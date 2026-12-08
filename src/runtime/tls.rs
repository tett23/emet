//! Pure-Rust TLS 1.2 and TLS 1.3 protocol state machine (ADR 0007, ADR 0013).
//!
//! Independent of OpenSSL and external TLS libraries:
//! - `MAX_PLAINTEXT = 16384`
//! - `MAX_CIPHERTEXT_TLS13 = 16384 + 256`
//! - `MAX_CIPHERTEXT_TLS12 = 16384 + 2048`
//! - `MAX_HANDSHAKE_MSG = 65536`
//! - `MAX_CERT_MSG = 262144`
//! - `MAX_USELESS_RECORDS = 16`

use std::fmt;
use std::io::{Read, Write};

use crate::runtime::crypto::{
    Sha256, aes128_gcm_open, aes128_gcm_seal, chacha20_poly1305_open, chacha20_poly1305_seal,
    ct_eq, ecdsa_p256_sha256_sign, ecdsa_p256_sha256_verify, ecdsa_p384_sha384_sign,
    ecdsa_p384_sha384_verify, ed25519_sign, ed25519_verify, hkdf_expand_label, hkdf_extract,
    hmac_sha256, rsa_modulus_bit_len, rsa_pkcs1v15_sha256_sign, rsa_pkcs1v15_sha256_verify,
    rsa_pkcs1v15_sha384_verify, rsa_pkcs1v15_sha512_verify, rsa_pss_sha256_sign,
    rsa_pss_sha256_verify, rsa_pss_sha384_verify, rsa_pss_sha512_verify, tls12_prf_sha256, x25519,
    x25519_basepoint,
};
use crate::runtime::os::random_bytes;
use crate::runtime::x509::{
    CertPool, Certificate, DEFAULT_DISTRUSTED_SPKI_HASHES, DEFAULT_MAX_RSA_KEY_SIZE, ExtKeyUsage,
    PublicKey, VerifyError, VerifyOptions, verify_certificate,
};

/// Maximum plaintext bytes per TLS record (RFC 8446 / Go `maxPlaintext`).
pub const MAX_PLAINTEXT: usize = 16_384;
/// Maximum TLS 1.3 ciphertext record payload (`16384 + 256`).
pub const MAX_CIPHERTEXT_TLS13: usize = 16_384 + 256;
/// Maximum TLS 1.2 ciphertext record payload (`16384 + 2048`).
pub const MAX_CIPHERTEXT_TLS12: usize = 16_384 + 2048;
/// Maximum single handshake message length (`65536`).
pub const MAX_HANDSHAKE_MSG: usize = 65_536;
/// Maximum Certificate handshake message length (`262144`).
pub const MAX_CERT_MSG: usize = 262_144;
/// Maximum consecutive empty/useless records before aborting (`16`).
pub const MAX_USELESS_RECORDS: usize = 16;

const TLS12_SUITE_ECDHE_ECDSA_CHACHA20: u16 = 0xcca9;
const TLS12_SUITE_ECDHE_RSA_CHACHA20: u16 = 0xcca8;
const TLS12_SUITE_ECDHE_ECDSA_AES128_GCM: u16 = 0xc02b;
const TLS12_SUITE_ECDHE_RSA_AES128_GCM: u16 = 0xc02f;
const TLS13_SUITE_CHACHA20_POLY1305: u16 = 0x1303;
const TLS13_SUITE_AES_128_GCM: u16 = 0x1301;

const SIG_ECDSA_SECP256R1_SHA256: u16 = 0x0403;
const SIG_ECDSA_SECP384R1_SHA384: u16 = 0x0503;
const SIG_ED25519: u16 = 0x0807;
const SIG_RSA_PSS_RSAE_SHA256: u16 = 0x0804;
const SIG_RSA_PSS_RSAE_SHA384: u16 = 0x0805;
const SIG_RSA_PSS_RSAE_SHA512: u16 = 0x0806;
const SIG_RSA_PKCS1_SHA256: u16 = 0x0401;
const SIG_RSA_PKCS1_SHA384: u16 = 0x0501;
const SIG_RSA_PKCS1_SHA512: u16 = 0x0601;

const RFC8446_DOWNGRADE_TLS12: &[u8; 8] = b"\x44\x4f\x57\x4e\x47\x52\x44\x01";
const RFC8446_DOWNGRADE_TLS11: &[u8; 8] = b"\x44\x4f\x57\x4e\x47\x52\x44\x00";

/// Supported TLS protocol versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TlsVersion {
    Tls12,
    Tls13,
}

/// TLS protocol alert codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TlsAlert {
    CloseNotify = 0,
    UnexpectedMessage = 10,
    BadRecordMac = 20,
    RecordOverflow = 22,
    HandshakeFailure = 40,
    BadCertificate = 42,
    UnsupportedCertificate = 43,
    CertificateExpired = 45,
    IllegalParameter = 47,
    UnknownCa = 48,
    DecodeError = 50,
    DecryptError = 51,
    ProtocolVersion = 70,
    InternalError = 80,
}

/// TLS record / handshake / I/O error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsError {
    Alert(TlsAlert),
    Io(String),
    Verify(String),
}

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Alert(a) => write!(f, "TLS alert {a:?}"),
            Self::Io(msg) => write!(f, "TLS I/O error: {msg}"),
            Self::Verify(msg) => write!(f, "TLS certificate verification error: {msg}"),
        }
    }
}

impl std::error::Error for TlsError {}

/// Raw TLS record frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsRecord {
    pub content_type: u8,
    pub legacy_version: u16,
    pub payload: Vec<u8>,
}

impl TlsRecord {
    /// Serializes a TLS record frame.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(5 + self.payload.len());
        out.push(self.content_type);
        out.extend_from_slice(&self.legacy_version.to_be_bytes());
        out.extend_from_slice(&(self.payload.len() as u16).to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Decodes a TLS record frame from `bytes`, enforcing `max_payload`.
    pub fn decode_with_limit(bytes: &[u8], max_payload: usize) -> Result<(Self, &[u8]), TlsAlert> {
        if bytes.len() < 5 {
            return Err(TlsAlert::DecodeError);
        }
        let content_type = bytes[0];
        let legacy_version = u16::from_be_bytes([bytes[1], bytes[2]]);
        let len = usize::from(u16::from_be_bytes([bytes[3], bytes[4]]));
        if len > max_payload {
            return Err(TlsAlert::RecordOverflow);
        }
        if bytes.len() < 5 + len {
            return Err(TlsAlert::DecodeError);
        }
        Ok((
            Self {
                content_type,
                legacy_version,
                payload: bytes[5..5 + len].to_vec(),
            },
            &bytes[5 + len..],
        ))
    }
}

fn read_record<S: Read>(stream: &mut S, max_payload: usize) -> Result<TlsRecord, TlsError> {
    let mut hdr = [0u8; 5];
    stream
        .read_exact(&mut hdr)
        .map_err(|e| TlsError::Io(e.to_string()))?;
    let content_type = hdr[0];
    let legacy_version = u16::from_be_bytes([hdr[1], hdr[2]]);
    let len = usize::from(u16::from_be_bytes([hdr[3], hdr[4]]));
    if len > max_payload {
        return Err(TlsError::Alert(TlsAlert::RecordOverflow));
    }
    let mut payload = vec![0u8; len];
    stream
        .read_exact(&mut payload)
        .map_err(|e| TlsError::Io(e.to_string()))?;
    Ok(TlsRecord {
        content_type,
        legacy_version,
        payload,
    })
}

fn write_record<S: Write>(stream: &mut S, rec: &TlsRecord) -> Result<(), TlsError> {
    stream
        .write_all(&rec.encode())
        .and_then(|()| stream.flush())
        .map_err(|e| TlsError::Io(e.to_string()))
}

fn send_plaintext_fatal_alert<S: Write>(stream: &mut S, alert: TlsAlert) {
    let rec = TlsRecord {
        content_type: 21,
        legacy_version: 0x0303,
        payload: vec![2, alert as u8],
    };
    let _ = write_record(stream, &rec);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AeadKind {
    ChaCha20Poly1305,
    Aes128Gcm,
}

struct TrafficKey {
    kind: AeadKind,
    key: [u8; 32],
    iv: [u8; 12],
    seq: u64,
}

impl TrafficKey {
    fn from_tls13_secret(secret: &[u8], kind: AeadKind) -> Result<Self, TlsError> {
        let key_len = match kind {
            AeadKind::ChaCha20Poly1305 => 32,
            AeadKind::Aes128Gcm => 16,
        };
        let key_vec = hkdf_expand_label(secret, "key", &[], key_len)
            .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        let iv_vec = hkdf_expand_label(secret, "iv", &[], 12)
            .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        let mut key = [0u8; 32];
        key[..key_len].copy_from_slice(&key_vec);
        Ok(Self {
            kind,
            key,
            iv: iv_vec.try_into().unwrap(),
            seq: 0,
        })
    }

    fn next_nonce(&mut self) -> Result<(u64, [u8; 12]), TlsError> {
        let cur = self.seq;
        let next = cur
            .checked_add(1)
            .ok_or(TlsError::Alert(TlsAlert::InternalError))?;
        let mut nonce = self.iv;
        let seq_be = cur.to_be_bytes();
        for i in 0..8 {
            nonce[4 + i] ^= seq_be[i];
        }
        self.seq = next;
        Ok((cur, nonce))
    }

    fn seal_aead(&self, nonce: &[u8; 12], aad: &[u8], pt: &[u8]) -> Vec<u8> {
        match self.kind {
            AeadKind::ChaCha20Poly1305 => chacha20_poly1305_seal(&self.key, nonce, aad, pt),
            AeadKind::Aes128Gcm => {
                let k16: &[u8; 16] = self.key[..16].try_into().unwrap();
                aes128_gcm_seal(k16, nonce, aad, pt)
            }
        }
    }

    fn open_aead(&self, nonce: &[u8; 12], aad: &[u8], ct_tag: &[u8]) -> Result<Vec<u8>, TlsError> {
        match self.kind {
            AeadKind::ChaCha20Poly1305 => chacha20_poly1305_open(&self.key, nonce, aad, ct_tag),
            AeadKind::Aes128Gcm => {
                let k16: &[u8; 16] = self.key[..16].try_into().unwrap();
                aes128_gcm_open(k16, nonce, aad, ct_tag)
            }
        }
        .map_err(|_| TlsError::Alert(TlsAlert::BadRecordMac))
    }

    fn seal_tls13(&mut self, inner_type: u8, plaintext: &[u8]) -> Result<TlsRecord, TlsError> {
        if plaintext.len() > MAX_PLAINTEXT {
            return Err(TlsError::Alert(TlsAlert::RecordOverflow));
        }
        let mut inner = Vec::with_capacity(plaintext.len() + 1);
        inner.extend_from_slice(plaintext);
        inner.push(inner_type);
        let ct_len = inner.len() + 16;
        let mut aad = [0u8; 5];
        aad[0] = 23;
        aad[1] = 0x03;
        aad[2] = 0x03;
        aad[3..5].copy_from_slice(&(ct_len as u16).to_be_bytes());
        let (_, nonce) = self.next_nonce()?;
        let payload = self.seal_aead(&nonce, &aad, &inner);
        Ok(TlsRecord {
            content_type: 23,
            legacy_version: 0x0303,
            payload,
        })
    }

    fn open_tls13(&mut self, rec: &TlsRecord) -> Result<(u8, Vec<u8>), TlsError> {
        if rec.content_type != 23 {
            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
        }
        if rec.payload.len() > MAX_CIPHERTEXT_TLS13 || rec.payload.len() < 17 {
            return Err(TlsError::Alert(TlsAlert::RecordOverflow));
        }
        let mut aad = [0u8; 5];
        aad[0] = rec.content_type;
        aad[1..3].copy_from_slice(&rec.legacy_version.to_be_bytes());
        aad[3..5].copy_from_slice(&(rec.payload.len() as u16).to_be_bytes());
        let (_, nonce) = self.next_nonce()?;
        let mut pt = self.open_aead(&nonce, &aad, &rec.payload)?;
        while pt.last() == Some(&0) {
            pt.pop();
        }
        let inner_type = pt
            .pop()
            .ok_or(TlsError::Alert(TlsAlert::UnexpectedMessage))?;
        if pt.len() > MAX_PLAINTEXT {
            return Err(TlsError::Alert(TlsAlert::RecordOverflow));
        }
        Ok((inner_type, pt))
    }

    fn seal_tls12(&mut self, content_type: u8, plaintext: &[u8]) -> Result<TlsRecord, TlsError> {
        if plaintext.len() > MAX_PLAINTEXT {
            return Err(TlsError::Alert(TlsAlert::RecordOverflow));
        }
        let (seq_val, chacha_nonce) = self.next_nonce()?;
        let mut aad = [0u8; 13];
        aad[0..8].copy_from_slice(&seq_val.to_be_bytes());
        aad[8] = content_type;
        aad[9] = 0x03;
        aad[10] = 0x03;
        aad[11..13].copy_from_slice(&(plaintext.len() as u16).to_be_bytes());
        let payload = match self.kind {
            AeadKind::ChaCha20Poly1305 => self.seal_aead(&chacha_nonce, &aad, plaintext),
            AeadKind::Aes128Gcm => {
                let explicit = seq_val.to_be_bytes();
                let mut gcm_nonce = [0u8; 12];
                gcm_nonce[0..4].copy_from_slice(&self.iv[0..4]);
                gcm_nonce[4..12].copy_from_slice(&explicit);
                let ct = self.seal_aead(&gcm_nonce, &aad, plaintext);
                let mut out = Vec::with_capacity(8 + ct.len());
                out.extend_from_slice(&explicit);
                out.extend_from_slice(&ct);
                out
            }
        };
        Ok(TlsRecord {
            content_type,
            legacy_version: 0x0303,
            payload,
        })
    }

    fn open_tls12(&mut self, rec: &TlsRecord) -> Result<Vec<u8>, TlsError> {
        if rec.payload.len() > MAX_CIPHERTEXT_TLS12 {
            return Err(TlsError::Alert(TlsAlert::RecordOverflow));
        }
        let (seq_val, chacha_nonce) = self.next_nonce()?;
        match self.kind {
            AeadKind::ChaCha20Poly1305 => {
                if rec.payload.len() < 16 {
                    return Err(TlsError::Alert(TlsAlert::BadRecordMac));
                }
                let pt_len = rec.payload.len() - 16;
                if pt_len > MAX_PLAINTEXT {
                    return Err(TlsError::Alert(TlsAlert::RecordOverflow));
                }
                let mut aad = [0u8; 13];
                aad[0..8].copy_from_slice(&seq_val.to_be_bytes());
                aad[8] = rec.content_type;
                aad[9..11].copy_from_slice(&rec.legacy_version.to_be_bytes());
                aad[11..13].copy_from_slice(&(pt_len as u16).to_be_bytes());
                self.open_aead(&chacha_nonce, &aad, &rec.payload)
            }
            AeadKind::Aes128Gcm => {
                if rec.payload.len() < 24 {
                    return Err(TlsError::Alert(TlsAlert::BadRecordMac));
                }
                let pt_len = rec.payload.len() - 24;
                if pt_len > MAX_PLAINTEXT {
                    return Err(TlsError::Alert(TlsAlert::RecordOverflow));
                }
                let mut gcm_nonce = [0u8; 12];
                gcm_nonce[0..4].copy_from_slice(&self.iv[0..4]);
                gcm_nonce[4..12].copy_from_slice(&rec.payload[..8]);
                let mut aad = [0u8; 13];
                aad[0..8].copy_from_slice(&seq_val.to_be_bytes());
                aad[8] = rec.content_type;
                aad[9..11].copy_from_slice(&rec.legacy_version.to_be_bytes());
                aad[11..13].copy_from_slice(&(pt_len as u16).to_be_bytes());
                self.open_aead(&gcm_nonce, &aad, &rec.payload[8..])
            }
        }
    }
}

/// Client configuration for [`TlsConnection::connect`].
pub struct TlsClientConfig<'a> {
    pub server_name: String,
    pub roots: &'a CertPool,
    pub min_version: TlsVersion,
    pub max_version: TlsVersion,
    pub current_time_secs: i64,
}

/// Server signing key variants supported by [`TlsServerOptions`].
#[derive(Clone)]
pub enum ServerSigningKey {
    EcP256([u8; 32]),
    EcP384([u8; 48]),
    Ed25519([u8; 32]),
    Rsa {
        modulus: Vec<u8>,
        exponent: Vec<u8>,
        private_exponent: Vec<u8>,
    },
}

/// Server configuration for [`TlsConnection::accept`].
pub struct TlsServerConfig {
    pub cert_chain: Vec<Certificate>,
    pub signing_key_p256_scalar: [u8; 32],
    pub version: TlsVersion,
}

/// Extended server options supporting P-256, P-384, Ed25519, RSA, and version ranges.
pub struct TlsServerOptions {
    pub cert_chain: Vec<Certificate>,
    pub signing_key: ServerSigningKey,
    pub min_version: TlsVersion,
    pub max_version: TlsVersion,
}

/// Established TLS 1.2 or TLS 1.3 connection wrapping a stream.
pub struct TlsConnection<S> {
    stream: S,
    version: TlsVersion,
    read_key: TrafficKey,
    write_key: TrafficKey,
    read_buf: Vec<u8>,
    read_pos: usize,
    useless_records: usize,
}

impl<S: Read + Write> TlsConnection<S> {
    /// Returns the negotiated TLS version.
    #[must_use]
    pub const fn negotiated_version(&self) -> TlsVersion {
        self.version
    }

    /// Sets the write record sequence number directly (for testing nonce exhaustion boundaries).
    #[doc(hidden)]
    pub fn set_write_seq_for_test(&mut self, seq: u64) {
        self.write_key.seq = seq;
    }

    /// Sends an authenticated encrypted `CloseNotify` alert to the peer.
    pub fn send_close_notify(&mut self) -> Result<(), TlsError> {
        let rec = match self.version {
            TlsVersion::Tls13 => self.write_key.seal_tls13(21, &[1, 0])?,
            TlsVersion::Tls12 => self.write_key.seal_tls12(21, &[1, 0])?,
        };
        write_record(&mut self.stream, &rec)
    }

    fn send_encrypted_fatal_alert(&mut self, alert: TlsAlert) {
        let rec = match self.version {
            TlsVersion::Tls13 => self.write_key.seal_tls13(21, &[2, alert as u8]),
            TlsVersion::Tls12 => self.write_key.seal_tls12(21, &[2, alert as u8]),
        };
        if let Ok(r) = rec {
            let _ = write_record(&mut self.stream, &r);
        }
    }

    /// Performs a TLS 1.2 or 1.3 client handshake and verifies the server certificate chain.
    pub fn connect(mut stream: S, config: TlsClientConfig<'_>) -> Result<Self, TlsError> {
        match Self::connect_inner(&mut stream, &config) {
            Ok((version, read_key, write_key)) => Ok(Self {
                stream,
                version,
                read_key,
                write_key,
                read_buf: Vec::new(),
                read_pos: 0,
                useless_records: 0,
            }),
            Err(e) => Err(e),
        }
    }

    fn connect_inner(
        stream: &mut S,
        config: &TlsClientConfig<'_>,
    ) -> Result<(TlsVersion, TrafficKey, TrafficKey), TlsError> {
        if config.min_version > config.max_version {
            send_plaintext_fatal_alert(stream, TlsAlert::ProtocolVersion);
            return Err(TlsError::Alert(TlsAlert::ProtocolVersion));
        }

        let mut client_random = [0u8; 32];
        let mut x25519_priv = [0u8; 32];
        random_bytes(&mut client_random).map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        random_bytes(&mut x25519_priv).map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        let x25519_pub = x25519_basepoint(&x25519_priv);

        let (ch_msg, offered_suites, offered_sig_schemes) = match build_client_hello(
            &client_random,
            &config.server_name,
            &x25519_pub,
            config.min_version,
            config.max_version,
        ) {
            Ok(res) => res,
            Err(e) => {
                if let TlsError::Alert(a) = e {
                    send_plaintext_fatal_alert(stream, a);
                }
                return Err(e);
            }
        };
        let mut transcript = Sha256::new();
        transcript.update(&ch_msg);

        write_record(
            stream,
            &TlsRecord {
                content_type: 22,
                legacy_version: 0x0301,
                payload: ch_msg,
            },
        )?;

        let mut useless_hs = 0usize;
        let sh_rec =
            read_handshake_record_bounded(stream, MAX_CIPHERTEXT_TLS12, &mut useless_hs, false)?;
        let sh_msg = match parse_single_handshake_msg(&sh_rec.payload, 2, MAX_HANDSHAKE_MSG) {
            Ok(m) => m,
            Err(e) => {
                emit_alert_for_err(stream, None, &e);
                return Err(e);
            }
        };
        transcript.update(&sh_rec.payload);
        let sh = match parse_server_hello(
            sh_msg,
            &offered_suites,
            config.min_version,
            config.max_version,
        ) {
            Ok(s) => s,
            Err(e) => {
                emit_alert_for_err(stream, None, &e);
                return Err(e);
            }
        };

        let version = sh.selected_version;
        if version == TlsVersion::Tls13 {
            let aead_kind = suite_aead_kind(sh.cipher_suite)?;
            let server_pub = match sh.key_share_x25519 {
                Some(pk) => pk,
                None => {
                    send_plaintext_fatal_alert(stream, TlsAlert::HandshakeFailure);
                    return Err(TlsError::Alert(TlsAlert::HandshakeFailure));
                }
            };
            let shared = x25519(&x25519_priv, &server_pub);
            if ct_eq(&shared, &[0u8; 32]) {
                send_plaintext_fatal_alert(stream, TlsAlert::IllegalParameter);
                return Err(TlsError::Alert(TlsAlert::IllegalParameter));
            }

            let early_secret = hkdf_extract(&[], &[0u8; 32]);
            let empty_hash = Sha256::digest(&[]);
            let derived_hs = hkdf_expand_label(&early_secret, "derived", &empty_hash, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let hs_secret = hkdf_extract(&derived_hs, &shared);

            let th_sh = transcript.clone().finalize();
            let c_hs_secret = hkdf_expand_label(&hs_secret, "c hs traffic", &th_sh, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let s_hs_secret = hkdf_expand_label(&hs_secret, "s hs traffic", &th_sh, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;

            let mut c_hs_key = TrafficKey::from_tls13_secret(&c_hs_secret, aead_kind)?;
            let mut s_hs_key = TrafficKey::from_tls13_secret(&s_hs_secret, aead_kind)?;

            let mut hs_buf = Vec::new();
            let ee_msg = match read_tls13_hs(
                stream,
                &mut s_hs_key,
                &mut hs_buf,
                8,
                MAX_HANDSHAKE_MSG,
                &mut useless_hs,
            ) {
                Ok(m) => m,
                Err(e) => {
                    emit_alert_for_err(stream, Some((TlsVersion::Tls13, &mut c_hs_key)), &e);
                    return Err(e);
                }
            };
            transcript.update(&ee_msg);

            let cert_msg = match read_tls13_hs(
                stream,
                &mut s_hs_key,
                &mut hs_buf,
                11,
                MAX_CERT_MSG,
                &mut useless_hs,
            ) {
                Ok(m) => m,
                Err(e) => {
                    emit_alert_for_err(stream, Some((TlsVersion::Tls13, &mut c_hs_key)), &e);
                    return Err(e);
                }
            };
            transcript.update(&cert_msg);
            let certs = match parse_tls13_certificate(&cert_msg[4..]) {
                Ok(c) => c,
                Err(e) => {
                    emit_alert_for_err(stream, Some((TlsVersion::Tls13, &mut c_hs_key)), &e);
                    return Err(e);
                }
            };
            if let Err(e) = verify_tls_chain(&certs, config) {
                emit_alert_for_err(stream, Some((TlsVersion::Tls13, &mut c_hs_key)), &e);
                return Err(e);
            }

            let th_before_cv = transcript.clone().finalize();
            let cv_msg = match read_tls13_hs(
                stream,
                &mut s_hs_key,
                &mut hs_buf,
                15,
                MAX_HANDSHAKE_MSG,
                &mut useless_hs,
            ) {
                Ok(m) => m,
                Err(e) => {
                    emit_alert_for_err(stream, Some((TlsVersion::Tls13, &mut c_hs_key)), &e);
                    return Err(e);
                }
            };
            if let Err(e) = verify_tls13_cert_verify(
                &certs[0],
                &th_before_cv,
                &cv_msg[4..],
                &offered_sig_schemes,
            ) {
                emit_alert_for_err(stream, Some((TlsVersion::Tls13, &mut c_hs_key)), &e);
                return Err(e);
            }
            transcript.update(&cv_msg);

            let th_before_sfin = transcript.clone().finalize();
            let sfin_msg = match read_tls13_hs(
                stream,
                &mut s_hs_key,
                &mut hs_buf,
                20,
                MAX_HANDSHAKE_MSG,
                &mut useless_hs,
            ) {
                Ok(m) => m,
                Err(e) => {
                    emit_alert_for_err(stream, Some((TlsVersion::Tls13, &mut c_hs_key)), &e);
                    return Err(e);
                }
            };
            let s_fin_key = hkdf_expand_label(&s_hs_secret, "finished", &[], 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let expected_sfin = hmac_sha256(&s_fin_key, &th_before_sfin);
            if !ct_eq(&sfin_msg[4..], &expected_sfin) {
                let err = TlsError::Alert(TlsAlert::DecryptError);
                emit_alert_for_err(stream, Some((TlsVersion::Tls13, &mut c_hs_key)), &err);
                return Err(err);
            }
            transcript.update(&sfin_msg);
            let th_server_fin = transcript.clone().finalize();

            let c_fin_key = hkdf_expand_label(&c_hs_secret, "finished", &[], 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let c_fin_verify = hmac_sha256(&c_fin_key, &th_server_fin);
            let c_fin_msg = wrap_handshake(20, &c_fin_verify);
            let c_fin_rec = c_hs_key.seal_tls13(22, &c_fin_msg)?;
            write_record(stream, &c_fin_rec)?;

            let derived_master = hkdf_expand_label(&hs_secret, "derived", &empty_hash, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let master_secret = hkdf_extract(&derived_master, &[0u8; 32]);
            let c_ap_secret = hkdf_expand_label(&master_secret, "c ap traffic", &th_server_fin, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let s_ap_secret = hkdf_expand_label(&master_secret, "s ap traffic", &th_server_fin, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;

            Ok((
                TlsVersion::Tls13,
                TrafficKey::from_tls13_secret(&s_ap_secret, aead_kind)?,
                TrafficKey::from_tls13_secret(&c_ap_secret, aead_kind)?,
            ))
        } else {
            // TLS 1.2: check BOTH RFC 8446 §4.1.3 downgrade sentinels (\x01 and \x00).
            if config.max_version == TlsVersion::Tls13
                && (&sh.random[24..] == RFC8446_DOWNGRADE_TLS12
                    || &sh.random[24..] == RFC8446_DOWNGRADE_TLS11)
            {
                send_plaintext_fatal_alert(stream, TlsAlert::IllegalParameter);
                return Err(TlsError::Alert(TlsAlert::IllegalParameter));
            }
            let aead_kind = suite_aead_kind(sh.cipher_suite)?;
            let expect_rsa_suite = is_rsa_tls12_suite(sh.cipher_suite);

            let cert_rec =
                read_handshake_record_bounded(stream, MAX_CERT_MSG, &mut useless_hs, false)?;
            let cert_msg = parse_single_handshake_msg(&cert_rec.payload, 11, MAX_CERT_MSG)?;
            transcript.update(&cert_rec.payload);
            let certs = match parse_tls12_certificate(cert_msg) {
                Ok(c) => c,
                Err(e) => {
                    emit_alert_for_err(stream, None, &e);
                    return Err(e);
                }
            };
            if let Err(e) = verify_tls_chain(&certs, config) {
                emit_alert_for_err(stream, None, &e);
                return Err(e);
            }

            let ske_rec =
                read_handshake_record_bounded(stream, MAX_HANDSHAKE_MSG, &mut useless_hs, false)?;
            let ske_msg = parse_single_handshake_msg(&ske_rec.payload, 12, MAX_HANDSHAKE_MSG)?;
            transcript.update(&ske_rec.payload);
            let server_pub = match parse_and_verify_tls12_ske(
                &certs[0],
                &client_random,
                &sh.random,
                ske_msg,
                &offered_sig_schemes,
                expect_rsa_suite,
            ) {
                Ok(pk) => pk,
                Err(e) => {
                    emit_alert_for_err(stream, None, &e);
                    return Err(e);
                }
            };

            let shd_rec =
                read_handshake_record_bounded(stream, MAX_HANDSHAKE_MSG, &mut useless_hs, false)?;
            let _ = parse_single_handshake_msg(&shd_rec.payload, 14, MAX_HANDSHAKE_MSG)?;
            transcript.update(&shd_rec.payload);

            let shared = x25519(&x25519_priv, &server_pub);
            if ct_eq(&shared, &[0u8; 32]) {
                send_plaintext_fatal_alert(stream, TlsAlert::IllegalParameter);
                return Err(TlsError::Alert(TlsAlert::IllegalParameter));
            }
            let mut cke_body = Vec::with_capacity(33);
            cke_body.push(32);
            cke_body.extend_from_slice(&x25519_pub);
            let cke_msg = wrap_handshake(16, &cke_body);
            transcript.update(&cke_msg);
            write_record(
                stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: cke_msg,
                },
            )?;

            let (mut write_key, mut read_key, master_secret) =
                derive_tls12_keys(&shared, &client_random, &sh.random, aead_kind);

            write_record(
                stream,
                &TlsRecord {
                    content_type: 20,
                    legacy_version: 0x0303,
                    payload: vec![1],
                },
            )?;
            let th_cfin = transcript.clone().finalize();
            let c_verify = tls12_prf_sha256(&master_secret, b"client finished", &th_cfin, 12);
            let c_fin_msg = wrap_handshake(20, &c_verify);
            transcript.update(&c_fin_msg);
            let c_fin_rec = write_key.seal_tls12(22, &c_fin_msg)?;
            write_record(stream, &c_fin_rec)?;

            let s_ccs = read_record(stream, 64)?;
            if s_ccs.content_type != 20 || s_ccs.payload != [1] {
                send_plaintext_fatal_alert(stream, TlsAlert::UnexpectedMessage);
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            let s_fin_rec = read_record(stream, MAX_CIPHERTEXT_TLS12)?;
            let s_fin_pt = match read_key.open_tls12(&s_fin_rec) {
                Ok(pt) => pt,
                Err(e) => {
                    emit_alert_for_err(stream, Some((TlsVersion::Tls12, &mut write_key)), &e);
                    return Err(e);
                }
            };
            let s_fin_verify = parse_single_handshake_msg(&s_fin_pt, 20, MAX_HANDSHAKE_MSG)?;
            let th_sfin = transcript.finalize();
            let expected_sfin = tls12_prf_sha256(&master_secret, b"server finished", &th_sfin, 12);
            if !ct_eq(s_fin_verify, &expected_sfin) {
                let err = TlsError::Alert(TlsAlert::DecryptError);
                emit_alert_for_err(stream, Some((TlsVersion::Tls12, &mut write_key)), &err);
                return Err(err);
            }

            Ok((TlsVersion::Tls12, read_key, write_key))
        }
    }

    /// Performs a TLS 1.2 or 1.3 server handshake using `config`.
    pub fn accept(stream: S, config: TlsServerConfig) -> Result<Self, TlsError> {
        let opts = TlsServerOptions {
            cert_chain: config.cert_chain,
            signing_key: ServerSigningKey::EcP256(config.signing_key_p256_scalar),
            min_version: config.version,
            max_version: config.version,
        };
        Self::accept_internal(stream, opts, true)
    }

    /// Performs a TLS 1.2 or 1.3 server handshake using extended [`TlsServerOptions`].
    pub fn accept_with_options(stream: S, options: TlsServerOptions) -> Result<Self, TlsError> {
        Self::accept_internal(stream, options, false)
    }

    fn accept_internal(
        mut stream: S,
        options: TlsServerOptions,
        legacy_emit_downgrade_sentinel: bool,
    ) -> Result<Self, TlsError> {
        match Self::accept_inner(&mut stream, &options, legacy_emit_downgrade_sentinel) {
            Ok((version, read_key, write_key)) => Ok(Self {
                stream,
                version,
                read_key,
                write_key,
                read_buf: Vec::new(),
                read_pos: 0,
                useless_records: 0,
            }),
            Err(e) => Err(e),
        }
    }

    fn accept_inner(
        stream: &mut S,
        config: &TlsServerOptions,
        legacy_emit_downgrade_sentinel: bool,
    ) -> Result<(TlsVersion, TrafficKey, TrafficKey), TlsError> {
        if config.cert_chain.is_empty() || config.min_version > config.max_version {
            send_plaintext_fatal_alert(stream, TlsAlert::InternalError);
            return Err(TlsError::Alert(TlsAlert::InternalError));
        }
        let mut useless_hs = 0usize;
        let ch_rec =
            read_handshake_record_bounded(stream, MAX_HANDSHAKE_MSG, &mut useless_hs, false)?;
        let ch_body = parse_single_handshake_msg(&ch_rec.payload, 1, MAX_HANDSHAKE_MSG)?;
        let ch = parse_client_hello(ch_body)?;
        let mut transcript = Sha256::new();
        transcript.update(&ch_rec.payload);

        let selected_version = if config.max_version == TlsVersion::Tls13 && ch.offers_tls13 {
            TlsVersion::Tls13
        } else if config.min_version <= TlsVersion::Tls12 {
            TlsVersion::Tls12
        } else {
            send_plaintext_fatal_alert(stream, TlsAlert::ProtocolVersion);
            return Err(TlsError::Alert(TlsAlert::ProtocolVersion));
        };

        let mut server_random = [0u8; 32];
        let mut x25519_priv = [0u8; 32];
        random_bytes(&mut server_random).map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        random_bytes(&mut x25519_priv).map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        let x25519_pub = x25519_basepoint(&x25519_priv);

        if selected_version == TlsVersion::Tls13 {
            let suite = if ch.cipher_suites.contains(&TLS13_SUITE_CHACHA20_POLY1305) {
                TLS13_SUITE_CHACHA20_POLY1305
            } else if ch.cipher_suites.contains(&TLS13_SUITE_AES_128_GCM) {
                TLS13_SUITE_AES_128_GCM
            } else {
                send_plaintext_fatal_alert(stream, TlsAlert::HandshakeFailure);
                return Err(TlsError::Alert(TlsAlert::HandshakeFailure));
            };
            let aead_kind = suite_aead_kind(suite)?;
            let client_pub = ch
                .key_share_x25519
                .ok_or(TlsError::Alert(TlsAlert::HandshakeFailure))?;
            let shared = x25519(&x25519_priv, &client_pub);
            if ct_eq(&shared, &[0u8; 32]) {
                send_plaintext_fatal_alert(stream, TlsAlert::IllegalParameter);
                return Err(TlsError::Alert(TlsAlert::IllegalParameter));
            }

            let sh_msg = build_server_hello_tls13(&server_random, suite, &x25519_pub);
            transcript.update(&sh_msg);
            write_record(
                stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: sh_msg,
                },
            )?;

            let early_secret = hkdf_extract(&[], &[0u8; 32]);
            let empty_hash = Sha256::digest(&[]);
            let derived_hs = hkdf_expand_label(&early_secret, "derived", &empty_hash, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let hs_secret = hkdf_extract(&derived_hs, &shared);

            let th_sh = transcript.clone().finalize();
            let c_hs_secret = hkdf_expand_label(&hs_secret, "c hs traffic", &th_sh, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let s_hs_secret = hkdf_expand_label(&hs_secret, "s hs traffic", &th_sh, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;

            let mut c_hs_key = TrafficKey::from_tls13_secret(&c_hs_secret, aead_kind)?;
            let mut s_hs_key = TrafficKey::from_tls13_secret(&s_hs_secret, aead_kind)?;

            let ee_msg = wrap_handshake(8, &[0, 0]);
            transcript.update(&ee_msg);
            let ee_rec = s_hs_key.seal_tls13(22, &ee_msg)?;
            write_record(stream, &ee_rec)?;

            let cert_msg = build_tls13_certificate(&config.cert_chain);
            transcript.update(&cert_msg);
            let cert_rec = s_hs_key.seal_tls13(22, &cert_msg)?;
            write_record(stream, &cert_rec)?;

            let th_before_cv = transcript.clone().finalize();
            let cv_msg = build_tls13_cert_verify(&config.signing_key, &th_before_cv)?;
            transcript.update(&cv_msg);
            let cv_rec = s_hs_key.seal_tls13(22, &cv_msg)?;
            write_record(stream, &cv_rec)?;

            let th_before_sfin = transcript.clone().finalize();
            let s_fin_key = hkdf_expand_label(&s_hs_secret, "finished", &[], 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let s_fin_verify = hmac_sha256(&s_fin_key, &th_before_sfin);
            let s_fin_msg = wrap_handshake(20, &s_fin_verify);
            transcript.update(&s_fin_msg);
            let s_fin_rec = s_hs_key.seal_tls13(22, &s_fin_msg)?;
            write_record(stream, &s_fin_rec)?;

            let th_server_fin = transcript.finalize();

            let mut hs_buf = Vec::new();
            let c_fin_msg = match read_tls13_hs(
                stream,
                &mut c_hs_key,
                &mut hs_buf,
                20,
                MAX_HANDSHAKE_MSG,
                &mut useless_hs,
            ) {
                Ok(m) => m,
                Err(e) => {
                    emit_alert_for_err(stream, Some((TlsVersion::Tls13, &mut s_hs_key)), &e);
                    return Err(e);
                }
            };
            let c_fin_key = hkdf_expand_label(&c_hs_secret, "finished", &[], 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let expected_cfin = hmac_sha256(&c_fin_key, &th_server_fin);
            if !ct_eq(&c_fin_msg[4..], &expected_cfin) {
                let err = TlsError::Alert(TlsAlert::DecryptError);
                emit_alert_for_err(stream, Some((TlsVersion::Tls13, &mut s_hs_key)), &err);
                return Err(err);
            }

            let derived_master = hkdf_expand_label(&hs_secret, "derived", &empty_hash, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let master_secret = hkdf_extract(&derived_master, &[0u8; 32]);
            let c_ap_secret = hkdf_expand_label(&master_secret, "c ap traffic", &th_server_fin, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let s_ap_secret = hkdf_expand_label(&master_secret, "s ap traffic", &th_server_fin, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;

            Ok((
                TlsVersion::Tls13,
                TrafficKey::from_tls13_secret(&c_ap_secret, aead_kind)?,
                TrafficKey::from_tls13_secret(&s_ap_secret, aead_kind)?,
            ))
        } else {
            // RFC 8446 §4.1.3 downgrade sentinel when server supports TLS 1.3 (or legacy `accept(Tls12)`)
            if legacy_emit_downgrade_sentinel || config.max_version == TlsVersion::Tls13 {
                server_random[24..32].copy_from_slice(RFC8446_DOWNGRADE_TLS12);
            }
            let is_rsa = matches!(config.signing_key, ServerSigningKey::Rsa { .. });
            let candidates = if is_rsa {
                [
                    TLS12_SUITE_ECDHE_RSA_CHACHA20,
                    TLS12_SUITE_ECDHE_RSA_AES128_GCM,
                ]
            } else {
                [
                    TLS12_SUITE_ECDHE_ECDSA_CHACHA20,
                    TLS12_SUITE_ECDHE_ECDSA_AES128_GCM,
                ]
            };
            let Some(&suite) = candidates.iter().find(|s| ch.cipher_suites.contains(s)) else {
                send_plaintext_fatal_alert(stream, TlsAlert::HandshakeFailure);
                return Err(TlsError::Alert(TlsAlert::HandshakeFailure));
            };
            let aead_kind = suite_aead_kind(suite)?;

            let sh_msg = build_server_hello_tls12(&server_random, suite);
            transcript.update(&sh_msg);
            write_record(
                stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: sh_msg,
                },
            )?;

            let cert_msg = build_tls12_certificate(&config.cert_chain);
            transcript.update(&cert_msg);
            write_record(
                stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: cert_msg,
                },
            )?;

            let ske_msg =
                build_tls12_ske(&ch.random, &server_random, &x25519_pub, &config.signing_key)?;
            transcript.update(&ske_msg);
            write_record(
                stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: ske_msg,
                },
            )?;

            let shd_msg = wrap_handshake(14, &[]);
            transcript.update(&shd_msg);
            write_record(
                stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: shd_msg,
                },
            )?;

            let cke_rec =
                read_handshake_record_bounded(stream, MAX_HANDSHAKE_MSG, &mut useless_hs, false)?;
            let cke_body = parse_single_handshake_msg(&cke_rec.payload, 16, MAX_HANDSHAKE_MSG)?;
            transcript.update(&cke_rec.payload);
            if cke_body.len() != 33 || cke_body[0] != 32 {
                send_plaintext_fatal_alert(stream, TlsAlert::DecodeError);
                return Err(TlsError::Alert(TlsAlert::DecodeError));
            }
            let client_pub: [u8; 32] = cke_body[1..33].try_into().unwrap();
            let shared = x25519(&x25519_priv, &client_pub);
            if ct_eq(&shared, &[0u8; 32]) {
                send_plaintext_fatal_alert(stream, TlsAlert::IllegalParameter);
                return Err(TlsError::Alert(TlsAlert::IllegalParameter));
            }

            let (mut read_key, mut write_key, master_secret) =
                derive_tls12_keys(&shared, &ch.random, &server_random, aead_kind);

            let c_ccs = read_record(stream, 64)?;
            if c_ccs.content_type != 20 || c_ccs.payload != [1] {
                send_plaintext_fatal_alert(stream, TlsAlert::UnexpectedMessage);
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            let c_fin_rec = read_record(stream, MAX_CIPHERTEXT_TLS12)?;
            let c_fin_pt = match read_key.open_tls12(&c_fin_rec) {
                Ok(pt) => pt,
                Err(e) => {
                    emit_alert_for_err(stream, Some((TlsVersion::Tls12, &mut write_key)), &e);
                    return Err(e);
                }
            };
            let c_fin_verify = parse_single_handshake_msg(&c_fin_pt, 20, MAX_HANDSHAKE_MSG)?;
            let th_cfin = transcript.clone().finalize();
            let expected_cfin = tls12_prf_sha256(&master_secret, b"client finished", &th_cfin, 12);
            if !ct_eq(c_fin_verify, &expected_cfin) {
                let err = TlsError::Alert(TlsAlert::DecryptError);
                emit_alert_for_err(stream, Some((TlsVersion::Tls12, &mut write_key)), &err);
                return Err(err);
            }
            transcript.update(&c_fin_pt);

            write_record(
                stream,
                &TlsRecord {
                    content_type: 20,
                    legacy_version: 0x0303,
                    payload: vec![1],
                },
            )?;
            let th_sfin = transcript.finalize();
            let s_verify = tls12_prf_sha256(&master_secret, b"server finished", &th_sfin, 12);
            let s_fin_msg = wrap_handshake(20, &s_verify);
            let s_fin_rec = write_key.seal_tls12(22, &s_fin_msg)?;
            write_record(stream, &s_fin_rec)?;

            Ok((TlsVersion::Tls12, read_key, write_key))
        }
    }

    fn pull_app_data(&mut self) -> Result<bool, TlsError> {
        loop {
            let max_rec = match self.version {
                TlsVersion::Tls13 => MAX_CIPHERTEXT_TLS13,
                TlsVersion::Tls12 => MAX_CIPHERTEXT_TLS12,
            };
            let rec = read_record(&mut self.stream, max_rec)?;
            match self.version {
                TlsVersion::Tls13 => {
                    if rec.content_type == 20 {
                        self.useless_records += 1;
                        if self.useless_records > MAX_USELESS_RECORDS {
                            self.send_encrypted_fatal_alert(TlsAlert::UnexpectedMessage);
                            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                        }
                        continue;
                    }
                    let (inner_type, pt) = match self.read_key.open_tls13(&rec) {
                        Ok(res) => res,
                        Err(e) => {
                            if let TlsError::Alert(a) = e {
                                self.send_encrypted_fatal_alert(a);
                            }
                            return Err(e);
                        }
                    };
                    match inner_type {
                        23 => {
                            if pt.is_empty() {
                                self.useless_records += 1;
                                if self.useless_records > MAX_USELESS_RECORDS {
                                    self.send_encrypted_fatal_alert(TlsAlert::UnexpectedMessage);
                                    return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                                }
                                continue;
                            }
                            self.useless_records = 0;
                            self.read_buf = pt;
                            self.read_pos = 0;
                            return Ok(true);
                        }
                        21 => {
                            if pt.len() >= 2 && pt[1] == 0 {
                                return Ok(false);
                            }
                            self.send_encrypted_fatal_alert(TlsAlert::UnexpectedMessage);
                            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                        }
                        _ => {
                            self.useless_records += 1;
                            if self.useless_records > MAX_USELESS_RECORDS {
                                self.send_encrypted_fatal_alert(TlsAlert::UnexpectedMessage);
                                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                            }
                        }
                    }
                }
                TlsVersion::Tls12 => {
                    // All post-CCS TLS 1.2 records (including Alerts) MUST pass AEAD open_tls12 first.
                    let pt = match self.read_key.open_tls12(&rec) {
                        Ok(pt) => pt,
                        Err(e) => {
                            if let TlsError::Alert(a) = e {
                                self.send_encrypted_fatal_alert(a);
                            }
                            return Err(e);
                        }
                    };
                    if rec.content_type == 21 {
                        if pt.len() >= 2 && pt[1] == 0 {
                            return Ok(false);
                        }
                        self.send_encrypted_fatal_alert(TlsAlert::UnexpectedMessage);
                        return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                    }
                    if rec.content_type != 23 {
                        self.send_encrypted_fatal_alert(TlsAlert::UnexpectedMessage);
                        return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                    }
                    if pt.is_empty() {
                        self.useless_records += 1;
                        if self.useless_records > MAX_USELESS_RECORDS {
                            self.send_encrypted_fatal_alert(TlsAlert::UnexpectedMessage);
                            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                        }
                        continue;
                    }
                    self.useless_records = 0;
                    self.read_buf = pt;
                    self.read_pos = 0;
                    return Ok(true);
                }
            }
        }
    }
}

fn emit_alert_for_err<S: Write>(
    stream: &mut S,
    enc_key: Option<(TlsVersion, &mut TrafficKey)>,
    err: &TlsError,
) {
    let alert = match err {
        TlsError::Alert(a) => *a,
        TlsError::Verify(_) => TlsAlert::BadCertificate,
        TlsError::Io(_) => return,
    };
    match enc_key {
        Some((TlsVersion::Tls13, key)) => {
            if let Ok(rec) = key.seal_tls13(21, &[2, alert as u8]) {
                let _ = write_record(stream, &rec);
            }
        }
        Some((TlsVersion::Tls12, key)) => {
            if let Ok(rec) = key.seal_tls12(21, &[2, alert as u8]) {
                let _ = write_record(stream, &rec);
            }
        }
        None => send_plaintext_fatal_alert(stream, alert),
    }
}

fn suite_aead_kind(suite: u16) -> Result<AeadKind, TlsError> {
    match suite {
        TLS13_SUITE_CHACHA20_POLY1305
        | TLS12_SUITE_ECDHE_ECDSA_CHACHA20
        | TLS12_SUITE_ECDHE_RSA_CHACHA20 => Ok(AeadKind::ChaCha20Poly1305),
        TLS13_SUITE_AES_128_GCM
        | TLS12_SUITE_ECDHE_ECDSA_AES128_GCM
        | TLS12_SUITE_ECDHE_RSA_AES128_GCM => Ok(AeadKind::Aes128Gcm),
        _ => Err(TlsError::Alert(TlsAlert::IllegalParameter)),
    }
}

const fn is_rsa_tls12_suite(suite: u16) -> bool {
    matches!(
        suite,
        TLS12_SUITE_ECDHE_RSA_CHACHA20 | TLS12_SUITE_ECDHE_RSA_AES128_GCM
    )
}

fn derive_tls12_keys(
    shared: &[u8; 32],
    client_random: &[u8; 32],
    server_random: &[u8; 32],
    kind: AeadKind,
) -> (TrafficKey, TrafficKey, Vec<u8>) {
    let mut rand_seed = Vec::with_capacity(64);
    rand_seed.extend_from_slice(client_random);
    rand_seed.extend_from_slice(server_random);
    let master_secret = tls12_prf_sha256(shared, b"master secret", &rand_seed, 48);

    let mut key_seed = Vec::with_capacity(64);
    key_seed.extend_from_slice(server_random);
    key_seed.extend_from_slice(client_random);

    let (key_len, iv_len) = match kind {
        AeadKind::ChaCha20Poly1305 => (32usize, 12usize),
        AeadKind::Aes128Gcm => (16usize, 4usize),
    };
    let kb = tls12_prf_sha256(
        &master_secret,
        b"key expansion",
        &key_seed,
        2 * key_len + 2 * iv_len,
    );
    let mut c_key = [0u8; 32];
    let mut s_key = [0u8; 32];
    c_key[..key_len].copy_from_slice(&kb[0..key_len]);
    s_key[..key_len].copy_from_slice(&kb[key_len..2 * key_len]);
    let mut c_iv = [0u8; 12];
    let mut s_iv = [0u8; 12];
    let iv_start = 2 * key_len;
    c_iv[..iv_len].copy_from_slice(&kb[iv_start..iv_start + iv_len]);
    s_iv[..iv_len].copy_from_slice(&kb[iv_start + iv_len..iv_start + 2 * iv_len]);

    let ck = TrafficKey {
        kind,
        key: c_key,
        iv: c_iv,
        seq: 0,
    };
    let sk = TrafficKey {
        kind,
        key: s_key,
        iv: s_iv,
        seq: 0,
    };
    (ck, sk, master_secret)
}

impl<S: Read + Write> Read for TlsConnection<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.read_pos >= self.read_buf.len() {
            match self.pull_app_data() {
                Ok(true) => {}
                Ok(false) => return Ok(0),
                Err(TlsError::Io(e))
                    if e.contains("unexpected end of file") || e.contains("eof") =>
                {
                    return Ok(0);
                }
                Err(e) => return Err(std::io::Error::other(e.to_string())),
            }
        }
        let avail = &self.read_buf[self.read_pos..];
        let take = avail.len().min(buf.len());
        buf[..take].copy_from_slice(&avail[..take]);
        self.read_pos += take;
        Ok(take)
    }
}

impl<S: Read + Write> Write for TlsConnection<S> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut written = 0usize;
        for chunk in buf.chunks(MAX_PLAINTEXT) {
            let rec = match self.version {
                TlsVersion::Tls13 => self.write_key.seal_tls13(23, chunk),
                TlsVersion::Tls12 => self.write_key.seal_tls12(23, chunk),
            }
            .map_err(|e| std::io::Error::other(e.to_string()))?;
            write_record(&mut self.stream, &rec)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            written += chunk.len();
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

// ============================================================================
// Handshake Message Builders & Parsers
// ============================================================================

fn wrap_handshake(hs_type: u8, body: &[u8]) -> Vec<u8> {
    let len = body.len();
    let mut out = Vec::with_capacity(4 + len);
    out.push(hs_type);
    out.push(((len >> 16) & 0xff) as u8);
    out.push(((len >> 8) & 0xff) as u8);
    out.push((len & 0xff) as u8);
    out.extend_from_slice(body);
    out
}

fn parse_single_handshake_msg(
    payload: &[u8],
    expected_type: u8,
    max_len: usize,
) -> Result<&[u8], TlsError> {
    if payload.len() < 4 {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let msg_type = payload[0];
    if msg_type != expected_type {
        return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
    }
    let len =
        (usize::from(payload[1]) << 16) | (usize::from(payload[2]) << 8) | usize::from(payload[3]);
    if len > max_len {
        return Err(TlsError::Alert(TlsAlert::RecordOverflow));
    }
    if payload.len() != 4 + len {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    Ok(&payload[4..])
}

fn read_handshake_record_bounded<S: Read>(
    stream: &mut S,
    max_payload: usize,
    useless_records: &mut usize,
    allow_ccs: bool,
) -> Result<TlsRecord, TlsError> {
    loop {
        let rec = read_record(stream, max_payload)?;
        if rec.content_type == 20 {
            if !allow_ccs || rec.payload != [1] {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            *useless_records += 1;
            if *useless_records > MAX_USELESS_RECORDS {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            continue;
        }
        if rec.content_type == 21 {
            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
        }
        if rec.content_type != 22 {
            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
        }
        if rec.payload.is_empty() {
            *useless_records += 1;
            if *useless_records > MAX_USELESS_RECORDS {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            continue;
        }
        *useless_records = 0;
        return Ok(rec);
    }
}

fn read_tls13_hs<S: Read>(
    stream: &mut S,
    hs_key: &mut TrafficKey,
    buf: &mut Vec<u8>,
    expected_type: u8,
    max_len: usize,
    useless_records: &mut usize,
) -> Result<Vec<u8>, TlsError> {
    while buf.len() < 4 {
        let rec = read_record(stream, MAX_CIPHERTEXT_TLS13)?;
        if rec.content_type == 20 {
            if rec.payload != [1] {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            *useless_records += 1;
            if *useless_records > MAX_USELESS_RECORDS {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            continue;
        }
        let (inner_type, pt) = hs_key.open_tls13(&rec)?;
        if inner_type != 22 {
            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
        }
        if pt.is_empty() {
            *useless_records += 1;
            if *useless_records > MAX_USELESS_RECORDS {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            continue;
        }
        *useless_records = 0;
        buf.extend_from_slice(&pt);
    }
    let msg_type = buf[0];
    if msg_type != expected_type {
        return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
    }
    let len = (usize::from(buf[1]) << 16) | (usize::from(buf[2]) << 8) | usize::from(buf[3]);
    if len > max_len {
        return Err(TlsError::Alert(TlsAlert::RecordOverflow));
    }
    while buf.len() < 4 + len {
        let rec = read_record(stream, MAX_CIPHERTEXT_TLS13)?;
        if rec.content_type == 20 {
            if rec.payload != [1] {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            *useless_records += 1;
            if *useless_records > MAX_USELESS_RECORDS {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            continue;
        }
        let (inner_type, pt) = hs_key.open_tls13(&rec)?;
        if inner_type != 22 {
            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
        }
        if pt.is_empty() {
            *useless_records += 1;
            if *useless_records > MAX_USELESS_RECORDS {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            continue;
        }
        *useless_records = 0;
        buf.extend_from_slice(&pt);
    }
    Ok(buf.drain(..4 + len).collect())
}

type BuiltClientHello = (Vec<u8>, Vec<u16>, Vec<u16>);

fn build_client_hello(
    random: &[u8; 32],
    server_name: &str,
    x25519_pub: &[u8; 32],
    min_ver: TlsVersion,
    max_ver: TlsVersion,
) -> Result<BuiltClientHello, TlsError> {
    let mut body = Vec::new();
    body.extend_from_slice(&0x0303u16.to_be_bytes()); // legacy_version
    body.extend_from_slice(random);
    body.push(0); // empty session_id

    let mut offered_suites = Vec::new();
    if max_ver == TlsVersion::Tls13 {
        offered_suites.push(TLS13_SUITE_CHACHA20_POLY1305);
        offered_suites.push(TLS13_SUITE_AES_128_GCM);
    }
    if min_ver == TlsVersion::Tls12 {
        offered_suites.push(TLS12_SUITE_ECDHE_ECDSA_CHACHA20);
        offered_suites.push(TLS12_SUITE_ECDHE_RSA_CHACHA20);
        offered_suites.push(TLS12_SUITE_ECDHE_ECDSA_AES128_GCM);
        offered_suites.push(TLS12_SUITE_ECDHE_RSA_AES128_GCM);
    }
    let mut suites_bytes = Vec::with_capacity(offered_suites.len() * 2);
    for &s in &offered_suites {
        suites_bytes.extend_from_slice(&s.to_be_bytes());
    }
    let suites_len =
        u16::try_from(suites_bytes.len()).map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
    body.extend_from_slice(&suites_len.to_be_bytes());
    body.extend_from_slice(&suites_bytes);

    body.push(1);
    body.push(0); // null compression

    let mut exts = Vec::new();
    // server_name (0) - only when non-empty and not an IP literal (RFC 6066 §3)
    if !server_name.is_empty() {
        let name_b = server_name.as_bytes();
        let name_len =
            u16::try_from(name_b.len()).map_err(|_| TlsError::Alert(TlsAlert::IllegalParameter))?;
        let list_len = name_len
            .checked_add(3)
            .ok_or(TlsError::Alert(TlsAlert::IllegalParameter))?;
        if server_name.parse::<std::net::IpAddr>().is_err() {
            let mut sni = Vec::with_capacity(usize::from(list_len) + 2);
            sni.extend_from_slice(&list_len.to_be_bytes());
            sni.push(0);
            sni.extend_from_slice(&name_len.to_be_bytes());
            sni.extend_from_slice(name_b);
            push_ext(&mut exts, 0, &sni)?;
        }
    }
    // supported_groups (10): x25519 (0x001d)
    push_ext(&mut exts, 10, &[0x00, 0x02, 0x00, 0x1d])?;
    // signature_algorithms (13)
    let offered_sig_schemes = vec![
        SIG_ECDSA_SECP256R1_SHA256,
        SIG_ECDSA_SECP384R1_SHA384,
        SIG_ED25519,
        SIG_RSA_PSS_RSAE_SHA256,
        SIG_RSA_PSS_RSAE_SHA384,
        SIG_RSA_PSS_RSAE_SHA512,
        SIG_RSA_PKCS1_SHA256,
        SIG_RSA_PKCS1_SHA384,
        SIG_RSA_PKCS1_SHA512,
    ];
    let mut sig_ext = Vec::with_capacity(2 + offered_sig_schemes.len() * 2);
    sig_ext.extend_from_slice(&((offered_sig_schemes.len() * 2) as u16).to_be_bytes());
    for &s in &offered_sig_schemes {
        sig_ext.extend_from_slice(&s.to_be_bytes());
    }
    push_ext(&mut exts, 13, &sig_ext)?;

    // supported_versions (43)
    let mut sv = Vec::new();
    if max_ver == TlsVersion::Tls13 {
        sv.extend_from_slice(&[0x03, 0x04]);
    }
    if min_ver == TlsVersion::Tls12 {
        sv.extend_from_slice(&[0x03, 0x03]);
    }
    let mut sv_ext = Vec::with_capacity(1 + sv.len());
    sv_ext.push(sv.len() as u8);
    sv_ext.extend_from_slice(&sv);
    push_ext(&mut exts, 43, &sv_ext)?;

    // key_share (51): x25519
    let mut ks = Vec::with_capacity(38);
    ks.extend_from_slice(&36u16.to_be_bytes());
    ks.extend_from_slice(&0x001du16.to_be_bytes());
    ks.extend_from_slice(&32u16.to_be_bytes());
    ks.extend_from_slice(x25519_pub);
    push_ext(&mut exts, 51, &ks)?;

    let exts_len =
        u16::try_from(exts.len()).map_err(|_| TlsError::Alert(TlsAlert::IllegalParameter))?;
    body.extend_from_slice(&exts_len.to_be_bytes());
    body.extend_from_slice(&exts);
    Ok((
        wrap_handshake(1, &body),
        offered_suites,
        offered_sig_schemes,
    ))
}

fn push_ext(out: &mut Vec<u8>, ext_type: u16, data: &[u8]) -> Result<(), TlsError> {
    let len = u16::try_from(data.len()).map_err(|_| TlsError::Alert(TlsAlert::IllegalParameter))?;
    out.extend_from_slice(&ext_type.to_be_bytes());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(data);
    Ok(())
}

struct ParsedClientHello {
    random: [u8; 32],
    cipher_suites: Vec<u16>,
    offers_tls13: bool,
    key_share_x25519: Option<[u8; 32]>,
}

fn parse_client_hello(body: &[u8]) -> Result<ParsedClientHello, TlsError> {
    if body.len() < 38 {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let random: [u8; 32] = body[2..34].try_into().unwrap();
    let mut p = 34usize;
    let sid_len = usize::from(body[p]);
    p += 1 + sid_len;
    if p + 2 > body.len() {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let cs_len = usize::from(u16::from_be_bytes([body[p], body[p + 1]]));
    p += 2;
    if cs_len < 2 || !cs_len.is_multiple_of(2) || p + cs_len > body.len() {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let mut cipher_suites = Vec::with_capacity(cs_len / 2);
    for &chunk in body[p..p + cs_len].as_chunks::<2>().0 {
        cipher_suites.push(u16::from_be_bytes(chunk));
    }
    p += cs_len;
    if p >= body.len() {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let comp_len = usize::from(body[p]);
    p += 1 + comp_len;
    let mut key_share_x25519 = None;
    let mut offers_tls13 = false;
    if p + 2 <= body.len() {
        let ext_len = usize::from(u16::from_be_bytes([body[p], body[p + 1]]));
        p += 2;
        if p + ext_len > body.len() {
            return Err(TlsError::Alert(TlsAlert::DecodeError));
        }
        let mut ep = p;
        let end = p + ext_len;
        while ep + 4 <= end {
            let etype = u16::from_be_bytes([body[ep], body[ep + 1]]);
            let elen = usize::from(u16::from_be_bytes([body[ep + 2], body[ep + 3]]));
            ep += 4;
            if ep + elen > end {
                return Err(TlsError::Alert(TlsAlert::DecodeError));
            }
            if etype == 43 && elen >= 3 {
                let sv_len = usize::from(body[ep]);
                if 1 + sv_len == elen && sv_len.is_multiple_of(2) {
                    for &pair in body[ep + 1..ep + elen].as_chunks::<2>().0 {
                        if pair == [0x03, 0x04] {
                            offers_tls13 = true;
                        }
                    }
                }
            } else if etype == 51 && elen >= 2 {
                let mut kp = ep + 2;
                while kp + 4 <= ep + elen {
                    let grp = u16::from_be_bytes([body[kp], body[kp + 1]]);
                    let klen = usize::from(u16::from_be_bytes([body[kp + 2], body[kp + 3]]));
                    kp += 4;
                    if grp == 0x001d && klen == 32 && kp + 32 <= ep + elen {
                        key_share_x25519 = Some(body[kp..kp + 32].try_into().unwrap());
                    }
                    kp += klen;
                }
            }
            ep += elen;
        }
    }
    Ok(ParsedClientHello {
        random,
        cipher_suites,
        offers_tls13,
        key_share_x25519,
    })
}

fn build_server_hello_tls13(random: &[u8; 32], suite: u16, x25519_pub: &[u8; 32]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&0x0303u16.to_be_bytes());
    body.extend_from_slice(random);
    body.push(0);
    body.extend_from_slice(&suite.to_be_bytes());
    body.push(0);

    let mut exts = Vec::new();
    let _ = push_ext(&mut exts, 43, &[0x03, 0x04]);
    let mut ks = Vec::with_capacity(36);
    ks.extend_from_slice(&0x001du16.to_be_bytes());
    ks.extend_from_slice(&32u16.to_be_bytes());
    ks.extend_from_slice(x25519_pub);
    let _ = push_ext(&mut exts, 51, &ks);

    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);
    wrap_handshake(2, &body)
}

fn build_server_hello_tls12(random: &[u8; 32], suite: u16) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&0x0303u16.to_be_bytes());
    body.extend_from_slice(random);
    body.push(0);
    body.extend_from_slice(&suite.to_be_bytes());
    body.push(0);
    body.extend_from_slice(&0u16.to_be_bytes());
    wrap_handshake(2, &body)
}

struct ParsedServerHello {
    random: [u8; 32],
    selected_version: TlsVersion,
    cipher_suite: u16,
    key_share_x25519: Option<[u8; 32]>,
}

fn parse_server_hello(
    body: &[u8],
    offered_suites: &[u16],
    min_ver: TlsVersion,
    max_ver: TlsVersion,
) -> Result<ParsedServerHello, TlsError> {
    if body.len() < 38 {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let legacy_version = u16::from_be_bytes([body[0], body[1]]);
    if legacy_version != 0x0303 {
        return Err(TlsError::Alert(TlsAlert::ProtocolVersion));
    }
    let random: [u8; 32] = body[2..34].try_into().unwrap();
    let mut p = 34usize;
    let sid_len = usize::from(body[p]);
    p += 1 + sid_len;
    if p + 3 > body.len() {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let cipher_suite = u16::from_be_bytes([body[p], body[p + 1]]);
    let compression = body[p + 2];
    p += 3;
    if compression != 0 {
        return Err(TlsError::Alert(TlsAlert::IllegalParameter));
    }
    if !offered_suites.contains(&cipher_suite) {
        return Err(TlsError::Alert(TlsAlert::IllegalParameter));
    }

    let mut selected_version = TlsVersion::Tls12;
    let mut saw_supported_versions = false;
    let mut key_share_x25519 = None;
    if p + 2 <= body.len() {
        let ext_len = usize::from(u16::from_be_bytes([body[p], body[p + 1]]));
        p += 2;
        if p + ext_len != body.len() {
            return Err(TlsError::Alert(TlsAlert::DecodeError));
        }
        let mut ep = p;
        let end = p + ext_len;
        while ep + 4 <= end {
            let etype = u16::from_be_bytes([body[ep], body[ep + 1]]);
            let elen = usize::from(u16::from_be_bytes([body[ep + 2], body[ep + 3]]));
            ep += 4;
            if ep + elen > end {
                return Err(TlsError::Alert(TlsAlert::DecodeError));
            }
            if etype == 43 {
                if elen != 2 {
                    return Err(TlsError::Alert(TlsAlert::DecodeError));
                }
                saw_supported_versions = true;
                match body[ep..ep + 2] {
                    [0x03, 0x04] => selected_version = TlsVersion::Tls13,
                    _ => return Err(TlsError::Alert(TlsAlert::ProtocolVersion)),
                }
            } else if etype == 51 && elen == 36 {
                let grp = u16::from_be_bytes([body[ep], body[ep + 1]]);
                let klen = u16::from_be_bytes([body[ep + 2], body[ep + 3]]);
                if grp == 0x001d && klen == 32 {
                    key_share_x25519 = Some(body[ep + 4..ep + 36].try_into().unwrap());
                }
            }
            ep += elen;
        }
        if ep != end {
            return Err(TlsError::Alert(TlsAlert::DecodeError));
        }
    } else if p != body.len() {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }

    if selected_version < min_ver || selected_version > max_ver {
        return Err(TlsError::Alert(TlsAlert::ProtocolVersion));
    }
    let suite_matches_ver = match selected_version {
        TlsVersion::Tls13 => {
            saw_supported_versions
                && matches!(
                    cipher_suite,
                    TLS13_SUITE_CHACHA20_POLY1305 | TLS13_SUITE_AES_128_GCM
                )
        }
        TlsVersion::Tls12 => {
            !saw_supported_versions
                && matches!(
                    cipher_suite,
                    TLS12_SUITE_ECDHE_ECDSA_CHACHA20
                        | TLS12_SUITE_ECDHE_RSA_CHACHA20
                        | TLS12_SUITE_ECDHE_ECDSA_AES128_GCM
                        | TLS12_SUITE_ECDHE_RSA_AES128_GCM
                )
        }
    };
    if !suite_matches_ver {
        return Err(TlsError::Alert(TlsAlert::IllegalParameter));
    }

    Ok(ParsedServerHello {
        random,
        selected_version,
        cipher_suite,
        key_share_x25519,
    })
}

fn build_tls13_certificate(certs: &[Certificate]) -> Vec<u8> {
    let mut entries = Vec::new();
    for cert in certs {
        let len = cert.raw_der.len();
        entries.push(((len >> 16) & 0xff) as u8);
        entries.push(((len >> 8) & 0xff) as u8);
        entries.push((len & 0xff) as u8);
        entries.extend_from_slice(&cert.raw_der);
        entries.extend_from_slice(&0u16.to_be_bytes());
    }
    let mut body = Vec::with_capacity(4 + entries.len());
    body.push(0);
    body.push(((entries.len() >> 16) & 0xff) as u8);
    body.push(((entries.len() >> 8) & 0xff) as u8);
    body.push((entries.len() & 0xff) as u8);
    body.extend_from_slice(&entries);
    wrap_handshake(11, &body)
}

fn parse_tls13_certificate(body: &[u8]) -> Result<Vec<Certificate>, TlsError> {
    if body.len() < 4 {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let ctx_len = usize::from(body[0]);
    let mut p = 1 + ctx_len;
    if p + 3 > body.len() {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let list_len =
        (usize::from(body[p]) << 16) | (usize::from(body[p + 1]) << 8) | usize::from(body[p + 2]);
    p += 3;
    if p + list_len != body.len() {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let mut certs = Vec::new();
    while p < body.len() {
        if p + 3 > body.len() {
            return Err(TlsError::Alert(TlsAlert::DecodeError));
        }
        let clen = (usize::from(body[p]) << 16)
            | (usize::from(body[p + 1]) << 8)
            | usize::from(body[p + 2]);
        p += 3;
        if p + clen + 2 > body.len() {
            return Err(TlsError::Alert(TlsAlert::DecodeError));
        }
        let cert = Certificate::from_der(&body[p..p + clen])
            .map_err(|_| TlsError::Alert(TlsAlert::BadCertificate))?;
        certs.push(cert);
        p += clen;
        let elen = usize::from(u16::from_be_bytes([body[p], body[p + 1]]));
        if p + 2 + elen > body.len() {
            return Err(TlsError::Alert(TlsAlert::DecodeError));
        }
        p += 2 + elen;
    }
    if certs.is_empty() {
        return Err(TlsError::Alert(TlsAlert::BadCertificate));
    }
    Ok(certs)
}

fn sign_with_server_key(
    key: &ServerSigningKey,
    msg: &[u8],
    is_tls13: bool,
) -> Result<(u16, Vec<u8>), TlsError> {
    match key {
        ServerSigningKey::EcP256(scalar) => {
            let sig = ecdsa_p256_sha256_sign(scalar, msg)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            Ok((SIG_ECDSA_SECP256R1_SHA256, sig))
        }
        ServerSigningKey::EcP384(scalar) => {
            let sig = ecdsa_p384_sha384_sign(scalar, msg)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            Ok((SIG_ECDSA_SECP384R1_SHA384, sig))
        }
        ServerSigningKey::Ed25519(seed) => Ok((SIG_ED25519, ed25519_sign(seed, msg).to_vec())),
        ServerSigningKey::Rsa {
            modulus,
            private_exponent,
            ..
        } => {
            if is_tls13 {
                let mut salt = [0u8; 32];
                random_bytes(&mut salt).map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
                let sig = rsa_pss_sha256_sign(modulus, private_exponent, msg, &salt)
                    .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
                Ok((SIG_RSA_PSS_RSAE_SHA256, sig))
            } else {
                let sig = rsa_pkcs1v15_sha256_sign(modulus, private_exponent, msg)
                    .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
                Ok((SIG_RSA_PKCS1_SHA256, sig))
            }
        }
    }
}

fn verify_sig_scheme(
    leaf: &Certificate,
    scheme: u16,
    msg: &[u8],
    sig: &[u8],
    offered_schemes: &[u16],
    is_tls13: bool,
) -> Result<(), TlsError> {
    if !offered_schemes.contains(&scheme) {
        return Err(TlsError::Alert(TlsAlert::IllegalParameter));
    }
    match (scheme, &leaf.public_key) {
        (SIG_ECDSA_SECP256R1_SHA256, PublicKey::EcP256 { uncompressed }) => {
            ecdsa_p256_sha256_verify(uncompressed, msg, sig)
                .map_err(|_| TlsError::Alert(TlsAlert::DecryptError))
        }
        (SIG_ECDSA_SECP384R1_SHA384, PublicKey::EcP384 { uncompressed }) => {
            ecdsa_p384_sha384_verify(uncompressed, msg, sig)
                .map_err(|_| TlsError::Alert(TlsAlert::DecryptError))
        }
        (SIG_ED25519, PublicKey::Ed25519 { key }) => {
            ed25519_verify(key, msg, sig).map_err(|_| TlsError::Alert(TlsAlert::DecryptError))
        }
        (
            SIG_RSA_PSS_RSAE_SHA256 | SIG_RSA_PSS_RSAE_SHA384 | SIG_RSA_PSS_RSAE_SHA512,
            PublicKey::Rsa { modulus, exponent },
        ) => {
            let bits = rsa_modulus_bit_len(modulus);
            if !(1024..=DEFAULT_MAX_RSA_KEY_SIZE).contains(&bits) {
                return Err(TlsError::Alert(TlsAlert::BadCertificate));
            }
            match scheme {
                SIG_RSA_PSS_RSAE_SHA256 => rsa_pss_sha256_verify(modulus, exponent, msg, sig),
                SIG_RSA_PSS_RSAE_SHA384 => rsa_pss_sha384_verify(modulus, exponent, msg, sig),
                SIG_RSA_PSS_RSAE_SHA512 => rsa_pss_sha512_verify(modulus, exponent, msg, sig),
                _ => unreachable!(),
            }
            .map_err(|_| TlsError::Alert(TlsAlert::DecryptError))
        }
        (
            SIG_RSA_PKCS1_SHA256 | SIG_RSA_PKCS1_SHA384 | SIG_RSA_PKCS1_SHA512,
            PublicKey::Rsa { modulus, exponent },
        ) if !is_tls13 => {
            let bits = rsa_modulus_bit_len(modulus);
            if !(1024..=DEFAULT_MAX_RSA_KEY_SIZE).contains(&bits) {
                return Err(TlsError::Alert(TlsAlert::BadCertificate));
            }
            match scheme {
                SIG_RSA_PKCS1_SHA256 => rsa_pkcs1v15_sha256_verify(modulus, exponent, msg, sig),
                SIG_RSA_PKCS1_SHA384 => rsa_pkcs1v15_sha384_verify(modulus, exponent, msg, sig),
                SIG_RSA_PKCS1_SHA512 => rsa_pkcs1v15_sha512_verify(modulus, exponent, msg, sig),
                _ => unreachable!(),
            }
            .map_err(|_| TlsError::Alert(TlsAlert::DecryptError))
        }
        _ => Err(TlsError::Alert(TlsAlert::IllegalParameter)),
    }
}

fn build_tls13_cert_verify(
    key: &ServerSigningKey,
    transcript_hash: &[u8; 32],
) -> Result<Vec<u8>, TlsError> {
    let mut content = vec![0x20u8; 64];
    content.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    content.push(0);
    content.extend_from_slice(transcript_hash);
    let (scheme, sig) = sign_with_server_key(key, &content, true)?;
    let mut body = Vec::with_capacity(4 + sig.len());
    body.extend_from_slice(&scheme.to_be_bytes());
    body.extend_from_slice(&(sig.len() as u16).to_be_bytes());
    body.extend_from_slice(&sig);
    Ok(wrap_handshake(15, &body))
}

fn verify_tls13_cert_verify(
    leaf: &Certificate,
    transcript_hash: &[u8; 32],
    body: &[u8],
    offered_schemes: &[u16],
) -> Result<(), TlsError> {
    if body.len() < 4 {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let scheme = u16::from_be_bytes([body[0], body[1]]);
    let sig_len = usize::from(u16::from_be_bytes([body[2], body[3]]));
    if body.len() != 4 + sig_len {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let mut content = vec![0x20u8; 64];
    content.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    content.push(0);
    content.extend_from_slice(transcript_hash);
    verify_sig_scheme(leaf, scheme, &content, &body[4..], offered_schemes, true)
}

fn build_tls12_certificate(certs: &[Certificate]) -> Vec<u8> {
    let mut entries = Vec::new();
    for cert in certs {
        let len = cert.raw_der.len();
        entries.push(((len >> 16) & 0xff) as u8);
        entries.push(((len >> 8) & 0xff) as u8);
        entries.push((len & 0xff) as u8);
        entries.extend_from_slice(&cert.raw_der);
    }
    let mut body = Vec::with_capacity(3 + entries.len());
    body.push(((entries.len() >> 16) & 0xff) as u8);
    body.push(((entries.len() >> 8) & 0xff) as u8);
    body.push((entries.len() & 0xff) as u8);
    body.extend_from_slice(&entries);
    wrap_handshake(11, &body)
}

fn parse_tls12_certificate(body: &[u8]) -> Result<Vec<Certificate>, TlsError> {
    if body.len() < 3 {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let total = (usize::from(body[0]) << 16) | (usize::from(body[1]) << 8) | usize::from(body[2]);
    if 3 + total != body.len() {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let mut p = 3usize;
    let mut certs = Vec::new();
    while p < body.len() {
        if p + 3 > body.len() {
            return Err(TlsError::Alert(TlsAlert::DecodeError));
        }
        let clen = (usize::from(body[p]) << 16)
            | (usize::from(body[p + 1]) << 8)
            | usize::from(body[p + 2]);
        p += 3;
        if p + clen > body.len() {
            return Err(TlsError::Alert(TlsAlert::DecodeError));
        }
        certs.push(
            Certificate::from_der(&body[p..p + clen])
                .map_err(|_| TlsError::Alert(TlsAlert::BadCertificate))?,
        );
        p += clen;
    }
    if certs.is_empty() {
        return Err(TlsError::Alert(TlsAlert::BadCertificate));
    }
    Ok(certs)
}

fn build_tls12_ske(
    client_random: &[u8; 32],
    server_random: &[u8; 32],
    x25519_pub: &[u8; 32],
    key: &ServerSigningKey,
) -> Result<Vec<u8>, TlsError> {
    let mut params = Vec::with_capacity(36);
    params.push(3);
    params.extend_from_slice(&0x001du16.to_be_bytes());
    params.push(32);
    params.extend_from_slice(x25519_pub);

    let mut signed = Vec::with_capacity(64 + params.len());
    signed.extend_from_slice(client_random);
    signed.extend_from_slice(server_random);
    signed.extend_from_slice(&params);
    let (scheme, sig) = sign_with_server_key(key, &signed, false)?;

    let mut body = params;
    body.extend_from_slice(&scheme.to_be_bytes());
    body.extend_from_slice(&(sig.len() as u16).to_be_bytes());
    body.extend_from_slice(&sig);
    Ok(wrap_handshake(12, &body))
}

fn parse_and_verify_tls12_ske(
    leaf: &Certificate,
    client_random: &[u8; 32],
    server_random: &[u8; 32],
    body: &[u8],
    offered_schemes: &[u16],
    expect_rsa: bool,
) -> Result<[u8; 32], TlsError> {
    if body.len() < 40 || body[0] != 3 || body[1..3] != [0x00, 0x1d] || body[3] != 32 {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let server_pub: [u8; 32] = body[4..36].try_into().unwrap();
    let scheme = u16::from_be_bytes([body[36], body[37]]);
    let sig_len = usize::from(u16::from_be_bytes([body[38], body[39]]));
    if body.len() != 40 + sig_len {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let is_rsa_key = matches!(leaf.public_key, PublicKey::Rsa { .. });
    if expect_rsa != is_rsa_key {
        return Err(TlsError::Alert(TlsAlert::IllegalParameter));
    }
    let mut signed = Vec::with_capacity(64 + 36);
    signed.extend_from_slice(client_random);
    signed.extend_from_slice(server_random);
    signed.extend_from_slice(&body[..36]);
    verify_sig_scheme(leaf, scheme, &signed, &body[40..], offered_schemes, false)?;
    Ok(server_pub)
}

fn verify_tls_chain(certs: &[Certificate], config: &TlsClientConfig<'_>) -> Result<(), TlsError> {
    verify_certificate(
        &certs[0],
        &VerifyOptions {
            roots: config.roots,
            intermediates: &certs[1..],
            dns_name: Some(config.server_name.as_str()),
            current_time_secs: config.current_time_secs,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &DEFAULT_DISTRUSTED_SPKI_HASHES,
        },
    )
    .map(|_| ())
    .map_err(|e| match e {
        VerifyError::Expired => TlsError::Verify(e.to_string()),
        _ => TlsError::Verify(e.to_string()),
    })
}
