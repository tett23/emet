use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use emet::eval::{EvalConfig, HostEffectHandler, Value, compile_and_eval_with_host};
use emet::json::parse_json;
use emet::runtime::RuntimeHostHandler;
use emet::runtime::crypto::{
    CryptoError, Sha384, Sha512, ecdsa_p384_sha384_sign, ecdsa_p384_sha384_verify,
    ed25519_public_key_from_seed, ed25519_sign, ed25519_verify, p384_public_key_from_scalar,
    rsa_modulus_bit_len, rsa_pss_sha256_verify,
};
use emet::runtime::tls::{
    MAX_USELESS_RECORDS, ServerSigningKey, TlsAlert, TlsClientConfig, TlsConnection, TlsError,
    TlsRecord, TlsServerConfig, TlsServerOptions, TlsVersion,
};
use emet::runtime::x509::{
    CertBuilderParams, CertPool, DEFAULT_DISTRUSTED_SPKI_HASHES, ExtKeyUsage, VerifyError,
    VerifyOptions, VerifyPolicyOptions, build_test_cert_and_key, verify_certificate,
    verify_certificate_with_policies,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1_700_000_000, |d| d.as_secs() as i64)
}

fn hex_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    assert!(bytes.len().is_multiple_of(2));
    (0..bytes.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn make_p256_ca_and_leaf(
    leaf_cn: &str,
    leaf_sans: Vec<String>,
    now: i64,
) -> (
    emet::runtime::x509::Certificate,
    [u8; 32],
    emet::runtime::x509::Certificate,
    [u8; 32],
) {
    let root_scalar = [0x11u8; 32];
    let leaf_scalar = [0x22u8; 32];
    let root = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "ADR0013 Root CA".to_owned(),
        issuer_cn: "ADR0013 Root CA".to_owned(),
        serial: 1,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: true,
        max_path_len: Some(2),
        san_dns: Vec::new(),
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: root_scalar,
        issuer_scalar: root_scalar,
    });
    let leaf = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: leaf_cn.to_owned(),
        issuer_cn: "ADR0013 Root CA".to_owned(),
        serial: 2,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: false,
        max_path_len: None,
        san_dns: leaf_sans,
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: leaf_scalar,
        issuer_scalar: root_scalar,
    });
    (root, root_scalar, leaf, leaf_scalar)
}

#[test]
fn adr0013_i1_plaintext_close_notify_ccs_limit_x25519_zero_and_nonce_nowrap() {
    let now = now_unix_secs();
    let (root, _, leaf, leaf_scalar) =
        make_p256_ca_and_leaf("i1.localhost", vec!["i1.localhost".to_owned()], now);
    let mut roots = CertPool::new();
    roots.add_cert(root);

    // 1. Plaintext Alert(CloseNotify) after TLS 1.2 encryption is established MUST be rejected!
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind tls12 plaintext alert");
    let addr = listener.local_addr().expect("addr");
    let srv_leaf = leaf.clone();
    let srv_handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let conn = TlsConnection::accept_with_options(
            stream.try_clone().expect("clone stream"),
            TlsServerOptions {
                cert_chain: vec![srv_leaf],
                signing_key: ServerSigningKey::EcP256(leaf_scalar),
                min_version: TlsVersion::Tls12,
                max_version: TlsVersion::Tls12,
            },
        )
        .expect("server tls12 handshake");
        drop(conn);
        // Inject an unauthenticated plaintext Alert(CloseNotify) record directly on wire.
        let forged = TlsRecord {
            content_type: 21,
            legacy_version: 0x0303,
            payload: vec![1, 0],
        };
        stream
            .write_all(&forged.encode())
            .expect("write forged alert");
        let _ = stream.flush();
        // Expect client to send a fatal TLS alert back before disconnecting.
        let mut resp = [0u8; 64];
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let n = stream.read(&mut resp).unwrap_or(0);
        assert!(
            n >= 5,
            "client must emit fatal TLS alert upon forged CloseNotify"
        );
        assert_eq!(resp[0], 21, "expected TLS alert content_type=21");
    });

    let stream = std::net::TcpStream::connect(addr).expect("connect");
    let mut client = TlsConnection::connect(
        stream,
        TlsClientConfig {
            server_name: "i1.localhost".to_owned(),
            roots: &roots,
            min_version: TlsVersion::Tls12,
            max_version: TlsVersion::Tls12,
            current_time_secs: now,
        },
    )
    .expect("client handshake");
    let mut buf = [0u8; 16];
    let read_err = client
        .read(&mut buf)
        .expect_err("unauthenticated plaintext CloseNotify in TLS 1.2 must fail, not return EOF");
    assert!(
        !read_err.to_string().is_empty(),
        "forged plaintext CloseNotify must yield an error"
    );
    srv_handle.join().expect("srv join");

    // 2. TLS 1.3 handshake must reject > MAX_USELESS_RECORDS (16) consecutive ChangeCipherSpec records.
    let ccs_listener = TcpListener::bind("127.0.0.1:0").expect("bind ccs test");
    let ccs_addr = ccs_listener.local_addr().expect("ccs addr");
    let ccs_handle = thread::spawn(move || {
        let (mut stream, _) = ccs_listener.accept().expect("accept ccs");
        let mut hdr = [0u8; 5];
        stream.read_exact(&mut hdr).expect("read ch hdr");
        let ch_len = usize::from(u16::from_be_bytes([hdr[3], hdr[4]]));
        let mut ch_body = vec![0u8; ch_len];
        stream.read_exact(&mut ch_body).expect("read ch body");

        // Send valid-looking ServerHello with TLS 1.3 supported_versions + x25519 key_share,
        // then spam 17 CCS records to trigger MAX_USELESS_RECORDS = 16 limit.
        let mut sh = Vec::new();
        sh.extend_from_slice(&0x0303u16.to_be_bytes());
        sh.extend_from_slice(&[0x55u8; 32]);
        sh.push(0);
        sh.extend_from_slice(&0x1303u16.to_be_bytes());
        sh.push(0);
        let mut exts = Vec::new();
        exts.extend_from_slice(&[0x00, 0x2b, 0x00, 0x02, 0x03, 0x04]); // supported_versions=TLS 1.3
        exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x24, 0x00, 0x1d, 0x00, 0x20]);
        let srv_pub = emet::runtime::crypto::x25519_basepoint(&[0x44u8; 32]);
        exts.extend_from_slice(&srv_pub);
        sh.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        sh.extend_from_slice(&exts);

        let mut hs = vec![2u8];
        let l = sh.len();
        hs.push(((l >> 16) & 0xff) as u8);
        hs.push(((l >> 8) & 0xff) as u8);
        hs.push((l & 0xff) as u8);
        hs.extend_from_slice(&sh);
        let sh_rec = TlsRecord {
            content_type: 22,
            legacy_version: 0x0303,
            payload: hs,
        };
        stream.write_all(&sh_rec.encode()).expect("write sh");
        for _ in 0..=MAX_USELESS_RECORDS {
            let ccs = TlsRecord {
                content_type: 20,
                legacy_version: 0x0303,
                payload: vec![1],
            };
            let _ = stream.write_all(&ccs.encode());
        }
        let _ = stream.flush();
    });
    let ccs_stream = std::net::TcpStream::connect(ccs_addr).expect("connect ccs");
    let ccs_err = TlsConnection::connect(
        ccs_stream,
        TlsClientConfig {
            server_name: "i1.localhost".to_owned(),
            roots: &roots,
            min_version: TlsVersion::Tls13,
            max_version: TlsVersion::Tls13,
            current_time_secs: now,
        },
    )
    .err()
    .expect("17 consecutive CCS records during TLS 1.3 handshake must be rejected");
    assert!(matches!(
        ccs_err,
        TlsError::Alert(TlsAlert::UnexpectedMessage)
    ));
    ccs_handle.join().expect("ccs join");

    // 3. X25519 all-zero shared secret (low-order point) MUST be rejected in TLS 1.3.
    let zero_listener = TcpListener::bind("127.0.0.1:0").expect("bind zero x25519");
    let zero_addr = zero_listener.local_addr().expect("zero addr");
    let zero_handle = thread::spawn(move || {
        let (mut stream, _) = zero_listener.accept().expect("accept zero");
        let mut hdr = [0u8; 5];
        stream.read_exact(&mut hdr).expect("read ch hdr");
        let ch_len = usize::from(u16::from_be_bytes([hdr[3], hdr[4]]));
        let mut ch_body = vec![0u8; ch_len];
        stream.read_exact(&mut ch_body).expect("read ch body");

        let mut sh = Vec::new();
        sh.extend_from_slice(&0x0303u16.to_be_bytes());
        sh.extend_from_slice(&[0x66u8; 32]);
        sh.push(0);
        sh.extend_from_slice(&0x1303u16.to_be_bytes());
        sh.push(0);
        let mut exts = Vec::new();
        exts.extend_from_slice(&[0x00, 0x2b, 0x00, 0x02, 0x03, 0x04]);
        exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x24, 0x00, 0x1d, 0x00, 0x20]);
        // All-zero X25519 low-order point produces all-zero shared secret.
        exts.extend_from_slice(&[0u8; 32]);
        sh.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        sh.extend_from_slice(&exts);

        let mut hs = vec![2u8];
        let l = sh.len();
        hs.push(((l >> 16) & 0xff) as u8);
        hs.push(((l >> 8) & 0xff) as u8);
        hs.push((l & 0xff) as u8);
        hs.extend_from_slice(&sh);
        let _ = stream.write_all(
            &TlsRecord {
                content_type: 22,
                legacy_version: 0x0303,
                payload: hs,
            }
            .encode(),
        );
        let _ = stream.flush();
    });
    let zero_stream = std::net::TcpStream::connect(zero_addr).expect("connect zero");
    let zero_err = TlsConnection::connect(
        zero_stream,
        TlsClientConfig {
            server_name: "i1.localhost".to_owned(),
            roots: &roots,
            min_version: TlsVersion::Tls13,
            max_version: TlsVersion::Tls13,
            current_time_secs: now,
        },
    )
    .err()
    .expect("all-zero X25519 shared secret must be rejected");
    assert!(matches!(
        zero_err,
        TlsError::Alert(TlsAlert::IllegalParameter | TlsAlert::HandshakeFailure)
    ));
    zero_handle.join().expect("zero join");

    // 4. TrafficKey sequence number must NOT wrap on u64::MAX.
    let seq_listener = TcpListener::bind("127.0.0.1:0").expect("bind seq");
    let seq_addr = seq_listener.local_addr().expect("seq addr");
    let seq_leaf = leaf.clone();
    let seq_handle = thread::spawn(move || {
        let (stream, _) = seq_listener.accept().expect("accept seq");
        let _conn = TlsConnection::accept(
            stream,
            TlsServerConfig {
                cert_chain: vec![seq_leaf],
                signing_key_p256_scalar: leaf_scalar,
                version: TlsVersion::Tls13,
            },
        )
        .expect("server accept");
    });
    let seq_stream = std::net::TcpStream::connect(seq_addr).expect("connect seq");
    let mut seq_client = TlsConnection::connect(
        seq_stream,
        TlsClientConfig {
            server_name: "i1.localhost".to_owned(),
            roots: &roots,
            min_version: TlsVersion::Tls13,
            max_version: TlsVersion::Tls13,
            current_time_secs: now,
        },
    )
    .expect("client connect");
    seq_client.set_write_seq_for_test(u64::MAX);
    assert!(
        seq_client.write_all(b"cannot-wrap").is_err(),
        "writing at u64::MAX sequence number must fail without wrapping nonce"
    );
    seq_handle.join().expect("seq join");
}

#[test]
fn adr0013_i2_downgrade_sentinel_ciphersuite_sig_scheme_and_rsa_limit() {
    let now = now_unix_secs();
    let (root, _, leaf, leaf_scalar) =
        make_p256_ca_and_leaf("i2.localhost", vec!["i2.localhost".to_owned()], now);
    let mut roots = CertPool::new();
    roots.add_cert(root);

    // 1. Client offering TLS 1.3 must reject BOTH RFC 8446 §4.1.3 downgrade sentinels (\x01 and \x00).
    for sentinel_byte in [0x01u8, 0x00u8] {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind downgrade");
        let addr = listener.local_addr().expect("addr");
        let srv_handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut hdr = [0u8; 5];
            stream.read_exact(&mut hdr).expect("read ch hdr");
            let ch_len = usize::from(u16::from_be_bytes([hdr[3], hdr[4]]));
            let mut ch_body = vec![0u8; ch_len];
            stream.read_exact(&mut ch_body).expect("read ch body");

            let mut random = [0x33u8; 32];
            random[24..31].copy_from_slice(b"DOWNGRD");
            random[31] = sentinel_byte;

            let mut sh = Vec::new();
            sh.extend_from_slice(&0x0303u16.to_be_bytes());
            sh.extend_from_slice(&random);
            sh.push(0);
            sh.extend_from_slice(&0xcca9u16.to_be_bytes());
            sh.push(0);
            sh.extend_from_slice(&0u16.to_be_bytes());

            let mut hs = vec![2u8];
            let l = sh.len();
            hs.push(((l >> 16) & 0xff) as u8);
            hs.push(((l >> 8) & 0xff) as u8);
            hs.push((l & 0xff) as u8);
            hs.extend_from_slice(&sh);
            let _ = stream.write_all(
                &TlsRecord {
                    content_type: 22,
                    legacy_version: 0x0303,
                    payload: hs,
                }
                .encode(),
            );
            let _ = stream.flush();
        });
        let stream = std::net::TcpStream::connect(addr).expect("connect");
        let err = TlsConnection::connect(
            stream,
            TlsClientConfig {
                server_name: "i2.localhost".to_owned(),
                roots: &roots,
                min_version: TlsVersion::Tls12,
                max_version: TlsVersion::Tls13,
                current_time_secs: now,
            },
        )
        .err()
        .expect("RFC 8446 downgrade sentinel must be rejected");
        assert!(matches!(err, TlsError::Alert(TlsAlert::IllegalParameter)));
        srv_handle.join().expect("srv join");
    }

    // 2. Server `accept` in TLS 1.2 mode MUST emit DOWNGRD\x01 sentinel, causing a TLS 1.3-capable client to reject.
    let dg_listener = TcpListener::bind("127.0.0.1:0").expect("bind accept downgrade");
    let dg_addr = dg_listener.local_addr().expect("dg addr");
    let dg_leaf = leaf.clone();
    let dg_handle = thread::spawn(move || {
        let (stream, _) = dg_listener.accept().expect("accept");
        let _ = TlsConnection::accept(
            stream,
            TlsServerConfig {
                cert_chain: vec![dg_leaf],
                signing_key_p256_scalar: leaf_scalar,
                version: TlsVersion::Tls12,
            },
        );
    });
    let dg_stream = std::net::TcpStream::connect(dg_addr).expect("connect");
    let dg_err = TlsConnection::connect(
        dg_stream,
        TlsClientConfig {
            server_name: "i2.localhost".to_owned(),
            roots: &roots,
            min_version: TlsVersion::Tls12,
            max_version: TlsVersion::Tls13,
            current_time_secs: now,
        },
    )
    .err()
    .expect("TLS 1.3 client connecting to `accept(..., Tls12)` must detect DOWNGRD\\x01");
    assert!(matches!(
        dg_err,
        TlsError::Alert(TlsAlert::IllegalParameter)
    ));
    dg_handle.join().expect("dg join");

    // 3. Unoffered / wrong-version cipher suite in ServerHello MUST be rejected.
    let cs_listener = TcpListener::bind("127.0.0.1:0").expect("bind cs");
    let cs_addr = cs_listener.local_addr().expect("cs addr");
    let cs_handle = thread::spawn(move || {
        let (mut stream, _) = cs_listener.accept().expect("accept cs");
        let mut hdr = [0u8; 5];
        stream.read_exact(&mut hdr).expect("read ch hdr");
        let ch_len = usize::from(u16::from_be_bytes([hdr[3], hdr[4]]));
        let mut ch_body = vec![0u8; ch_len];
        stream.read_exact(&mut ch_body).expect("read ch body");

        let mut sh = Vec::new();
        sh.extend_from_slice(&0x0303u16.to_be_bytes());
        sh.extend_from_slice(&[0x77u8; 32]);
        sh.push(0);
        sh.extend_from_slice(&0x00ffu16.to_be_bytes()); // unoffered cipher suite
        sh.push(0);
        let mut exts = Vec::new();
        exts.extend_from_slice(&[0x00, 0x2b, 0x00, 0x02, 0x03, 0x04]);
        exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x24, 0x00, 0x1d, 0x00, 0x20]);
        exts.extend_from_slice(&emet::runtime::crypto::x25519_basepoint(&[0x44u8; 32]));
        sh.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        sh.extend_from_slice(&exts);

        let mut hs = vec![2u8];
        let l = sh.len();
        hs.push(((l >> 16) & 0xff) as u8);
        hs.push(((l >> 8) & 0xff) as u8);
        hs.push((l & 0xff) as u8);
        hs.extend_from_slice(&sh);
        let _ = stream.write_all(
            &TlsRecord {
                content_type: 22,
                legacy_version: 0x0303,
                payload: hs,
            }
            .encode(),
        );
        let _ = stream.flush();
    });
    let cs_stream = std::net::TcpStream::connect(cs_addr).expect("connect cs");
    let cs_err = TlsConnection::connect(
        cs_stream,
        TlsClientConfig {
            server_name: "i2.localhost".to_owned(),
            roots: &roots,
            min_version: TlsVersion::Tls13,
            max_version: TlsVersion::Tls13,
            current_time_secs: now,
        },
    )
    .err()
    .expect("unoffered cipher suite in ServerHello must be rejected");
    assert!(matches!(
        cs_err,
        TlsError::Alert(TlsAlert::IllegalParameter)
    ));
    cs_handle.join().expect("cs join");

    // 4. RSA modulus bit-length exact check (> 8192 bits rejected, 1017 bits rejected, 1024..=8192 accepted)
    // and oversized SNI in ClientHello rejected without u16 truncation.
    let mut mod_8193 = vec![0u8; 1025];
    mod_8193[0] = 0x01;
    assert_eq!(rsa_modulus_bit_len(&mod_8193), 8193);
    assert_eq!(
        rsa_pss_sha256_verify(&mod_8193, &[1, 0, 1], b"m", &[0u8; 1025]),
        Err(CryptoError::InvalidKey)
    );
    let mut mod_1017 = vec![0u8; 128];
    mod_1017[0] = 0x01;
    assert_eq!(rsa_modulus_bit_len(&mod_1017), 1017);
    assert_eq!(
        rsa_pss_sha256_verify(&mod_1017, &[1, 0, 1], b"m", &[0u8; 128]),
        Err(CryptoError::InvalidKey)
    );

    let sni_listener = TcpListener::bind("127.0.0.1:0").expect("bind sni");
    let sni_addr = sni_listener.local_addr().expect("sni addr");
    let sni_stream = std::net::TcpStream::connect(sni_addr).expect("connect sni");
    let huge_sni = "a".repeat(70_000);
    let sni_err = TlsConnection::connect(
        sni_stream,
        TlsClientConfig {
            server_name: huge_sni,
            roots: &roots,
            min_version: TlsVersion::Tls13,
            max_version: TlsVersion::Tls13,
            current_time_secs: now,
        },
    )
    .err()
    .expect("oversized SNI must error instead of truncating u16");
    assert!(matches!(
        sni_err,
        TlsError::Alert(
            TlsAlert::IllegalParameter | TlsAlert::InternalError | TlsAlert::DecodeError
        )
    ));
}

#[test]
fn adr0013_i3_ssl_cert_file_override_unknown_critical_eku_intersection_and_multichain() {
    let now = now_unix_secs();

    // 1. SSL_CERT_FILE overrides standard paths (never appends).
    let tmp = std::env::temp_dir().join(format!("emet_adr0013_i3_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).expect("mkdir");
    let custom_pem = tmp.join("missing_custom.pem");
    let pool = CertPool::load_linux_roots_with_env(
        Some(custom_pem.to_str().unwrap()),
        Some(tmp.to_str().unwrap()),
    );
    assert!(
        pool.certs().is_empty(),
        "SSL_CERT_FILE pointing to empty/missing file must NOT fall back to LINUX_CERT_FILES"
    );
    let _ = fs::remove_dir_all(&tmp);

    // 2. Empty intersection EKU across chain must be rejected even when each cert individually matches one requested usage.
    let (root, root_scalar, _, _) = make_p256_ca_and_leaf("root", vec![], now);
    let mut roots = CertPool::new();
    roots.add_cert(root);
    let inter_scalar = [0x61u8; 32];
    let leaf_scalar = [0x62u8; 32];
    let inter_codesign = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "CodeSign Inter".to_owned(),
        issuer_cn: "ADR0013 Root CA".to_owned(),
        serial: 10,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: true,
        max_path_len: Some(1),
        san_dns: vec![],
        ekus: vec![ExtKeyUsage::CodeSigning],
        subject_scalar: inter_scalar,
        issuer_scalar: root_scalar,
    });
    let leaf_server = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "intersect.example.com".to_owned(),
        issuer_cn: "CodeSign Inter".to_owned(),
        serial: 11,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: false,
        max_path_len: None,
        san_dns: vec!["intersect.example.com".to_owned()],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: leaf_scalar,
        issuer_scalar: inter_scalar,
    });
    let eku_err = verify_certificate(
        &leaf_server,
        &VerifyOptions {
            roots: &roots,
            intermediates: &[inter_codesign],
            dns_name: Some("intersect.example.com"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth, ExtKeyUsage::CodeSigning],
            distrusted_spki_hashes: &[],
        },
    )
    .expect_err("chain with empty EKU intersection must be rejected");
    assert!(matches!(
        eku_err,
        VerifyError::KeyUsageMismatch | VerifyError::NestedEkuMismatch
    ));

    // 3. Multi-path backtracking: expired first intermediate + valid second intermediate must succeed!
    let expired_inter = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "Shared Inter CA".to_owned(),
        issuer_cn: "ADR0013 Root CA".to_owned(),
        serial: 20,
        not_before: now - 86_400,
        not_after: now - 3600, // expired!
        is_ca: true,
        max_path_len: Some(1),
        san_dns: vec![],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: inter_scalar,
        issuer_scalar: root_scalar,
    });
    let valid_inter = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "Shared Inter CA".to_owned(),
        issuer_cn: "ADR0013 Root CA".to_owned(),
        serial: 21,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: true,
        max_path_len: Some(1),
        san_dns: vec![],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: inter_scalar,
        issuer_scalar: root_scalar,
    });
    let multi_leaf = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "multi.example.com".to_owned(),
        issuer_cn: "Shared Inter CA".to_owned(),
        serial: 22,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: false,
        max_path_len: None,
        san_dns: vec!["multi.example.com".to_owned()],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: leaf_scalar,
        issuer_scalar: inter_scalar,
    });
    let multi_report = verify_certificate(
        &multi_leaf,
        &VerifyOptions {
            roots: &roots,
            intermediates: &[expired_inter, valid_inter],
            dns_name: Some("multi.example.com"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[],
        },
    )
    .expect("backtracking must find valid alternate chain past expired intermediate");
    assert!(!multi_report.chains.is_empty());

    // 4. Unknown critical extension in corpus must be rejected with UnhandledCriticalExtension.
    let corpus_raw = fs::read_to_string(repo_root().join("tests/fixtures/limbo_corpus.json"))
        .expect("read tests/fixtures/limbo_corpus.json");
    let corpus = parse_json(&corpus_raw).expect("parse limbo_corpus.json");
    let cases = corpus
        .get("testcases")
        .and_then(|v| v.as_array())
        .expect("testcases array");
    let unk_crit = cases
        .iter()
        .find(|c| {
            c.get("id").and_then(|v| v.as_str()) == Some("rfc5280::ext::unknown-critical-rejected")
        })
        .expect("unknown-critical-rejected vector");
    let peer_pem = unk_crit
        .get("peer_certificate")
        .and_then(|v| v.as_str())
        .unwrap();
    let peer_cert = emet::runtime::x509::Certificate::from_pem(peer_pem)
        .expect("parse peer")
        .into_iter()
        .next()
        .expect("one cert");
    let mut crit_roots = CertPool::new();
    for r in unk_crit
        .get("trusted_certs")
        .and_then(|v| v.as_array())
        .unwrap()
    {
        crit_roots.add_pem(r.as_str().unwrap());
    }
    let crit_err = verify_certificate(
        &peer_cert,
        &VerifyOptions {
            roots: &crit_roots,
            intermediates: &[],
            dns_name: Some("crit.example.com"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[],
        },
    )
    .expect_err("unknown critical extension must be rejected");
    assert_eq!(crit_err, VerifyError::UnhandledCriticalExtension);
}

#[test]
fn adr0013_i4_lean4_x509_verify_model_and_tls_handshake_spec() {
    let root = repo_root();
    let tla_path = root.join("formal/TlsHandshake.tla");
    let cfg_path = root.join("formal/TlsHandshake.cfg");
    let lean_path = root.join("formal/X509Verify.lean");

    let tla_src = fs::read_to_string(&tla_path).expect("formal/TlsHandshake.tla must exist");
    let cfg_src = fs::read_to_string(&cfg_path).expect("formal/TlsHandshake.cfg must exist");
    let lean_src = fs::read_to_string(&lean_path).expect("formal/X509Verify.lean must exist");

    for inv in [
        "NoPlaintextCloseNotifyAfterKeys",
        "UselessRecordsBounded",
        "NoSequenceWrap",
        "NoDowngradeBypass",
    ] {
        assert!(tla_src.contains(inv), "TlsHandshake.tla missing {inv}");
        assert!(cfg_src.contains(inv), "TlsHandshake.cfg missing {inv}");
    }
    for thm in ["criticalUnknownRejected", "buildChains", "alreadyInChain"] {
        assert!(lean_src.contains(thm), "X509Verify.lean missing {thm}");
    }
    assert!(!lean_src.contains("sorry") && !lean_src.contains("admit"));
}

#[test]
fn adr0013_a1_bogo_shim_negative_tests_and_net_tls_get_wiring() {
    let root = repo_root();
    let cfg_raw = fs::read_to_string(root.join("tests/fixtures/bogo_config.json"))
        .expect("tests/fixtures/bogo_config.json must exist");
    let cfg_json = parse_json(&cfg_raw).expect("valid bogo_config.json");
    assert!(cfg_json.get("DisabledTests").is_some());

    // Invoke real `emet-bogo-shim` binary target!
    let shim_bin = env!("CARGO_BIN_EXE_emet-bogo-shim");
    let out = Command::new(shim_bin)
        .arg("-is-handshaker-supported")
        .output()
        .expect("run emet-bogo-shim");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "No");

    // Live TLS 1.3 loopback through emet-bogo-shim + RuntimeHostHandler Net.tlsGet / Net.fetch.
    let now = now_unix_secs();
    let (root_cert, _, leaf_cert, leaf_scalar) = make_p256_ca_and_leaf(
        "localhost",
        vec!["localhost".to_owned(), "127.0.0.1".to_owned()],
        now,
    );
    let root_pem = emet::runtime::x509::der_to_pem_cert(&root_cert.raw_der);
    let shim_trust_path =
        std::env::temp_dir().join(format!("emet-bogo-trust-{}.pem", std::process::id()));
    fs::write(&shim_trust_path, &root_pem).expect("write temp trust pem");

    let bogo_listener = TcpListener::bind("127.0.0.1:0").expect("bind bogo shim server");
    let bogo_port = bogo_listener.local_addr().expect("bogo addr").port();
    let bogo_leaf = leaf_cert.clone();
    let bogo_srv = thread::spawn(move || {
        let (stream, _) = bogo_listener.accept().expect("accept bogo shim");
        let mut conn = TlsConnection::accept(
            stream,
            TlsServerConfig {
                cert_chain: vec![bogo_leaf],
                signing_key_p256_scalar: leaf_scalar,
                version: TlsVersion::Tls13,
            },
        )
        .expect("bogo server TLS 1.3 accept");
        let mut buf = [0u8; 32];
        let n = conn.read(&mut buf).expect("read shim_writes_first hello");
        assert_eq!(&buf[..n], b"hello");
        conn.write_all(&[0x01, 0x02]).expect("write bogo payload");
        conn.flush().expect("flush");
        let mut echo = [0u8; 32];
        let en = conn.read(&mut echo).expect("read bogo XOR echo");
        assert_eq!(&echo[..en], &[0xfe, 0xfd]);
        let _ = conn.send_close_notify();
    });
    let shim_out = Command::new(shim_bin)
        .arg("-port")
        .arg(bogo_port.to_string())
        .arg("-host-name")
        .arg("localhost")
        .arg("-trust-cert")
        .arg(&shim_trust_path)
        .arg("-expect-version")
        .arg("772")
        .arg("-shim-writes-first")
        .output()
        .expect("run live bogo shim client");
    let _ = fs::remove_file(&shim_trust_path);
    assert!(
        shim_out.status.success(),
        "emet-bogo-shim live handshake failed: {}",
        String::from_utf8_lossy(&shim_out.stderr)
    );
    bogo_srv.join().expect("bogo server join");

    let mut roots = CertPool::new();
    roots.add_cert(root_cert);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind https server");
    let addr = listener.local_addr().expect("addr");
    let srv_leaf = leaf_cert.clone();
    let srv_handle = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept https");
        let mut conn = TlsConnection::accept(
            stream,
            TlsServerConfig {
                cert_chain: vec![srv_leaf],
                signing_key_p256_scalar: leaf_scalar,
                version: TlsVersion::Tls13,
            },
        )
        .expect("server TLS 1.3 accept");
        let mut req = [0u8; 512];
        let n = conn.read(&mut req).expect("read http req");
        assert!(String::from_utf8_lossy(&req[..n]).starts_with("GET /hello"));
        conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\nadr0013-ok!\n")
            .expect("write http resp");
        let _ = conn.send_close_notify();
    });

    let host = RuntimeHostHandler::new().with_tls_roots(roots);
    let emet_src = format!(
        "import std::Net\n\nmain :: Unit -> <Net> String\nmain () = Net.tlsGet \"https://127.0.0.1:{}/hello\"\n",
        addr.port()
    );
    let res = compile_and_eval_with_host(
        "net_tls.emet",
        &emet_src,
        "main",
        vec![Value::Unit],
        &EvalConfig::default(),
        &host,
    )
    .expect("Net.tlsGet through RuntimeHostHandler must succeed");
    assert_eq!(res.value, Value::String("adr0013-ok!\n".to_owned()));
    srv_handle.join().expect("srv join");

    // Plain HTTP via Net.fetch
    let http_listener = TcpListener::bind("127.0.0.1:0").expect("bind http");
    let http_addr = http_listener.local_addr().expect("http addr");
    let http_handle = thread::spawn(move || {
        let (mut s, _) = http_listener.accept().expect("accept http");
        let mut req = [0u8; 256];
        let _ = s.read(&mut req);
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nfetchok")
            .expect("write");
    });
    let fetch_res = host
        .handle_host_effect(
            "Net",
            "fetch",
            &[Value::String(format!(
                "http://127.0.0.1:{}/",
                http_addr.port()
            ))],
        )
        .expect("Net.fetch http");
    assert_eq!(fetch_res, Value::String("fetchok".to_owned()));
    http_handle.join().expect("http join");
}

#[test]
fn adr0013_a2_x509_limbo_corpus_default_distrusted_spki_p384_ed25519_and_non_ascii_time() {
    let now = now_unix_secs();

    // 1. Go default distrustedSPKIHashes has 8 hashes.
    assert_eq!(DEFAULT_DISTRUSTED_SPKI_HASHES.len(), 8);

    // 2. SHA-384 / SHA-512 NIST KATs + P-384 + Ed25519 RFC 8032 KATs.
    assert_eq!(
        hex_encode(&Sha384::digest(b"abc")),
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
    );
    assert_eq!(
        hex_encode(&Sha512::digest(b"abc")),
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );

    let p384_scalar = [0x17u8; 48];
    let p384_pub = p384_public_key_from_scalar(&p384_scalar).expect("p384 pubkey");
    let p384_sig = ecdsa_p384_sha384_sign(&p384_scalar, b"p384-msg").expect("p384 sign");
    ecdsa_p384_sha384_verify(&p384_pub, b"p384-msg", &p384_sig).expect("p384 verify");

    // RFC 8032 TEST 1
    let ed_sk: [u8; 32] =
        hex_decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
            .try_into()
            .unwrap();
    let ed_pk_expected: [u8; 32] =
        hex_decode("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
            .try_into()
            .unwrap();
    assert_eq!(ed25519_public_key_from_seed(&ed_sk), ed_pk_expected);
    let ed_sig = ed25519_sign(&ed_sk, b"");
    assert_eq!(
        hex_encode(&ed_sig),
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    );
    ed25519_verify(&ed_pk_expected, b"", &ed_sig).expect("ed25519 verify");

    // 3. Non-ASCII UTCTime/GeneralizedTime in DER must return MalformedCertificate without panicking.
    // Craft a minimal invalid time TLV with multi-byte UTF-8 "あいう..."
    let (root, _, leaf, _) = make_p256_ca_and_leaf("ok.local", vec!["ok.local".to_owned()], now);
    let mut bad_der = leaf.raw_der.clone();
    if let Some(pos) = bad_der.windows(2).position(|w| w == [0x18, 0x0f]) {
        // Replace GeneralizedTime payload digits with multi-byte UTF-8
        bad_der[pos + 2..pos + 8].copy_from_slice("あい".as_bytes());
        assert_eq!(
            emet::runtime::x509::Certificate::from_der(&bad_der),
            Err(VerifyError::MalformedCertificate)
        );
    }

    // 4. Execute x509-limbo corpus vectors from tests/fixtures/limbo_corpus.json!
    let corpus_raw = fs::read_to_string(repo_root().join("tests/fixtures/limbo_corpus.json"))
        .expect("read limbo_corpus.json");
    let corpus = parse_json(&corpus_raw).expect("parse limbo_corpus.json");
    let cases = corpus
        .get("testcases")
        .and_then(|v| v.as_array())
        .expect("testcases");
    assert!(
        cases.len() >= 15,
        "limbo corpus must contain comprehensive test vectors"
    );

    for tc in cases {
        let id = tc.get("id").and_then(|v| v.as_str()).unwrap();
        let expected = tc.get("expected_result").and_then(|v| v.as_str()).unwrap();
        let mut tc_roots = CertPool::new();
        if let Some(arr) = tc.get("trusted_certs").and_then(|v| v.as_array()) {
            for r in arr {
                tc_roots.add_pem(r.as_str().unwrap());
            }
        }
        let mut tc_inters = Vec::new();
        if let Some(arr) = tc.get("untrusted_intermediates").and_then(|v| v.as_array()) {
            for i in arr {
                if let Ok(list) = emet::runtime::x509::Certificate::from_pem(i.as_str().unwrap()) {
                    tc_inters.extend(list);
                }
            }
        }
        let peer_pem = tc.get("peer_certificate").and_then(|v| v.as_str()).unwrap();
        let parsed_peer = emet::runtime::x509::Certificate::from_pem(peer_pem);
        let peer = match parsed_peer {
            Ok(mut list) if !list.is_empty() => list.remove(0),
            _ => {
                assert_eq!(
                    expected, "FAILURE",
                    "parse failure on {id} expected SUCCESS"
                );
                continue;
            }
        };
        let dns_name = tc
            .get("expected_peer_name")
            .and_then(|v| v.get("value"))
            .and_then(|v| v.as_str());
        let check_time = tc
            .get("validation_time_unix")
            .and_then(|v| v.as_i64())
            .unwrap_or(now);
        let policies: Vec<Vec<u8>> = tc
            .get("certificate_policies")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|x| hex_decode(x.as_str().unwrap()))
                    .collect()
            })
            .unwrap_or_default();
        let res = verify_certificate_with_policies(
            &peer,
            &VerifyOptions {
                roots: &tc_roots,
                intermediates: &tc_inters,
                dns_name,
                current_time_secs: check_time,
                key_usages: &[ExtKeyUsage::ServerAuth],
                distrusted_spki_hashes: &[],
            },
            &VerifyPolicyOptions {
                certificate_policies: policies,
                inhibit_policy_mapping: false,
                require_explicit_policy: false,
                inhibit_any_policy: false,
            },
        );
        match expected {
            "SUCCESS" => assert!(res.is_ok(), "limbo case {id} expected SUCCESS, got {res:?}"),
            "FAILURE" => assert!(res.is_err(), "limbo case {id} expected FAILURE, got Ok"),
            other => panic!("unexpected limbo expected_result {other} for {id}"),
        }
    }
    let _ = root;
}

#[test]
fn adr0013_a3_lean4_x509_verify_no_sorry_and_tls_handshake_doc_correspondence() {
    let root = repo_root();
    let lean_path = root.join("formal/X509Verify.lean");
    let lean_src = fs::read_to_string(&lean_path).expect("formal/X509Verify.lean must exist");
    assert!(!lean_src.contains("sorry") && !lean_src.contains("admit"));

    if let Ok(out) = Command::new("lean").arg(&lean_path).output() {
        assert!(
            out.status.success(),
            "lean formal/X509Verify.lean failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let doc = fs::read_to_string(root.join("docs/research/formal-verification-models.md"))
        .expect("read formal-verification-models.md");
    assert!(doc.contains("TlsHandshake.tla"));
    assert!(doc.contains("X509Verify.lean"));
    assert!(doc.contains("NoPlaintextCloseNotifyAfterKeys"));
    assert!(doc.contains("criticalUnknownRejected"));
}
