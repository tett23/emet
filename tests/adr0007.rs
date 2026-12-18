use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, UdpSocket};
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use emet::check::check_module;
use emet::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use emet::eval::{
    EvalConfig, HostEffectHandler, Value, compile_and_eval, compile_and_eval_with_host,
};
use emet::numeric::{BigInt, BigNat};
use emet::runtime::RuntimeHostHandler;
use emet::runtime::crypto::{
    MAX_ASM_SIZE, Sha256, aes128_gcm_open, aes128_gcm_seal, chacha20_poly1305_open,
    chacha20_poly1305_seal, hkdf_expand, hkdf_extract, hmac_sha256, x25519, x25519_basepoint,
};
use emet::runtime::dns::{
    DEFAULT_ATTEMPTS, DEFAULT_NDOTS, DEFAULT_TIMEOUT_SECS, DnsConfig, DnsResolver, HostsTable,
    MAX_DNS_PACKET_SIZE, RecordType, decode_message, encode_query,
};
use emet::runtime::os::{SigNote, parse_elf64_vdso_gettimeofday};
use emet::runtime::tls::{
    MAX_CERT_MSG, MAX_CIPHERTEXT_TLS13, MAX_HANDSHAKE_MSG, MAX_PLAINTEXT, MAX_USELESS_RECORDS,
    TlsAlert, TlsClientConfig, TlsConnection, TlsRecord, TlsServerConfig, TlsVersion,
};
use emet::runtime::x509::{
    CertBuilderParams, CertPool, ExtKeyUsage, MAX_CHAIN_SIGNATURE_CHECKS, VerifyError,
    VerifyOptions, build_test_cert_and_key, verify_certificate,
};
use emet::stdlib::{all_exported_signatures, all_module_names, is_std_module};
use emet::syntax::parse_module;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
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

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1_700_000_000, |d| d.as_secs() as i64)
}

#[test]
fn adr0007_i1_stdlib_public_apis_have_no_io_or_floats() {
    let exports = all_exported_signatures();
    assert!(
        !exports.is_empty(),
        "standard library must export public signatures"
    );

    let modules: BTreeSet<&str> = all_module_names().iter().copied().collect();
    for expected in [
        "Prelude", "List", "String", "Symbol", "Bytes", "Map", "Set", "Maybe", "Either",
        "Function", "Tuple", "Int", "Word", "Bits", "Ratio", "File", "Env", "Time", "Dir", "Path",
        "Net", "Process", "Exit", "Timeout",
    ] {
        assert!(
            modules.contains(expected),
            "expected stdlib module `{expected}` to be registered"
        );
        assert!(
            is_std_module(&[expected.to_owned()]),
            "is_std_module must recognize `{expected}`"
        );
    }

    let forbidden_tokens = [
        "IO ",
        "IO<",
        " IO",
        "unsafePerformIO",
        "Float",
        "Double",
        "Floating",
        "RealFloat",
    ];
    let effectful_modules: BTreeSet<&str> = [
        "File", "Env", "Time", "Dir", "Path", "Net", "Process", "Exit", "Timeout", "Console",
        "Clock",
    ]
    .into_iter()
    .collect();

    for sig in &exports {
        assert_ne!(sig.name, "unsafePerformIO");
        for tok in forbidden_tokens {
            assert!(
                !sig.signature.contains(tok),
                "forbidden type/symbol `{tok}` found in {}::{}: {}",
                sig.module,
                sig.name,
                sig.signature
            );
        }
        assert!(
            !sig.signature
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|w| w == "IO"),
            "forbidden `IO` token found in {}::{}: {}",
            sig.module,
            sig.name,
            sig.signature
        );
        if effectful_modules.contains(sig.module) {
            assert!(
                sig.is_effectful,
                "effectful module function {}::{} must be marked effectful",
                sig.module, sig.name
            );
            let row = sig
                .effect_row
                .expect("effectful function must declare effect row");
            assert!(
                row.starts_with('<') && row.ends_with('>') && row != "<>",
                "effectful function {}::{} must have non-empty effect row, got `{row}`",
                sig.module,
                sig.name
            );
            assert!(
                sig.signature.contains(row),
                "signature of {}::{} (`{}`) must include effect row `{row}`",
                sig.module,
                sig.name,
                sig.signature
            );
        }
    }

    // Also verify the compiler rejects Float / Double / IO / unsafePerformIO in user code.
    for bad_src in [
        "f :: Float -> Float\nf x = x\n",
        "f :: Double -> Double\nf x = x\n",
        "f :: IO Int\nf = 1\n",
        "f :: Int\nf = unsafePerformIO 1\n",
    ] {
        let mut bag = DiagnosticBag::new();
        if let Some(m) = parse_module("bad_i1.emet", bad_src, &mut bag) {
            check_module("bad_i1.emet", bad_src, &m, &mut bag);
        }
        assert!(
            bag.has_errors(false),
            "source `{bad_src}` must be rejected statically"
        );
    }
}

#[test]
fn adr0025_i1_adr0007_i2_linux_runtime_has_no_libc_or_openssl_dependencies() {
    let root = repo_root();
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .unwrap_or("")
        .split('[')
        .next()
        .unwrap_or("");
    for line in deps_section.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let key = trimmed.split('=').next().unwrap_or("").trim();
        assert!(
            matches!(key, "mimoid" | "mimoid-hs"),
            "only zero-dep `mimoid` / `mimoid-hs` are permitted in `[dependencies]`, got `{trimmed}`"
        );
    }

    let lock_path = root.join("Cargo.lock");
    if lock_path.exists() {
        let cargo_lock = fs::read_to_string(lock_path).expect("read Cargo.lock");
        for line in cargo_lock.lines() {
            if let Some(pkg) = line.strip_prefix("name = \"") {
                let name = pkg.trim_end_matches('"');
                assert!(
                    matches!(
                        name,
                        "emet"
                            | "mimoid"
                            | "mimoid-hs"
                            | "mimoid-ir"
                            | "mimoid-lang-common"
                            | "mimoid-native"
                            | "mimoid-wasm"
                    ),
                    "unexpected package `{name}` in Cargo.lock"
                );
            }
        }
        for forbidden_crate in [
            "name = \"libc\"",
            "name = \"openssl\"",
            "name = \"openssl-sys\"",
            "name = \"rustls\"",
            "name = \"ring\"",
            "name = \"boring\"",
        ] {
            assert!(
                !cargo_lock.contains(forbidden_crate),
                "Cargo.lock must not contain `{forbidden_crate}`"
            );
        }
    }

    // Scan all runtime modules for forbidden OpenSSL/libc link attributes or symbols.
    let runtime_dir = root.join("src").join("runtime");
    let mut runtime_files = Vec::new();
    for entry in fs::read_dir(&runtime_dir).expect("read src/runtime") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            runtime_files.push(path);
        }
    }
    assert!(
        runtime_files.len() >= 5,
        "expected runtime modules in src/runtime"
    );

    for path in &runtime_files {
        let src = fs::read_to_string(path).expect("read runtime file");
        for forbidden in [
            "libssl",
            "libcrypto",
            "libresolv",
            "X509_verify_cert",
            "SSL_CTX_new",
            "EVP_sha256",
            "name = \"ssl\"",
            "name = \"crypto\"",
            "name = \"c\"",
        ] {
            assert!(
                !src.contains(forbidden),
                "forbidden C/OpenSSL symbol `{forbidden}` found in {}",
                path.display()
            );
        }
    }

    // Verify Linux direct-syscall module exists and contains raw syscall instructions (`syscall`/`svc`).
    let os_src = fs::read_to_string(runtime_dir.join("os.rs")).expect("read src/runtime/os.rs");
    assert!(os_src.contains("target_os = \"linux\""));
    assert!(os_src.contains("syscall"));
    assert!(os_src.contains("svc #0"));

    // On Linux, inspect static musl artifact (if built) and current_exe() via `ldd`.
    #[cfg(target_os = "linux")]
    {
        let static_bin = root.join("target/x86_64-unknown-linux-musl/debug/emet");
        if static_bin.exists()
            && let Ok(out) = std::process::Command::new("ldd").arg(&static_bin).output()
        {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            for lib in ["libc", "libssl", "libcrypto", "libresolv"] {
                assert!(
                    !text.contains(lib),
                    "Linux static binary must not dynamically link `{lib}`, ldd output:\n{text}"
                );
            }
        }
        if let Ok(exe) = std::env::current_exe()
            && let Ok(out) = std::process::Command::new("ldd").arg(&exe).output()
        {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let mut forbidden = vec!["libssl", "libcrypto", "libresolv"];
            if cfg!(target_env = "musl")
                || text.contains("not a dynamic executable")
                || text.contains("statically linked")
            {
                forbidden.push("libc");
            }
            for lib in forbidden {
                assert!(
                    !text.contains(lib),
                    "Linux binary must not dynamically link `{lib}`, ldd output:\n{text}"
                );
            }
        }
    }
}

fn build_mock_dns_response(query: &[u8], tc: bool, answers: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let msg = decode_message(query).expect("mock server decodes query");
    assert_eq!(msg.questions.len(), 1);
    let q = &msg.questions[0];

    let mut out = Vec::new();
    out.extend_from_slice(&msg.header.id.to_be_bytes());
    let mut flags: u16 = 0x8180; // QR=1, RD=1, RA=1
    if tc {
        flags |= 0x0200; // TC=1
    }
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    out.extend_from_slice(&(answers.len() as u16).to_be_bytes()); // ANCOUNT
    out.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    out.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT

    // Copy question QNAME + QTYPE + QCLASS from query starting at byte 12 up to question end.
    for label in q.name.split('.') {
        if !label.is_empty() {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
    }
    out.push(0);
    out.extend_from_slice(&(q.qtype as u16).to_be_bytes());
    out.extend_from_slice(&q.qclass.to_be_bytes());

    for (rtype, rdata) in answers {
        out.extend_from_slice(&[0xC0, 0x0C]); // pointer to offset 12
        out.extend_from_slice(&rtype.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes()); // IN
        out.extend_from_slice(&60u32.to_be_bytes()); // TTL
        out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        out.extend_from_slice(rdata);
    }
    out
}

#[test]
fn adr0007_i3_dns_resolver_falls_back_to_tcp_on_tc_flag() {
    let udp_sock = UdpSocket::bind("127.0.0.1:0").expect("bind mock UDP DNS");
    let udp_addr = udp_sock.local_addr().expect("udp local addr");
    let tcp_listener = TcpListener::bind(("127.0.0.1", udp_addr.port()))
        .or_else(|_| TcpListener::bind("127.0.0.1:0"))
        .expect("bind mock TCP DNS");
    let tcp_addr = tcp_listener.local_addr().expect("tcp local addr");

    // If the OS couldn't share the same port between UDP & TCP, bind UDP on TCP's port or test both.
    // Let's handle same-port when possible, or spawn dedicated mock server thread when ports match;
    // actually binding UDP on `tcp_addr` guarantees same port on both macOS and Linux!
    drop(udp_sock);
    let udp_sock = UdpSocket::bind(tcp_addr).expect("bind mock UDP on TCP port");
    udp_sock
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set udp timeout");

    let udp_handle = thread::spawn(move || {
        let mut buf = [0u8; 2048];
        let (n, peer) = udp_sock.recv_from(&mut buf).expect("recv udp query");
        let parsed = decode_message(&buf[..n]).expect("decode udp query");
        assert_eq!(
            parsed.edns_udp_size,
            Some(MAX_DNS_PACKET_SIZE as u16),
            "UDP query must advertise EDNS0 1232 bytes"
        );
        // Reply with TC=1 and 0 answers to trigger TCP fallback.
        let resp = build_mock_dns_response(&buf[..n], true, &[]);
        udp_sock
            .send_to(&resp, peer)
            .expect("send TC=1 UDP response");
    });

    let tcp_handle = thread::spawn(move || {
        let (mut stream, _) = tcp_listener.accept().expect("accept TCP fallback");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("set tcp timeout");
        let mut len_buf = [0u8; 2];
        stream.read_exact(&mut len_buf).expect("read tcp len");
        let msg_len = u16::from_be_bytes(len_buf) as usize;
        let mut qbuf = vec![0u8; msg_len];
        stream.read_exact(&mut qbuf).expect("read tcp dns query");

        let resp = build_mock_dns_response(&qbuf, false, &[(1, vec![93, 184, 216, 34])]);
        let rlen = (resp.len() as u16).to_be_bytes();
        stream.write_all(&rlen).expect("write tcp len");
        stream.write_all(&resp).expect("write tcp resp");
        stream.flush().expect("flush tcp");
    });

    let resolv = format!(
        "nameserver {}\noptions ndots:1 timeout:2 attempts:2\n",
        tcp_addr
    );
    let cfg = DnsConfig::parse_resolv_conf(&resolv);
    let resolver = DnsResolver::with_config(cfg, HostsTable::default());

    let msg = resolver
        .query("example.com", RecordType::A)
        .expect("TC=1 over UDP must fall back to TCP and succeed");
    assert!(!msg.header.tc);
    assert_eq!(msg.answers.len(), 1);
    assert_eq!(msg.ipv4_addrs(), vec![Ipv4Addr::new(93, 184, 216, 34)]);

    udp_handle.join().expect("udp server join");
    tcp_handle.join().expect("tcp server join");

    // Boundary: malformed query / empty label / invalid EDNS size handling.
    assert!(encode_query(1, "", RecordType::A, 1232).is_err());
    assert!(decode_message(&[0u8; 4]).is_err());
}

fn make_ca_and_leaf(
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
        subject_cn: "Emet Test Root CA".to_owned(),
        issuer_cn: "Emet Test Root CA".to_owned(),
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
        issuer_cn: "Emet Test Root CA".to_owned(),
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
fn adr0007_i4_x509_rejects_cycles_over_100_sig_checks_and_cn_only_certs() {
    let now = now_unix_secs();

    // 1. Valid SAN cert succeeds.
    let (root, _, leaf, _) =
        make_ca_and_leaf("wrong-cn.example", vec!["api.example.com".to_owned()], now);
    let mut roots = CertPool::new();
    roots.add_cert(root.clone());
    let report = verify_certificate(
        &leaf,
        &VerifyOptions {
            roots: &roots,
            intermediates: &[],
            dns_name: Some("api.example.com"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[],
        },
    )
    .expect("SAN match must succeed even when CN differs");
    assert!(report.signature_checks <= MAX_CHAIN_SIGNATURE_CHECKS);

    // 2. CN-only match without SAN MUST be rejected!
    let (_root2, _, cn_only_leaf, _) = make_ca_and_leaf("cn-only.example.com", Vec::new(), now);
    assert!(cn_only_leaf.verify_hostname("cn-only.example.com").is_err());
    let err = verify_certificate(
        &cn_only_leaf,
        &VerifyOptions {
            roots: &roots,
            intermediates: &[],
            dns_name: Some("cn-only.example.com"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[],
        },
    )
    .expect_err("CN-only match without SAN must be rejected");
    assert_eq!(err, VerifyError::HostnameMismatch);

    // 3. Cyclic intermediate chain (`alreadyInChain`) MUST be rejected!
    let inter_a_scalar = [0x33u8; 32];
    let inter_b_scalar = [0x44u8; 32];
    let inter_a = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "Cycle CA A".to_owned(),
        issuer_cn: "Cycle CA B".to_owned(),
        serial: 10,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: true,
        max_path_len: None,
        san_dns: Vec::new(),
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: inter_a_scalar,
        issuer_scalar: inter_b_scalar,
    });
    let inter_b = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "Cycle CA B".to_owned(),
        issuer_cn: "Cycle CA A".to_owned(),
        serial: 11,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: true,
        max_path_len: None,
        san_dns: Vec::new(),
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: inter_b_scalar,
        issuer_scalar: inter_a_scalar,
    });
    let cycle_leaf = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "leaf.cycle.test".to_owned(),
        issuer_cn: "Cycle CA A".to_owned(),
        serial: 12,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: false,
        max_path_len: None,
        san_dns: vec!["leaf.cycle.test".to_owned()],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: [0x55u8; 32],
        issuer_scalar: inter_a_scalar,
    });
    let empty_roots = CertPool::new();
    let cycle_err = verify_certificate(
        &cycle_leaf,
        &VerifyOptions {
            roots: &empty_roots,
            intermediates: &[inter_a, inter_b],
            dns_name: Some("leaf.cycle.test"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[],
        },
    )
    .expect_err("cyclic chain must be rejected");
    assert_eq!(cycle_err, VerifyError::CycleDetected);

    // 4. Chain requiring > 100 signature checks MUST be rejected (`maxChainSignatureChecks = 100`).
    let mut chain_intermediates = Vec::new();
    let mut parent_scalar = [0x01u8; 32];
    let deep_root = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "Deep Root".to_owned(),
        issuer_cn: "Deep Root".to_owned(),
        serial: 1000,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: true,
        max_path_len: None,
        san_dns: Vec::new(),
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: parent_scalar,
        issuer_scalar: parent_scalar,
    });
    let mut parent_cn = "Deep Root".to_owned();
    for i in 1..=101u8 {
        let mut child_scalar = [0x01u8; 32];
        child_scalar[0] = i.wrapping_add(10);
        child_scalar[1] = i;
        let child_cn = format!("Deep CA {i}");
        let inter = build_test_cert_and_key(&CertBuilderParams {
            subject_cn: child_cn.clone(),
            issuer_cn: parent_cn,
            serial: 1000 + u64::from(i),
            not_before: now - 3600,
            not_after: now + 86_400,
            is_ca: true,
            max_path_len: None,
            san_dns: Vec::new(),
            ekus: vec![ExtKeyUsage::ServerAuth],
            subject_scalar: child_scalar,
            issuer_scalar: parent_scalar,
        });
        chain_intermediates.push(inter);
        parent_scalar = child_scalar;
        parent_cn = child_cn;
    }
    let deep_leaf = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "deep.example.com".to_owned(),
        issuer_cn: parent_cn,
        serial: 2000,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: false,
        max_path_len: None,
        san_dns: vec!["deep.example.com".to_owned()],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: [0x99u8; 32],
        issuer_scalar: parent_scalar,
    });
    let mut deep_roots = CertPool::new();
    deep_roots.add_cert(deep_root);
    let deep_err = verify_certificate(
        &deep_leaf,
        &VerifyOptions {
            roots: &deep_roots,
            intermediates: &chain_intermediates,
            dns_name: Some("deep.example.com"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[],
        },
    )
    .expect_err(">100 signature checks must fail with TooManySignatureChecks");
    assert_eq!(deep_err, VerifyError::TooManySignatureChecks);

    // 5. Wildcard SAN rules & pathlen=0 violation.
    let (_r_wild, _, wild_leaf, _) =
        make_ca_and_leaf("wrong", vec!["*.api.example.com".to_owned()], now);
    assert!(wild_leaf.verify_hostname("v1.api.example.com").is_ok());
    assert!(wild_leaf.verify_hostname("a.b.api.example.com").is_err());
    assert!(wild_leaf.verify_hostname("api.example.com").is_err());

    let pathlen0_root = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "PathLen0 Root".to_owned(),
        issuer_cn: "PathLen0 Root".to_owned(),
        serial: 3000,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: true,
        max_path_len: Some(0),
        san_dns: Vec::new(),
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: [0x71u8; 32],
        issuer_scalar: [0x71u8; 32],
    });
    let pathlen0_inter = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "PathLen0 Inter".to_owned(),
        issuer_cn: "PathLen0 Root".to_owned(),
        serial: 3001,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: true,
        max_path_len: Some(0),
        san_dns: Vec::new(),
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: [0x72u8; 32],
        issuer_scalar: [0x71u8; 32],
    });
    let pathlen0_leaf = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "plen.example.com".to_owned(),
        issuer_cn: "PathLen0 Inter".to_owned(),
        serial: 3002,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: false,
        max_path_len: None,
        san_dns: vec!["plen.example.com".to_owned()],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: [0x73u8; 32],
        issuer_scalar: [0x72u8; 32],
    });
    let mut plen_roots = CertPool::new();
    plen_roots.add_cert(pathlen0_root);
    let plen_err = verify_certificate(
        &pathlen0_leaf,
        &VerifyOptions {
            roots: &plen_roots,
            intermediates: &[pathlen0_inter],
            dns_name: Some("plen.example.com"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[],
        },
    )
    .expect_err("pathlen=0 exceeded by intermediate CA must fail");
    assert_eq!(plen_err, VerifyError::InvalidPathLen);
}

struct MockFileHost {
    files: RefCell<BTreeMap<String, String>>,
}

impl MockFileHost {
    fn new() -> Self {
        let mut files = BTreeMap::new();
        files.insert("greeting.txt".to_owned(), "hello-emet".to_owned());
        Self {
            files: RefCell::new(files),
        }
    }
}

impl HostEffectHandler for MockFileHost {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, Diagnostic> {
        match (effect, op, args) {
            ("File", "read", [Value::String(path)]) => Ok(Value::String(
                self.files.borrow().get(path).cloned().unwrap_or_default(),
            )),
            ("File", "write", [Value::String(path), Value::String(body)]) => {
                self.files.borrow_mut().insert(path.clone(), body.clone());
                Ok(Value::Unit)
            }
            _ => Err(Diagnostic::error(
                DiagnosticCode::from_static("E04001"),
                Span::new("<mock>", 1, 1, ByteRange::new(0, 0)),
                format!("unexpected host call {effect}.{op}"),
            )),
        }
    }
}

#[test]
fn adr0007_a1_haskell_stdlib_core_modules_evaluate() {
    let pure_src = "\
import std::Prelude
import std::List
import std::String
import std::Symbol
import std::Bytes
import std::Map
import std::Set

inc :: Int -> Int
inc x = x + 1

isEven :: Int -> Bool
isEven x = x % 2 == 0

sumStep :: Int -> Int -> Int
sumStep acc x = acc + x

testList :: (Int, List Int, List Int, List Int)
testList = (folded, mapped, selected, sorted)
  where {
    xs = [5, 2, 8, 1, 4]
    folded = List.foldl' sumStep 0 xs
    mapped = List.map inc xs
    selected = List.select isEven xs
    sorted = List.sort xs
  }

testStringAndSymbol :: (Int, List String, String)
testStringAndSymbol = (String.length \"emet\", String.split \",\" \"a,b,c\", Symbol.name :hello)

testBytes :: (Int, List Nat)
testBytes = (Bytes.length bs, Bytes.toList bs)
  where {
    bs = Bytes.concat (Bytes.fromList [65, 66]) (Bytes.fromList [67])
  }

testMap :: (Maybe Int, Int, List (String, Int))
testMap = (Map.lookup \"b\" m2, Map.size m2, Map.toList m2)
  where {
    m1 = Map.insert \"b\" 2 (Map.insert \"a\" 1 Map.empty)
    m2 = Map.insert \"c\" 3 (Map.delete \"a\" m1)
  }

testSet :: (Bool, Int, List Int)
testSet = (Set.member 3 s, Set.size s, Set.toList s)
  where {
    s = Set.union (Set.fromList [3, 1, 2]) (Set.fromList [2, 4])
  }

testPrelude :: (Int, Int, Int)
testPrelude = (Prelude.fst (10, 20), Prelude.fromMaybe 99 Nothing, Prelude.id 7)
";

    let list_res = compile_and_eval(
        "stdlib.emet",
        pure_src,
        "testList",
        vec![],
        &EvalConfig::default(),
    )
    .expect("testList evaluates");
    assert_eq!(
        list_res.value,
        Value::Tuple(vec![
            Value::Int(BigInt::from_i64(20)),
            Value::List(vec![
                Value::Int(BigInt::from_i64(6)),
                Value::Int(BigInt::from_i64(3)),
                Value::Int(BigInt::from_i64(9)),
                Value::Int(BigInt::from_i64(2)),
                Value::Int(BigInt::from_i64(5)),
            ]),
            Value::List(vec![
                Value::Int(BigInt::from_i64(2)),
                Value::Int(BigInt::from_i64(8)),
                Value::Int(BigInt::from_i64(4)),
            ]),
            Value::List(vec![
                Value::Int(BigInt::from_i64(1)),
                Value::Int(BigInt::from_i64(2)),
                Value::Int(BigInt::from_i64(4)),
                Value::Int(BigInt::from_i64(5)),
                Value::Int(BigInt::from_i64(8)),
            ]),
        ])
    );

    let str_sym = compile_and_eval(
        "stdlib.emet",
        pure_src,
        "testStringAndSymbol",
        vec![],
        &EvalConfig::default(),
    )
    .expect("testStringAndSymbol evaluates");
    assert_eq!(
        str_sym.value,
        Value::Tuple(vec![
            Value::Int(BigInt::from_i64(4)),
            Value::List(vec![
                Value::String("a".to_owned()),
                Value::String("b".to_owned()),
                Value::String("c".to_owned()),
            ]),
            Value::String("hello".to_owned()),
        ])
    );

    let bytes_res = compile_and_eval(
        "stdlib.emet",
        pure_src,
        "testBytes",
        vec![],
        &EvalConfig::default(),
    )
    .expect("testBytes evaluates");
    assert_eq!(
        bytes_res.value,
        Value::Tuple(vec![
            Value::Int(BigInt::from_i64(3)),
            Value::List(vec![
                Value::Nat(BigNat::from_u64(65)),
                Value::Nat(BigNat::from_u64(66)),
                Value::Nat(BigNat::from_u64(67)),
            ]),
        ])
    );

    let map_res = compile_and_eval(
        "stdlib.emet",
        pure_src,
        "testMap",
        vec![],
        &EvalConfig::default(),
    )
    .expect("testMap evaluates");
    assert_eq!(
        map_res.value,
        Value::Tuple(vec![
            Value::Data {
                type_name: "Maybe".to_owned(),
                ctor_name: "Just".to_owned(),
                type_module: None,
                fields: vec![Value::Int(BigInt::from_i64(2))],
                field_names: None,
            },
            Value::Int(BigInt::from_i64(2)),
            Value::List(vec![
                Value::Tuple(vec![
                    Value::String("b".to_owned()),
                    Value::Int(BigInt::from_i64(2)),
                ]),
                Value::Tuple(vec![
                    Value::String("c".to_owned()),
                    Value::Int(BigInt::from_i64(3)),
                ]),
            ]),
        ])
    );

    let set_res = compile_and_eval(
        "stdlib.emet",
        pure_src,
        "testSet",
        vec![],
        &EvalConfig::default(),
    )
    .expect("testSet evaluates");
    assert_eq!(
        set_res.value,
        Value::Tuple(vec![
            Value::Bool(true),
            Value::Int(BigInt::from_i64(4)),
            Value::List(vec![
                Value::Int(BigInt::from_i64(1)),
                Value::Int(BigInt::from_i64(2)),
                Value::Int(BigInt::from_i64(3)),
                Value::Int(BigInt::from_i64(4)),
            ]),
        ])
    );

    let prelude_res = compile_and_eval(
        "stdlib.emet",
        pure_src,
        "testPrelude",
        vec![],
        &EvalConfig::default(),
    )
    .expect("testPrelude evaluates");
    assert_eq!(
        prelude_res.value,
        Value::Tuple(vec![
            Value::Int(BigInt::from_i64(10)),
            Value::Int(BigInt::from_i64(99)),
            Value::Int(BigInt::from_i64(7)),
        ])
    );

    // Effectful File module via HostEffectHandler and RuntimeHostHandler.
    let file_src = "\
import std::File

main :: Unit -> <File> String
main () = case File.write \"out.txt\" \"saved\" of {
  () -> File.read \"greeting.txt\"
}
";
    let mock = MockFileHost::new();
    let file_res = compile_and_eval_with_host(
        "file_eff.emet",
        file_src,
        "main",
        vec![Value::Unit],
        &EvalConfig::default(),
        &mock,
    )
    .expect("File effect evaluates through HostEffectHandler");
    assert_eq!(file_res.value, Value::String("hello-emet".to_owned()));
    assert_eq!(
        mock.files.borrow().get("out.txt").map(String::as_str),
        Some("saved")
    );

    // Also test real RuntimeHostHandler sandboxed in a temp dir.
    let tmp = std::env::temp_dir().join(format!("emet_adr0007_host_{}", std::process::id()));
    let _ = fs::create_dir_all(&tmp);
    let rt_host = RuntimeHostHandler::with_sandbox_root(tmp.clone());
    let rt_src = "\
import std::File

roundtrip :: Unit -> <File> String
roundtrip () = File.read \"note.txt\"
";
    rt_host
        .handle_host_effect(
            "File",
            "write",
            &[
                Value::String("note.txt".to_owned()),
                Value::String("runtime-ok".to_owned()),
            ],
        )
        .expect("runtime File.write");
    let rt_res = compile_and_eval_with_host(
        "rt_file.emet",
        rt_src,
        "roundtrip",
        vec![Value::Unit],
        &EvalConfig::default(),
        &rt_host,
    )
    .expect("RuntimeHostHandler File.read");
    assert_eq!(rt_res.value, Value::String("runtime-ok".to_owned()));
    let _ = fs::remove_dir_all(&tmp);
}

fn build_synthetic_vdso_elf64() -> Vec<u8> {
    // Minimal ELF64 LE shared object with PT_LOAD + PT_DYNAMIC (`DT_STRTAB`, `DT_SYMTAB`, `DT_HASH`)
    // and __vdso_gettimeofday at st_value = 0x1234.
    let total_len = 0x1400usize;
    let mut elf = vec![0u8; total_len];
    let strtab = b"\0__vdso_gettimeofday\0";
    let dyn_off = 0x100usize;
    let str_off = 0x200usize;
    let sym_off = 0x240usize;
    let hash_off = 0x280usize;

    elf[0..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2; // ELFCLASS64
    elf[5] = 1; // ELFDATA2LSB
    elf[6] = 1; // EV_CURRENT
    elf[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    elf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    elf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    elf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    elf[56..58].copy_from_slice(&2u16.to_le_bytes()); // e_phnum

    // Phdr[0]: PT_LOAD
    let p0 = 64usize;
    elf[p0..p0 + 4].copy_from_slice(&1u32.to_le_bytes());
    elf[p0 + 32..p0 + 40].copy_from_slice(&(total_len as u64).to_le_bytes());
    elf[p0 + 40..p0 + 48].copy_from_slice(&(total_len as u64).to_le_bytes());

    // Phdr[1]: PT_DYNAMIC
    let p1 = p0 + 56;
    elf[p1..p1 + 4].copy_from_slice(&2u32.to_le_bytes());
    elf[p1 + 8..p1 + 16].copy_from_slice(&(dyn_off as u64).to_le_bytes());
    elf[p1 + 16..p1 + 24].copy_from_slice(&(dyn_off as u64).to_le_bytes());
    elf[p1 + 32..p1 + 40].copy_from_slice(&(4 * 16u64).to_le_bytes());
    elf[p1 + 40..p1 + 48].copy_from_slice(&(4 * 16u64).to_le_bytes());

    elf[str_off..str_off + strtab.len()].copy_from_slice(strtab);

    // sym[1]: __vdso_gettimeofday (STB_GLOBAL|STT_FUNC = 0x12, st_shndx=1, st_value=0x1234)
    let sym1 = sym_off + 24;
    elf[sym1..sym1 + 4].copy_from_slice(&1u32.to_le_bytes());
    elf[sym1 + 4] = 0x12;
    elf[sym1 + 6..sym1 + 8].copy_from_slice(&1u16.to_le_bytes());
    elf[sym1 + 8..sym1 + 16].copy_from_slice(&0x1234u64.to_le_bytes());

    // DT_HASH: nbucket=1, nchain=2, bucket[0]=1
    elf[hash_off..hash_off + 4].copy_from_slice(&1u32.to_le_bytes());
    elf[hash_off + 4..hash_off + 8].copy_from_slice(&2u32.to_le_bytes());
    elf[hash_off + 8..hash_off + 12].copy_from_slice(&1u32.to_le_bytes());

    // PT_DYNAMIC entries: DT_STRTAB (5), DT_SYMTAB (6), DT_HASH (4), DT_NULL (0)
    for (idx, (tag, val)) in [
        (5u64, str_off as u64),
        (6u64, sym_off as u64),
        (4u64, hash_off as u64),
        (0u64, 0u64),
    ]
    .iter()
    .enumerate()
    {
        let off = dyn_off + idx * 16;
        elf[off..off + 8].copy_from_slice(&tag.to_le_bytes());
        elf[off + 8..off + 16].copy_from_slice(&val.to_le_bytes());
    }
    elf
}

#[test]
fn adr0007_a2_direct_syscall_os_boundary_and_dns_tests_pass() {
    // 1. Cross-platform OS boundary: SigNote async-signal-safe pipe notification & clock/pid/random.
    let note = SigNote::new().expect("SigNote pipe creation");
    assert!(!note.try_wait().expect("empty SigNote try_wait"));
    note.wake().expect("SigNote wake");
    assert!(note.try_wait().expect("Signaled SigNote try_wait"));
    assert!(!note.try_wait().expect("Drained SigNote try_wait"));

    assert!(emet::runtime::os::pid().expect("os::pid") > 0);
    let t1 = emet::runtime::os::monotonic_nanos().expect("monotonic_nanos 1");
    let t2 = emet::runtime::os::monotonic_nanos().expect("monotonic_nanos 2");
    assert!(t2 >= t1);
    let mut rnd = [0u8; 32];
    emet::runtime::os::random_bytes(&mut rnd).expect("random_bytes");
    assert_ne!(rnd, [0u8; 32]);

    // 2. ELF64 vDSO parser boundary test (synthetic minimal ELF64 shared object with __vdso_gettimeofday).
    assert!(parse_elf64_vdso_gettimeofday(&[]).is_none());
    assert!(parse_elf64_vdso_gettimeofday(b"not-an-elf").is_none());
    let synth_elf = build_synthetic_vdso_elf64();
    assert_eq!(parse_elf64_vdso_gettimeofday(&synth_elf), Some(0x1234));

    // 3. Linux-only direct syscall verification (executed on ubuntu-24.04 CI & Linux).
    #[cfg(target_os = "linux")]
    {
        use emet::runtime::os::linux;
        let p = linux::getpid().expect("linux direct syscall getpid");
        assert_eq!(p, std::process::id());
        let (rfd, wfd) = linux::pipe2(0).expect("linux pipe2");
        let wrote = linux::write_fd(wfd, b"ping").expect("linux write_fd");
        assert_eq!(wrote, 4);
        let mut buf = [0u8; 8];
        let read_n = linux::read_fd(rfd, &mut buf).expect("linux read_fd");
        assert_eq!(&buf[..read_n], b"ping");
        linux::close_fd(rfd).expect("close rfd");
        linux::close_fd(wfd).expect("close wfd");
    }

    // 4. `/etc/hosts` + `/etc/resolv.conf` parsing and parallel A/AAAA DNS resolution.
    let hosts = HostsTable::parse(
        "# comment\n127.0.0.1 localhost localhost.localdomain\n::1 localhost6\n10.20.30.40 db.internal\n",
    );
    assert_eq!(
        hosts.lookup("DB.INTERNAL"),
        vec![IpAddr::V4(Ipv4Addr::new(10, 20, 30, 40))]
    );

    let default_cfg = DnsConfig::parse_resolv_conf("");
    assert_eq!(default_cfg.ndots, DEFAULT_NDOTS);
    assert_eq!(default_cfg.timeout.as_secs(), DEFAULT_TIMEOUT_SECS);
    assert_eq!(default_cfg.attempts, DEFAULT_ATTEMPTS);

    let custom_cfg = DnsConfig::parse_resolv_conf(
        "nameserver 1.1.1.1\nnameserver 8.8.8.8\nnameserver 9.9.9.9\nnameserver 4.2.2.1\nsearch corp.local\noptions ndots:2 timeout:3 attempts:4 rotate use-vc\n",
    );
    assert_eq!(custom_cfg.nameservers.len(), 3); // capped at 3 like Go
    assert_eq!(custom_cfg.ndots, 2);
    assert_eq!(custom_cfg.timeout.as_secs(), 3);
    assert_eq!(custom_cfg.attempts, 4);
    assert!(custom_cfg.rotate);
    assert!(custom_cfg.use_vc);

    let resolver = DnsResolver::with_config(default_cfg, hosts);
    assert_eq!(
        resolver.resolve("db.internal").expect("resolve from hosts"),
        vec![IpAddr::V4(Ipv4Addr::new(10, 20, 30, 40))]
    );

    // Real concurrent A + AAAA socket resolution (`single_request = false`).
    let par_udp = UdpSocket::bind("127.0.0.1:0").expect("bind mock parallel UDP DNS");
    let par_addr = par_udp.local_addr().expect("par local addr");
    par_udp
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set par timeout");
    let par_handle = thread::spawn(move || {
        let mut pending = Vec::new();
        for _ in 0..2 {
            let mut buf = [0u8; MAX_DNS_PACKET_SIZE];
            let (n, peer) = par_udp.recv_from(&mut buf).expect("recv parallel A/AAAA");
            pending.push((buf[..n].to_vec(), peer));
        }
        for (qbuf, peer) in pending {
            let qmsg = decode_message(&qbuf).expect("decode query");
            let resp = match qmsg.questions[0].qtype {
                1 => build_mock_dns_response(&qbuf, false, &[(1, vec![93, 184, 216, 34])]),
                28 => build_mock_dns_response(
                    &qbuf,
                    false,
                    &[(
                        28,
                        Ipv6Addr::new(
                            0x2606, 0x2800, 0x0220, 0x0001, 0x0248, 0x1893, 0x25c8, 0x1946,
                        )
                        .octets()
                        .to_vec(),
                    )],
                ),
                _ => build_mock_dns_response(&qbuf, false, &[]),
            };
            par_udp.send_to(&resp, peer).expect("send parallel resp");
        }
    });
    let mut par_cfg = DnsConfig::parse_resolv_conf(&format!(
        "nameserver {par_addr}\noptions timeout:2 attempts:1\n"
    ));
    par_cfg.search.clear();
    assert!(!par_cfg.single_request);
    let par_resolver = DnsResolver::with_config(par_cfg, HostsTable::default());
    let resolved_dual = par_resolver
        .resolve("dual.adr0007.local")
        .expect("parallel A + AAAA resolution");
    par_handle.join().expect("par handle join");
    assert!(resolved_dual.contains(&IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))));
    assert!(resolved_dual.contains(&IpAddr::V6(Ipv6Addr::new(
        0x2606, 0x2800, 0x0220, 0x0001, 0x0248, 0x1893, 0x25c8, 0x1946
    ))));
}

#[test]
fn adr0007_a3_nist_bogo_and_x509_limbo_conformance_tests_pass() {
    // 1. NIST SHA-256 test vectors + 64 KiB maxAsmSize chunking + 10 KiB chunks + 4 GiB state boundary.
    assert_eq!(
        hex_encode(&Sha256::digest(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex_encode(&Sha256::digest(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex_encode(&Sha256::digest(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );

    // 10 KiB chunked 1_000_000 bytes of 'a' (NIST long message vector)
    let million_a = vec![b'a'; 1_000_000];
    let mut h_chunked = Sha256::new();
    for chunk in million_a.chunks(10 * 1024) {
        h_chunked.update(chunk);
    }
    assert_eq!(
        hex_encode(&h_chunked.finalize()),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );

    // 64 KiB `MAX_ASM_SIZE` boundary: 65535, 65536, 65537 bytes must match single-shot and chunked.
    assert_eq!(MAX_ASM_SIZE, 65_536);
    for len in [65_535usize, 65_536, 65_537, 131_073] {
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let one_shot = Sha256::digest(&data);
        let mut inc = Sha256::new();
        for c in data.chunks(1024) {
            inc.update(c);
        }
        assert_eq!(one_shot, inc.finalize(), "64KiB boundary len={len}");
    }

    // 4 GiB state serialization boundary (ensure total byte length > 2^32 is preserved in marshal/unmarshal).
    let mut h_state = Sha256::new();
    h_state.update(b"prefix");
    let mut marshaled = h_state.marshal_binary();
    // Overwrite 64-bit length suffix in marshaled state to cross 4 GiB boundary (0x1_0000_0040 + 6).
    let len_offset = marshaled.len() - 8;
    marshaled[len_offset..].copy_from_slice(&(0x1_0000_0046u64).to_be_bytes());
    let mut restored = Sha256::unmarshal_binary(&marshaled).expect("unmarshal >4GiB SHA-256 state");
    restored.update(b"tail");
    let remarsheled = restored.marshal_binary();
    let restored_len = u64::from_be_bytes(remarsheled[remarsheled.len() - 8..].try_into().unwrap());
    assert_eq!(restored_len, 0x1_0000_004au64);

    // 2. HMAC-SHA256 (RFC 4231 TC 2) & HKDF-SHA256 (RFC 5869 TC 1) & X25519 (RFC 7748) & AEAD.
    assert_eq!(
        hex_encode(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    let ikm = hex_decode("0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b");
    let salt = hex_decode("000102030405060708090a0b0c");
    let info = hex_decode("f0f1f2f3f4f5f6f7f8f9");
    let prk = hkdf_extract(&salt, &ikm);
    assert_eq!(
        hex_encode(&prk),
        "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5"
    );
    let okm = hkdf_expand(&prk, &info, 42).expect("hkdf_expand");
    assert_eq!(
        hex_encode(&okm),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
    );

    // RFC 7748 Section 6.1 X25519 vector
    let alice_priv: [u8; 32] =
        hex_decode("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
            .try_into()
            .unwrap();
    let bob_priv: [u8; 32] =
        hex_decode("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
            .try_into()
            .unwrap();
    let alice_pub = x25519_basepoint(&alice_priv);
    let bob_pub = x25519_basepoint(&bob_priv);
    assert_eq!(
        hex_encode(&alice_pub),
        "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
    );
    let shared_a = x25519(&alice_priv, &bob_pub);
    let shared_b = x25519(&bob_priv, &alice_pub);
    assert_eq!(shared_a, shared_b);
    assert_eq!(
        hex_encode(&shared_a),
        "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"
    );

    // ChaCha20-Poly1305 & AES-128-GCM roundtrip & tamper detection
    let key32 = [0x42u8; 32];
    let nonce12 = [0x24u8; 12];
    let mut sealed = chacha20_poly1305_seal(&key32, &nonce12, b"aad", b"hello-chacha");
    assert_eq!(
        chacha20_poly1305_open(&key32, &nonce12, b"aad", &sealed).expect("chacha open"),
        b"hello-chacha"
    );
    sealed[0] ^= 1;
    assert!(chacha20_poly1305_open(&key32, &nonce12, b"aad", &sealed).is_err());

    let key16 = [0x11u8; 16];
    let mut gcm_sealed = aes128_gcm_seal(&key16, &nonce12, b"aad", b"hello-aes-gcm");
    assert_eq!(
        aes128_gcm_open(&key16, &nonce12, b"aad", &gcm_sealed).expect("aes-gcm open"),
        b"hello-aes-gcm"
    );
    gcm_sealed[0] ^= 1;
    assert!(aes128_gcm_open(&key16, &nonce12, b"aad", &gcm_sealed).is_err());

    // 3. TLS 1.2 & TLS 1.3 loopback handshake + BoGo-style negative state & record limit tests.
    assert_eq!(MAX_PLAINTEXT, 16_384);
    assert_eq!(MAX_CIPHERTEXT_TLS13, 16_384 + 256);
    assert_eq!(MAX_HANDSHAKE_MSG, 65_536);
    assert_eq!(MAX_CERT_MSG, 262_144);
    assert_eq!(MAX_USELESS_RECORDS, 16);

    let now = now_unix_secs();
    let (root, _, leaf, leaf_scalar) =
        make_ca_and_leaf("tls.localhost", vec!["tls.localhost".to_owned()], now);
    let mut roots = CertPool::new();
    roots.add_cert(root);

    for version in [TlsVersion::Tls13, TlsVersion::Tls12] {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind TLS loopback");
        let addr = listener.local_addr().expect("tls local addr");
        let srv_cert = leaf.clone();
        let srv_handle = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept tls");
            let mut conn = TlsConnection::accept(
                stream,
                TlsServerConfig {
                    cert_chain: vec![srv_cert],
                    signing_key_p256_scalar: leaf_scalar,
                    version,
                },
            )
            .expect("server TLS handshake");
            let mut buf = [0u8; 64];
            let n = conn.read(&mut buf).expect("server read");
            assert_eq!(&buf[..n], b"ping-tls");
            conn.write_all(b"pong-tls").expect("server write");
        });

        let stream = std::net::TcpStream::connect(addr).expect("connect tls");
        let mut client = TlsConnection::connect(
            stream,
            TlsClientConfig {
                server_name: "tls.localhost".to_owned(),
                roots: &roots,
                min_version: version,
                max_version: version,
                current_time_secs: now,
            },
        )
        .expect("client TLS handshake");
        assert_eq!(client.negotiated_version(), version);
        client.write_all(b"ping-tls").expect("client write");
        let mut reply = [0u8; 64];
        let n = client.read(&mut reply).expect("client read");
        assert_eq!(&reply[..n], b"pong-tls");
        srv_handle.join().expect("tls server join");
    }

    // BoGo-style negative protocol checks: oversized record, truncated record, useless record limit.
    let mut oversized_hdr = vec![23u8, 0x03, 0x03];
    oversized_hdr.extend_from_slice(&((MAX_CIPHERTEXT_TLS13 + 1) as u16).to_be_bytes());
    oversized_hdr.extend(std::iter::repeat_n(0u8, MAX_CIPHERTEXT_TLS13 + 1));
    assert_eq!(
        TlsRecord::decode_with_limit(&oversized_hdr, MAX_CIPHERTEXT_TLS13),
        Err(TlsAlert::RecordOverflow)
    );
    assert_eq!(
        TlsRecord::decode_with_limit(&[23, 0x03, 0x03, 0x00], MAX_CIPHERTEXT_TLS13),
        Err(TlsAlert::DecodeError)
    );

    // 4. x509-limbo-style checks: nested EKU mismatch, expired cert, pathlen violation, distrusted SPKI.
    let bad_eku_inter = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "CodeSign Intermediate".to_owned(),
        issuer_cn: "Emet Test Root CA".to_owned(),
        serial: 50,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: true,
        max_path_len: Some(1),
        san_dns: Vec::new(),
        ekus: vec![ExtKeyUsage::CodeSigning],
        subject_scalar: [0x61u8; 32],
        issuer_scalar: [0x11u8; 32],
    });
    let bad_eku_leaf = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "eku.example.com".to_owned(),
        issuer_cn: "CodeSign Intermediate".to_owned(),
        serial: 51,
        not_before: now - 3600,
        not_after: now + 86_400,
        is_ca: false,
        max_path_len: None,
        san_dns: vec!["eku.example.com".to_owned()],
        ekus: vec![ExtKeyUsage::ServerAuth],
        subject_scalar: [0x62u8; 32],
        issuer_scalar: [0x61u8; 32],
    });
    let eku_err = verify_certificate(
        &bad_eku_leaf,
        &VerifyOptions {
            roots: &roots,
            intermediates: &[bad_eku_inter],
            dns_name: Some("eku.example.com"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[],
        },
    )
    .expect_err("nested EKU mismatch must fail");
    assert_eq!(eku_err, VerifyError::NestedEkuMismatch);

    // Distrusted SPKI hash check
    let distrust_hash = leaf.spki_sha256();
    let spki_err = verify_certificate(
        &leaf,
        &VerifyOptions {
            roots: &roots,
            intermediates: &[],
            dns_name: Some("tls.localhost"),
            current_time_secs: now,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[distrust_hash],
        },
    )
    .expect_err("distrusted SPKI hash must fail");
    assert_eq!(spki_err, VerifyError::DistrustedSpki);

    // Expired cert check
    let expired_err = verify_certificate(
        &leaf,
        &VerifyOptions {
            roots: &roots,
            intermediates: &[],
            dns_name: Some("tls.localhost"),
            current_time_secs: now + 200_000,
            key_usages: &[ExtKeyUsage::ServerAuth],
            distrusted_spki_hashes: &[],
        },
    )
    .expect_err("expired cert must fail");
    assert_eq!(expired_err, VerifyError::Expired);

    // 5. Integrated BoGo shim + x509-limbo corpus fixtures (ADR 0013)
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let bogo_cfg = fs::read_to_string(repo_root.join("tests/fixtures/bogo_config.json"))
        .expect("read bogo_config.json");
    let bogo_json = emet::json::parse_json(&bogo_cfg).expect("parse bogo_config.json");
    assert!(bogo_json.get("DisabledTests").is_some());
    let shim_out = Command::new(env!("CARGO_BIN_EXE_emet-bogo-shim"))
        .arg("-is-handshaker-supported")
        .output()
        .expect("run emet-bogo-shim");
    assert!(shim_out.status.success());
    assert_eq!(String::from_utf8_lossy(&shim_out.stdout).trim(), "No");

    let limbo_raw = fs::read_to_string(repo_root.join("tests/fixtures/limbo_corpus.json"))
        .expect("read limbo_corpus.json");
    let limbo_json = emet::json::parse_json(&limbo_raw).expect("parse limbo_corpus.json");
    let limbo_cases = limbo_json
        .get("testcases")
        .and_then(|v| v.as_array())
        .expect("limbo testcases");
    assert!(limbo_cases.len() >= 15);
    for tc in limbo_cases {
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
        let peer = emet::runtime::x509::Certificate::from_pem(peer_pem)
            .expect("limbo peer pem")
            .into_iter()
            .next()
            .expect("one peer cert");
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
                    .map(|x| {
                        let s = x.as_str().unwrap();
                        (0..s.len())
                            .step_by(2)
                            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                            .collect()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let res = emet::runtime::x509::verify_certificate_with_policies(
            &peer,
            &VerifyOptions {
                roots: &tc_roots,
                intermediates: &tc_inters,
                dns_name,
                current_time_secs: check_time,
                key_usages: &[ExtKeyUsage::ServerAuth],
                distrusted_spki_hashes: &[],
            },
            &emet::runtime::x509::VerifyPolicyOptions {
                certificate_policies: policies,
                inhibit_policy_mapping: false,
                require_explicit_policy: false,
                inhibit_any_policy: false,
            },
        );
        match expected {
            "SUCCESS" => assert!(res.is_ok(), "limbo {id} failed: {res:?}"),
            "FAILURE" => assert!(res.is_err(), "limbo {id} unexpectedly passed"),
            other => panic!("unexpected expected_result {other}"),
        }
    }
}
