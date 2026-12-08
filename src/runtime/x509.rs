//! Pure-Rust X.509 DER/PEM parser, path verifier, and hostname checker (ADR 0007).
//!
//! Independent of OpenSSL X.509 verification:
//! - `MAX_CHAIN_SIGNATURE_CHECKS = 100`
//! - `alreadyInChain` cycle detection (`CycleDetected`)
//! - SAN-only `verify_hostname` (ignores legacy Common Name)
//! - Nested EKU and `pathlen` validation
//! - Distrusted SPKI SHA-256 blocklist
//! - Linux PEM root loading (6 files + 2 dirs with symlink dedup) and macOS Trust boundary

use std::collections::BTreeSet;
use std::fmt;
#[cfg(not(target_os = "linux"))]
use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;

use crate::runtime::crypto::{
    Sha256, ecdsa_p256_sha256_sign, ecdsa_p256_sha256_verify, p256_public_key_from_scalar,
    rsa_pkcs1v15_sha256_verify,
};

/// Maximum signature checks allowed across X.509 path building/verification (Go `maxChainSignatureChecks`).
pub const MAX_CHAIN_SIGNATURE_CHECKS: usize = 100;
/// Maximum RSA modulus bit-length accepted during verification.
pub const DEFAULT_MAX_RSA_KEY_SIZE: usize = 8192;

/// Standard Linux CA bundle file paths (matching Go `crypto/x509/root_linux.go`).
pub const LINUX_CERT_FILES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

/// Standard Linux CA certificate directory paths (matching Go `crypto/x509/root.go`).
pub const LINUX_CERT_DIRS: &[&str] = &["/etc/ssl/certs", "/etc/pki/tls/certs"];

/// Extended Key Usage (EKU) purpose identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtKeyUsage {
    Any,
    ServerAuth,
    ClientAuth,
    CodeSigning,
    EmailProtection,
    Oid(String),
}

impl ExtKeyUsage {
    fn from_oid_bytes(oid_der: &[u8]) -> Self {
        match oid_der {
            [0x55, 0x1d, 0x25, 0x00] => Self::Any,
            [0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01] => Self::ServerAuth,
            [0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02] => Self::ClientAuth,
            [0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x03] => Self::CodeSigning,
            [0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x04] => Self::EmailProtection,
            other => Self::Oid(format_oid_bytes(other)),
        }
    }

    fn to_oid_bytes(&self) -> Vec<u8> {
        match self {
            Self::Any => vec![0x55, 0x1d, 0x25, 0x00],
            Self::ServerAuth => vec![0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01],
            Self::ClientAuth => vec![0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02],
            Self::CodeSigning => vec![0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x03],
            Self::EmailProtection => vec![0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x04],
            Self::Oid(_) => vec![0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01],
        }
    }
}

/// Errors returned by X.509 parsing or path verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    MalformedCertificate,
    Expired,
    NotYetValid,
    UnknownAuthority,
    CycleDetected,
    TooManySignatureChecks,
    HostnameMismatch,
    InvalidPathLen,
    KeyUsageMismatch,
    NestedEkuMismatch,
    InvalidSignature,
    DistrustedSpki,
    WeakKey,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedCertificate => f.write_str("malformed X.509 certificate"),
            Self::Expired => f.write_str("certificate has expired"),
            Self::NotYetValid => f.write_str("certificate is not yet valid"),
            Self::UnknownAuthority => f.write_str("certificate signed by unknown authority"),
            Self::CycleDetected => f.write_str("cyclic certificate chain detected"),
            Self::TooManySignatureChecks => {
                f.write_str("exceeded maximum chain signature checks (100)")
            }
            Self::HostnameMismatch => f.write_str("hostname does not match any SAN entry"),
            Self::InvalidPathLen => f.write_str("BasicConstraints pathLenConstraint violated"),
            Self::KeyUsageMismatch => f.write_str("certificate key usage invalid for CA/leaf"),
            Self::NestedEkuMismatch => f.write_str("nested extended key usage mismatch"),
            Self::InvalidSignature => f.write_str("certificate signature verification failed"),
            Self::DistrustedSpki => f.write_str("certificate SPKI hash is distrusted"),
            Self::WeakKey => f.write_str("certificate public key violates size constraints"),
        }
    }
}

impl std::error::Error for VerifyError {}

/// Parsed public key inside SubjectPublicKeyInfo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicKey {
    EcP256 {
        uncompressed: Vec<u8>,
    },
    Rsa {
        modulus: Vec<u8>,
        exponent: Vec<u8>,
    },
    Other {
        oid: Vec<u8>,
        raw_bitstring: Vec<u8>,
    },
}

/// Parsed signature algorithm OID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureAlgorithm {
    EcdsaWithSha256,
    RsaSha256,
    Other(Vec<u8>),
}

/// Subject Alternative Name entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SanEntry {
    Dns(String),
    Ip(IpAddr),
}

/// Parsed X.509 v3 certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Certificate {
    pub raw_der: Vec<u8>,
    pub tbs_der: Vec<u8>,
    pub serial_number: Vec<u8>,
    pub sig_alg: SignatureAlgorithm,
    pub signature: Vec<u8>,
    pub issuer_raw: Vec<u8>,
    pub subject_raw: Vec<u8>,
    pub subject_cn: Option<String>,
    pub not_before: i64,
    pub not_after: i64,
    pub spki_raw: Vec<u8>,
    pub public_key: PublicKey,
    pub is_ca: bool,
    pub has_basic_constraints: bool,
    pub max_path_len: Option<usize>,
    pub key_usage_cert_sign: Option<bool>,
    pub ekus: Vec<ExtKeyUsage>,
    pub sans: Vec<SanEntry>,
}

impl Certificate {
    /// Parses a single DER-encoded X.509 certificate.
    pub fn from_der(der: &[u8]) -> Result<Self, VerifyError> {
        let (outer, rest) = read_tlv(der)?;
        if !rest.is_empty() || outer.tag != 0x30 {
            return Err(VerifyError::MalformedCertificate);
        }
        let mut cursor = outer.value;
        let (tbs_tlv, after_tbs) = read_tlv(cursor)?;
        if tbs_tlv.tag != 0x30 {
            return Err(VerifyError::MalformedCertificate);
        }
        let tbs_len = cursor.len() - after_tbs.len();
        let tbs_der = cursor[..tbs_len].to_vec();
        cursor = after_tbs;

        let (alg_tlv, after_alg) = read_tlv(cursor)?;
        let sig_alg = parse_sig_alg(alg_tlv)?;
        cursor = after_alg;

        let (sig_tlv, tail) = read_tlv(cursor)?;
        if !tail.is_empty()
            || sig_tlv.tag != 0x03
            || sig_tlv.value.is_empty()
            || sig_tlv.value[0] != 0
        {
            return Err(VerifyError::MalformedCertificate);
        }
        let signature = sig_tlv.value[1..].to_vec();

        // Parse TBSCertificate fields
        let mut tc = tbs_tlv.value;
        // Optional [0] version
        if let Some((ver_tlv, next)) = read_tlv(tc).ok().filter(|(t, _)| t.tag == 0xA0) {
            let _ = ver_tlv;
            tc = next;
        }
        let (serial_tlv, tc) = read_tlv(tc)?;
        if serial_tlv.tag != 0x02 {
            return Err(VerifyError::MalformedCertificate);
        }
        let serial_number = serial_tlv.value.to_vec();

        let (_tbs_alg_tlv, tc) = read_tlv(tc)?;
        let (issuer_tlv, tc_after_issuer) = read_tlv(tc)?;
        let issuer_raw = tc[..tc.len() - tc_after_issuer.len()].to_vec();
        let (validity_tlv, tc) = read_tlv(tc_after_issuer)?;
        let (not_before, not_after) = parse_validity(validity_tlv)?;

        let (subject_tlv, tc_after_subject) = read_tlv(tc)?;
        let subject_raw = tc[..tc.len() - tc_after_subject.len()].to_vec();
        let subject_cn = extract_cn_from_name(subject_tlv.value);

        let (spki_tlv, mut tc) = read_tlv(tc_after_subject)?;
        let spki_raw = tc_after_subject[..tc_after_subject.len() - tc.len()].to_vec();
        let public_key = parse_spki(spki_tlv)?;

        let mut is_ca = false;
        let mut has_basic_constraints = false;
        let mut max_path_len = None;
        let mut key_usage_cert_sign = None;
        let mut ekus = Vec::new();
        let mut sans = Vec::new();

        // Optional issuerUniqueID [1], subjectUniqueID [2], extensions [3]
        while !tc.is_empty() {
            let (opt_tlv, next) = read_tlv(tc)?;
            tc = next;
            if opt_tlv.tag == 0xA3 {
                let (exts_seq, exts_tail) = read_tlv(opt_tlv.value)?;
                if exts_seq.tag != 0x30 || !exts_tail.is_empty() {
                    return Err(VerifyError::MalformedCertificate);
                }
                let mut ec = exts_seq.value;
                while !ec.is_empty() {
                    let (ext_tlv, next_ec) = read_tlv(ec)?;
                    ec = next_ec;
                    if ext_tlv.tag != 0x30 {
                        return Err(VerifyError::MalformedCertificate);
                    }
                    parse_extension(
                        ext_tlv.value,
                        &mut is_ca,
                        &mut has_basic_constraints,
                        &mut max_path_len,
                        &mut key_usage_cert_sign,
                        &mut ekus,
                        &mut sans,
                    )?;
                }
            }
        }
        let _ = issuer_tlv;

        Ok(Self {
            raw_der: der.to_vec(),
            tbs_der,
            serial_number,
            sig_alg,
            signature,
            issuer_raw,
            subject_raw,
            subject_cn,
            not_before,
            not_after,
            spki_raw,
            public_key,
            is_ca,
            has_basic_constraints,
            max_path_len,
            key_usage_cert_sign,
            ekus,
            sans,
        })
    }

    /// Parses all `BEGIN CERTIFICATE` blocks from a PEM string.
    pub fn from_pem(pem: &str) -> Result<Vec<Self>, VerifyError> {
        let mut certs = Vec::new();
        let mut in_block = false;
        let mut b64 = String::new();
        for line in pem.lines() {
            let t = line.trim();
            if t == "-----BEGIN CERTIFICATE-----" {
                in_block = true;
                b64.clear();
            } else if t == "-----END CERTIFICATE-----" {
                if in_block {
                    let der = base64_decode(&b64)?;
                    certs.push(Self::from_der(&der)?);
                    in_block = false;
                }
            } else if in_block {
                b64.push_str(t);
            }
        }
        Ok(certs)
    }

    /// Computes the SHA-256 digest of the DER-encoded SubjectPublicKeyInfo (`spki_raw`).
    #[must_use]
    pub fn spki_sha256(&self) -> [u8; 32] {
        Sha256::digest(&self.spki_raw)
    }

    /// Verifies `host` strictly against SAN (`SubjectAltName`) entries, ignoring legacy CN.
    pub fn verify_hostname(&self, host: &str) -> Result<(), VerifyError> {
        let normalized = host.trim_end_matches('.').to_ascii_lowercase();
        if normalized.is_empty() || self.sans.is_empty() {
            return Err(VerifyError::HostnameMismatch);
        }

        if let Ok(ip) = normalized.parse::<IpAddr>() {
            for san in &self.sans {
                if let SanEntry::Ip(san_ip) = san
                    && *san_ip == ip
                {
                    return Ok(());
                }
            }
            return Err(VerifyError::HostnameMismatch);
        }

        for san in &self.sans {
            if let SanEntry::Dns(pattern) = san
                && match_dns_hostname(&pattern.to_ascii_lowercase(), &normalized)
            {
                return Ok(());
            }
        }
        Err(VerifyError::HostnameMismatch)
    }

    /// Cryptographically verifies `self`'s signature using `parent`'s public key.
    pub fn check_signature_from(&self, parent: &Self) -> Result<(), VerifyError> {
        match (&self.sig_alg, &parent.public_key) {
            (SignatureAlgorithm::EcdsaWithSha256, PublicKey::EcP256 { uncompressed }) => {
                ecdsa_p256_sha256_verify(uncompressed, &self.tbs_der, &self.signature)
                    .map_err(|_| VerifyError::InvalidSignature)
            }
            (SignatureAlgorithm::RsaSha256, PublicKey::Rsa { modulus, exponent }) => {
                let bits = modulus.iter().skip_while(|&&b| b == 0).count() * 8;
                if !(1024..=DEFAULT_MAX_RSA_KEY_SIZE).contains(&bits) {
                    return Err(VerifyError::WeakKey);
                }
                rsa_pkcs1v15_sha256_verify(modulus, exponent, &self.tbs_der, &self.signature)
                    .map_err(|_| VerifyError::InvalidSignature)
            }
            _ => Err(VerifyError::InvalidSignature),
        }
    }
}

fn match_dns_hostname(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim_end_matches('.');
    if pattern == host {
        return true;
    }
    let Some(rest) = pattern.strip_prefix("*.") else {
        return false;
    };
    if rest.is_empty() || !rest.contains('.') {
        return false;
    }
    let Some((first_label, tail)) = host.split_once('.') else {
        return false;
    };
    !first_label.is_empty() && tail == rest
}

/// Pool of trusted root CA certificates.
#[derive(Debug, Clone, Default)]
pub struct CertPool {
    certs: Vec<Certificate>,
    system_trust: bool,
}

impl CertPool {
    /// Creates an empty certificate pool.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            certs: Vec::new(),
            system_trust: false,
        }
    }

    /// Returns `true` if this pool delegates trust evaluation to the OS trust store (macOS `Security.framework`).
    #[must_use]
    pub const fn is_system_trust(&self) -> bool {
        self.system_trust
    }

    /// Adds a parsed certificate to the pool.
    pub fn add_cert(&mut self, cert: Certificate) {
        if !self.certs.iter().any(|c| c.raw_der == cert.raw_der) {
            self.certs.push(cert);
        }
    }

    /// Parses PEM certificates from `pem` and adds valid entries to the pool.
    pub fn add_pem(&mut self, pem: &str) -> usize {
        let mut added = 0usize;
        if let Ok(list) = Certificate::from_pem(pem) {
            for cert in list {
                let prev = self.certs.len();
                self.add_cert(cert);
                if self.certs.len() > prev {
                    added += 1;
                }
            }
        }
        added
    }

    /// Returns all certificates in the pool.
    #[must_use]
    pub fn certs(&self) -> &[Certificate] {
        &self.certs
    }

    /// Loads root PEM certificates from standard Linux paths and `SSL_CERT_FILE`/`SSL_CERT_DIR`,
    /// deduplicating symlink targets.
    #[must_use]
    pub fn load_linux_roots() -> Self {
        #[cfg(target_os = "linux")]
        let (file_env, dir_env) = (
            crate::runtime::os::linux::lookup_env("SSL_CERT_FILE"),
            crate::runtime::os::linux::lookup_env("SSL_CERT_DIR"),
        );
        #[cfg(not(target_os = "linux"))]
        let (file_env, dir_env) = (
            std::env::var("SSL_CERT_FILE").ok(),
            std::env::var("SSL_CERT_DIR").ok(),
        );

        let mut files: Vec<PathBuf> = Vec::new();
        if let Some(f) = file_env {
            files.push(PathBuf::from(f));
        }
        files.extend(LINUX_CERT_FILES.iter().map(PathBuf::from));

        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(d) = dir_env {
            for part in d.split(':') {
                if !part.is_empty() {
                    dirs.push(PathBuf::from(part));
                }
            }
        }
        dirs.extend(LINUX_CERT_DIRS.iter().map(PathBuf::from));

        Self::load_linux_roots_from_paths(&files, &dirs)
    }

    /// Loads PEM root certificates from explicit `files` and `dirs` with symlink deduplication.
    #[must_use]
    pub fn load_linux_roots_from_paths(files: &[PathBuf], dirs: &[PathBuf]) -> Self {
        let mut pool = Self::new();
        let mut seen_canon = BTreeSet::new();

        #[cfg(target_os = "linux")]
        {
            use crate::runtime::os::linux;
            for path in files {
                if let Ok(canon) = linux::canonicalize(path)
                    && seen_canon.insert(canon.clone())
                    && let Ok(pem) = linux::read_to_string(&canon)
                    && pool.add_pem(&pem) > 0
                {
                    break;
                }
            }

            for dir in dirs {
                if let Ok(names) = linux::read_dir_names(dir) {
                    for name in names {
                        let p = dir.join(name);
                        if let Ok(canon) = linux::canonicalize(&p)
                            && linux::is_file(&canon)
                            && seen_canon.insert(canon.clone())
                            && let Ok(pem) = linux::read_to_string(&canon)
                        {
                            pool.add_pem(&pem);
                        }
                    }
                }
            }
        }

        #[cfg(not(target_os = "linux"))]
        {
            for path in files {
                if let Ok(canon) = fs::canonicalize(path)
                    && seen_canon.insert(canon.clone())
                    && let Ok(pem) = fs::read_to_string(&canon)
                    && pool.add_pem(&pem) > 0
                {
                    break;
                }
            }

            for dir in dirs {
                if let Ok(entries) = fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if let Ok(canon) = fs::canonicalize(&p)
                            && canon.is_file()
                            && seen_canon.insert(canon.clone())
                            && let Ok(pem) = fs::read_to_string(&canon)
                        {
                            pool.add_pem(&pem);
                        }
                    }
                }
            }
        }

        pool
    }

    /// Loads system root certificates for the current OS.
    #[must_use]
    pub fn load_system_roots() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::load_linux_roots()
        }
        #[cfg(target_os = "macos")]
        {
            Self {
                certs: Vec::new(),
                system_trust: true,
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_trust {
    use core::ffi::c_void;
    use core::ptr;

    use super::{Certificate, VerifyError, VerifyOptions, VerifyReport};

    type CFTypeRef = *const c_void;
    type CFAllocatorRef = CFTypeRef;
    type CFArrayRef = CFTypeRef;
    type CFMutableArrayRef = *mut c_void;
    type CFDataRef = CFTypeRef;
    type CFStringRef = CFTypeRef;
    type CFDateRef = CFTypeRef;
    type CFErrorRef = CFTypeRef;
    type SecCertificateRef = CFTypeRef;
    type SecPolicyRef = CFTypeRef;
    type SecTrustRef = CFTypeRef;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const APPLE_EPOCH_UNIX_SECS: i64 = 978_307_200;
    const ERR_SEC_CERTIFICATE_EXPIRED: isize = -67818;
    const ERR_SEC_HOST_NAME_MISMATCH: isize = -67602;
    const ERR_SEC_NOT_TRUSTED: isize = -67843;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFArrayCreateMutable(
            allocator: CFAllocatorRef,
            capacity: isize,
            callbacks: *const c_void,
        ) -> CFMutableArrayRef;
        fn CFArrayAppendValue(the_array: CFMutableArrayRef, value: *const c_void);
        fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
        fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: isize) -> CFDataRef;
        fn CFDataGetLength(the_data: CFDataRef) -> isize;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFDateCreate(allocator: CFAllocatorRef, at: f64) -> CFDateRef;
        fn CFErrorGetCode(err: CFErrorRef) -> isize;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecCertificateCreateWithData(
            allocator: CFAllocatorRef,
            data: CFDataRef,
        ) -> SecCertificateRef;
        fn SecCertificateCopyData(certificate: SecCertificateRef) -> CFDataRef;
        fn SecPolicyCreateSSL(server: u8, hostname: CFStringRef) -> SecPolicyRef;
        fn SecTrustCreateWithCertificates(
            certificates: CFTypeRef,
            policies: CFTypeRef,
            trust: *mut SecTrustRef,
        ) -> i32;
        fn SecTrustSetVerifyDate(trust: SecTrustRef, verify_date: CFDateRef) -> i32;
        fn SecTrustEvaluateWithError(trust: SecTrustRef, error: *mut CFErrorRef) -> u8;
        fn SecTrustCopyCertificateChain(trust: SecTrustRef) -> CFArrayRef;
    }

    struct CfOwned(CFTypeRef);

    impl CfOwned {
        fn from_nonnull(ptr: CFTypeRef) -> Option<Self> {
            (!ptr.is_null()).then_some(Self(ptr))
        }

        const fn as_raw(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for CfOwned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn cert_to_sec_ref(der: &[u8]) -> Result<CfOwned, VerifyError> {
        let len = isize::try_from(der.len()).map_err(|_| VerifyError::MalformedCertificate)?;
        let data = CfOwned::from_nonnull(unsafe { CFDataCreate(ptr::null(), der.as_ptr(), len) })
            .ok_or(VerifyError::MalformedCertificate)?;
        CfOwned::from_nonnull(unsafe { SecCertificateCreateWithData(ptr::null(), data.as_raw()) })
            .ok_or(VerifyError::MalformedCertificate)
    }

    pub fn verify_system_trust(
        leaf: &Certificate,
        opts: &VerifyOptions<'_>,
    ) -> Result<VerifyReport, VerifyError> {
        let certs_arr = unsafe { CFArrayCreateMutable(ptr::null(), 0, ptr::null()) };
        let certs_guard =
            CfOwned::from_nonnull(certs_arr.cast_const()).ok_or(VerifyError::UnknownAuthority)?;

        let mut retained_items: Vec<CfOwned> = Vec::with_capacity(1 + opts.intermediates.len());
        let leaf_ref = cert_to_sec_ref(&leaf.raw_der)?;
        unsafe { CFArrayAppendValue(certs_arr, leaf_ref.as_raw()) };
        retained_items.push(leaf_ref);

        for inter in opts.intermediates {
            let inter_ref = cert_to_sec_ref(&inter.raw_der)?;
            unsafe { CFArrayAppendValue(certs_arr, inter_ref.as_raw()) };
            retained_items.push(inter_ref);
        }

        let host_cf = if let Some(dns) = opts.dns_name {
            let len = isize::try_from(dns.len()).map_err(|_| VerifyError::HostnameMismatch)?;
            Some(
                CfOwned::from_nonnull(unsafe {
                    CFStringCreateWithBytes(
                        ptr::null(),
                        dns.as_ptr(),
                        len,
                        K_CF_STRING_ENCODING_UTF8,
                        0,
                    )
                })
                .ok_or(VerifyError::HostnameMismatch)?,
            )
        } else {
            None
        };

        let policy_ref = CfOwned::from_nonnull(unsafe {
            SecPolicyCreateSSL(1, host_cf.as_ref().map_or(ptr::null(), CfOwned::as_raw))
        })
        .ok_or(VerifyError::UnknownAuthority)?;

        let policies_arr = unsafe { CFArrayCreateMutable(ptr::null(), 1, ptr::null()) };
        let policies_guard = CfOwned::from_nonnull(policies_arr.cast_const())
            .ok_or(VerifyError::UnknownAuthority)?;
        unsafe { CFArrayAppendValue(policies_arr, policy_ref.as_raw()) };

        let mut trust_raw: SecTrustRef = ptr::null();
        let status = unsafe {
            SecTrustCreateWithCertificates(
                certs_guard.as_raw(),
                policies_guard.as_raw(),
                &raw mut trust_raw,
            )
        };
        if status != 0 || trust_raw.is_null() {
            return Err(VerifyError::UnknownAuthority);
        }
        let trust_guard = CfOwned(trust_raw);

        let cf_secs = (opts.current_time_secs - APPLE_EPOCH_UNIX_SECS) as f64;
        let date_ref = CfOwned::from_nonnull(unsafe { CFDateCreate(ptr::null(), cf_secs) })
            .ok_or(VerifyError::UnknownAuthority)?;
        if unsafe { SecTrustSetVerifyDate(trust_guard.as_raw(), date_ref.as_raw()) } != 0 {
            return Err(VerifyError::UnknownAuthority);
        }

        let mut err_raw: CFErrorRef = ptr::null();
        let trusted = unsafe { SecTrustEvaluateWithError(trust_guard.as_raw(), &raw mut err_raw) };
        let err_guard = CfOwned::from_nonnull(err_raw);
        if trusted == 0 {
            let code = err_guard.as_ref().map_or(ERR_SEC_NOT_TRUSTED, |e| unsafe {
                CFErrorGetCode(e.as_raw())
            });
            return Err(match code {
                ERR_SEC_CERTIFICATE_EXPIRED => VerifyError::Expired,
                ERR_SEC_HOST_NAME_MISMATCH => VerifyError::HostnameMismatch,
                ERR_SEC_NOT_TRUSTED => VerifyError::UnknownAuthority,
                _ => VerifyError::UnknownAuthority,
            });
        }

        let chain_ref =
            CfOwned::from_nonnull(unsafe { SecTrustCopyCertificateChain(trust_guard.as_raw()) })
                .ok_or(VerifyError::UnknownAuthority)?;

        let count = unsafe { CFArrayGetCount(chain_ref.as_raw()) };
        if count <= 0 {
            return Err(VerifyError::UnknownAuthority);
        }
        let mut parsed_chain = Vec::with_capacity(count as usize);
        for i in 0..count {
            let sec_cert = unsafe { CFArrayGetValueAtIndex(chain_ref.as_raw(), i) };
            let data_ref = CfOwned::from_nonnull(unsafe { SecCertificateCopyData(sec_cert) })
                .ok_or(VerifyError::MalformedCertificate)?;
            let dlen = unsafe { CFDataGetLength(data_ref.as_raw()) };
            if dlen <= 0 {
                return Err(VerifyError::MalformedCertificate);
            }
            let dptr = unsafe { CFDataGetBytePtr(data_ref.as_raw()) };
            let der = unsafe { core::slice::from_raw_parts(dptr, dlen as usize) };
            parsed_chain.push(Certificate::from_der(der)?);
        }

        drop(retained_items);
        Ok(VerifyReport {
            chains: vec![parsed_chain],
            signature_checks: count as usize,
        })
    }
}

/// Verification options for [`verify_certificate`].
pub struct VerifyOptions<'a> {
    pub roots: &'a CertPool,
    pub intermediates: &'a [Certificate],
    pub dns_name: Option<&'a str>,
    pub current_time_secs: i64,
    pub key_usages: &'a [ExtKeyUsage],
    pub distrusted_spki_hashes: &'a [[u8; 32]],
}

/// Successful verification result including built chains and signature check count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyReport {
    pub chains: Vec<Vec<Certificate>>,
    pub signature_checks: usize,
}

/// Verifies `leaf` against `opts` using Go-compatible X.509 path validation rules.
pub fn verify_certificate(
    leaf: &Certificate,
    opts: &VerifyOptions<'_>,
) -> Result<VerifyReport, VerifyError> {
    if opts.distrusted_spki_hashes.contains(&leaf.spki_sha256()) {
        return Err(VerifyError::DistrustedSpki);
    }
    if opts.current_time_secs < leaf.not_before {
        return Err(VerifyError::NotYetValid);
    }
    if opts.current_time_secs > leaf.not_after {
        return Err(VerifyError::Expired);
    }
    check_key_size(leaf)?;
    check_eku(leaf, opts.key_usages, true)?;

    if let Some(host) = opts.dns_name {
        leaf.verify_hostname(host)?;
    }

    #[cfg(target_os = "macos")]
    if opts.roots.is_system_trust() {
        let report = macos_trust::verify_system_trust(leaf, opts)?;
        for verified in &report.chains {
            check_chain_no_cycles(verified)?;
            validate_chain_constraints(verified, opts)?;
        }
        return Ok(report);
    }

    let mut sig_checks = 0usize;
    let mut chain = vec![leaf.clone()];
    let mut chains = Vec::new();
    let mut last_err: Option<VerifyError> = None;

    build_chains(
        leaf,
        opts,
        &mut chain,
        &mut sig_checks,
        &mut chains,
        &mut last_err,
    )?;

    if chains.is_empty() {
        return Err(last_err.unwrap_or(VerifyError::UnknownAuthority));
    }

    // Check pathlen and nested EKU across the verified chain(s).
    for verified in &chains {
        validate_chain_constraints(verified, opts)?;
    }

    Ok(VerifyReport {
        chains,
        signature_checks: sig_checks,
    })
}

fn check_key_size(cert: &Certificate) -> Result<(), VerifyError> {
    if let PublicKey::Rsa { modulus, .. } = &cert.public_key {
        let bits = modulus.iter().skip_while(|&&b| b == 0).count() * 8;
        if !(1024..=DEFAULT_MAX_RSA_KEY_SIZE).contains(&bits) {
            return Err(VerifyError::WeakKey);
        }
    }
    Ok(())
}

fn check_eku(
    cert: &Certificate,
    requested: &[ExtKeyUsage],
    is_leaf: bool,
) -> Result<(), VerifyError> {
    if requested.is_empty() || cert.ekus.is_empty() {
        return Ok(());
    }
    if requested.contains(&ExtKeyUsage::Any) || cert.ekus.contains(&ExtKeyUsage::Any) {
        return Ok(());
    }
    let ok = requested.iter().any(|req| cert.ekus.contains(req));
    if ok {
        Ok(())
    } else if is_leaf {
        Err(VerifyError::KeyUsageMismatch)
    } else {
        Err(VerifyError::NestedEkuMismatch)
    }
}

fn already_in_chain(chain: &[Certificate], candidate: &Certificate) -> bool {
    chain.iter().any(|c| {
        c.raw_der == candidate.raw_der
            || (c.subject_raw == candidate.subject_raw
                && c.spki_raw == candidate.spki_raw
                && c.sans == candidate.sans)
    })
}

#[cfg(target_os = "macos")]
fn check_chain_no_cycles(chain: &[Certificate]) -> Result<(), VerifyError> {
    for i in 0..chain.len() {
        if already_in_chain(&chain[..i], &chain[i]) {
            return Err(VerifyError::CycleDetected);
        }
    }
    Ok(())
}

fn validate_chain_constraints(
    chain: &[Certificate],
    opts: &VerifyOptions<'_>,
) -> Result<(), VerifyError> {
    // chain[0] = leaf, chain[1..n-1] = intermediates, chain[n-1] = root
    for (idx, cert) in chain.iter().enumerate() {
        if opts.distrusted_spki_hashes.contains(&cert.spki_sha256()) {
            return Err(VerifyError::DistrustedSpki);
        }
        if opts.current_time_secs < cert.not_before {
            return Err(VerifyError::NotYetValid);
        }
        if opts.current_time_secs > cert.not_after {
            return Err(VerifyError::Expired);
        }
        check_key_size(cert)?;
        if idx > 0 {
            if !cert.is_ca || cert.key_usage_cert_sign == Some(false) {
                return Err(VerifyError::KeyUsageMismatch);
            }
            if let Some(max_len) = cert.max_path_len {
                let intermediates_below = idx - 1;
                if intermediates_below > max_len {
                    return Err(VerifyError::InvalidPathLen);
                }
            }
            check_eku(cert, opts.key_usages, false)?;
        }
    }
    Ok(())
}

fn build_chains(
    current: &Certificate,
    opts: &VerifyOptions<'_>,
    chain: &mut Vec<Certificate>,
    sig_checks: &mut usize,
    out_chains: &mut Vec<Vec<Certificate>>,
    last_err: &mut Option<VerifyError>,
) -> Result<(), VerifyError> {
    // 1. Check trusted roots first.
    for root in opts.roots.certs() {
        if root.subject_raw != current.issuer_raw {
            continue;
        }
        *sig_checks += 1;
        if *sig_checks > MAX_CHAIN_SIGNATURE_CHECKS {
            return Err(VerifyError::TooManySignatureChecks);
        }
        if current.check_signature_from(root).is_ok() {
            let mut full = chain.clone();
            if root.raw_der != current.raw_der {
                full.push(root.clone());
            }
            out_chains.push(full);
            return Ok(());
        }
        *last_err = Some(VerifyError::InvalidSignature);
    }

    // 2. Try intermediates.
    for inter in opts.intermediates {
        if inter.subject_raw != current.issuer_raw {
            continue;
        }
        if already_in_chain(chain, inter) {
            *last_err = Some(VerifyError::CycleDetected);
            continue;
        }
        *sig_checks += 1;
        if *sig_checks > MAX_CHAIN_SIGNATURE_CHECKS {
            return Err(VerifyError::TooManySignatureChecks);
        }
        if let Err(e) = current.check_signature_from(inter) {
            *last_err = Some(e);
            continue;
        }
        chain.push(inter.clone());
        build_chains(inter, opts, chain, sig_checks, out_chains, last_err)?;
        chain.pop();
        if !out_chains.is_empty() {
            return Ok(());
        }
    }

    Ok(())
}

// ============================================================================
// ASN.1 DER & PEM Decoding Helpers
// ============================================================================

struct DerTlv<'a> {
    tag: u8,
    value: &'a [u8],
}

fn read_tlv(input: &[u8]) -> Result<(DerTlv<'_>, &[u8]), VerifyError> {
    if input.len() < 2 {
        return Err(VerifyError::MalformedCertificate);
    }
    let tag = input[0];
    let len_byte = input[1];
    let (len, hdr_len) = if (len_byte & 0x80) == 0 {
        (usize::from(len_byte), 2usize)
    } else {
        let num_octets = usize::from(len_byte & 0x7f);
        if num_octets == 0 || num_octets > 4 || input.len() < 2 + num_octets {
            return Err(VerifyError::MalformedCertificate);
        }
        let mut l = 0usize;
        for &b in &input[2..2 + num_octets] {
            l = (l << 8) | usize::from(b);
        }
        // Reject non-canonical DER lengths
        if l < 128 {
            return Err(VerifyError::MalformedCertificate);
        }
        (l, 2 + num_octets)
    };
    if hdr_len + len > input.len() {
        return Err(VerifyError::MalformedCertificate);
    }
    Ok((
        DerTlv {
            tag,
            value: &input[hdr_len..hdr_len + len],
        },
        &input[hdr_len + len..],
    ))
}

fn parse_sig_alg(tlv: DerTlv<'_>) -> Result<SignatureAlgorithm, VerifyError> {
    if tlv.tag != 0x30 {
        return Err(VerifyError::MalformedCertificate);
    }
    let (oid_tlv, _) = read_tlv(tlv.value)?;
    if oid_tlv.tag != 0x06 {
        return Err(VerifyError::MalformedCertificate);
    }
    match oid_tlv.value {
        // 1.2.840.10045.4.3.2 (ecdsa-with-SHA256)
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02] => Ok(SignatureAlgorithm::EcdsaWithSha256),
        // 1.2.840.113549.1.1.11 (sha256WithRSAEncryption)
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b] => Ok(SignatureAlgorithm::RsaSha256),
        other => Ok(SignatureAlgorithm::Other(other.to_vec())),
    }
}

fn parse_spki(tlv: DerTlv<'_>) -> Result<PublicKey, VerifyError> {
    if tlv.tag != 0x30 {
        return Err(VerifyError::MalformedCertificate);
    }
    let (alg_seq, rest) = read_tlv(tlv.value)?;
    let (bitstr, tail) = read_tlv(rest)?;
    if alg_seq.tag != 0x30 || bitstr.tag != 0x03 || !tail.is_empty() || bitstr.value.is_empty() {
        return Err(VerifyError::MalformedCertificate);
    }
    let key_bytes = &bitstr.value[1..];
    let (oid_tlv, alg_rest) = read_tlv(alg_seq.value)?;
    if oid_tlv.tag != 0x06 {
        return Err(VerifyError::MalformedCertificate);
    }
    // 1.2.840.10045.2.1 (id-ecPublicKey) + 1.2.840.10045.3.1.7 (prime256v1)
    if oid_tlv.value == [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]
        && let Ok((curve_oid, _)) = read_tlv(alg_rest)
        && curve_oid.tag == 0x06
        && curve_oid.value == [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]
    {
        return Ok(PublicKey::EcP256 {
            uncompressed: key_bytes.to_vec(),
        });
    }
    // 1.2.840.113549.1.1.1 (rsaEncryption)
    if oid_tlv.value == [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01] {
        let (rsa_seq, _) = read_tlv(key_bytes)?;
        if rsa_seq.tag != 0x30 {
            return Err(VerifyError::MalformedCertificate);
        }
        let (mod_tlv, rem) = read_tlv(rsa_seq.value)?;
        let (exp_tlv, _) = read_tlv(rem)?;
        if mod_tlv.tag != 0x02 || exp_tlv.tag != 0x02 {
            return Err(VerifyError::MalformedCertificate);
        }
        return Ok(PublicKey::Rsa {
            modulus: mod_tlv.value.to_vec(),
            exponent: exp_tlv.value.to_vec(),
        });
    }
    Ok(PublicKey::Other {
        oid: oid_tlv.value.to_vec(),
        raw_bitstring: key_bytes.to_vec(),
    })
}

fn parse_validity(tlv: DerTlv<'_>) -> Result<(i64, i64), VerifyError> {
    if tlv.tag != 0x30 {
        return Err(VerifyError::MalformedCertificate);
    }
    let (nb_tlv, rest) = read_tlv(tlv.value)?;
    let (na_tlv, tail) = read_tlv(rest)?;
    if !tail.is_empty() {
        return Err(VerifyError::MalformedCertificate);
    }
    Ok((parse_asn1_time(nb_tlv)?, parse_asn1_time(na_tlv)?))
}

fn parse_asn1_time(tlv: DerTlv<'_>) -> Result<i64, VerifyError> {
    let s = std::str::from_utf8(tlv.value).map_err(|_| VerifyError::MalformedCertificate)?;
    let (year, rest) = match tlv.tag {
        // UTCTime: YYMMDDHHMMSSZ
        0x17 if s.len() >= 13 && s.ends_with('Z') => {
            let yy: i64 = s[0..2]
                .parse()
                .map_err(|_| VerifyError::MalformedCertificate)?;
            let yr = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            (yr, &s[2..12])
        }
        // GeneralizedTime: YYYYMMDDHHMMSSZ
        0x18 if s.len() >= 15 && s.ends_with('Z') => {
            let yr: i64 = s[0..4]
                .parse()
                .map_err(|_| VerifyError::MalformedCertificate)?;
            (yr, &s[4..14])
        }
        _ => return Err(VerifyError::MalformedCertificate),
    };
    let month: i64 = rest[0..2]
        .parse()
        .map_err(|_| VerifyError::MalformedCertificate)?;
    let day: i64 = rest[2..4]
        .parse()
        .map_err(|_| VerifyError::MalformedCertificate)?;
    let hour: i64 = rest[4..6]
        .parse()
        .map_err(|_| VerifyError::MalformedCertificate)?;
    let min: i64 = rest[6..8]
        .parse()
        .map_err(|_| VerifyError::MalformedCertificate)?;
    let sec: i64 = rest[8..10]
        .parse()
        .map_err(|_| VerifyError::MalformedCertificate)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(VerifyError::MalformedCertificate);
    }
    Ok(days_from_civil(year, month, day) * 86_400 + hour * 3600 + min * 60 + sec)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn extract_cn_from_name(mut name_seq: &[u8]) -> Option<String> {
    while !name_seq.is_empty() {
        let (rdn_set, next) = read_tlv(name_seq).ok()?;
        name_seq = next;
        let mut sc = rdn_set.value;
        while !sc.is_empty() {
            let (atv, snext) = read_tlv(sc).ok()?;
            sc = snext;
            let (oid, after_oid) = read_tlv(atv.value).ok()?;
            let (val, _) = read_tlv(after_oid).ok()?;
            // 2.5.4.3 = CN
            if oid.tag == 0x06 && oid.value == [0x55, 0x04, 0x03] {
                return std::str::from_utf8(val.value).ok().map(str::to_owned);
            }
        }
    }
    None
}

fn parse_extension(
    ext_bytes: &[u8],
    is_ca: &mut bool,
    has_basic_constraints: &mut bool,
    max_path_len: &mut Option<usize>,
    key_usage_cert_sign: &mut Option<bool>,
    ekus: &mut Vec<ExtKeyUsage>,
    sans: &mut Vec<SanEntry>,
) -> Result<(), VerifyError> {
    let (oid_tlv, mut rem) = read_tlv(ext_bytes)?;
    if oid_tlv.tag != 0x06 {
        return Err(VerifyError::MalformedCertificate);
    }
    if let Ok((crit_tlv, next)) = read_tlv(rem)
        && crit_tlv.tag == 0x01
    {
        rem = next;
    }
    let (oct_tlv, tail) = read_tlv(rem)?;
    if oct_tlv.tag != 0x04 || !tail.is_empty() {
        return Err(VerifyError::MalformedCertificate);
    }
    match oid_tlv.value {
        // BasicConstraints 2.5.29.19
        [0x55, 0x1d, 0x13] => {
            *has_basic_constraints = true;
            let (bc_seq, _) = read_tlv(oct_tlv.value)?;
            if bc_seq.tag != 0x30 {
                return Err(VerifyError::MalformedCertificate);
            }
            let mut bcur = bc_seq.value;
            if let Ok((ca_tlv, next)) = read_tlv(bcur)
                && ca_tlv.tag == 0x01
            {
                *is_ca = ca_tlv.value.first().is_some_and(|&b| b != 0);
                bcur = next;
            }
            if let Ok((plen_tlv, _)) = read_tlv(bcur)
                && plen_tlv.tag == 0x02
            {
                let mut plen = 0usize;
                for &b in plen_tlv.value {
                    plen = (plen << 8) | usize::from(b);
                }
                *max_path_len = Some(plen);
            }
        }
        // KeyUsage 2.5.29.15
        [0x55, 0x1d, 0x0f] => {
            let (ku_bs, _) = read_tlv(oct_tlv.value)?;
            if ku_bs.tag == 0x03 && ku_bs.value.len() >= 2 {
                // keyCertSign is bit 5 (0x04 in first byte)
                *key_usage_cert_sign = Some((ku_bs.value[1] & 0x04) != 0);
            }
        }
        // SubjectAltName 2.5.29.17
        [0x55, 0x1d, 0x11] => {
            let (san_seq, _) = read_tlv(oct_tlv.value)?;
            if san_seq.tag != 0x30 {
                return Err(VerifyError::MalformedCertificate);
            }
            let mut scur = san_seq.value;
            while !scur.is_empty() {
                let (gn, next) = read_tlv(scur)?;
                scur = next;
                match gn.tag {
                    // dNSName [2]
                    0x82 => {
                        if let Ok(s) = std::str::from_utf8(gn.value) {
                            sans.push(SanEntry::Dns(s.to_owned()));
                        }
                    }
                    // iPAddress [7]
                    0x87 => {
                        if gn.value.len() == 4 {
                            let b: [u8; 4] = gn.value.try_into().unwrap();
                            sans.push(SanEntry::Ip(IpAddr::from(b)));
                        } else if gn.value.len() == 16 {
                            let b: [u8; 16] = gn.value.try_into().unwrap();
                            sans.push(SanEntry::Ip(IpAddr::from(b)));
                        }
                    }
                    _ => {}
                }
            }
        }
        // ExtKeyUsage 2.5.29.37
        [0x55, 0x1d, 0x25] => {
            let (eku_seq, _) = read_tlv(oct_tlv.value)?;
            if eku_seq.tag != 0x30 {
                return Err(VerifyError::MalformedCertificate);
            }
            let mut ecur = eku_seq.value;
            while !ecur.is_empty() {
                let (oid, next) = read_tlv(ecur)?;
                ecur = next;
                if oid.tag == 0x06 {
                    ekus.push(ExtKeyUsage::from_oid_bytes(oid.value));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn format_oid_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let first = bytes[0] / 40;
    let second = bytes[0] % 40;
    let mut parts = vec![first.to_string(), second.to_string()];
    let mut val = 0u64;
    for &b in &bytes[1..] {
        val = (val << 7) | u64::from(b & 0x7f);
        if (b & 0x80) == 0 {
            parts.push(val.to_string());
            val = 0;
        }
    }
    parts.join(".")
}

fn base64_decode(input: &str) -> Result<Vec<u8>, VerifyError> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(VerifyError::MalformedCertificate),
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1u32 << bits) - 1;
        }
    }
    Ok(out)
}

// ============================================================================
// Pure-Rust X.509 Certificate Builder (for hermetic conformance & loopback tests)
// ============================================================================

/// Parameters for building a signed ECDSA P-256 X.509 v3 certificate.
pub struct CertBuilderParams {
    pub subject_cn: String,
    pub issuer_cn: String,
    pub serial: u64,
    pub not_before: i64,
    pub not_after: i64,
    pub is_ca: bool,
    pub max_path_len: Option<usize>,
    pub san_dns: Vec<String>,
    pub ekus: Vec<ExtKeyUsage>,
    pub subject_scalar: [u8; 32],
    pub issuer_scalar: [u8; 32],
}

/// Builds and signs a DER-encoded X.509 v3 certificate using ECDSA P-256 SHA-256.
#[must_use]
pub fn build_test_cert_and_key(params: &CertBuilderParams) -> Certificate {
    let pubkey = p256_public_key_from_scalar(&params.subject_scalar).expect("valid P-256 scalar");
    let tbs = encode_tbs(params, &pubkey);
    let sig = ecdsa_p256_sha256_sign(&params.issuer_scalar, &tbs).expect("P-256 sign succeeds");

    // ecdsaWithSHA256 AlgorithmIdentifier: 30 0a 06 08 2a 86 48 ce 3d 04 03 02
    let alg = [
        0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
    ];
    let mut sig_bs = Vec::with_capacity(sig.len() + 1);
    sig_bs.push(0x00);
    sig_bs.extend_from_slice(&sig);
    let sig_tlv = der_tlv(0x03, &sig_bs);

    let mut outer_body = Vec::with_capacity(tbs.len() + alg.len() + sig_tlv.len());
    outer_body.extend_from_slice(&tbs);
    outer_body.extend_from_slice(&alg);
    outer_body.extend_from_slice(&sig_tlv);
    let full_der = der_tlv(0x30, &outer_body);
    Certificate::from_der(&full_der).expect("self-built X.509 certificate parses")
}

fn der_tlv(tag: u8, val: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(val.len() + 6);
    out.push(tag);
    let len = val.len();
    if len < 128 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0x82);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x83);
        out.push(((len >> 16) & 0xff) as u8);
        out.push(((len >> 8) & 0xff) as u8);
        out.push((len & 0xff) as u8);
    }
    out.extend_from_slice(val);
    out
}

fn encode_cn_name(cn: &str) -> Vec<u8> {
    let oid = der_tlv(0x06, &[0x55, 0x04, 0x03]);
    let val = der_tlv(0x0c, cn.as_bytes());
    let mut atv_body = oid;
    atv_body.extend_from_slice(&val);
    let atv = der_tlv(0x30, &atv_body);
    let rdn = der_tlv(0x31, &atv);
    der_tlv(0x30, &rdn)
}

fn format_generalized_time(epoch_secs: i64) -> Vec<u8> {
    let days = epoch_secs.div_euclid(86_400);
    let rem = epoch_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let s = format!("{y:04}{m:02}{d:02}{hh:02}{mm:02}{ss:02}Z");
    der_tlv(0x18, s.as_bytes())
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

fn encode_tbs(params: &CertBuilderParams, pubkey: &[u8; 65]) -> Vec<u8> {
    let mut body = Vec::new();
    // [0] version v3 (INTEGER 2)
    body.extend_from_slice(&der_tlv(0xA0, &der_tlv(0x02, &[2])));
    // serialNumber
    let serial_bytes = params.serial.to_be_bytes();
    let first_nz = serial_bytes.iter().position(|&b| b != 0).unwrap_or(7);
    let mut s_slice = serial_bytes[first_nz..].to_vec();
    if s_slice[0] & 0x80 != 0 {
        s_slice.insert(0, 0);
    }
    body.extend_from_slice(&der_tlv(0x02, &s_slice));
    // signature AlgId (ecdsaWithSHA256)
    body.extend_from_slice(&[
        0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
    ]);
    // issuer & validity & subject
    body.extend_from_slice(&encode_cn_name(&params.issuer_cn));
    let mut val_body = format_generalized_time(params.not_before);
    val_body.extend_from_slice(&format_generalized_time(params.not_after));
    body.extend_from_slice(&der_tlv(0x30, &val_body));
    body.extend_from_slice(&encode_cn_name(&params.subject_cn));

    // SPKI: id-ecPublicKey + prime256v1
    let spki_alg = [
        0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86,
        0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
    ];
    let mut bs = Vec::with_capacity(66);
    bs.push(0x00);
    bs.extend_from_slice(pubkey);
    let mut spki_body = spki_alg.to_vec();
    spki_body.extend_from_slice(&der_tlv(0x03, &bs));
    body.extend_from_slice(&der_tlv(0x30, &spki_body));

    // Extensions [3]
    let mut exts = Vec::new();
    // BasicConstraints (2.5.29.19)
    let mut bc_body = Vec::new();
    if params.is_ca {
        bc_body.extend_from_slice(&der_tlv(0x01, &[0xff]));
        if let Some(plen) = params.max_path_len {
            bc_body.extend_from_slice(&der_tlv(0x02, &[plen as u8]));
        }
    }
    let bc_val = der_tlv(0x04, &der_tlv(0x30, &bc_body));
    let mut bc_ext = der_tlv(0x06, &[0x55, 0x1d, 0x13]);
    bc_ext.extend_from_slice(&der_tlv(0x01, &[0xff]));
    bc_ext.extend_from_slice(&bc_val);
    exts.extend_from_slice(&der_tlv(0x30, &bc_ext));

    // KeyUsage (2.5.29.15)
    let ku_byte = if params.is_ca { 0x06u8 } else { 0x80u8 };
    let ku_val = der_tlv(0x04, &der_tlv(0x03, &[0x01, ku_byte]));
    let mut ku_ext = der_tlv(0x06, &[0x55, 0x1d, 0x0f]);
    ku_ext.extend_from_slice(&ku_val);
    exts.extend_from_slice(&der_tlv(0x30, &ku_ext));

    // SAN (2.5.29.17)
    if !params.san_dns.is_empty() {
        let mut san_body = Vec::new();
        for dns in &params.san_dns {
            san_body.extend_from_slice(&der_tlv(0x82, dns.as_bytes()));
        }
        let san_val = der_tlv(0x04, &der_tlv(0x30, &san_body));
        let mut san_ext = der_tlv(0x06, &[0x55, 0x1d, 0x11]);
        san_ext.extend_from_slice(&san_val);
        exts.extend_from_slice(&der_tlv(0x30, &san_ext));
    }

    // EKU (2.5.29.37)
    if !params.ekus.is_empty() {
        let mut eku_body = Vec::new();
        for eku in &params.ekus {
            eku_body.extend_from_slice(&der_tlv(0x06, &eku.to_oid_bytes()));
        }
        let eku_val = der_tlv(0x04, &der_tlv(0x30, &eku_body));
        let mut eku_ext = der_tlv(0x06, &[0x55, 0x1d, 0x25]);
        eku_ext.extend_from_slice(&eku_val);
        exts.extend_from_slice(&der_tlv(0x30, &eku_ext));
    }

    body.extend_from_slice(&der_tlv(0xA3, &der_tlv(0x30, &exts)));
    der_tlv(0x30, &body)
}
