//! Pure-Rust TLS 1.2 and TLS 1.3 protocol state machine (ADR 0007).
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
    Sha256, chacha20_poly1305_open, chacha20_poly1305_seal, ct_eq, ecdsa_p256_sha256_sign,
    ecdsa_p256_sha256_verify, hkdf_expand_label, hkdf_extract, hmac_sha256, tls12_prf_sha256,
    x25519, x25519_basepoint,
};
use crate::runtime::os::random_bytes;
use crate::runtime::x509::{
    CertPool, Certificate, ExtKeyUsage, PublicKey, VerifyOptions, verify_certificate,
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
const TLS13_SUITE_CHACHA20_POLY1305: u16 = 0x1303;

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
    CertificateExpired = 45,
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

struct TrafficKey {
    key: [u8; 32],
    iv: [u8; 12],
    seq: u64,
}

impl TrafficKey {
    fn from_tls13_secret(secret: &[u8]) -> Result<Self, TlsError> {
        let key_vec = hkdf_expand_label(secret, "key", &[], 32)
            .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        let iv_vec = hkdf_expand_label(secret, "iv", &[], 12)
            .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        Ok(Self {
            key: key_vec.try_into().unwrap(),
            iv: iv_vec.try_into().unwrap(),
            seq: 0,
        })
    }

    fn nonce(&mut self) -> [u8; 12] {
        let mut nonce = self.iv;
        let seq_be = self.seq.to_be_bytes();
        for i in 0..8 {
            nonce[4 + i] ^= seq_be[i];
        }
        self.seq = self.seq.wrapping_add(1);
        nonce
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
        let nonce = self.nonce();
        let payload = chacha20_poly1305_seal(&self.key, &nonce, &aad, &inner);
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
        if rec.payload.len() > MAX_CIPHERTEXT_TLS13 {
            return Err(TlsError::Alert(TlsAlert::RecordOverflow));
        }
        let mut aad = [0u8; 5];
        aad[0] = rec.content_type;
        aad[1..3].copy_from_slice(&rec.legacy_version.to_be_bytes());
        aad[3..5].copy_from_slice(&(rec.payload.len() as u16).to_be_bytes());
        let nonce = self.nonce();
        let mut pt = chacha20_poly1305_open(&self.key, &nonce, &aad, &rec.payload)
            .map_err(|_| TlsError::Alert(TlsAlert::BadRecordMac))?;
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
        let seq_val = self.seq;
        let nonce = self.nonce();
        let mut aad = [0u8; 13];
        aad[0..8].copy_from_slice(&seq_val.to_be_bytes());
        aad[8] = content_type;
        aad[9] = 0x03;
        aad[10] = 0x03;
        aad[11..13].copy_from_slice(&(plaintext.len() as u16).to_be_bytes());
        let payload = chacha20_poly1305_seal(&self.key, &nonce, &aad, plaintext);
        Ok(TlsRecord {
            content_type,
            legacy_version: 0x0303,
            payload,
        })
    }

    fn open_tls12(&mut self, rec: &TlsRecord) -> Result<Vec<u8>, TlsError> {
        if rec.payload.len() > MAX_CIPHERTEXT_TLS12 || rec.payload.len() < 16 {
            return Err(TlsError::Alert(TlsAlert::RecordOverflow));
        }
        let pt_len = rec.payload.len() - 16;
        if pt_len > MAX_PLAINTEXT {
            return Err(TlsError::Alert(TlsAlert::RecordOverflow));
        }
        let seq_val = self.seq;
        let nonce = self.nonce();
        let mut aad = [0u8; 13];
        aad[0..8].copy_from_slice(&seq_val.to_be_bytes());
        aad[8] = rec.content_type;
        aad[9..11].copy_from_slice(&rec.legacy_version.to_be_bytes());
        aad[11..13].copy_from_slice(&(pt_len as u16).to_be_bytes());
        chacha20_poly1305_open(&self.key, &nonce, &aad, &rec.payload)
            .map_err(|_| TlsError::Alert(TlsAlert::BadRecordMac))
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

/// Server configuration for [`TlsConnection::accept`].
pub struct TlsServerConfig {
    pub cert_chain: Vec<Certificate>,
    pub signing_key_p256_scalar: [u8; 32],
    pub version: TlsVersion,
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

    /// Performs a TLS 1.2 or 1.3 client handshake and verifies the server certificate chain.
    pub fn connect(mut stream: S, config: TlsClientConfig<'_>) -> Result<Self, TlsError> {
        if config.min_version > config.max_version {
            return Err(TlsError::Alert(TlsAlert::ProtocolVersion));
        }

        let mut client_random = [0u8; 32];
        let mut x25519_priv = [0u8; 32];
        random_bytes(&mut client_random).map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        random_bytes(&mut x25519_priv).map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        let x25519_pub = x25519_basepoint(&x25519_priv);

        let ch_msg = build_client_hello(
            &client_random,
            &config.server_name,
            &x25519_pub,
            config.min_version,
            config.max_version,
        );
        let mut transcript = Sha256::new();
        transcript.update(&ch_msg);

        write_record(
            &mut stream,
            &TlsRecord {
                content_type: 22,
                legacy_version: 0x0301,
                payload: ch_msg,
            },
        )?;

        let sh_rec = read_record(&mut stream, MAX_CIPHERTEXT_TLS12)?;
        if sh_rec.content_type != 22 {
            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
        }
        let sh_msg = parse_single_handshake_msg(&sh_rec.payload, 2, MAX_HANDSHAKE_MSG)?;
        transcript.update(&sh_rec.payload);
        let sh = parse_server_hello(sh_msg)?;

        let version = sh.selected_version;
        if version < config.min_version || version > config.max_version {
            return Err(TlsError::Alert(TlsAlert::ProtocolVersion));
        }

        if version == TlsVersion::Tls13 {
            let server_pub = sh
                .key_share_x25519
                .ok_or(TlsError::Alert(TlsAlert::HandshakeFailure))?;
            let shared = x25519(&x25519_priv, &server_pub);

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

            let mut c_hs_key = TrafficKey::from_tls13_secret(&c_hs_secret)?;
            let mut s_hs_key = TrafficKey::from_tls13_secret(&s_hs_secret)?;

            // Read EncryptedExtensions, Certificate, CertificateVerify, Finished
            let mut hs_buf = Vec::new();
            let ee_msg = read_tls13_hs(
                &mut stream,
                &mut s_hs_key,
                &mut hs_buf,
                8,
                MAX_HANDSHAKE_MSG,
            )?;
            transcript.update(&ee_msg);

            let cert_msg =
                read_tls13_hs(&mut stream, &mut s_hs_key, &mut hs_buf, 11, MAX_CERT_MSG)?;
            transcript.update(&cert_msg);
            let certs = parse_tls13_certificate(&cert_msg[4..])?;
            verify_tls_chain(&certs, &config)?;

            let th_before_cv = transcript.clone().finalize();
            let cv_msg = read_tls13_hs(
                &mut stream,
                &mut s_hs_key,
                &mut hs_buf,
                15,
                MAX_HANDSHAKE_MSG,
            )?;
            verify_tls13_cert_verify(&certs[0], &th_before_cv, &cv_msg[4..])?;
            transcript.update(&cv_msg);

            let th_before_sfin = transcript.clone().finalize();
            let sfin_msg = read_tls13_hs(
                &mut stream,
                &mut s_hs_key,
                &mut hs_buf,
                20,
                MAX_HANDSHAKE_MSG,
            )?;
            let s_fin_key = hkdf_expand_label(&s_hs_secret, "finished", &[], 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let expected_sfin = hmac_sha256(&s_fin_key, &th_before_sfin);
            if !ct_eq(&sfin_msg[4..], &expected_sfin) {
                return Err(TlsError::Alert(TlsAlert::DecryptError));
            }
            transcript.update(&sfin_msg);
            let th_server_fin = transcript.clone().finalize();

            // Send client Finished
            let c_fin_key = hkdf_expand_label(&c_hs_secret, "finished", &[], 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let c_fin_verify = hmac_sha256(&c_fin_key, &th_server_fin);
            let c_fin_msg = wrap_handshake(20, &c_fin_verify);
            let c_fin_rec = c_hs_key.seal_tls13(22, &c_fin_msg)?;
            write_record(&mut stream, &c_fin_rec)?;

            // Derive application traffic secrets
            let derived_master = hkdf_expand_label(&hs_secret, "derived", &empty_hash, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let master_secret = hkdf_extract(&derived_master, &[0u8; 32]);
            let c_ap_secret = hkdf_expand_label(&master_secret, "c ap traffic", &th_server_fin, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let s_ap_secret = hkdf_expand_label(&master_secret, "s ap traffic", &th_server_fin, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;

            Ok(Self {
                stream,
                version: TlsVersion::Tls13,
                read_key: TrafficKey::from_tls13_secret(&s_ap_secret)?,
                write_key: TrafficKey::from_tls13_secret(&c_ap_secret)?,
                read_buf: Vec::new(),
                read_pos: 0,
                useless_records: 0,
            })
        } else {
            // TLS 1.2: Certificate, ServerKeyExchange, ServerHelloDone
            // Check RFC 8446 downgrade sentinel if client offered TLS 1.3
            if config.max_version == TlsVersion::Tls13
                && &sh.random[24..] == b"\x44\x4f\x57\x4e\x47\x52\x44\x01"
            {
                return Err(TlsError::Alert(TlsAlert::IllegalParameterCompat));
            }

            let cert_rec = read_record(&mut stream, MAX_CERT_MSG)?;
            let cert_msg = parse_single_handshake_msg(&cert_rec.payload, 11, MAX_CERT_MSG)?;
            transcript.update(&cert_rec.payload);
            let certs = parse_tls12_certificate(cert_msg)?;
            verify_tls_chain(&certs, &config)?;

            let ske_rec = read_record(&mut stream, MAX_HANDSHAKE_MSG)?;
            let ske_msg = parse_single_handshake_msg(&ske_rec.payload, 12, MAX_HANDSHAKE_MSG)?;
            transcript.update(&ske_rec.payload);
            let server_pub =
                parse_and_verify_tls12_ske(&certs[0], &client_random, &sh.random, ske_msg)?;

            let shd_rec = read_record(&mut stream, MAX_HANDSHAKE_MSG)?;
            let _ = parse_single_handshake_msg(&shd_rec.payload, 14, MAX_HANDSHAKE_MSG)?;
            transcript.update(&shd_rec.payload);

            let shared = x25519(&x25519_priv, &server_pub);
            let mut cke_body = Vec::with_capacity(33);
            cke_body.push(32);
            cke_body.extend_from_slice(&x25519_pub);
            let cke_msg = wrap_handshake(16, &cke_body);
            transcript.update(&cke_msg);
            write_record(
                &mut stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: cke_msg,
                },
            )?;

            let mut rand_seed = Vec::with_capacity(64);
            rand_seed.extend_from_slice(&client_random);
            rand_seed.extend_from_slice(&sh.random);
            let master_secret = tls12_prf_sha256(&shared, b"master secret", &rand_seed, 48);

            let mut key_seed = Vec::with_capacity(64);
            key_seed.extend_from_slice(&sh.random);
            key_seed.extend_from_slice(&client_random);
            // key_block: client_write_key(32) + server_write_key(32) + client_iv(12) + server_iv(12)
            let kb = tls12_prf_sha256(&master_secret, b"key expansion", &key_seed, 88);
            let mut write_key = TrafficKey {
                key: kb[0..32].try_into().unwrap(),
                iv: kb[64..76].try_into().unwrap(),
                seq: 0,
            };
            let mut read_key = TrafficKey {
                key: kb[32..64].try_into().unwrap(),
                iv: kb[76..88].try_into().unwrap(),
                seq: 0,
            };

            // Send CCS + client Finished
            write_record(
                &mut stream,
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
            write_record(&mut stream, &c_fin_rec)?;

            // Read server CCS + server Finished
            let s_ccs = read_record(&mut stream, 64)?;
            if s_ccs.content_type != 20 || s_ccs.payload != [1] {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            let s_fin_rec = read_record(&mut stream, MAX_CIPHERTEXT_TLS12)?;
            let s_fin_pt = read_key.open_tls12(&s_fin_rec)?;
            let s_fin_verify = parse_single_handshake_msg(&s_fin_pt, 20, MAX_HANDSHAKE_MSG)?;
            let th_sfin = transcript.finalize();
            let expected_sfin = tls12_prf_sha256(&master_secret, b"server finished", &th_sfin, 12);
            if !ct_eq(s_fin_verify, &expected_sfin) {
                return Err(TlsError::Alert(TlsAlert::DecryptError));
            }

            Ok(Self {
                stream,
                version: TlsVersion::Tls12,
                read_key,
                write_key,
                read_buf: Vec::new(),
                read_pos: 0,
                useless_records: 0,
            })
        }
    }

    /// Performs a TLS 1.2 or 1.3 server handshake using `config`.
    pub fn accept(mut stream: S, config: TlsServerConfig) -> Result<Self, TlsError> {
        if config.cert_chain.is_empty() {
            return Err(TlsError::Alert(TlsAlert::InternalError));
        }
        let ch_rec = read_record(&mut stream, MAX_HANDSHAKE_MSG)?;
        if ch_rec.content_type != 22 {
            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
        }
        let ch_body = parse_single_handshake_msg(&ch_rec.payload, 1, MAX_HANDSHAKE_MSG)?;
        let ch = parse_client_hello(ch_body)?;
        let mut transcript = Sha256::new();
        transcript.update(&ch_rec.payload);

        let mut server_random = [0u8; 32];
        let mut x25519_priv = [0u8; 32];
        random_bytes(&mut server_random).map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        random_bytes(&mut x25519_priv).map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
        let x25519_pub = x25519_basepoint(&x25519_priv);

        if config.version == TlsVersion::Tls13 {
            let client_pub = ch
                .key_share_x25519
                .ok_or(TlsError::Alert(TlsAlert::HandshakeFailure))?;
            let sh_msg = build_server_hello_tls13(&server_random, &x25519_pub);
            transcript.update(&sh_msg);
            write_record(
                &mut stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: sh_msg,
                },
            )?;

            let shared = x25519(&x25519_priv, &client_pub);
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

            let mut c_hs_key = TrafficKey::from_tls13_secret(&c_hs_secret)?;
            let mut s_hs_key = TrafficKey::from_tls13_secret(&s_hs_secret)?;

            // EncryptedExtensions
            let ee_msg = wrap_handshake(8, &[0, 0]);
            transcript.update(&ee_msg);
            let ee_rec = s_hs_key.seal_tls13(22, &ee_msg)?;
            write_record(&mut stream, &ee_rec)?;

            // Certificate
            let cert_msg = build_tls13_certificate(&config.cert_chain);
            transcript.update(&cert_msg);
            let cert_rec = s_hs_key.seal_tls13(22, &cert_msg)?;
            write_record(&mut stream, &cert_rec)?;

            // CertificateVerify
            let th_before_cv = transcript.clone().finalize();
            let cv_msg = build_tls13_cert_verify(&config.signing_key_p256_scalar, &th_before_cv)?;
            transcript.update(&cv_msg);
            let cv_rec = s_hs_key.seal_tls13(22, &cv_msg)?;
            write_record(&mut stream, &cv_rec)?;

            // Server Finished
            let th_before_sfin = transcript.clone().finalize();
            let s_fin_key = hkdf_expand_label(&s_hs_secret, "finished", &[], 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let s_fin_verify = hmac_sha256(&s_fin_key, &th_before_sfin);
            let s_fin_msg = wrap_handshake(20, &s_fin_verify);
            transcript.update(&s_fin_msg);
            let s_fin_rec = s_hs_key.seal_tls13(22, &s_fin_msg)?;
            write_record(&mut stream, &s_fin_rec)?;

            let th_server_fin = transcript.finalize();

            // Read client Finished
            let mut hs_buf = Vec::new();
            let c_fin_msg = read_tls13_hs(
                &mut stream,
                &mut c_hs_key,
                &mut hs_buf,
                20,
                MAX_HANDSHAKE_MSG,
            )?;
            let c_fin_key = hkdf_expand_label(&c_hs_secret, "finished", &[], 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let expected_cfin = hmac_sha256(&c_fin_key, &th_server_fin);
            if !ct_eq(&c_fin_msg[4..], &expected_cfin) {
                return Err(TlsError::Alert(TlsAlert::DecryptError));
            }

            let derived_master = hkdf_expand_label(&hs_secret, "derived", &empty_hash, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let master_secret = hkdf_extract(&derived_master, &[0u8; 32]);
            let c_ap_secret = hkdf_expand_label(&master_secret, "c ap traffic", &th_server_fin, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
            let s_ap_secret = hkdf_expand_label(&master_secret, "s ap traffic", &th_server_fin, 32)
                .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;

            Ok(Self {
                stream,
                version: TlsVersion::Tls13,
                read_key: TrafficKey::from_tls13_secret(&c_ap_secret)?,
                write_key: TrafficKey::from_tls13_secret(&s_ap_secret)?,
                read_buf: Vec::new(),
                read_pos: 0,
                useless_records: 0,
            })
        } else {
            // TLS 1.2 ServerHello, Certificate, ServerKeyExchange, ServerHelloDone
            let sh_msg = build_server_hello_tls12(&server_random);
            transcript.update(&sh_msg);
            write_record(
                &mut stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: sh_msg,
                },
            )?;

            let cert_msg = build_tls12_certificate(&config.cert_chain);
            transcript.update(&cert_msg);
            write_record(
                &mut stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: cert_msg,
                },
            )?;

            let ske_msg = build_tls12_ske(
                &ch.random,
                &server_random,
                &x25519_pub,
                &config.signing_key_p256_scalar,
            )?;
            transcript.update(&ske_msg);
            write_record(
                &mut stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: ske_msg,
                },
            )?;

            let shd_msg = wrap_handshake(14, &[]);
            transcript.update(&shd_msg);
            write_record(
                &mut stream,
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: shd_msg,
                },
            )?;

            let cke_rec = read_record(&mut stream, MAX_HANDSHAKE_MSG)?;
            let cke_body = parse_single_handshake_msg(&cke_rec.payload, 16, MAX_HANDSHAKE_MSG)?;
            transcript.update(&cke_rec.payload);
            if cke_body.len() != 33 || cke_body[0] != 32 {
                return Err(TlsError::Alert(TlsAlert::DecodeError));
            }
            let client_pub: [u8; 32] = cke_body[1..33].try_into().unwrap();
            let shared = x25519(&x25519_priv, &client_pub);

            let mut rand_seed = Vec::with_capacity(64);
            rand_seed.extend_from_slice(&ch.random);
            rand_seed.extend_from_slice(&server_random);
            let master_secret = tls12_prf_sha256(&shared, b"master secret", &rand_seed, 48);

            let mut key_seed = Vec::with_capacity(64);
            key_seed.extend_from_slice(&server_random);
            key_seed.extend_from_slice(&ch.random);
            let kb = tls12_prf_sha256(&master_secret, b"key expansion", &key_seed, 88);
            let mut read_key = TrafficKey {
                key: kb[0..32].try_into().unwrap(),
                iv: kb[64..76].try_into().unwrap(),
                seq: 0,
            };
            let mut write_key = TrafficKey {
                key: kb[32..64].try_into().unwrap(),
                iv: kb[76..88].try_into().unwrap(),
                seq: 0,
            };

            let c_ccs = read_record(&mut stream, 64)?;
            if c_ccs.content_type != 20 || c_ccs.payload != [1] {
                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
            }
            let c_fin_rec = read_record(&mut stream, MAX_CIPHERTEXT_TLS12)?;
            let c_fin_pt = read_key.open_tls12(&c_fin_rec)?;
            let c_fin_verify = parse_single_handshake_msg(&c_fin_pt, 20, MAX_HANDSHAKE_MSG)?;
            let th_cfin = transcript.clone().finalize();
            let expected_cfin = tls12_prf_sha256(&master_secret, b"client finished", &th_cfin, 12);
            if !ct_eq(c_fin_verify, &expected_cfin) {
                return Err(TlsError::Alert(TlsAlert::DecryptError));
            }
            transcript.update(&c_fin_pt);

            write_record(
                &mut stream,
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
            write_record(&mut stream, &s_fin_rec)?;

            Ok(Self {
                stream,
                version: TlsVersion::Tls12,
                read_key,
                write_key,
                read_buf: Vec::new(),
                read_pos: 0,
                useless_records: 0,
            })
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
                            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                        }
                        continue;
                    }
                    let (inner_type, pt) = self.read_key.open_tls13(&rec)?;
                    match inner_type {
                        23 => {
                            if pt.is_empty() {
                                self.useless_records += 1;
                                if self.useless_records > MAX_USELESS_RECORDS {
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
                            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                        }
                        _ => {
                            self.useless_records += 1;
                            if self.useless_records > MAX_USELESS_RECORDS {
                                return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                            }
                        }
                    }
                }
                TlsVersion::Tls12 => {
                    if rec.content_type == 21 && rec.payload.len() >= 2 && rec.payload[1] == 0 {
                        return Ok(false);
                    }
                    let pt = self.read_key.open_tls12(&rec)?;
                    if rec.content_type == 21 {
                        if pt.len() >= 2 && pt[1] == 0 {
                            return Ok(false);
                        }
                        return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                    }
                    if rec.content_type != 23 {
                        return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
                    }
                    if pt.is_empty() {
                        self.useless_records += 1;
                        if self.useless_records > MAX_USELESS_RECORDS {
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

impl TlsAlert {
    #[allow(non_upper_case_globals)]
    const IllegalParameterCompat: Self = Self::UnexpectedMessage;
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

fn read_tls13_hs<S: Read>(
    stream: &mut S,
    hs_key: &mut TrafficKey,
    buf: &mut Vec<u8>,
    expected_type: u8,
    max_len: usize,
) -> Result<Vec<u8>, TlsError> {
    while buf.len() < 4 {
        let rec = read_record(stream, MAX_CIPHERTEXT_TLS13)?;
        if rec.content_type == 20 {
            continue;
        }
        let (inner_type, pt) = hs_key.open_tls13(&rec)?;
        if inner_type != 22 {
            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
        }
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
            continue;
        }
        let (inner_type, pt) = hs_key.open_tls13(&rec)?;
        if inner_type != 22 {
            return Err(TlsError::Alert(TlsAlert::UnexpectedMessage));
        }
        buf.extend_from_slice(&pt);
    }
    Ok(buf.drain(..4 + len).collect())
}

fn build_client_hello(
    random: &[u8; 32],
    server_name: &str,
    x25519_pub: &[u8; 32],
    min_ver: TlsVersion,
    max_ver: TlsVersion,
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&0x0303u16.to_be_bytes()); // legacy_version
    body.extend_from_slice(random);
    body.push(0); // empty session_id

    let mut suites = Vec::new();
    if max_ver == TlsVersion::Tls13 {
        suites.extend_from_slice(&TLS13_SUITE_CHACHA20_POLY1305.to_be_bytes());
    }
    if min_ver == TlsVersion::Tls12 {
        suites.extend_from_slice(&TLS12_SUITE_ECDHE_ECDSA_CHACHA20.to_be_bytes());
    }
    body.extend_from_slice(&(suites.len() as u16).to_be_bytes());
    body.extend_from_slice(&suites);

    body.push(1);
    body.push(0); // null compression

    let mut exts = Vec::new();
    // server_name (0)
    if !server_name.is_empty() {
        let name_b = server_name.as_bytes();
        let mut sni = Vec::new();
        sni.extend_from_slice(&((name_b.len() + 3) as u16).to_be_bytes());
        sni.push(0);
        sni.extend_from_slice(&(name_b.len() as u16).to_be_bytes());
        sni.extend_from_slice(name_b);
        push_ext(&mut exts, 0, &sni);
    }
    // supported_groups (10): x25519 (0x001d)
    push_ext(&mut exts, 10, &[0x00, 0x02, 0x00, 0x1d]);
    // signature_algorithms (13): ecdsa_secp256r1_sha256 (0x0403)
    push_ext(&mut exts, 13, &[0x00, 0x02, 0x04, 0x03]);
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
    push_ext(&mut exts, 43, &sv_ext);
    // key_share (51): x25519
    let mut ks = Vec::with_capacity(38);
    ks.extend_from_slice(&36u16.to_be_bytes());
    ks.extend_from_slice(&0x001du16.to_be_bytes());
    ks.extend_from_slice(&32u16.to_be_bytes());
    ks.extend_from_slice(x25519_pub);
    push_ext(&mut exts, 51, &ks);

    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);
    wrap_handshake(1, &body)
}

fn push_ext(out: &mut Vec<u8>, ext_type: u16, data: &[u8]) {
    out.extend_from_slice(&ext_type.to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
}

struct ParsedClientHello {
    random: [u8; 32],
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
    p += 2 + cs_len;
    if p >= body.len() {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let comp_len = usize::from(body[p]);
    p += 1 + comp_len;
    let mut key_share_x25519 = None;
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
            if etype == 51 && elen >= 2 {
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
        key_share_x25519,
    })
}

fn build_server_hello_tls13(random: &[u8; 32], x25519_pub: &[u8; 32]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&0x0303u16.to_be_bytes());
    body.extend_from_slice(random);
    body.push(0);
    body.extend_from_slice(&TLS13_SUITE_CHACHA20_POLY1305.to_be_bytes());
    body.push(0);

    let mut exts = Vec::new();
    push_ext(&mut exts, 43, &[0x03, 0x04]);
    let mut ks = Vec::with_capacity(36);
    ks.extend_from_slice(&0x001du16.to_be_bytes());
    ks.extend_from_slice(&32u16.to_be_bytes());
    ks.extend_from_slice(x25519_pub);
    push_ext(&mut exts, 51, &ks);

    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);
    wrap_handshake(2, &body)
}

fn build_server_hello_tls12(random: &[u8; 32]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&0x0303u16.to_be_bytes());
    body.extend_from_slice(random);
    body.push(0);
    body.extend_from_slice(&TLS12_SUITE_ECDHE_ECDSA_CHACHA20.to_be_bytes());
    body.push(0);
    body.extend_from_slice(&0u16.to_be_bytes());
    wrap_handshake(2, &body)
}

struct ParsedServerHello {
    random: [u8; 32],
    selected_version: TlsVersion,
    key_share_x25519: Option<[u8; 32]>,
}

fn parse_server_hello(body: &[u8]) -> Result<ParsedServerHello, TlsError> {
    if body.len() < 38 {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let random: [u8; 32] = body[2..34].try_into().unwrap();
    let mut p = 34usize;
    let sid_len = usize::from(body[p]);
    p += 1 + sid_len + 3; // cipher_suite(2) + compression(1)
    if p > body.len() {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let mut selected_version = TlsVersion::Tls12;
    let mut key_share_x25519 = None;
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
            if etype == 43 && elen == 2 && body[ep..ep + 2] == [0x03, 0x04] {
                selected_version = TlsVersion::Tls13;
            } else if etype == 51 && elen == 36 {
                let grp = u16::from_be_bytes([body[ep], body[ep + 1]]);
                let klen = u16::from_be_bytes([body[ep + 2], body[ep + 3]]);
                if grp == 0x001d && klen == 32 {
                    key_share_x25519 = Some(body[ep + 4..ep + 36].try_into().unwrap());
                }
            }
            ep += elen;
        }
    }
    Ok(ParsedServerHello {
        random,
        selected_version,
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
        entries.extend_from_slice(&0u16.to_be_bytes()); // empty entry extensions
    }
    let mut body = Vec::with_capacity(4 + entries.len());
    body.push(0); // request_context len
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
        p += 2 + elen;
    }
    if certs.is_empty() {
        return Err(TlsError::Alert(TlsAlert::BadCertificate));
    }
    Ok(certs)
}

fn build_tls13_cert_verify(
    scalar: &[u8; 32],
    transcript_hash: &[u8; 32],
) -> Result<Vec<u8>, TlsError> {
    let mut content = vec![0x20u8; 64];
    content.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    content.push(0);
    content.extend_from_slice(transcript_hash);
    let sig = ecdsa_p256_sha256_sign(scalar, &content)
        .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;
    let mut body = Vec::with_capacity(4 + sig.len());
    body.extend_from_slice(&0x0403u16.to_be_bytes());
    body.extend_from_slice(&(sig.len() as u16).to_be_bytes());
    body.extend_from_slice(&sig);
    Ok(wrap_handshake(15, &body))
}

fn verify_tls13_cert_verify(
    leaf: &Certificate,
    transcript_hash: &[u8; 32],
    body: &[u8],
) -> Result<(), TlsError> {
    if body.len() < 4 {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let sig_len = usize::from(u16::from_be_bytes([body[2], body[3]]));
    if body.len() != 4 + sig_len {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let PublicKey::EcP256 { uncompressed } = &leaf.public_key else {
        return Err(TlsError::Alert(TlsAlert::BadCertificate));
    };
    let mut content = vec![0x20u8; 64];
    content.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    content.push(0);
    content.extend_from_slice(transcript_hash);
    ecdsa_p256_sha256_verify(uncompressed, &content, &body[4..])
        .map_err(|_| TlsError::Alert(TlsAlert::DecryptError))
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
    scalar: &[u8; 32],
) -> Result<Vec<u8>, TlsError> {
    // curve_type = named_curve (3), named_curve = x25519 (0x001d), len = 32, pubkey
    let mut params = Vec::with_capacity(36);
    params.push(3);
    params.extend_from_slice(&0x001du16.to_be_bytes());
    params.push(32);
    params.extend_from_slice(x25519_pub);

    let mut signed = Vec::with_capacity(64 + params.len());
    signed.extend_from_slice(client_random);
    signed.extend_from_slice(server_random);
    signed.extend_from_slice(&params);
    let sig = ecdsa_p256_sha256_sign(scalar, &signed)
        .map_err(|_| TlsError::Alert(TlsAlert::InternalError))?;

    let mut body = params;
    body.extend_from_slice(&0x0403u16.to_be_bytes());
    body.extend_from_slice(&(sig.len() as u16).to_be_bytes());
    body.extend_from_slice(&sig);
    Ok(wrap_handshake(12, &body))
}

fn parse_and_verify_tls12_ske(
    leaf: &Certificate,
    client_random: &[u8; 32],
    server_random: &[u8; 32],
    body: &[u8],
) -> Result<[u8; 32], TlsError> {
    if body.len() < 40 || body[0] != 3 || body[1..3] != [0x00, 0x1d] || body[3] != 32 {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let server_pub: [u8; 32] = body[4..36].try_into().unwrap();
    let sig_len = usize::from(u16::from_be_bytes([body[38], body[39]]));
    if body.len() != 40 + sig_len {
        return Err(TlsError::Alert(TlsAlert::DecodeError));
    }
    let PublicKey::EcP256 { uncompressed } = &leaf.public_key else {
        return Err(TlsError::Alert(TlsAlert::BadCertificate));
    };
    let mut signed = Vec::with_capacity(64 + 36);
    signed.extend_from_slice(client_random);
    signed.extend_from_slice(server_random);
    signed.extend_from_slice(&body[..36]);
    ecdsa_p256_sha256_verify(uncompressed, &signed, &body[40..])
        .map_err(|_| TlsError::Alert(TlsAlert::DecryptError))?;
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
            distrusted_spki_hashes: &[],
        },
    )
    .map(|_| ())
    .map_err(|e| TlsError::Verify(e.to_string()))
}
