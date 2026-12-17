//! Pure-Rust X.509 DER/PEM parser, path verifier, and hostname checker (ADR 0007).
//!
//! Independent of OpenSSL X.509 verification:
//! - `MAX_CHAIN_SIGNATURE_CHECKS = 100`
//! - `alreadyInChain` cycle detection (`CycleDetected`)
//! - SAN-only `verify_hostname` (ignores legacy Common Name)
//! - Nested EKU and `pathlen` validation
//! - Distrusted SPKI SHA-256 blocklist
//! - Linux PEM root loading (6 files + 2 dirs with symlink dedup) and macOS Trust boundary

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
#[cfg(not(target_os = "linux"))]
use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;

use crate::runtime::crypto::{
    Sha256, ecdsa_p256_sha256_sign, ecdsa_p256_sha256_verify, ecdsa_p384_sha384_sign,
    ecdsa_p384_sha384_verify, ed25519_public_key_from_seed, ed25519_sign, ed25519_verify,
    p256_public_key_from_scalar, p384_public_key_from_scalar, rsa_modulus_bit_len,
    rsa_pkcs1v15_sha256_verify, rsa_pkcs1v15_sha384_verify, rsa_pkcs1v15_sha512_verify,
    rsa_pss_sha256_verify, rsa_pss_sha384_verify, rsa_pss_sha512_verify,
};

/// Maximum signature checks allowed across X.509 path building/verification (Go `maxChainSignatureChecks`).
pub const MAX_CHAIN_SIGNATURE_CHECKS: usize = 100;
/// Maximum RSA modulus bit-length accepted during verification.
pub const DEFAULT_MAX_RSA_KEY_SIZE: usize = 8192;

/// Go standard library default distrusted SPKI SHA-256 hashes (8 entries).
pub const DEFAULT_DISTRUSTED_SPKI_HASHES: [[u8; 32]; 8] = [
    [
        0xeb, 0xed, 0x64, 0x75, 0xc2, 0xc2, 0xd8, 0x0f, 0xcb, 0x19, 0x9f, 0x3f, 0xe8, 0xdd, 0x6e,
        0x6b, 0x3c, 0xe6, 0x0b, 0x77, 0xeb, 0x15, 0xd4, 0xe4, 0x2c, 0x3d, 0xec, 0x0c, 0x6f, 0x5b,
        0x51, 0x05,
    ],
    [
        0x49, 0xdd, 0x35, 0x3d, 0xc2, 0xb9, 0x19, 0xa3, 0x77, 0x06, 0x45, 0x11, 0x7d, 0x0e, 0x60,
        0xc1, 0x61, 0x15, 0xe7, 0xd1, 0xbc, 0x25, 0x9e, 0xef, 0xe7, 0x34, 0xb0, 0x0e, 0xa4, 0x34,
        0xfe, 0x5f,
    ],
    [
        0xe0, 0x25, 0x4c, 0x7f, 0xcd, 0xc2, 0x65, 0xe2, 0xf0, 0xf8, 0xa4, 0x28, 0xda, 0xbb, 0x75,
        0xab, 0x4a, 0xe0, 0x39, 0xb4, 0x87, 0x2d, 0x62, 0xf5, 0xee, 0x57, 0xf0, 0x87, 0x7d, 0x5a,
        0x8a, 0x41,
    ],
    [
        0x5c, 0x06, 0x60, 0xa2, 0xb1, 0x64, 0x91, 0x0d, 0x8f, 0xf5, 0x89, 0xc1, 0x8e, 0x14, 0x55,
        0x2e, 0x9e, 0x0e, 0xc2, 0x37, 0xdc, 0xef, 0xe2, 0xcb, 0x73, 0x6d, 0x41, 0xa4, 0x81, 0x1f,
        0x81, 0xa0,
    ],
    [
        0x43, 0xbf, 0xfa, 0x19, 0xd6, 0xef, 0x65, 0x14, 0x51, 0xf6, 0x84, 0x1e, 0x01, 0x99, 0x31,
        0xe9, 0x6f, 0x6f, 0x2e, 0xae, 0xff, 0x28, 0xab, 0x4b, 0x6f, 0x1c, 0xe4, 0x57, 0x6d, 0xe2,
        0x71, 0x7b,
    ],
    [
        0x63, 0xec, 0xef, 0xee, 0x43, 0x1d, 0x49, 0x52, 0x3b, 0xc1, 0x13, 0x6c, 0x4e, 0x72, 0xd0,
        0x20, 0x6a, 0x47, 0x70, 0x86, 0xca, 0xf6, 0x06, 0xcd, 0x5c, 0xf0, 0x25, 0x68, 0x6c, 0x10,
        0x9c, 0xf8,
    ],
    [
        0xec, 0x4f, 0xfa, 0x1a, 0xd0, 0xac, 0x88, 0x08, 0x13, 0x14, 0xb7, 0xaa, 0xff, 0xef, 0x6a,
        0x91, 0xf9, 0x7c, 0xd5, 0x72, 0x91, 0xbb, 0x5b, 0xa6, 0x86, 0xc5, 0x41, 0x5f, 0x5e, 0xb4,
        0xf6, 0xb6,
    ],
    [
        0x92, 0xc0, 0x63, 0xd6, 0x7e, 0x8f, 0x14, 0xdb, 0x71, 0xd2, 0x88, 0xe1, 0x12, 0x66, 0xff,
        0xda, 0xf6, 0x9c, 0xbf, 0x11, 0x5f, 0x7b, 0xab, 0x14, 0xf3, 0xbc, 0x2f, 0x68, 0xd2, 0x5e,
        0x0e, 0x30,
    ],
];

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
    UnhandledCriticalExtension,
    NameConstraintViolation,
    PolicyViolation,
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
            Self::UnhandledCriticalExtension => {
                f.write_str("certificate contains unhandled critical extension")
            }
            Self::NameConstraintViolation => {
                f.write_str("certificate name violates CA NameConstraints")
            }
            Self::PolicyViolation => {
                f.write_str("certificate chain violates RFC 9618 policy constraints")
            }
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
    EcP384 {
        uncompressed: Vec<u8>,
    },
    Ed25519 {
        key: [u8; 32],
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

/// Supported hash algorithms for RSA-PSS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PssHash {
    Sha256,
    Sha384,
    Sha512,
}

/// Parsed signature algorithm OID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureAlgorithm {
    EcdsaWithSha256,
    EcdsaWithSha384,
    Ed25519,
    RsaSha256,
    RsaSha384,
    RsaSha512,
    RsaPss { hash: PssHash, salt_len: usize },
    Other(Vec<u8>),
}

/// Subject Alternative Name entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SanEntry {
    Dns(String),
    Ip(IpAddr),
    Email(String),
    Uri(String),
}

/// Parsed X.509 `NameConstraints` (`2.5.29.30`) subtrees.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NameConstraints {
    pub permitted_dns: Vec<String>,
    pub excluded_dns: Vec<String>,
    pub permitted_ips: Vec<(IpAddr, IpAddr)>,
    pub excluded_ips: Vec<(IpAddr, IpAddr)>,
    pub permitted_uris: Vec<String>,
    pub excluded_uris: Vec<String>,
    pub permitted_emails: Vec<String>,
    pub excluded_emails: Vec<String>,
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
    pub san_ext_raw: Option<Vec<u8>>,
    pub has_name_constraints: bool,
    pub name_constraints: NameConstraints,
    pub policies: Vec<Vec<u8>>,
    pub policy_mappings: Vec<(Vec<u8>, Vec<u8>)>,
    pub require_explicit_policy: Option<usize>,
    pub inhibit_policy_mapping: Option<usize>,
    pub inhibit_any_policy: Option<usize>,
    pub unhandled_critical_extensions: Vec<Vec<u8>>,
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

        let (tbs_alg_tlv, tc) = read_tlv(tc)?;
        let tbs_sig_alg = parse_sig_alg(tbs_alg_tlv)?;
        if tbs_sig_alg != sig_alg {
            return Err(VerifyError::MalformedCertificate);
        }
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

        let mut exts_state = ParsedExtensionsState::default();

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
                    parse_extension(ext_tlv.value, &mut exts_state)?;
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
            is_ca: exts_state.is_ca,
            has_basic_constraints: exts_state.has_basic_constraints,
            max_path_len: exts_state.max_path_len,
            key_usage_cert_sign: exts_state.key_usage_cert_sign,
            ekus: exts_state.ekus,
            sans: exts_state.sans,
            san_ext_raw: exts_state.san_ext_raw,
            has_name_constraints: exts_state.has_name_constraints,
            name_constraints: exts_state.name_constraints,
            policies: exts_state.policies,
            policy_mappings: exts_state.policy_mappings,
            require_explicit_policy: exts_state.require_explicit_policy,
            inhibit_policy_mapping: exts_state.inhibit_policy_mapping,
            inhibit_any_policy: exts_state.inhibit_any_policy,
            unhandled_critical_extensions: exts_state.unhandled_critical_extensions,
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
    /// Strips IPv6 square brackets (`[::1]`) before parsing IP literals.
    pub fn verify_hostname(&self, host: &str) -> Result<(), VerifyError> {
        if host.is_empty() || self.sans.is_empty() {
            return Err(VerifyError::HostnameMismatch);
        }
        let candidate_ip = if host.len() >= 3 && host.starts_with('[') && host.ends_with(']') {
            &host[1..host.len() - 1]
        } else {
            host
        };
        if let Ok(ip) = candidate_ip.parse::<IpAddr>() {
            for san in &self.sans {
                if let SanEntry::Ip(san_ip) = san
                    && *san_ip == ip
                {
                    return Ok(());
                }
            }
            return Err(VerifyError::HostnameMismatch);
        }

        let normalized = host.trim_end_matches('.').to_ascii_lowercase();
        if normalized.is_empty() {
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
            (SignatureAlgorithm::EcdsaWithSha384, PublicKey::EcP384 { uncompressed }) => {
                ecdsa_p384_sha384_verify(uncompressed, &self.tbs_der, &self.signature)
                    .map_err(|_| VerifyError::InvalidSignature)
            }
            (SignatureAlgorithm::Ed25519, PublicKey::Ed25519 { key }) => {
                ed25519_verify(key, &self.tbs_der, &self.signature)
                    .map_err(|_| VerifyError::InvalidSignature)
            }
            (SignatureAlgorithm::RsaSha256, PublicKey::Rsa { modulus, exponent }) => {
                check_rsa_bits(modulus)?;
                rsa_pkcs1v15_sha256_verify(modulus, exponent, &self.tbs_der, &self.signature)
                    .map_err(|_| VerifyError::InvalidSignature)
            }
            (SignatureAlgorithm::RsaSha384, PublicKey::Rsa { modulus, exponent }) => {
                check_rsa_bits(modulus)?;
                rsa_pkcs1v15_sha384_verify(modulus, exponent, &self.tbs_der, &self.signature)
                    .map_err(|_| VerifyError::InvalidSignature)
            }
            (SignatureAlgorithm::RsaSha512, PublicKey::Rsa { modulus, exponent }) => {
                check_rsa_bits(modulus)?;
                rsa_pkcs1v15_sha512_verify(modulus, exponent, &self.tbs_der, &self.signature)
                    .map_err(|_| VerifyError::InvalidSignature)
            }
            (
                SignatureAlgorithm::RsaPss { hash, salt_len },
                PublicKey::Rsa { modulus, exponent },
            ) => {
                check_rsa_bits(modulus)?;
                match (hash, *salt_len) {
                    (PssHash::Sha256, 32) => {
                        rsa_pss_sha256_verify(modulus, exponent, &self.tbs_der, &self.signature)
                    }
                    (PssHash::Sha384, 48) => {
                        rsa_pss_sha384_verify(modulus, exponent, &self.tbs_der, &self.signature)
                    }
                    (PssHash::Sha512, 64) => {
                        rsa_pss_sha512_verify(modulus, exponent, &self.tbs_der, &self.signature)
                    }
                    _ => return Err(VerifyError::InvalidSignature),
                }
                .map_err(|_| VerifyError::InvalidSignature)
            }
            _ => Err(VerifyError::InvalidSignature),
        }
    }
}

fn check_rsa_bits(modulus: &[u8]) -> Result<(), VerifyError> {
    let bits = rsa_modulus_bit_len(modulus);
    if !(1024..=DEFAULT_MAX_RSA_KEY_SIZE).contains(&bits) {
        return Err(VerifyError::WeakKey);
    }
    Ok(())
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
    /// deduplicating symlink targets. When `SSL_CERT_FILE` or `SSL_CERT_DIR` is set and non-empty,
    /// it overrides the default paths rather than appending (matching Go `crypto/x509/root.go`).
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

        Self::load_linux_roots_with_env(file_env.as_deref(), dir_env.as_deref())
    }

    /// Loads Linux-style PEM roots using explicit `SSL_CERT_FILE` / `SSL_CERT_DIR` overrides.
    #[must_use]
    pub fn load_linux_roots_with_env(file_env: Option<&str>, dir_env: Option<&str>) -> Self {
        let files: Vec<PathBuf> = match file_env.filter(|s| !s.is_empty()) {
            Some(f) => vec![PathBuf::from(f)],
            None => LINUX_CERT_FILES.iter().map(PathBuf::from).collect(),
        };

        let dirs: Vec<PathBuf> = match dir_env.filter(|s| !s.is_empty()) {
            Some(d) => d
                .split(':')
                .filter(|part| !part.is_empty())
                .map(PathBuf::from)
                .collect(),
            None => LINUX_CERT_DIRS.iter().map(PathBuf::from).collect(),
        };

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
        #[cfg(any(target_os = "wasi", target_os = "windows"))]
        {
            Self::new()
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

/// Policy verification options (RFC 9618) for [`verify_certificate_with_policies`].
#[derive(Debug, Clone, Default)]
pub struct VerifyPolicyOptions {
    pub certificate_policies: Vec<Vec<u8>>,
    pub inhibit_policy_mapping: bool,
    pub require_explicit_policy: bool,
    pub inhibit_any_policy: bool,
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

fn is_distrusted_spki(cert: &Certificate, extra: &[[u8; 32]]) -> bool {
    let h = cert.spki_sha256();
    DEFAULT_DISTRUSTED_SPKI_HASHES.contains(&h) || extra.contains(&h)
}

/// Verifies `leaf` against `opts` using Go-compatible X.509 path validation rules.
pub fn verify_certificate(
    leaf: &Certificate,
    opts: &VerifyOptions<'_>,
) -> Result<VerifyReport, VerifyError> {
    verify_certificate_with_policies(leaf, opts, &VerifyPolicyOptions::default())
}

/// Verifies `leaf` against `opts` and explicit RFC 9618 `policy_opts`.
pub fn verify_certificate_with_policies(
    leaf: &Certificate,
    opts: &VerifyOptions<'_>,
    policy_opts: &VerifyPolicyOptions,
) -> Result<VerifyReport, VerifyError> {
    if !leaf.unhandled_critical_extensions.is_empty() {
        return Err(VerifyError::UnhandledCriticalExtension);
    }
    if is_distrusted_spki(leaf, opts.distrusted_spki_hashes) {
        return Err(VerifyError::DistrustedSpki);
    }
    if opts.current_time_secs < leaf.not_before {
        return Err(VerifyError::NotYetValid);
    }
    if opts.current_time_secs > leaf.not_after {
        return Err(VerifyError::Expired);
    }
    check_key_size(leaf)?;
    check_chain_for_key_usage(std::slice::from_ref(leaf), opts.key_usages)?;

    if let Some(host) = opts.dns_name {
        leaf.verify_hostname(host)?;
    }

    #[cfg(target_os = "macos")]
    if opts.roots.is_system_trust() {
        let report = macos_trust::verify_system_trust(leaf, opts)?;
        for verified in &report.chains {
            check_chain_no_cycles(verified)?;
            validate_chain_constraints(verified, opts, policy_opts)?;
        }
        return Ok(report);
    }

    let mut sig_checks = 0usize;
    let mut chain = vec![leaf.clone()];
    let mut chains = Vec::new();
    let mut last_err: Option<VerifyError> = None;

    let build_res = build_chains(
        leaf,
        opts,
        &mut chain,
        &mut sig_checks,
        &mut chains,
        &mut last_err,
    );

    if chains.is_empty() {
        build_res?;
        return Err(last_err.unwrap_or(VerifyError::UnknownAuthority));
    }

    let mut valid_chains = Vec::new();
    let mut constraint_err: Option<VerifyError> = None;
    for candidate in chains {
        match validate_chain_constraints(&candidate, opts, policy_opts) {
            Ok(()) => valid_chains.push(candidate),
            Err(e) => {
                if constraint_err.is_none() {
                    constraint_err = Some(e);
                }
            }
        }
    }

    if valid_chains.is_empty() {
        return Err(constraint_err
            .or(last_err)
            .unwrap_or(VerifyError::UnknownAuthority));
    }

    Ok(VerifyReport {
        chains: valid_chains,
        signature_checks: sig_checks,
    })
}

fn check_key_size(cert: &Certificate) -> Result<(), VerifyError> {
    if let PublicKey::Rsa { modulus, .. } = &cert.public_key {
        check_rsa_bits(modulus)?;
    }
    Ok(())
}

/// Go `checkChainForKeyUsage` (`verify.go:994-1046`): checks that the intersection
/// of EKUs across all certificates in `chain` contains at least one requested usage.
fn check_chain_for_key_usage(
    chain: &[Certificate],
    key_usages: &[ExtKeyUsage],
) -> Result<(), VerifyError> {
    let effective: Vec<ExtKeyUsage> = if key_usages.is_empty() {
        vec![ExtKeyUsage::ServerAuth]
    } else {
        key_usages.to_vec()
    };
    if effective.contains(&ExtKeyUsage::Any) {
        return Ok(());
    }

    let mut remaining: Vec<Option<ExtKeyUsage>> = effective.into_iter().map(Some).collect();
    for (i, cert) in chain.iter().enumerate().rev() {
        if cert.ekus.is_empty() || cert.ekus.contains(&ExtKeyUsage::Any) {
            continue;
        }
        for slot in &mut remaining {
            if let Some(req) = slot
                && !cert.ekus.contains(req)
            {
                *slot = None;
            }
        }
        if remaining.iter().all(Option::is_none) {
            return if i == 0 {
                Err(VerifyError::KeyUsageMismatch)
            } else {
                Err(VerifyError::NestedEkuMismatch)
            };
        }
    }
    Ok(())
}

fn already_in_chain(chain: &[Certificate], candidate: &Certificate) -> bool {
    chain.iter().any(|c| {
        c.raw_der == candidate.raw_der
            || (c.subject_raw == candidate.subject_raw
                && c.spki_raw == candidate.spki_raw
                && c.san_ext_raw == candidate.san_ext_raw)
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
    policy_opts: &VerifyPolicyOptions,
) -> Result<(), VerifyError> {
    // chain[0] = leaf, chain[1..n-1] = intermediates, chain[n-1] = root
    for (idx, cert) in chain.iter().enumerate() {
        if !cert.unhandled_critical_extensions.is_empty() {
            return Err(VerifyError::UnhandledCriticalExtension);
        }
        if is_distrusted_spki(cert, opts.distrusted_spki_hashes) {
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
        }
    }
    check_chain_for_key_usage(chain, opts.key_usages)?;
    check_chain_name_constraints(chain)?;
    if !policies_valid(chain, policy_opts) {
        return Err(VerifyError::PolicyViolation);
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
        if root.raw_der != current.raw_der && already_in_chain(chain, root) {
            *last_err = Some(VerifyError::CycleDetected);
            continue;
        }
        *sig_checks += 1;
        if *sig_checks > MAX_CHAIN_SIGNATURE_CHECKS {
            return Err(VerifyError::TooManySignatureChecks);
        }
        if let Err(e) = current.check_signature_from(root) {
            *last_err = Some(e);
            continue;
        }
        let mut full = chain.clone();
        if root.raw_der != current.raw_der {
            full.push(root.clone());
        }
        out_chains.push(full);
    }

    // 2. Try intermediates (collect all valid candidates for backtracking within MAX_CHAIN_SIGNATURE_CHECKS).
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
        let res = build_chains(inter, opts, chain, sig_checks, out_chains, last_err);
        chain.pop();
        if res == Err(VerifyError::TooManySignatureChecks) {
            return res;
        }
    }

    Ok(())
}

// ============================================================================
// NameConstraints (2.5.29.30) & RFC 9618 Policy Graph Verification
// ============================================================================

fn dns_has_suffix(constraint: &str, name: &str) -> bool {
    let c = constraint.to_ascii_lowercase();
    let n = name.to_ascii_lowercase();
    if c.is_empty() {
        return true;
    }
    if c.len() > n.len() {
        return false;
    }
    if !n.ends_with(&c) {
        return false;
    }
    if !c.starts_with('.') && n.len() > c.len() && n.as_bytes()[n.len() - c.len() - 1] != b'.' {
        return false;
    }
    true
}

fn match_dns_constraint_list(list: &[String], name: &str, permitted: bool) -> bool {
    if list.iter().any(|c| dns_has_suffix(c, name)) {
        return true;
    }
    if !permitted && let Some(rest) = name.strip_prefix("*.") {
        for c in list {
            if let Some((_, c_tail)) = c.split_once('.')
                && c_tail.eq_ignore_ascii_case(rest)
            {
                return true;
            }
        }
    }
    false
}

fn ip_in_subnet(ip: IpAddr, net_ip: IpAddr, mask: IpAddr) -> bool {
    match (ip, net_ip, mask) {
        (IpAddr::V4(a), IpAddr::V4(b), IpAddr::V4(m)) => {
            let ao = a.octets();
            let bo = b.octets();
            let mo = m.octets();
            (0..4).all(|i| (ao[i] & mo[i]) == (bo[i] & mo[i]))
        }
        (IpAddr::V6(a), IpAddr::V6(b), IpAddr::V6(m)) => {
            let ao = a.octets();
            let bo = b.octets();
            let mo = m.octets();
            (0..16).all(|i| (ao[i] & mo[i]) == (bo[i] & mo[i]))
        }
        _ => false,
    }
}

fn extract_uri_host(uri: &str) -> Option<String> {
    let (_, after_scheme) = uri.split_once("://")?;
    let authority = after_scheme.split('/').next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        &host_port[1..end]
    } else if let Some((h, _)) = host_port.rsplit_once(':') {
        h
    } else {
        host_port
    };
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

fn match_email_constraint(constraint: &str, email: &str) -> bool {
    let Some((e_local, e_domain)) = email.split_once('@') else {
        return false;
    };
    if let Some((c_local, c_domain)) = constraint.split_once('@') {
        e_local == c_local && e_domain.eq_ignore_ascii_case(c_domain)
    } else {
        dns_has_suffix(constraint, e_domain)
    }
}

fn check_san_against_nc(cert: &Certificate, nc: &NameConstraints) -> Result<(), VerifyError> {
    for san in &cert.sans {
        match san {
            SanEntry::Dns(d) => {
                if !nc.permitted_dns.is_empty()
                    && !match_dns_constraint_list(&nc.permitted_dns, d, true)
                {
                    return Err(VerifyError::NameConstraintViolation);
                }
                if match_dns_constraint_list(&nc.excluded_dns, d, false) {
                    return Err(VerifyError::NameConstraintViolation);
                }
            }
            SanEntry::Ip(ip) => {
                if !nc.permitted_ips.is_empty()
                    && !nc
                        .permitted_ips
                        .iter()
                        .any(|&(net, mask)| ip_in_subnet(*ip, net, mask))
                {
                    return Err(VerifyError::NameConstraintViolation);
                }
                if nc
                    .excluded_ips
                    .iter()
                    .any(|&(net, mask)| ip_in_subnet(*ip, net, mask))
                {
                    return Err(VerifyError::NameConstraintViolation);
                }
            }
            SanEntry::Uri(uri) => {
                let host = extract_uri_host(uri).ok_or(VerifyError::NameConstraintViolation)?;
                if !nc.permitted_uris.is_empty()
                    && !match_dns_constraint_list(&nc.permitted_uris, &host, true)
                {
                    return Err(VerifyError::NameConstraintViolation);
                }
                if match_dns_constraint_list(&nc.excluded_uris, &host, false) {
                    return Err(VerifyError::NameConstraintViolation);
                }
            }
            SanEntry::Email(email) => {
                if !nc.permitted_emails.is_empty()
                    && !nc
                        .permitted_emails
                        .iter()
                        .any(|c| match_email_constraint(c, email))
                {
                    return Err(VerifyError::NameConstraintViolation);
                }
                if nc
                    .excluded_emails
                    .iter()
                    .any(|c| match_email_constraint(c, email))
                {
                    return Err(VerifyError::NameConstraintViolation);
                }
            }
        }
    }
    Ok(())
}

fn check_chain_name_constraints(chain: &[Certificate]) -> Result<(), VerifyError> {
    for i in 0..chain.len() {
        if chain[i].san_ext_raw.is_none() {
            continue;
        }
        for ancestor in &chain[i + 1..] {
            if ancestor.has_name_constraints {
                check_san_against_nc(&chain[i], &ancestor.name_constraints)?;
            }
        }
    }
    Ok(())
}

/// `2.5.29.32.0` (`anyPolicy`) DER OID value bytes.
const ANY_POLICY_OID_VAL: &[u8] = &[0x55, 0x1d, 0x20, 0x00];

struct PolicyNode {
    valid_policy: Vec<u8>,
    expected_policy_set: Vec<Vec<u8>>,
    parents: BTreeSet<usize>,
    children: BTreeSet<usize>,
}

struct PolicyGraph {
    nodes: Vec<PolicyNode>,
    strata: Vec<BTreeMap<Vec<u8>, usize>>,
    parent_index: BTreeMap<Vec<u8>, Vec<usize>>,
    depth: usize,
}

impl PolicyGraph {
    fn new() -> Self {
        let root = PolicyNode {
            valid_policy: ANY_POLICY_OID_VAL.to_vec(),
            expected_policy_set: vec![ANY_POLICY_OID_VAL.to_vec()],
            parents: BTreeSet::new(),
            children: BTreeSet::new(),
        };
        let mut strata0 = BTreeMap::new();
        strata0.insert(ANY_POLICY_OID_VAL.to_vec(), 0);
        Self {
            nodes: vec![root],
            strata: vec![strata0],
            parent_index: BTreeMap::new(),
            depth: 0,
        }
    }

    fn incr_depth(&mut self) {
        self.parent_index.clear();
        for &node_id in self.strata[self.depth].values() {
            for exp in &self.nodes[node_id].expected_policy_set {
                self.parent_index
                    .entry(exp.clone())
                    .or_default()
                    .push(node_id);
            }
        }
        self.depth += 1;
        self.strata.push(BTreeMap::new());
    }

    fn insert(&mut self, valid_policy: Vec<u8>, parents: &[usize]) -> usize {
        let id = self.nodes.len();
        let mut pset = BTreeSet::new();
        for &pid in parents {
            pset.insert(pid);
            self.nodes[pid].children.insert(id);
        }
        self.nodes.push(PolicyNode {
            valid_policy: valid_policy.clone(),
            expected_policy_set: vec![valid_policy.clone()],
            parents: pset,
            children: BTreeSet::new(),
        });
        self.strata[self.depth].insert(valid_policy, id);
        id
    }

    fn delete_leaf(&mut self, policy: &[u8]) {
        let Some(id) = self.strata[self.depth].remove(policy) else {
            return;
        };
        let parents: Vec<usize> = self.nodes[id].parents.iter().copied().collect();
        for pid in parents {
            self.nodes[pid].children.remove(&id);
        }
        let children: Vec<usize> = self.nodes[id].children.iter().copied().collect();
        for cid in children {
            self.nodes[cid].parents.remove(&id);
        }
    }

    fn prune(&mut self) {
        for level in (1..self.depth).rev() {
            let entries: Vec<(Vec<u8>, usize)> = self.strata[level]
                .iter()
                .map(|(k, &v)| (k.clone(), v))
                .collect();
            for (k, id) in entries {
                if self.nodes[id].children.is_empty() {
                    let parents: Vec<usize> = self.nodes[id].parents.iter().copied().collect();
                    for pid in parents {
                        self.nodes[pid].children.remove(&id);
                    }
                    self.strata[level].remove(&k);
                }
            }
        }
    }

    fn valid_policy_nodes(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for level in (0..=self.depth).rev() {
            for &id in self.strata[level].values() {
                if self.nodes[id].valid_policy == ANY_POLICY_OID_VAL {
                    continue;
                }
                if self.nodes[id].parents.len() == 1
                    && let Some(&pid) = self.nodes[id].parents.iter().next()
                    && self.nodes[pid].valid_policy == ANY_POLICY_OID_VAL
                {
                    out.push(id);
                }
            }
        }
        out
    }
}

/// Validates certificate policies along `chain` per RFC 5280 / RFC 9618 (Go `policiesValid`).
fn policies_valid(chain: &[Certificate], opts: &VerifyPolicyOptions) -> bool {
    if chain.len() <= 1 {
        return true;
    }
    let n = chain.len() - 1;
    let mut pg: Option<PolicyGraph> = Some(PolicyGraph::new());
    let mut inhibit_any_policy = if opts.inhibit_any_policy { 0 } else { n + 1 };
    let mut explicit_policy = if opts.require_explicit_policy {
        0
    } else {
        n + 1
    };
    let mut policy_mapping = if opts.inhibit_policy_mapping {
        0
    } else {
        n + 1
    };

    let mut initial_user_policy_set: BTreeSet<Vec<u8>> =
        opts.certificate_policies.iter().cloned().collect();
    if initial_user_policy_set.is_empty() {
        initial_user_policy_set.insert(ANY_POLICY_OID_VAL.to_vec());
    }

    for i in (0..n).rev() {
        let cert = &chain[i];
        let is_self_signed = cert.issuer_raw == cert.subject_raw;

        if cert.policies.is_empty() {
            pg = None;
        }
        if explicit_policy == 0 && pg.is_none() {
            return false;
        }

        if let Some(graph) = pg.as_mut() {
            graph.incr_depth();
            let mut policies = BTreeSet::new();

            for policy in &cert.policies {
                policies.insert(policy.clone());
                if policy.as_slice() == ANY_POLICY_OID_VAL {
                    continue;
                }
                let mut parents = graph.parent_index.get(policy).cloned().unwrap_or_default();
                if parents.is_empty()
                    && let Some(&any_parent) = graph.strata[graph.depth - 1].get(ANY_POLICY_OID_VAL)
                {
                    parents.push(any_parent);
                }
                if !parents.is_empty() {
                    graph.insert(policy.clone(), &parents);
                }
            }

            if policies.contains(ANY_POLICY_OID_VAL)
                && (inhibit_any_policy > 0 || (n - i < n && is_self_signed))
            {
                let mut missing: BTreeMap<Vec<u8>, Vec<usize>> = BTreeMap::new();
                let parent_ids: Vec<usize> =
                    graph.strata[graph.depth - 1].values().copied().collect();
                for pid in parent_ids {
                    let expected = graph.nodes[pid].expected_policy_set.clone();
                    for exp in expected {
                        if !graph.strata[graph.depth].contains_key(&exp) {
                            missing.entry(exp).or_default().push(pid);
                        }
                    }
                }
                for (oid_bytes, parents) in missing {
                    graph.insert(oid_bytes, &parents);
                }
            }

            graph.prune();

            if i != 0 && !cert.policy_mappings.is_empty() {
                let mut mappings: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
                for (issuer_dom, subject_dom) in &cert.policy_mappings {
                    if policy_mapping > 0 {
                        if issuer_dom.as_slice() == ANY_POLICY_OID_VAL
                            || subject_dom.as_slice() == ANY_POLICY_OID_VAL
                        {
                            return false;
                        }
                        mappings
                            .entry(issuer_dom.clone())
                            .or_default()
                            .push(subject_dom.clone());
                    } else {
                        graph.delete_leaf(issuer_dom);
                    }
                }
                graph.prune();
                for (issuer_pol, subject_pols) in mappings {
                    if let Some(&matching) = graph.strata[graph.depth].get(&issuer_pol) {
                        graph.nodes[matching].expected_policy_set = subject_pols;
                    } else if let Some(&any_leaf) =
                        graph.strata[graph.depth].get(ANY_POLICY_OID_VAL)
                    {
                        let new_id = graph.insert(issuer_pol, &[any_leaf]);
                        graph.nodes[new_id].expected_policy_set = subject_pols;
                    }
                }
            }
        }

        if i != 0 {
            if !is_self_signed {
                explicit_policy = explicit_policy.saturating_sub(1);
                policy_mapping = policy_mapping.saturating_sub(1);
                inhibit_any_policy = inhibit_any_policy.saturating_sub(1);
            }
            if let Some(req) = cert.require_explicit_policy {
                explicit_policy = explicit_policy.min(req);
            }
            if let Some(inh_pm) = cert.inhibit_policy_mapping {
                policy_mapping = policy_mapping.min(inh_pm);
            }
            if let Some(inh_ap) = cert.inhibit_any_policy {
                inhibit_any_policy = inhibit_any_policy.min(inh_ap);
            }
        }
    }

    explicit_policy = explicit_policy.saturating_sub(1);
    if chain[0].require_explicit_policy == Some(0) {
        explicit_policy = 0;
    }

    let mut authority_constrained = BTreeSet::new();
    if let Some(graph) = &pg {
        for nid in graph.valid_policy_nodes() {
            authority_constrained.insert(graph.nodes[nid].valid_policy.clone());
        }
        if let Some(&any_id) = graph.strata[graph.depth].get(ANY_POLICY_OID_VAL) {
            authority_constrained.insert(graph.nodes[any_id].valid_policy.clone());
        }
    }

    let mut user_constrained = authority_constrained.clone();
    if initial_user_policy_set.len() != 1 || !initial_user_policy_set.contains(ANY_POLICY_OID_VAL) {
        user_constrained.retain(|p| initial_user_policy_set.contains(p));
        if authority_constrained.contains(ANY_POLICY_OID_VAL) {
            for p in &initial_user_policy_set {
                user_constrained.insert(p.clone());
            }
        }
    }

    !(explicit_policy == 0 && user_constrained.is_empty())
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
    let (oid_tlv, rem) = read_tlv(tlv.value)?;
    if oid_tlv.tag != 0x06 {
        return Err(VerifyError::MalformedCertificate);
    }
    match oid_tlv.value {
        // 1.2.840.10045.4.3.2 (ecdsa-with-SHA256)
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02] => Ok(SignatureAlgorithm::EcdsaWithSha256),
        // 1.2.840.10045.4.3.3 (ecdsa-with-SHA384)
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03] => Ok(SignatureAlgorithm::EcdsaWithSha384),
        // 1.3.101.112 (id-Ed25519)
        [0x2b, 0x65, 0x70] => Ok(SignatureAlgorithm::Ed25519),
        // 1.2.840.113549.1.1.11 (sha256WithRSAEncryption)
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b] => Ok(SignatureAlgorithm::RsaSha256),
        // 1.2.840.113549.1.1.12 (sha384WithRSAEncryption)
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c] => Ok(SignatureAlgorithm::RsaSha384),
        // 1.2.840.113549.1.1.13 (sha512WithRSAEncryption)
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d] => Ok(SignatureAlgorithm::RsaSha512),
        // 1.2.840.113549.1.1.10 (id-RSASSA-PSS)
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a] => parse_rsassa_pss_params(rem),
        other => Ok(SignatureAlgorithm::Other(other.to_vec())),
    }
}

fn parse_rsassa_pss_params(rem: &[u8]) -> Result<SignatureAlgorithm, VerifyError> {
    let (seq, tail) = read_tlv(rem)?;
    if seq.tag != 0x30 || !tail.is_empty() {
        return Err(VerifyError::MalformedCertificate);
    }
    let mut hash = PssHash::Sha256;
    let mut salt_len: Option<usize> = None;
    let mut cur = seq.value;
    while !cur.is_empty() {
        let (field, next) = read_tlv(cur)?;
        cur = next;
        match field.tag {
            // [0] hashAlgorithm
            0xA0 => {
                let (alg_seq, _) = read_tlv(field.value)?;
                if alg_seq.tag != 0x30 {
                    return Err(VerifyError::MalformedCertificate);
                }
                let (h_oid, _) = read_tlv(alg_seq.value)?;
                if h_oid.tag != 0x06 {
                    return Err(VerifyError::MalformedCertificate);
                }
                hash = match h_oid.value {
                    [0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01] => PssHash::Sha256,
                    [0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02] => PssHash::Sha384,
                    [0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03] => PssHash::Sha512,
                    _ => {
                        return Ok(SignatureAlgorithm::Other(vec![
                            0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a,
                        ]));
                    }
                };
            }
            // [2] saltLength
            0xA2 => {
                let (int_tlv, _) = read_tlv(field.value)?;
                if int_tlv.tag != 0x02 {
                    return Err(VerifyError::MalformedCertificate);
                }
                salt_len = Some(parse_non_negative_asn1_int(int_tlv.value)?);
            }
            _ => {}
        }
    }
    let expected_salt = match hash {
        PssHash::Sha256 => 32,
        PssHash::Sha384 => 48,
        PssHash::Sha512 => 64,
    };
    Ok(SignatureAlgorithm::RsaPss {
        hash,
        salt_len: salt_len.unwrap_or(expected_salt),
    })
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
    if bitstr.value[0] != 0 {
        return Err(VerifyError::MalformedCertificate);
    }
    let key_bytes = &bitstr.value[1..];
    let (oid_tlv, alg_rest) = read_tlv(alg_seq.value)?;
    if oid_tlv.tag != 0x06 {
        return Err(VerifyError::MalformedCertificate);
    }
    // 1.2.840.10045.2.1 (id-ecPublicKey)
    if oid_tlv.value == [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]
        && let Ok((curve_oid, _)) = read_tlv(alg_rest)
        && curve_oid.tag == 0x06
    {
        // 1.2.840.10045.3.1.7 (prime256v1)
        if curve_oid.value == [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07] {
            return Ok(PublicKey::EcP256 {
                uncompressed: key_bytes.to_vec(),
            });
        }
        // 1.3.132.0.34 (secp384r1)
        if curve_oid.value == [0x2b, 0x81, 0x04, 0x00, 0x22] {
            return Ok(PublicKey::EcP384 {
                uncompressed: key_bytes.to_vec(),
            });
        }
    }
    // 1.3.101.112 (id-Ed25519)
    if oid_tlv.value == [0x2b, 0x65, 0x70] {
        let key: [u8; 32] = key_bytes
            .try_into()
            .map_err(|_| VerifyError::MalformedCertificate)?;
        return Ok(PublicKey::Ed25519 { key });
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
    if !tlv.value.is_ascii() {
        return Err(VerifyError::MalformedCertificate);
    }
    let s = std::str::from_utf8(tlv.value).map_err(|_| VerifyError::MalformedCertificate)?;
    let (year, rest) = match tlv.tag {
        // UTCTime: YYMMDDHHMMSSZ
        0x17 if s.len() == 13 && s.ends_with('Z') => {
            if !s.as_bytes()[..12].iter().all(u8::is_ascii_digit) {
                return Err(VerifyError::MalformedCertificate);
            }
            let yy: i64 = s[0..2]
                .parse()
                .map_err(|_| VerifyError::MalformedCertificate)?;
            let yr = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            (yr, &s[2..12])
        }
        // GeneralizedTime: YYYYMMDDHHMMSSZ
        0x18 if s.len() == 15 && s.ends_with('Z') => {
            if !s.as_bytes()[..14].iter().all(u8::is_ascii_digit) {
                return Err(VerifyError::MalformedCertificate);
            }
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
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=59).contains(&sec)
    {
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

#[derive(Default)]
struct ParsedExtensionsState {
    is_ca: bool,
    has_basic_constraints: bool,
    max_path_len: Option<usize>,
    key_usage_cert_sign: Option<bool>,
    ekus: Vec<ExtKeyUsage>,
    sans: Vec<SanEntry>,
    san_ext_raw: Option<Vec<u8>>,
    has_name_constraints: bool,
    name_constraints: NameConstraints,
    policies: Vec<Vec<u8>>,
    policy_mappings: Vec<(Vec<u8>, Vec<u8>)>,
    require_explicit_policy: Option<usize>,
    inhibit_policy_mapping: Option<usize>,
    inhibit_any_policy: Option<usize>,
    unhandled_critical_extensions: Vec<Vec<u8>>,
}

fn parse_non_negative_asn1_int(bytes: &[u8]) -> Result<usize, VerifyError> {
    if bytes.is_empty() || (bytes[0] & 0x80) != 0 {
        return Err(VerifyError::MalformedCertificate);
    }
    if bytes.len() > 1 && bytes[0] == 0 && (bytes[1] & 0x80) == 0 {
        return Err(VerifyError::MalformedCertificate);
    }
    let trimmed = if bytes.len() > 1 && bytes[0] == 0 {
        &bytes[1..]
    } else {
        bytes
    };
    if trimmed.len() > 8 {
        return Err(VerifyError::MalformedCertificate);
    }
    let mut val = 0u64;
    for &b in trimmed {
        val = (val << 8) | u64::from(b);
    }
    if val > i64::MAX as u64 {
        return Err(VerifyError::MalformedCertificate);
    }
    usize::try_from(val).map_err(|_| VerifyError::MalformedCertificate)
}

fn is_valid_ip_mask(mask: &[u8]) -> bool {
    let mut saw_zero = false;
    for &b in mask {
        for bit in (0..8).rev() {
            let one = ((b >> bit) & 1) == 1;
            if saw_zero && one {
                return false;
            }
            if !one {
                saw_zero = true;
            }
        }
    }
    true
}

fn parse_name_constraint_subtrees(
    subtrees_bytes: &[u8],
    dns_out: &mut Vec<String>,
    ips_out: &mut Vec<(IpAddr, IpAddr)>,
    uris_out: &mut Vec<String>,
    emails_out: &mut Vec<String>,
) -> Result<bool, VerifyError> {
    let mut cur = subtrees_bytes;
    let mut unhandled = false;
    while !cur.is_empty() {
        let (subtree, next) = read_tlv(cur)?;
        cur = next;
        if subtree.tag != 0x30 {
            return Err(VerifyError::MalformedCertificate);
        }
        let (base, _) = read_tlv(subtree.value)?;
        match base.tag {
            // rfc822Name [1]
            0x81 => {
                if !base.value.is_ascii() {
                    return Err(VerifyError::MalformedCertificate);
                }
                let s = std::str::from_utf8(base.value)
                    .map_err(|_| VerifyError::MalformedCertificate)?;
                emails_out.push(s.to_owned());
            }
            // dNSName [2]
            0x82 => {
                if !base.value.is_ascii() {
                    return Err(VerifyError::MalformedCertificate);
                }
                let s = std::str::from_utf8(base.value)
                    .map_err(|_| VerifyError::MalformedCertificate)?;
                dns_out.push(s.to_owned());
            }
            // uniformResourceIdentifier [6]
            0x86 => {
                if !base.value.is_ascii() {
                    return Err(VerifyError::MalformedCertificate);
                }
                let s = std::str::from_utf8(base.value)
                    .map_err(|_| VerifyError::MalformedCertificate)?;
                uris_out.push(s.to_owned());
            }
            // iPAddress [7]
            0x87 => {
                if base.value.len() == 8 {
                    let ip: [u8; 4] = base.value[..4].try_into().unwrap();
                    let mask: [u8; 4] = base.value[4..8].try_into().unwrap();
                    if !is_valid_ip_mask(&mask) {
                        return Err(VerifyError::MalformedCertificate);
                    }
                    ips_out.push((IpAddr::from(ip), IpAddr::from(mask)));
                } else if base.value.len() == 32 {
                    let ip: [u8; 16] = base.value[..16].try_into().unwrap();
                    let mask: [u8; 16] = base.value[16..32].try_into().unwrap();
                    if !is_valid_ip_mask(&mask) {
                        return Err(VerifyError::MalformedCertificate);
                    }
                    ips_out.push((IpAddr::from(ip), IpAddr::from(mask)));
                } else {
                    return Err(VerifyError::MalformedCertificate);
                }
            }
            _ => {
                unhandled = true;
            }
        }
    }
    Ok(unhandled)
}

fn parse_extension(ext_bytes: &[u8], st: &mut ParsedExtensionsState) -> Result<(), VerifyError> {
    let (oid_tlv, mut rem) = read_tlv(ext_bytes)?;
    if oid_tlv.tag != 0x06 {
        return Err(VerifyError::MalformedCertificate);
    }
    let mut critical = false;
    if let Ok((crit_tlv, next)) = read_tlv(rem)
        && crit_tlv.tag == 0x01
    {
        if crit_tlv.value.len() != 1 {
            return Err(VerifyError::MalformedCertificate);
        }
        critical = crit_tlv.value[0] != 0;
        rem = next;
    }
    let (oct_tlv, tail) = read_tlv(rem)?;
    if oct_tlv.tag != 0x04 || !tail.is_empty() {
        return Err(VerifyError::MalformedCertificate);
    }

    let mut unhandled = false;
    match oid_tlv.value {
        // BasicConstraints 2.5.29.19
        [0x55, 0x1d, 0x13] => {
            st.has_basic_constraints = true;
            let (bc_seq, bc_tail) = read_tlv(oct_tlv.value)?;
            if bc_seq.tag != 0x30 || !bc_tail.is_empty() {
                return Err(VerifyError::MalformedCertificate);
            }
            let mut bcur = bc_seq.value;
            if let Ok((ca_tlv, next)) = read_tlv(bcur)
                && ca_tlv.tag == 0x01
            {
                st.is_ca = ca_tlv.value.first().is_some_and(|&b| b != 0);
                bcur = next;
            }
            if !bcur.is_empty() {
                let (plen_tlv, plen_tail) = read_tlv(bcur)?;
                if plen_tlv.tag != 0x02 || !plen_tail.is_empty() {
                    return Err(VerifyError::MalformedCertificate);
                }
                st.max_path_len = Some(parse_non_negative_asn1_int(plen_tlv.value)?);
            }
        }
        // KeyUsage 2.5.29.15
        [0x55, 0x1d, 0x0f] => {
            let (ku_bs, ku_tail) = read_tlv(oct_tlv.value)?;
            if ku_bs.tag != 0x03 || !ku_tail.is_empty() {
                return Err(VerifyError::MalformedCertificate);
            }
            if ku_bs.value.len() >= 2 {
                // keyCertSign is bit 5 (0x04 in first byte)
                st.key_usage_cert_sign = Some((ku_bs.value[1] & 0x04) != 0);
            }
        }
        // SubjectAltName 2.5.29.17
        [0x55, 0x1d, 0x11] => {
            st.san_ext_raw = Some(oct_tlv.value.to_vec());
            let (san_seq, san_tail) = read_tlv(oct_tlv.value)?;
            if san_seq.tag != 0x30 || !san_tail.is_empty() {
                return Err(VerifyError::MalformedCertificate);
            }
            let mut scur = san_seq.value;
            let before = st.sans.len();
            while !scur.is_empty() {
                let (gn, next) = read_tlv(scur)?;
                scur = next;
                match gn.tag {
                    // rfc822Name [1]
                    0x81 => {
                        if let Ok(s) = std::str::from_utf8(gn.value) {
                            st.sans.push(SanEntry::Email(s.to_owned()));
                        }
                    }
                    // dNSName [2]
                    0x82 => {
                        if let Ok(s) = std::str::from_utf8(gn.value) {
                            st.sans.push(SanEntry::Dns(s.to_owned()));
                        }
                    }
                    // uniformResourceIdentifier [6]
                    0x86 => {
                        if let Ok(s) = std::str::from_utf8(gn.value) {
                            st.sans.push(SanEntry::Uri(s.to_owned()));
                        }
                    }
                    // iPAddress [7]
                    0x87 => {
                        if gn.value.len() == 4 {
                            let b: [u8; 4] = gn.value.try_into().unwrap();
                            st.sans.push(SanEntry::Ip(IpAddr::from(b)));
                        } else if gn.value.len() == 16 {
                            let b: [u8; 16] = gn.value.try_into().unwrap();
                            st.sans.push(SanEntry::Ip(IpAddr::from(b)));
                        } else {
                            return Err(VerifyError::MalformedCertificate);
                        }
                    }
                    _ => {}
                }
            }
            if st.sans.len() == before {
                unhandled = true;
            }
        }
        // NameConstraints 2.5.29.30
        [0x55, 0x1d, 0x1e] => {
            st.has_name_constraints = true;
            let (nc_seq, nc_tail) = read_tlv(oct_tlv.value)?;
            if nc_seq.tag != 0x30 || !nc_tail.is_empty() {
                return Err(VerifyError::MalformedCertificate);
            }
            let mut ncur = nc_seq.value;
            while !ncur.is_empty() {
                let (sub, next) = read_tlv(ncur)?;
                ncur = next;
                match sub.tag {
                    0xA0 => {
                        if parse_name_constraint_subtrees(
                            sub.value,
                            &mut st.name_constraints.permitted_dns,
                            &mut st.name_constraints.permitted_ips,
                            &mut st.name_constraints.permitted_uris,
                            &mut st.name_constraints.permitted_emails,
                        )? {
                            unhandled = true;
                        }
                    }
                    0xA1 => {
                        if parse_name_constraint_subtrees(
                            sub.value,
                            &mut st.name_constraints.excluded_dns,
                            &mut st.name_constraints.excluded_ips,
                            &mut st.name_constraints.excluded_uris,
                            &mut st.name_constraints.excluded_emails,
                        )? {
                            unhandled = true;
                        }
                    }
                    _ => return Err(VerifyError::MalformedCertificate),
                }
            }
        }
        // CertificatePolicies 2.5.29.32
        [0x55, 0x1d, 0x20] => {
            let (pol_seq, pol_tail) = read_tlv(oct_tlv.value)?;
            if pol_seq.tag != 0x30 || !pol_tail.is_empty() {
                return Err(VerifyError::MalformedCertificate);
            }
            let mut pcur = pol_seq.value;
            while !pcur.is_empty() {
                let (pi, next) = read_tlv(pcur)?;
                pcur = next;
                if pi.tag != 0x30 {
                    return Err(VerifyError::MalformedCertificate);
                }
                let (oid_tlv, _) = read_tlv(pi.value)?;
                if oid_tlv.tag != 0x06 {
                    return Err(VerifyError::MalformedCertificate);
                }
                st.policies.push(oid_tlv.value.to_vec());
            }
        }
        // PolicyMappings 2.5.29.33
        [0x55, 0x1d, 0x21] => {
            let (pm_seq, pm_tail) = read_tlv(oct_tlv.value)?;
            if pm_seq.tag != 0x30 || !pm_tail.is_empty() {
                return Err(VerifyError::MalformedCertificate);
            }
            let mut pcur = pm_seq.value;
            while !pcur.is_empty() {
                let (pair, next) = read_tlv(pcur)?;
                pcur = next;
                if pair.tag != 0x30 {
                    return Err(VerifyError::MalformedCertificate);
                }
                let (issuer_oid, rem2) = read_tlv(pair.value)?;
                let (subj_oid, rem3) = read_tlv(rem2)?;
                if issuer_oid.tag != 0x06 || subj_oid.tag != 0x06 || !rem3.is_empty() {
                    return Err(VerifyError::MalformedCertificate);
                }
                st.policy_mappings
                    .push((issuer_oid.value.to_vec(), subj_oid.value.to_vec()));
            }
        }
        // PolicyConstraints 2.5.29.36
        [0x55, 0x1d, 0x24] => {
            let (pc_seq, pc_tail) = read_tlv(oct_tlv.value)?;
            if pc_seq.tag != 0x30 || !pc_tail.is_empty() {
                return Err(VerifyError::MalformedCertificate);
            }
            let mut pcur = pc_seq.value;
            while !pcur.is_empty() {
                let (field, next) = read_tlv(pcur)?;
                pcur = next;
                match field.tag {
                    0x80 => {
                        st.require_explicit_policy =
                            Some(parse_non_negative_asn1_int(field.value)?);
                    }
                    0x81 => {
                        st.inhibit_policy_mapping = Some(parse_non_negative_asn1_int(field.value)?);
                    }
                    _ => return Err(VerifyError::MalformedCertificate),
                }
            }
        }
        // InhibitAnyPolicy 2.5.29.54
        [0x55, 0x1d, 0x36] => {
            let (int_tlv, tail) = read_tlv(oct_tlv.value)?;
            if int_tlv.tag != 0x02 || !tail.is_empty() {
                return Err(VerifyError::MalformedCertificate);
            }
            st.inhibit_any_policy = Some(parse_non_negative_asn1_int(int_tlv.value)?);
        }
        // ExtKeyUsage 2.5.29.37
        [0x55, 0x1d, 0x25] => {
            let (eku_seq, eku_tail) = read_tlv(oct_tlv.value)?;
            if eku_seq.tag != 0x30 || !eku_tail.is_empty() {
                return Err(VerifyError::MalformedCertificate);
            }
            let mut ecur = eku_seq.value;
            while !ecur.is_empty() {
                let (oid, next) = read_tlv(ecur)?;
                ecur = next;
                if oid.tag == 0x06 {
                    st.ekus.push(ExtKeyUsage::from_oid_bytes(oid.value));
                }
            }
        }
        // SubjectKeyIdentifier 2.5.29.14 (RFC 5280 §4.2.1.2: MUST be non-critical)
        [0x55, 0x1d, 0x0e] => {
            if critical {
                unhandled = true;
            }
        }
        // CRLDistributionPoints 2.5.29.31 & AuthorityKeyIdentifier 2.5.29.35
        [0x55, 0x1d, 0x1f] | [0x55, 0x1d, 0x23] => {}
        // AuthorityInfoAccess 1.3.6.1.5.5.7.1.1 (MUST be non-critical)
        [0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x01, 0x01] => {
            if critical {
                unhandled = true;
            }
        }
        _ => {
            unhandled = true;
        }
    }
    if critical && unhandled {
        st.unhandled_critical_extensions
            .push(oid_tlv.value.to_vec());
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
        for entry in &params.san_dns {
            if let Ok(ip) = entry.parse::<IpAddr>() {
                match ip {
                    IpAddr::V4(v4) => san_body.extend_from_slice(&der_tlv(0x87, &v4.octets())),
                    IpAddr::V6(v6) => san_body.extend_from_slice(&der_tlv(0x87, &v6.octets())),
                }
            } else {
                san_body.extend_from_slice(&der_tlv(0x82, entry.as_bytes()));
            }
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

/// Key type used by [`build_custom_test_cert`].
#[derive(Clone)]
pub enum TestCertKey {
    EcP256([u8; 32]),
    EcP384([u8; 48]),
    Ed25519([u8; 32]),
}

/// Raw X.509 extension specification for [`build_custom_test_cert`].
#[derive(Clone)]
pub struct RawExtensionSpec {
    pub oid_der: Vec<u8>,
    pub critical: bool,
    pub value_der: Vec<u8>,
}

/// Parameters for [`build_custom_test_cert`].
pub struct CustomCertBuilderParams {
    pub subject_cn: String,
    pub issuer_cn: String,
    pub serial: u64,
    pub not_before: i64,
    pub not_after: i64,
    pub is_ca: bool,
    pub max_path_len: Option<usize>,
    pub sans: Vec<SanEntry>,
    pub ekus: Vec<ExtKeyUsage>,
    pub subject_key: TestCertKey,
    pub issuer_key: TestCertKey,
    pub extra_extensions: Vec<RawExtensionSpec>,
}

/// Builds and signs a DER-encoded X.509 v3 certificate supporting P-256, P-384, Ed25519, and custom extensions.
#[must_use]
pub fn build_custom_test_cert(params: &CustomCertBuilderParams) -> Certificate {
    let mut body = Vec::new();
    body.extend_from_slice(&der_tlv(0xA0, &der_tlv(0x02, &[2])));

    let serial_bytes = params.serial.to_be_bytes();
    let first_nz = serial_bytes.iter().position(|&b| b != 0).unwrap_or(7);
    let mut s_slice = serial_bytes[first_nz..].to_vec();
    if s_slice[0] & 0x80 != 0 {
        s_slice.insert(0, 0);
    }
    body.extend_from_slice(&der_tlv(0x02, &s_slice));

    let alg_id: Vec<u8> = match &params.issuer_key {
        TestCertKey::EcP256(_) => vec![
            0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
        ],
        TestCertKey::EcP384(_) => vec![
            0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03,
        ],
        TestCertKey::Ed25519(_) => vec![0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70],
    };
    body.extend_from_slice(&alg_id);
    body.extend_from_slice(&encode_cn_name(&params.issuer_cn));
    let mut val_body = format_generalized_time(params.not_before);
    val_body.extend_from_slice(&format_generalized_time(params.not_after));
    body.extend_from_slice(&der_tlv(0x30, &val_body));
    body.extend_from_slice(&encode_cn_name(&params.subject_cn));

    let spki = match &params.subject_key {
        TestCertKey::EcP256(s) => {
            let pk = p256_public_key_from_scalar(s).expect("valid P-256 scalar");
            let mut bs = vec![0x00];
            bs.extend_from_slice(&pk);
            let mut spki_body = vec![
                0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
                0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
            ];
            spki_body.extend_from_slice(&der_tlv(0x03, &bs));
            der_tlv(0x30, &spki_body)
        }
        TestCertKey::EcP384(s) => {
            let pk = p384_public_key_from_scalar(s).expect("valid P-384 scalar");
            let mut bs = vec![0x00];
            bs.extend_from_slice(&pk);
            let mut spki_body = vec![
                0x30, 0x10, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x05, 0x2b,
                0x81, 0x04, 0x00, 0x22,
            ];
            spki_body.extend_from_slice(&der_tlv(0x03, &bs));
            der_tlv(0x30, &spki_body)
        }
        TestCertKey::Ed25519(seed) => {
            let pk = ed25519_public_key_from_seed(seed);
            let mut bs = vec![0x00];
            bs.extend_from_slice(&pk);
            let mut spki_body = vec![0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70];
            spki_body.extend_from_slice(&der_tlv(0x03, &bs));
            der_tlv(0x30, &spki_body)
        }
    };
    body.extend_from_slice(&spki);

    let mut exts = Vec::new();
    let mut bc_body = Vec::new();
    if params.is_ca {
        bc_body.extend_from_slice(&der_tlv(0x01, &[0xff]));
        if let Some(plen) = params.max_path_len {
            bc_body.extend_from_slice(&der_tlv(0x02, &[plen as u8]));
        }
    }
    let mut bc_ext = der_tlv(0x06, &[0x55, 0x1d, 0x13]);
    bc_ext.extend_from_slice(&der_tlv(0x01, &[0xff]));
    bc_ext.extend_from_slice(&der_tlv(0x04, &der_tlv(0x30, &bc_body)));
    exts.extend_from_slice(&der_tlv(0x30, &bc_ext));

    let ku_byte = if params.is_ca { 0x06u8 } else { 0x80u8 };
    let mut ku_ext = der_tlv(0x06, &[0x55, 0x1d, 0x0f]);
    ku_ext.extend_from_slice(&der_tlv(0x04, &der_tlv(0x03, &[0x01, ku_byte])));
    exts.extend_from_slice(&der_tlv(0x30, &ku_ext));

    if !params.sans.is_empty() {
        let mut san_body = Vec::new();
        for san in &params.sans {
            match san {
                SanEntry::Email(s) => san_body.extend_from_slice(&der_tlv(0x81, s.as_bytes())),
                SanEntry::Dns(s) => san_body.extend_from_slice(&der_tlv(0x82, s.as_bytes())),
                SanEntry::Uri(s) => san_body.extend_from_slice(&der_tlv(0x86, s.as_bytes())),
                SanEntry::Ip(IpAddr::V4(v4)) => {
                    san_body.extend_from_slice(&der_tlv(0x87, &v4.octets()));
                }
                SanEntry::Ip(IpAddr::V6(v6)) => {
                    san_body.extend_from_slice(&der_tlv(0x87, &v6.octets()));
                }
            }
        }
        let mut san_ext = der_tlv(0x06, &[0x55, 0x1d, 0x11]);
        san_ext.extend_from_slice(&der_tlv(0x04, &der_tlv(0x30, &san_body)));
        exts.extend_from_slice(&der_tlv(0x30, &san_ext));
    }

    if !params.ekus.is_empty() {
        let mut eku_body = Vec::new();
        for eku in &params.ekus {
            eku_body.extend_from_slice(&der_tlv(0x06, &eku.to_oid_bytes()));
        }
        let mut eku_ext = der_tlv(0x06, &[0x55, 0x1d, 0x25]);
        eku_ext.extend_from_slice(&der_tlv(0x04, &der_tlv(0x30, &eku_body)));
        exts.extend_from_slice(&der_tlv(0x30, &eku_ext));
    }

    for extra in &params.extra_extensions {
        let mut ext_seq = der_tlv(0x06, &extra.oid_der);
        if extra.critical {
            ext_seq.extend_from_slice(&der_tlv(0x01, &[0xff]));
        }
        ext_seq.extend_from_slice(&der_tlv(0x04, &extra.value_der));
        exts.extend_from_slice(&der_tlv(0x30, &ext_seq));
    }

    body.extend_from_slice(&der_tlv(0xA3, &der_tlv(0x30, &exts)));
    let tbs = der_tlv(0x30, &body);

    let sig = match &params.issuer_key {
        TestCertKey::EcP256(s) => ecdsa_p256_sha256_sign(s, &tbs).expect("P-256 sign"),
        TestCertKey::EcP384(s) => ecdsa_p384_sha384_sign(s, &tbs).expect("P-384 sign"),
        TestCertKey::Ed25519(seed) => ed25519_sign(seed, &tbs).to_vec(),
    };
    let mut sig_bs = Vec::with_capacity(sig.len() + 1);
    sig_bs.push(0x00);
    sig_bs.extend_from_slice(&sig);
    let sig_tlv = der_tlv(0x03, &sig_bs);

    let mut outer_body = Vec::with_capacity(tbs.len() + alg_id.len() + sig_tlv.len());
    outer_body.extend_from_slice(&tbs);
    outer_body.extend_from_slice(&alg_id);
    outer_body.extend_from_slice(&sig_tlv);
    let full_der = der_tlv(0x30, &outer_body);
    Certificate::from_der(&full_der).expect("custom X.509 certificate parses")
}

/// Encodes `der` as a standard PEM `CERTIFICATE` block.
#[must_use]
pub fn der_to_pem_cert(der: &[u8]) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::with_capacity(der.len().div_ceil(3) * 4);
    for chunk in der.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        b64.push(B64[((n >> 18) & 63) as usize] as char);
        b64.push(B64[((n >> 12) & 63) as usize] as char);
        b64.push(if chunk.len() > 1 {
            B64[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        b64.push(if chunk.len() > 2 {
            B64[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).unwrap());
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}
