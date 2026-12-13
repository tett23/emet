use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::cbor::{DEFAULT_MAX_CBOR_DEPTH, encode_cbor, parse_cbor, parse_cbor_with_depth};
use emet::compiler::mcore_ir::{
    FrontendCoreModule, MAX_EXACT_INT_WORDS, MCORE_BIN_MAGIC, MCORE_IR_SCHEMA_VERSION_V2,
    MCORE_MAX_EXPR_DEPTH, parse_frontend_core_binary,
};
use emet::diagnostic::DiagnosticBag;
use emet::embed::lint_project;
use emet::ffi::{
    EmetBytes, emet_buffer_free, emet_call_cbor, emet_compile_cbor, emet_engine_free,
    emet_engine_new, emet_ide_query_cbor, emet_load_memory_project, emet_program_free,
};
use emet::fmt::format_source;
use emet::json::{
    DEFAULT_MAX_JSON_DEPTH, JsonValue, parse_json, parse_json_with_max_depth, render_json,
};
use emet::lsp::{LspServer, lsp_pos_to_utf8_offset, recover_parsed_prefix, utf8_offset_to_lsp_pos};
use emet::manifest::{find_manifest_root_with_provider, parse_toml};
use emet::numeric::parse_numeric_literal;
use emet::peg_json::{decode_peg_auto, decode_peg_cbor, decode_peg_json, peg_ast_to_module};
use emet::runtime::crypto::{
    aes128_gcm_open, chacha20_poly1305_open, ecdsa_p256_sha256_verify, ecdsa_p384_sha384_verify,
    ed25519_verify, parse_der_uint, rsa_pkcs1v15_sha256_verify, rsa_pss_sha256_verify,
};
use emet::runtime::dns::{DnsConfig, decode_message, read_name};
use emet::runtime::os::{
    checked_timespec_nanos, parse_elf64_vdso_gettimeofday, parse_elf64_vdso_symbol,
    validate_linux_openat_args,
};
use emet::runtime::tls::{
    ServerSigningKey, TlsClientConfig, TlsConnection, TlsRecord, TlsServerOptions, TlsVersion,
};
use emet::runtime::x509::{CertBuilderParams, CertPool, Certificate, build_test_cert_and_key};
use emet::syntax::{check_literal, parse_module, validate_source_bytes};
use emet::vfs::MemorySourceProvider;

const FUZZ_TARGETS: [(&str, Option<&str>); 12] = [
    ("syntax_fmt", Some("syntax.dict")),
    ("manifest_toml", Some("syntax.dict")),
    ("cbor_decode", Some("json_cbor.dict")),
    ("json_decode", Some("json_cbor.dict")),
    ("peg_payload", Some("json_cbor.dict")),
    ("mcor_decode", Some("mcor.dict")),
    ("lsp_protocol", Some("json_cbor.dict")),
    ("embed_cabi", Some("json_cbor.dict")),
    ("dns_decode", None),
    ("x509_der_pem", Some("tls_x509.dict")),
    ("tls_record", Some("tls_x509.dict")),
    ("crypto_and_os", None),
];

struct BoundedMemStream {
    incoming: Vec<u8>,
    pos: usize,
    outgoing: Vec<u8>,
}

impl BoundedMemStream {
    fn new(incoming: Vec<u8>) -> Self {
        Self {
            incoming,
            pos: 0,
            outgoing: Vec::new(),
        }
    }
}

impl Read for BoundedMemStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.incoming.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.incoming.len() - self.pos);
        buf[..n].copy_from_slice(&self.incoming[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Write for BoundedMemStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.outgoing.len() < 65_536 {
            let take = buf.len().min(65_536 - self.outgoing.len());
            self.outgoing.extend_from_slice(&buf[..take]);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("emet_adr0029_{label}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn exercise_all_boundaries(bytes: &[u8], text: &str) {
    // 1. syntax_fmt
    let mut bag = DiagnosticBag::new();
    let _ = validate_source_bytes("fuzz.emet", bytes, &mut bag);
    let mut parse_bag = DiagnosticBag::new();
    let _ = parse_module("fuzz.emet", text, &mut parse_bag);
    let _ = check_literal(text);
    let _ = parse_numeric_literal(text);
    let _ = format_source("fuzz.emet", text);

    // 2. manifest_toml
    let _ = parse_toml("emet.toml", text);
    let provider = MemorySourceProvider::new().with_file("emet.toml", text);
    let _ = find_manifest_root_with_provider(Path::new("sub/main.emet"), &provider);

    // 3. cbor_decode
    let _ = parse_cbor(bytes);
    let _ = parse_cbor_with_depth(bytes, DEFAULT_MAX_CBOR_DEPTH);

    // 4. json_decode
    let _ = parse_json(text);
    let _ = parse_json_with_max_depth(text, DEFAULT_MAX_JSON_DEPTH);

    // 5. peg_payload
    let _ = decode_peg_json(text);
    let _ = decode_peg_cbor(bytes);
    if let Ok(peg) = decode_peg_auto(bytes) {
        let mut peg_bag = DiagnosticBag::new();
        let _ = peg_ast_to_module("fuzz.emet", &peg, &mut peg_bag);
    }

    // 6. mcor_decode
    if let Ok(m) = parse_frontend_core_binary(bytes) {
        let _ = m.validate_expr_depth(MCORE_MAX_EXPR_DEPTH);
    }

    // 7. lsp_protocol
    let len = text.len();
    for off in [0, len / 2, len, len.saturating_add(7)] {
        let (line, col) = utf8_offset_to_lsp_pos(text, off);
        let back = lsp_pos_to_utf8_offset(text, line, col);
        assert!(back <= text.len());
    }
    let _ = recover_parsed_prefix("file:///fuzz.emet", text);
    if let Ok(msg) = parse_json(text) {
        let mut server = LspServer::new();
        let _ = server.handle_message(&msg);
    }

    // 8. embed_cabi
    let mut files = BTreeMap::new();
    files.insert("emet.toml".to_owned(), text.to_owned());
    files.insert("src/main.emet".to_owned(), text.to_owned());
    let _ = MemorySourceProvider::from_files(files.clone());
    let _ = lint_project(&files);

    // 9. dns_decode
    let _ = decode_message(bytes);
    let mut pos = 0usize;
    let _ = read_name(bytes, &mut pos);
    let _ = DnsConfig::parse_resolv_conf(text);

    // 10. x509_der_pem
    if let Ok(cert) = Certificate::from_der(bytes) {
        let _ = cert.verify_hostname("example.com");
    }
    let _ = Certificate::from_pem(text);
    let mut pool = CertPool::new();
    let _ = pool.add_pem(text);

    // 11. tls_record
    let _ = TlsRecord::decode_with_limit(bytes, 20_000);
    let empty_pool = CertPool::new();
    let _ = TlsConnection::connect(
        BoundedMemStream::new(bytes.to_vec()),
        TlsClientConfig {
            server_name: "example.com".to_owned(),
            roots: &empty_pool,
            min_version: TlsVersion::Tls12,
            max_version: TlsVersion::Tls13,
            current_time_secs: 1_700_000_000,
        },
    );
    let scalar = [7u8; 32];
    let server_cert = build_test_cert_and_key(&CertBuilderParams {
        subject_cn: "example.com".to_owned(),
        issuer_cn: "example.com".to_owned(),
        serial: 1,
        not_before: 1_600_000_000,
        not_after: 1_900_000_000,
        is_ca: false,
        max_path_len: None,
        san_dns: vec!["example.com".to_owned()],
        ekus: vec![],
        subject_scalar: scalar,
        issuer_scalar: scalar,
    });
    let _ = TlsConnection::accept_with_options(
        BoundedMemStream::new(bytes.to_vec()),
        TlsServerOptions {
            cert_chain: vec![server_cert],
            signing_key: ServerSigningKey::EcP256(scalar),
            min_version: TlsVersion::Tls12,
            max_version: TlsVersion::Tls13,
        },
    );

    // 12. crypto_and_os
    let _ = parse_der_uint(bytes);
    let key32 = [0x11u8; 32];
    let key16 = [0x22u8; 16];
    let nonce12 = [0x33u8; 12];
    let _ = chacha20_poly1305_open(&key32, &nonce12, b"aad", bytes);
    let _ = aes128_gcm_open(&key16, &nonce12, b"aad", bytes);
    let _ = ecdsa_p256_sha256_verify(bytes, b"msg", bytes);
    let _ = ecdsa_p384_sha384_verify(bytes, b"msg", bytes);
    let _ = ed25519_verify(&key32, b"msg", bytes);
    let _ = rsa_pkcs1v15_sha256_verify(bytes, &[0x01, 0x00, 0x01], b"msg", bytes);
    let _ = rsa_pss_sha256_verify(bytes, &[0x01, 0x00, 0x01], b"msg", bytes);
    let _ = parse_elf64_vdso_gettimeofday(bytes);
    let _ = parse_elf64_vdso_symbol(bytes, "__vdso_gettimeofday", Some("LINUX_2.6"));
    let _ = validate_linux_openat_args(bytes);
    let _ = checked_timespec_nanos(i64::MAX, 0);
}

#[test]
fn adr0029_i1_all_fuzz_targets_survive_empty_boundary_and_max_len_inputs() {
    // Verify all 12 fuzz target files exist.
    for (target, _) in FUZZ_TARGETS {
        let path = repo_root()
            .join("fuzz/fuzz_targets")
            .join(format!("{target}.rs"));
        assert!(path.is_file(), "missing fuzz target {}", path.display());
    }

    // Empty input
    exercise_all_boundaries(&[], "");

    // Invalid UTF-8 bytes
    let invalid_utf8 = [0xffu8, 0xfe, 0x80, 0xc0, 0xaf, 0x00, 0x30, 0x82];
    let lossy = String::from_utf8_lossy(&invalid_utf8).into_owned();
    exercise_all_boundaries(&invalid_utf8, &lossy);

    // 20000-byte boundary
    let max_bytes = vec![0x41u8; 20_000];
    let max_text = "A".repeat(20_000);
    exercise_all_boundaries(&max_bytes, &max_text);

    // Depth limits exceeded:
    // JSON depth 257 > 256
    let deep_json = format!("{}0{}", "[".repeat(257), "]".repeat(257));
    assert!(parse_json(&deep_json).is_err());

    // CBOR depth 257 > 256
    let mut deep_cbor = vec![0x81u8; 257];
    deep_cbor.push(0xf6);
    assert!(parse_cbor(&deep_cbor).is_err());

    // Syntax depth 257 > 256
    let deep_syntax = format!(
        "pub main :: Int\nmain = {}1{}\n",
        "(".repeat(257),
        ")".repeat(257)
    );
    let mut syn_bag = DiagnosticBag::new();
    let _ = parse_module("deep.emet", &deep_syntax, &mut syn_bag);
    assert!(syn_bag.has_errors(false));

    // TOML depth 129 > 128
    let deep_toml = format!("a = {}1{}\n", "[".repeat(129), "]".repeat(129));
    assert!(parse_toml("emet.toml", &deep_toml).is_err());

    // MCOR depth 4097 > MCORE_MAX_EXPR_DEPTH and malformed exact-int words > MAX_EXACT_INT_WORDS
    assert_eq!(MCORE_MAX_EXPR_DEPTH, 4096);
    assert_eq!(MAX_EXACT_INT_WORDS, 64);
    let mut fake_mcor = Vec::new();
    fake_mcor.extend_from_slice(MCORE_BIN_MAGIC);
    fake_mcor.extend_from_slice(&MCORE_IR_SCHEMA_VERSION_V2.to_le_bytes());
    fake_mcor.extend_from_slice(&0xffffu16.to_le_bytes());
    fake_mcor.extend_from_slice(&[0xffu8; 32]);
    assert!(parse_frontend_core_binary(&fake_mcor).is_err());
    let empty_mod = FrontendCoreModule::from_binary_bytes(&fake_mcor);
    assert!(empty_mod.is_err());

    // DNS pointer loop
    let dns_loop = [
        0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc0, 0x0c, 0x00,
        0x01, 0x00, 0x01,
    ];
    assert!(decode_message(&dns_loop).is_err());

    // LSP position monotonicity across multi-byte UTF-8 and CRLF
    let utf8_sample = "a\r\nb😀c\nd";
    let mut prev_back = 0usize;
    for off in 0..=utf8_sample.len() {
        let (line, col) = utf8_offset_to_lsp_pos(utf8_sample, off);
        let back = lsp_pos_to_utf8_offset(utf8_sample, line, col);
        assert!(back <= utf8_sample.len());
        assert!(
            back >= prev_back || utf8_sample.as_bytes().get(off.saturating_sub(1)) == Some(&b'\r')
        );
        prev_back = back;
    }

    // Regression (minimized fuzz crash [34, 92, 245] -> "\"\\\u{fffd}"):
    // invalid multi-byte escape in JSON string must return Err without panicking in err_at.
    let minimized_crash = String::from_utf8_lossy(&[34, 92, 245]).into_owned();
    assert!(parse_json(&minimized_crash).is_err());
    assert!(parse_json("\"\\é").is_err());
    assert!(parse_json("\"\\u\u{fffd}").is_err());

    // Regression (CI manifest_toml fuzz crash `Ilxc//9g//9cdQcR////MA==`):
    // invalid multi-byte unicode/escape in TOML strings must return Err without panicking.
    let toml_crash = String::from_utf8_lossy(&[
        34, 92, 92, 255, 255, 96, 255, 255, 92, 117, 7, 17, 255, 255, 255, 48,
    ])
    .into_owned();
    assert!(parse_toml("emet.toml", &toml_crash).is_err());
    assert!(parse_toml("emet.toml", "k = \"\\u\u{fffd}0\"").is_err());
    assert!(parse_toml("emet.toml", "k = \"\\U\u{fffd}0\"").is_err());
    assert!(parse_toml("emet.toml", "k = [\"\\u\u{fffd}0\", 1]").is_err());
    assert!(parse_toml("emet.toml", "k = [\"\\\u{fffd}\", 1]").is_err());
}

#[test]
fn adr0029_i2_fmt_cbor_json_roundtrip_and_cabi_no_panic_code() {
    // Ensure fuzz targets include invariant assertions.
    for (target, needle) in [
        ("syntax_fmt", "format_source"),
        ("cbor_decode", "encode_cbor"),
        ("json_decode", "render_json"),
        ("embed_cabi", "emet_compile_cbor"),
    ] {
        let src = fs::read_to_string(
            repo_root()
                .join("fuzz/fuzz_targets")
                .join(format!("{target}.rs")),
        )
        .expect("read fuzz target");
        assert!(src.contains(needle), "{target}.rs missing {needle}");
    }

    // format_source idempotence + parse_module check
    let samples = [
        "pub main :: Int\nmain = 1 + 2\n",
        "import M ()\npub f :: Int -> Int\nf x = case x of {\n  0 -> 1\n  _ -> x\n}\n",
    ];
    for src in samples {
        let formatted = format_source("app.emet", src).expect("format_source");
        let reformatted = format_source("app.emet", &formatted).expect("re-format");
        assert_eq!(formatted, reformatted);
        let mut bag = DiagnosticBag::new();
        assert!(parse_module("app.emet", &formatted, &mut bag).is_some());
        assert!(!bag.has_errors(false));
    }

    // CBOR roundtrip
    let cbor_val = JsonValue::Object(vec![
        (
            "k".to_owned(),
            JsonValue::Array(vec![
                JsonValue::Number("42".to_owned()),
                JsonValue::Bool(true),
                JsonValue::Null,
            ]),
        ),
        ("neg".to_owned(), JsonValue::Number("-7".to_owned())),
    ]);
    let encoded_cbor = encode_cbor(&cbor_val).expect("encode_cbor");
    let decoded_cbor = parse_cbor(&encoded_cbor).expect("parse_cbor");
    let reencoded_cbor = encode_cbor(&decoded_cbor).expect("re-encode_cbor");
    assert_eq!(parse_cbor(&reencoded_cbor), Ok(decoded_cbor));

    // JSON roundtrip
    let json_text = r#"{"a":[1,-2,true,false,null,"hi\n"],"b":{}}"#;
    let parsed_json = parse_json(json_text).expect("parse_json");
    let rendered = render_json(&parsed_json);
    assert_eq!(parse_json(&rendered), Ok(parsed_json));

    // C ABI never returns -1 and cleans up all handles/buffers
    let files_entries = vec![
        (
            "emet.toml".to_owned(),
            JsonValue::String("[package]\nname = \"fuzz_cabi\"\nversion = \"0.1.0\"\n".to_owned()),
        ),
        (
            "src/main.emet".to_owned(),
            JsonValue::String("pub add :: Int -> Int -> Int\nadd x y = x + y\n".to_owned()),
        ),
    ];
    let files_cbor = encode_cbor(&JsonValue::Object(vec![
        ("files".to_owned(), JsonValue::Object(files_entries)),
        (
            "config".to_owned(),
            JsonValue::Object(vec![
                (
                    "step_limit".to_owned(),
                    JsonValue::Number("10000".to_owned()),
                ),
                (
                    "max_return_spread".to_owned(),
                    JsonValue::Number("4096".to_owned()),
                ),
            ]),
        ),
    ]))
    .expect("encode files cbor");

    let call_req = encode_cbor(&JsonValue::Object(vec![
        ("fn".to_owned(), JsonValue::String("add".to_owned())),
        (
            "args".to_owned(),
            JsonValue::Array(vec![
                JsonValue::Number("2".to_owned()),
                JsonValue::Number("3".to_owned()),
            ]),
        ),
    ]))
    .expect("encode call req");

    let compile_req = encode_cbor(&JsonValue::Object(vec![
        (
            "target".to_owned(),
            JsonValue::String("wasm32-unknown-unknown".to_owned()),
        ),
        ("emit".to_owned(), JsonValue::String("staticlib".to_owned())),
        (
            "step_limit".to_owned(),
            JsonValue::Number("10000".to_owned()),
        ),
    ]))
    .expect("encode compile req");

    let ide_req = encode_cbor(&JsonValue::Object(vec![
        ("kind".to_owned(), JsonValue::String("format".to_owned())),
        (
            "file".to_owned(),
            JsonValue::String("src/main.emet".to_owned()),
        ),
        (
            "source".to_owned(),
            JsonValue::String("pub main :: Int\nmain = 1\n".to_owned()),
        ),
    ]))
    .expect("encode ide req");

    unsafe {
        let eng = emet_engine_new();
        assert!(!eng.is_null());

        let mut bad_prog = std::ptr::null_mut();
        let mut bad_diag = EmetBytes::empty();
        let bad_payload = [0xffu8, 0x00, 0x1a];
        let rc_bad_load = emet_load_memory_project(
            eng,
            bad_payload.as_ptr(),
            bad_payload.len(),
            &mut bad_prog,
            &mut bad_diag,
        );
        assert_ne!(rc_bad_load, -1);
        emet_buffer_free(bad_diag);
        emet_program_free(bad_prog);

        let mut prog = std::ptr::null_mut();
        let mut diag = EmetBytes::empty();
        let rc_load = emet_load_memory_project(
            eng,
            files_cbor.as_ptr(),
            files_cbor.len(),
            &mut prog,
            &mut diag,
        );
        assert_eq!(rc_load, 0);
        emet_buffer_free(diag);

        for raw in [call_req.as_slice(), bad_payload.as_slice()] {
            let mut resp = EmetBytes::empty();
            let rc = emet_call_cbor(prog, raw.as_ptr(), raw.len(), &mut resp);
            assert_ne!(rc, -1);
            emet_buffer_free(resp);
        }
        for raw in [compile_req.as_slice(), bad_payload.as_slice()] {
            let mut art = EmetBytes::empty();
            let mut resp = EmetBytes::empty();
            let rc = emet_compile_cbor(prog, raw.as_ptr(), raw.len(), &mut art, &mut resp);
            assert_ne!(rc, -1);
            emet_buffer_free(art);
            emet_buffer_free(resp);
        }
        for raw in [ide_req.as_slice(), bad_payload.as_slice()] {
            let mut resp = EmetBytes::empty();
            let rc = emet_ide_query_cbor(eng, raw.as_ptr(), raw.len(), &mut resp);
            assert_ne!(rc, -1);
            emet_buffer_free(resp);
        }

        emet_program_free(prog);
        emet_engine_free(eng);
    }
}

#[test]
fn adr0029_i3_fuzz_workspace_isolated_from_root_cargo_and_musl() {
    let root = repo_root();
    let root_cargo = fs::read_to_string(root.join("Cargo.toml")).expect("read root Cargo.toml");
    assert!(!root_cargo.contains("[workspace]"));
    assert!(!root_cargo.contains("libfuzzer-sys"));

    let root_lock = fs::read_to_string(root.join("Cargo.lock")).expect("read root Cargo.lock");
    for line in root_lock.lines() {
        if let Some(pkg) = line.strip_prefix("name = \"") {
            let name = pkg.trim_end_matches('"');
            assert!(
                name == "emet" || name == "mimoid",
                "unexpected package in root Cargo.lock: {name}"
            );
        }
    }

    let fuzz_cargo =
        fs::read_to_string(root.join("fuzz/Cargo.toml")).expect("read fuzz/Cargo.toml");
    assert!(fuzz_cargo.contains("[workspace]"));
    assert!(fuzz_cargo.contains("members = [\".\"]"));
    assert!(fuzz_cargo.contains("[package.metadata]"));
    assert!(fuzz_cargo.contains("cargo-fuzz = true"));
    assert!(fuzz_cargo.contains("edition = \"2024\""));
    assert!(fuzz_cargo.contains("libfuzzer-sys = \"0.4.13\""));
    assert!(fuzz_cargo.contains("emet = { path = \"..\" }"));
    assert!(!fuzz_cargo.contains("arbitrary"));

    let deps_block = fuzz_cargo
        .split("[dependencies]")
        .nth(1)
        .and_then(|s| s.split("\n[").next())
        .expect("fuzz [dependencies]");
    let dep_keys: Vec<&str> = deps_block
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split('=').next().unwrap_or("").trim())
        .collect();
    assert_eq!(dep_keys, vec!["libfuzzer-sys", "emet"]);

    let fuzz_lock = fs::read_to_string(root.join("fuzz/Cargo.lock")).expect("read fuzz/Cargo.lock");
    assert!(fuzz_lock.contains("name = \"libfuzzer-sys\""));
    assert!(fuzz_lock.contains("name = \"emet\""));

    let gitignore = fs::read_to_string(root.join("fuzz/.gitignore")).expect("read fuzz/.gitignore");
    for entry in ["target/", "corpus/", "artifacts/"] {
        assert!(
            gitignore.lines().any(|l| l.trim() == entry),
            "missing {entry} in fuzz/.gitignore"
        );
    }
}

#[test]
fn adr0029_i4_fuzz_run_sh_validates_args_seeds_dict_and_limits() {
    let run_sh = repo_root().join("fuzz/run.sh");
    let meta = fs::metadata(&run_sh).expect("stat fuzz/run.sh");
    assert!(
        meta.permissions().mode() & 0o111 != 0,
        "fuzz/run.sh must be executable"
    );

    let script_text = fs::read_to_string(&run_sh).expect("read fuzz/run.sh");
    assert!(script_text.starts_with("#!/bin/sh\n"));
    for flag in [
        "-max_total_time=$seconds",
        "-max_len=20000",
        "-timeout=10",
        "-rss_limit_mb=2048",
        "-malloc_limit_mb=256",
    ] {
        assert!(script_text.contains(flag), "fuzz/run.sh missing {flag}");
    }

    // Rejection cases against real fuzz/run.sh
    for bad_args in [
        vec![],
        vec!["--unknown", "cbor_decode", "1"],
        vec!["invalid", "1"],
        vec!["../cbor_decode", "1"],
        vec!["a/b", "1"],
        vec!["cbor_decode", "0"],
        vec!["cbor_decode", "-1"],
        vec!["cbor_decode", "abc"],
        vec!["cbor_decode", "1", "extra"],
    ] {
        let out = Command::new("sh")
            .arg(&run_sh)
            .args(&bad_args)
            .output()
            .expect("run fuzz/run.sh");
        assert!(
            !out.status.success(),
            "fuzz/run.sh unexpectedly succeeded for {bad_args:?}"
        );
    }

    // Test isolated temp copy of fuzz/ with a stub cargo to verify corpus order, dicts, and empty --seeds rejection.
    let tmp = unique_temp_dir("run_sh");
    let fake_bin = tmp.join("bin");
    let fake_fuzz = tmp.join("fuzz");
    fs::create_dir_all(&fake_bin).expect("mkdir bin");
    fs::create_dir_all(fake_fuzz.join("dict")).expect("mkdir dict");
    fs::create_dir_all(fake_fuzz.join("seeds/cbor_decode")).expect("mkdir seeds");
    fs::copy(&run_sh, fake_fuzz.join("run.sh")).expect("copy run.sh");
    fs::write(fake_fuzz.join("nightly.txt"), "nightly-2026-11-01\n").expect("write nightly");
    for dict_name in [
        "syntax.dict",
        "json_cbor.dict",
        "mcor.dict",
        "tls_x509.dict",
    ] {
        fs::write(fake_fuzz.join("dict").join(dict_name), "\"test\"\n").expect("write dict");
    }

    let cargo_stub = fake_bin.join("cargo");
    fs::write(&cargo_stub, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").expect("write stub cargo");
    fs::set_permissions(&cargo_stub, fs::Permissions::from_mode(0o755)).expect("chmod stub cargo");
    let path_env = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // Empty seeds directory must fail under --seeds
    let empty_seeds_out = Command::new("sh")
        .arg(fake_fuzz.join("run.sh"))
        .args(["--seeds", "cbor_decode", "1"])
        .env("PATH", &path_env)
        .output()
        .expect("run empty seeds");
    assert!(
        !empty_seeds_out.status.success(),
        "--seeds with empty seed dir must fail"
    );

    // Non-empty seeds dir succeeds and passes corpus/<target> first, seeds/<target> second, dict after --
    fs::write(fake_fuzz.join("seeds/cbor_decode/s1.bin"), b"\xf6").expect("write seed");
    let ok_seeds_out = Command::new("sh")
        .arg(fake_fuzz.join("run.sh"))
        .args(["--seeds", "cbor_decode", "30"])
        .env("PATH", &path_env)
        .output()
        .expect("run valid seeds");
    assert!(
        ok_seeds_out.status.success(),
        "valid --seeds failed: {}",
        String::from_utf8_lossy(&ok_seeds_out.stderr)
    );
    let args_lines: Vec<String> = String::from_utf8_lossy(&ok_seeds_out.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        args_lines,
        vec![
            "+nightly-2026-11-01",
            "fuzz",
            "run",
            "cbor_decode",
            "corpus/cbor_decode",
            "seeds/cbor_decode",
            "--",
            "-dict=dict/json_cbor.dict",
            "-max_total_time=30",
            "-max_len=20000",
            "-timeout=10",
            "-rss_limit_mb=2048",
            "-malloc_limit_mb=256",
        ]
    );
    assert!(fake_fuzz.join("corpus/cbor_decode").is_dir());

    // Target without dict (`dns_decode`, `crypto_and_os`) omits -dict=
    for no_dict_target in ["dns_decode", "crypto_and_os"] {
        let out = Command::new("sh")
            .arg(fake_fuzz.join("run.sh"))
            .args([no_dict_target, "15"])
            .env("PATH", &path_env)
            .output()
            .expect("run no dict target");
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("-dict="),
            "{no_dict_target} must not use dict"
        );
        assert!(stdout.contains("-max_total_time=15"));
    }

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn adr0029_a1_all_twelve_fuzz_targets_registered_with_dict_and_seeds() {
    let root = repo_root();
    let nightly = fs::read_to_string(root.join("fuzz/nightly.txt")).expect("read fuzz/nightly.txt");
    assert_eq!(nightly.trim(), "nightly-2026-11-01");

    let fuzz_cargo =
        fs::read_to_string(root.join("fuzz/Cargo.toml")).expect("read fuzz/Cargo.toml");
    assert!(
        root.join("fuzz/src/lib.rs").is_file(),
        "missing fuzz/src/lib.rs"
    );

    for dict_name in [
        "syntax.dict",
        "json_cbor.dict",
        "mcor.dict",
        "tls_x509.dict",
    ] {
        let dict_path = root.join("fuzz/dict").join(dict_name);
        let content = fs::read_to_string(&dict_path)
            .unwrap_or_else(|e| panic!("missing {}: {e}", dict_path.display()));
        assert!(
            !content.trim().is_empty(),
            "{} must be non-empty",
            dict_path.display()
        );
    }

    let bin_blocks: Vec<&str> = fuzz_cargo.split("[[bin]]").skip(1).collect();
    assert_eq!(
        bin_blocks.len(),
        12,
        "fuzz/Cargo.toml must register exactly 12 [[bin]] targets"
    );

    for (target, expected_dict) in FUZZ_TARGETS {
        let block = bin_blocks
            .iter()
            .find(|b| b.contains(&format!("name = \"{target}\"")))
            .unwrap_or_else(|| panic!("missing [[bin]] for {target}"));
        assert!(block.contains(&format!("path = \"fuzz_targets/{target}.rs\"")));
        assert!(block.contains("test = false"));
        assert!(block.contains("doc = false"));
        assert!(block.contains("bench = false"));

        let target_src = root.join("fuzz/fuzz_targets").join(format!("{target}.rs"));
        assert!(target_src.is_file(), "missing {}", target_src.display());

        if let Some(dict_file) = expected_dict {
            assert!(root.join("fuzz/dict").join(dict_file).is_file());
        }

        let seed_dir = root.join("fuzz/seeds").join(target);
        assert!(seed_dir.is_dir(), "missing seed dir {}", seed_dir.display());
        let non_empty_seeds = fs::read_dir(&seed_dir)
            .expect("read seed dir")
            .filter_map(Result::ok)
            .filter(|e| {
                e.metadata()
                    .map(|m| m.is_file() && m.len() > 0)
                    .unwrap_or(false)
            })
            .count();
        assert!(
            non_empty_seeds >= 1,
            "seed dir {} must contain at least one non-empty seed file",
            seed_dir.display()
        );
    }
}

fn assert_all_uses_pinned_to_sha(workflow_path: &Path) {
    let text = fs::read_to_string(workflow_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", workflow_path.display()));
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("uses:")
            .or_else(|| trimmed.strip_prefix("- uses:"))
        {
            let spec = rest.split('#').next().unwrap_or("").trim();
            let sha = spec.split('@').nth(1).unwrap_or("");
            assert!(
                sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "{}:{}: action `{spec}` must be pinned to 40-char SHA",
                workflow_path.display(),
                idx + 1
            );
        }
    }
}

#[test]
fn adr0029_a2_ci_and_scheduled_fuzz_workflows_pinned_and_classified() {
    let root = repo_root();
    let ci_path = root.join(".github/workflows/ci.yml");
    let sched_path = root.join(".github/workflows/fuzz-scheduled.yml");

    assert_all_uses_pinned_to_sha(&ci_path);
    assert_all_uses_pinned_to_sha(&sched_path);

    let ci_text = fs::read_to_string(&ci_path).expect("read ci.yml");
    assert!(ci_text.contains("\n  fuzz:\n"));
    assert!(ci_text.contains("needs: classify"));
    assert!(ci_text.contains("needs.classify.outputs.docs_only != 'true'"));
    assert!(ci_text.contains("fail-fast: false"));
    assert!(ci_text.contains("cargo-fuzz --version 0.13.2 --locked"));
    assert!(ci_text.contains("sh scripts/ci/fuzz-smoke-pair.sh"));
    for slot in ["first", "second"] {
        assert!(ci_text.contains(&format!("fuzz-artifacts-${{{{ matrix.{slot} }}}}")));
        assert!(ci_text.contains(&format!("fuzz/artifacts/${{{{ matrix.{slot} }}}}")));
    }
    assert!(ci_text.contains("if-no-files-found: ignore"));

    let sched_text = fs::read_to_string(&sched_path).expect("read fuzz-scheduled.yml");
    assert!(sched_text.contains("23 3 * * 1,4"));
    assert!(sched_text.contains("workflow_dispatch:"));
    assert!(sched_text.contains("contents: read"));
    assert!(sched_text.contains("timeout-minutes: 60"));
    assert!(sched_text.contains("fail-fast: false"));
    assert!(sched_text.contains("actions/cache/restore@"));
    assert!(sched_text.contains("actions/cache/save@"));
    assert!(sched_text.contains("fuzz-corpus-${{ matrix.target }}-"));
    assert!(sched_text.contains("sh fuzz/run.sh --seeds ${{ matrix.target }} 600"));
    assert!(sched_text.contains("if: always()"));
    assert!(sched_text.contains("if: failure()"));

    for (target, _) in FUZZ_TARGETS {
        assert!(ci_text.contains(target), "ci.yml missing target {target}");
        assert!(
            sched_text.contains(target),
            "fuzz-scheduled.yml missing target {target}"
        );
    }

    // Verify classify-changes.sh classifies fuzz/ changes as docs_only=false
    let tmp = unique_temp_dir("classify");
    let init_git = |args: &[&str]| {
        let st = Command::new("git")
            .current_dir(&tmp)
            .args(args)
            .status()
            .expect("git");
        assert!(st.success(), "git {args:?} failed");
    };
    init_git(&["init", "-q", "-b", "main"]);
    init_git(&["config", "user.name", "test"]);
    init_git(&["config", "user.email", "test@example.com"]);
    init_git(&["config", "commit.gpgsign", "false"]);
    init_git(&["config", "core.hooksPath", "/dev/null"]);
    fs::write(tmp.join("README.md"), "# emet\n").expect("write README");
    init_git(&["add", "-A"]);
    init_git(&["commit", "-qm", "init"]);

    fs::create_dir_all(tmp.join("fuzz")).expect("mkdir fuzz");
    fs::write(tmp.join("fuzz/nightly.txt"), "nightly-2026-11-01\n").expect("write fuzz file");
    init_git(&["add", "-A"]);
    init_git(&["commit", "-qm", "fuzz change"]);

    let classify = Command::new(root.join("scripts/ci/classify-changes.sh"))
        .current_dir(&tmp)
        .args(["HEAD^", "HEAD"])
        .output()
        .expect("run classify-changes.sh");
    assert!(classify.status.success());
    assert_eq!(
        String::from_utf8_lossy(&classify.stdout).trim(),
        "docs_only=false"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn adr0029_a3_docs_specs_readme_roadmap_and_musl_synced() {
    let root = repo_root();
    let adr = fs::read_to_string(root.join("docs/adr/0029-untrusted-input-fuzzing-and-ci.md"))
        .expect("read ADR 0029");
    let status = adr.lines().nth(2).expect("ADR 0029 status");
    assert!(status.starts_with("Status: superseded ["));
    assert!(status.contains("docs/adr/0055-share-pr-fuzz-builds.md"));
    assert!(status.contains(r#""kind":"replace""#));

    let specs =
        fs::read_to_string(root.join("docs/specifications.md")).expect("read specifications.md");
    let adr_entry = specs
        .lines()
        .find(|line| line.starts_with("- [ADR 0029:"))
        .expect("specifications list ADR 0029");
    assert!(adr_entry.contains("`superseded`"));
    assert!(adr_entry.contains("adr/0055-share-pr-fuzz-builds.md"));
    assert!(specs.contains("fuzz/"));
    assert!(specs.contains("fuzz-scheduled.yml"));

    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("read roadmap.md");
    assert!(!roadmap.contains("0029-untrusted-input-fuzzing-and-ci.md"));
    assert!(!roadmap.contains("検証と品質保証"));

    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    assert!(readme.contains("fuzz/"));
    assert!(readme.contains("fuzz-scheduled.yml"));

    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    assert!(readme_ja.contains("fuzz/"));
    assert!(readme_ja.contains("fuzz-scheduled.yml"));
}
