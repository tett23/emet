use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

use emet::cbor::{encode_cbor, parse_cbor};
use emet::ffi::{
    EmetBytes, EmetEngine, EmetProgram, emet_buffer_free, emet_call_cbor, emet_engine_free,
    emet_engine_new, emet_ide_query_cbor, emet_load_memory_project, emet_program_free,
};
use emet::json::JsonValue;

static WINDOWS_CARGO_LOCK: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"))
}

fn installed_rustup_targets() -> Vec<String> {
    let Ok(out) = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn run_target_cargo(args: &[&str], rustflags: Option<&str>) -> Output {
    let _guard = WINDOWS_CARGO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new("cargo");
    cmd.current_dir(repo_root())
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_TARGET_DIR", target_dir())
        .args(args);
    if let Some(flags) = rustflags {
        cmd.env("RUSTFLAGS", flags);
    }
    cmd.output().expect("spawn cargo for Windows target")
}

fn assert_no_warnings(output: &Output, context: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let warning_lines: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("warning:"))
        .collect();
    assert!(
        warning_lines.is_empty(),
        "{context}: unexpected compiler/cargo warnings:\n{stderr}"
    );
}

fn staticlib_contains_symbol(bytes: &[u8], sym: &str) -> bool {
    bytes.windows(sym.len()).any(|w| w == sym.as_bytes())
}

#[test]
fn adr0097_i1_windows_targets_build_staticlib_and_export_c_abi() {
    let root = repo_root();
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    assert!(
        cargo_toml.contains(r#"crate-type = ["rlib", "staticlib", "cdylib"]"#),
        "Cargo.toml must keep staticlib crate-type"
    );

    let header = fs::read_to_string(root.join("include/emet.h")).expect("read include/emet.h");
    let ffi_src = fs::read_to_string(root.join("src/ffi.rs")).expect("read src/ffi.rs");
    let required_c_abi = [
        "emet_engine_new",
        "emet_engine_free",
        "emet_load_memory_project",
        "emet_program_free",
        "emet_call_cbor",
        "emet_compile_cbor",
        "emet_ide_query_cbor",
        "emet_explain_cbor",
        "emet_buffer_free",
        "emet_set_parser_callback",
        "emet_clear_parser_callback",
        "emet_grammar_source",
    ];
    for sym in required_c_abi {
        assert!(
            header.contains(sym),
            "include/emet.h must declare C ABI symbol `{sym}`"
        );
        assert!(
            ffi_src.contains(&format!("fn {sym}(")),
            "src/ffi.rs must define C ABI symbol `{sym}`"
        );
    }

    let installed = installed_rustup_targets();
    let windows_targets = ["x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc"];
    let available: Vec<&str> = windows_targets
        .into_iter()
        .filter(|t| installed.iter().any(|i| i == t))
        .collect();

    if cfg!(target_os = "windows") {
        assert!(
            !available.is_empty(),
            "at least one Windows target must be installed on Windows hosts"
        );
    }

    for target in available {
        let check = run_target_cargo(
            &["check", "--target", target, "--lib", "--locked"],
            Some("-D warnings"),
        );
        let check_err = String::from_utf8_lossy(&check.stderr);
        assert!(
            check.status.success(),
            "cargo check --target {target} --lib --locked failed:\n{check_err}"
        );
        assert_no_warnings(&check, &format!("{target} cargo check"));

        // Build `staticlib` directly via `--crate-type staticlib` so both Windows hosts and
        // Unix cross-check hosts produce `libemet.a` / `emet.lib` without needing a target `cdylib` linker.
        let build = run_target_cargo(
            &[
                "rustc",
                "--target",
                target,
                "--lib",
                "--locked",
                "--crate-type",
                "staticlib",
            ],
            Some("-D warnings"),
        );
        let build_err = String::from_utf8_lossy(&build.stderr);
        assert!(
            build.status.success(),
            "cargo rustc --target {target} --lib --locked --crate-type staticlib failed:\n{build_err}"
        );
        assert_no_warnings(&build, &format!("{target} cargo rustc staticlib"));

        let lib_name = if target.ends_with("-msvc") {
            "emet.lib"
        } else {
            "libemet.a"
        };
        let lib_path = target_dir().join(target).join("debug").join(lib_name);
        assert!(
            lib_path.is_file(),
            "expected staticlib at {}",
            lib_path.display()
        );
        let bytes = fs::read(&lib_path).expect("read staticlib");
        assert!(
            bytes.starts_with(b"!<arch>\n"),
            "staticlib {} must be a valid archive",
            lib_path.display()
        );
        for sym in required_c_abi {
            assert!(
                staticlib_contains_symbol(&bytes, sym),
                "staticlib {} must export `{sym}`",
                lib_path.display()
            );
        }
    }
}

unsafe fn bytes_to_cbor(buf: EmetBytes) -> JsonValue {
    assert!(!buf.ptr.is_null(), "expected non-null CBOR buffer");
    let slice = unsafe { std::slice::from_raw_parts(buf.ptr, buf.len) };
    let val = parse_cbor(slice).expect("parse CBOR response");
    unsafe { emet_buffer_free(buf) };
    val
}

fn c_load_project(
    engine: *const EmetEngine,
    files: &BTreeMap<String, String>,
) -> (i32, *mut EmetProgram, JsonValue) {
    let obj = JsonValue::Object(
        files
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
            .collect(),
    );
    let cbor = encode_cbor(&obj).expect("encode files");
    let mut prog: *mut EmetProgram = std::ptr::null_mut();
    let mut diag = EmetBytes::empty();
    let rc = unsafe {
        emet_load_memory_project(engine, cbor.as_ptr(), cbor.len(), &mut prog, &mut diag)
    };
    let diag_val = if !diag.ptr.is_null() && diag.len > 0 {
        unsafe { bytes_to_cbor(diag) }
    } else {
        unsafe { emet_buffer_free(diag) };
        JsonValue::Null
    };
    (rc, prog, diag_val)
}

fn c_call(prog: *const EmetProgram, fn_name: &str, args: Vec<JsonValue>) -> (i32, JsonValue) {
    let req = encode_cbor(&JsonValue::Object(vec![
        ("fn".into(), JsonValue::String(fn_name.into())),
        ("args".into(), JsonValue::Array(args)),
    ]))
    .expect("encode call req");
    let mut resp = EmetBytes::empty();
    let rc = unsafe { emet_call_cbor(prog, req.as_ptr(), req.len(), &mut resp) };
    let val = unsafe { bytes_to_cbor(resp) };
    (rc, val)
}

fn c_ide_query(engine: *const EmetEngine, req: JsonValue) -> (i32, JsonValue) {
    let req_bytes = encode_cbor(&req).expect("encode IDE query");
    let mut resp = EmetBytes::empty();
    let rc = unsafe { emet_ide_query_cbor(engine, req_bytes.as_ptr(), req_bytes.len(), &mut resp) };
    let val = unsafe { bytes_to_cbor(resp) };
    (rc, val)
}

#[test]
fn adr0097_i2_crlf_and_backslash_paths_normalized_identically() {
    let manifest = "[package]\nname = \"win_parity\"\nversion = \"0.1.0\"\n";
    let main_lf = "pub greet :: Int -> Int\ngreet x = x + 1\n";
    let main_crlf = main_lf.replace('\n', "\r\n");

    let engine = emet_engine_new();
    assert!(!engine.is_null(), "emet_engine_new must succeed");

    // 1. Standard `/` virtual path + LF loads, evaluates, and answers IDE queries.
    let mut ok_files = BTreeMap::new();
    ok_files.insert("emet.toml".to_owned(), manifest.to_owned());
    ok_files.insert("src/main.emet".to_owned(), main_lf.to_owned());

    let (rc_ok, prog_ok, diag_ok) = c_load_project(engine, &ok_files);
    assert_eq!(rc_ok, 0, "expected valid project load, got {diag_ok:?}");
    assert!(!prog_ok.is_null());

    let (call_rc, call_val) = c_call(prog_ok, "greet", vec![JsonValue::Number("41".into())]);
    assert_eq!(call_rc, 0, "emet_call_cbor failed: {call_val:?}");
    assert_eq!(
        call_val.get("value").and_then(JsonValue::as_i64),
        Some(42),
        "greet 41 must return 42: {call_val:?}"
    );
    unsafe { emet_program_free(prog_ok) };

    // 2. Backslash in virtual path must be rejected consistently across Unix and Windows.
    let mut backslash_files = BTreeMap::new();
    backslash_files.insert("emet.toml".to_owned(), manifest.to_owned());
    backslash_files.insert(r"src\main.emet".to_owned(), main_lf.to_owned());
    let (rc_bs, prog_bs, diag_bs) = c_load_project(engine, &backslash_files);
    assert_eq!(rc_bs, 1, "backslash virtual path must fail load");
    assert!(prog_bs.is_null());
    let bs_diags = diag_bs
        .get("diagnostics")
        .and_then(JsonValue::as_array)
        .expect("diagnostics array");
    assert!(
        bs_diags
            .iter()
            .any(|d| d.get("code").and_then(JsonValue::as_str) == Some("E03005")),
        "expected E03005 for backslash virtual path, got {diag_bs:?}"
    );

    // 3. CRLF source in project load must emit E01001 consistently on all platforms.
    let mut crlf_files = BTreeMap::new();
    crlf_files.insert("emet.toml".to_owned(), manifest.to_owned());
    crlf_files.insert("src/main.emet".to_owned(), main_crlf.clone());
    let (rc_crlf, prog_crlf, diag_crlf) = c_load_project(engine, &crlf_files);
    assert_eq!(rc_crlf, 1, "CRLF source must fail strict project load");
    assert!(prog_crlf.is_null());
    let crlf_diags = diag_crlf
        .get("diagnostics")
        .and_then(JsonValue::as_array)
        .expect("diagnostics array");
    assert!(
        crlf_diags
            .iter()
            .any(|d| d.get("code").and_then(JsonValue::as_str) == Some("E01001")),
        "expected E01001 for CRLF source, got {diag_crlf:?}"
    );

    // 4. `emet_ide_query_cbor` `format` normalizes CRLF to identical LF output.
    let (fmt_lf_rc, fmt_lf_val) = c_ide_query(
        engine,
        JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("format".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("source".into(), JsonValue::String(main_lf.to_owned())),
        ]),
    );
    let (fmt_crlf_rc, fmt_crlf_val) = c_ide_query(
        engine,
        JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("format".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("source".into(), JsonValue::String(main_crlf)),
        ]),
    );
    assert_eq!(fmt_lf_rc, 0, "LF format failed: {fmt_lf_val:?}");
    assert_eq!(fmt_crlf_rc, 0, "CRLF format failed: {fmt_crlf_val:?}");
    assert_eq!(
        fmt_lf_val.get("result"),
        fmt_crlf_val.get("result"),
        "format query must normalize CRLF identically to LF"
    );

    let formatted_via_api = emet::fmt::format_source(
        Path::new("src/main.emet").to_str().unwrap(),
        &main_lf.replace('\n', "\r\n"),
    )
    .expect("format_source normalizes CRLF");
    assert_eq!(formatted_via_api, main_lf);

    unsafe { emet_engine_free(engine) };
}
