use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::haskell_import::{HaskellDepSources, collect_haskell_dep_sources, compile_haskell_deps};
use emet::typesys::check_project_dir;
use emet::vfs::OsSourceProvider;

const EXPECTED_MIMOID_REV: &str = "d38130c131dd15429cbdf39ca9406aa52bee2ac6";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0127_{label}_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn host_target() -> TargetTriple {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        TargetTriple::Aarch64AppleDarwin
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        TargetTriple::Aarch64UnknownLinuxGnu
    } else if cfg!(all(target_os = "linux", target_env = "musl")) {
        TargetTriple::X86_64UnknownLinuxMusl
    } else if cfg!(all(target_os = "windows", target_env = "gnu")) {
        TargetTriple::X86_64PcWindowsGnu
    } else if cfg!(target_os = "windows") {
        TargetTriple::X86_64PcWindowsMsvc
    } else {
        TargetTriple::X86_64UnknownLinuxGnu
    }
}

fn write_files(dir: &Path, files: &[(&str, &str)]) {
    for (rel, body) in files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(path, body).expect("write file");
    }
}

fn compile_and_run_native(dir: &Path) -> String {
    let cfg = BuildConfig {
        target: host_target(),
        emit: EmitKind::Exe,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(dir, &cfg).expect("compile native exe");
    let exe_path = dir.join(if cfg!(windows) {
        "out_exe.exe"
    } else {
        "out_exe"
    });
    fs::write(&exe_path, &art.wasm).expect("write exe");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&exe_path).expect("stat exe").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&exe_path, perms).expect("chmod +x");
    }
    let out = Command::new(&exe_path).output().expect("run native exe");
    assert!(
        out.status.success(),
        "native exe failed (status {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn compile_and_run_wasi_if_available(dir: &Path) -> Option<String> {
    let cfg = BuildConfig {
        target: TargetTriple::Wasm32WasiP1,
        emit: EmitKind::Auto,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(dir, &cfg).expect("compile wasm32-wasip1");
    assert!(
        art.wasm.starts_with(b"\0asm"),
        "wasm32-wasip1 output must start with wasm magic"
    );
    let wasm_path = dir.join("out.wasm");
    fs::write(&wasm_path, &art.wasm).expect("write wasm");

    let wasmtime_bin = std::env::var_os("EMET_WASMTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("wasmtime"));
    let probe = Command::new(&wasmtime_bin).arg("--version").output().ok()?;
    if !probe.status.success() {
        return None;
    }
    let out = Command::new(&wasmtime_bin)
        .arg("run")
        .arg(&wasm_path)
        .output()
        .expect("run wasmtime on wasm32-wasip1");
    assert!(
        out.status.success(),
        "wasmtime failed (status {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn assert_qualified_export<'a>(
    exports: &'a [emet::haskell_import::HaskellExportBridge],
    name: &str,
    expected_raw: &str,
) -> &'a str {
    let exp = exports
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("missing export `{name}`"));
    assert_eq!(
        exp.raw_core_symbol, expected_raw,
        "export `{name}` raw_core_symbol must be module-qualified"
    );
    assert!(
        exp.prefixed_core_symbol.ends_with(&format!("__{name}")),
        "export `{name}` prefixed_core_symbol must remain module-qualified: {}",
        exp.prefixed_core_symbol
    );
    exp.prefixed_core_symbol.as_str()
}

#[test]
fn adr0127_i1_a1_mimoid_rev_pinned() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));

    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    for dep in ["mimoid =", "mimoid-hs ="] {
        let line = cargo_toml
            .lines()
            .find(|l| l.trim_start().starts_with(dep))
            .unwrap_or_else(|| panic!("Cargo.toml missing `{dep}`"));
        assert!(
            line.contains(EXPECTED_MIMOID_REV),
            "Cargo.toml `{dep}` must pin {EXPECTED_MIMOID_REV}: {line}"
        );
    }

    for lock_rel in ["Cargo.lock", "fuzz/Cargo.lock"] {
        let lock = fs::read_to_string(root.join(lock_rel))
            .unwrap_or_else(|e| panic!("read {lock_rel}: {e}"));
        let sources: Vec<&str> = lock.lines().filter(|l| l.contains("mimoid.git")).collect();
        assert!(!sources.is_empty(), "{lock_rel} must reference mimoid.git");
        for line in sources {
            assert!(
                line.contains(EXPECTED_MIMOID_REV),
                "{lock_rel} must pin {EXPECTED_MIMOID_REV}: {line}"
            );
        }
    }

    for doc_rel in ["README.md", "README.ja.md", "docs/specifications.md"] {
        let doc = fs::read_to_string(root.join(doc_rel)).expect("read doc");
        assert!(
            doc.contains(EXPECTED_MIMOID_REV),
            "{doc_rel} must mention mimoid rev {EXPECTED_MIMOID_REV}"
        );
    }

    for test_rel in [
        "tests/adr0027.rs",
        "tests/adr0038.rs",
        "tests/adr0113.rs",
        "tests/adr0116.rs",
        "tests/adr0117.rs",
        "tests/adr0119.rs",
        "tests/adr0120.rs",
        "tests/adr0121.rs",
        "tests/adr0123.rs",
        "tests/adr0124.rs",
        "tests/adr0126.rs",
    ] {
        let src = fs::read_to_string(root.join(test_rel)).expect("read test");
        assert!(
            src.contains(EXPECTED_MIMOID_REV),
            "{test_rel} must pin {EXPECTED_MIMOID_REV}"
        );
    }
}

#[test]
fn adr0127_i2_i3_a2_multi_module_same_name_exports() {
    let dir = unique_temp_dir("i2_i3_a2_multi_mod");
    let manifest = r#"
[package]
name = "adr0127_multi_mod"
version = "0.1.0"

[dependencies]
hs_pkg = { path = "hs", lang = "haskell" }
"#;
    let alpha_hs = r#"module Alpha (renderJson, parse) where

renderJson :: Int -> Int
renderJson x = x * 10 + 1

parse :: String -> Int
parse s = length s + 100
"#;
    let beta_hs = r#"module Beta (renderJson, parse) where

renderJson :: Bool -> Int
renderJson flag = if flag then 200 else 300

parse :: Int -> Int -> Int
parse a b = a * 1000 + b * 7
"#;
    let main_src = r#"
import std::Haskell
import hs_pkg::Alpha
import hs_pkg::Beta

pub main :: Int
main =
  Haskell.toInt (Alpha::renderJson (Haskell.fromInt 3))
    + Haskell.toInt (Alpha::parse (Haskell.fromString "hello"))
    + Haskell.toInt (Beta::renderJson (Haskell.fromBool True))
    + Haskell.toInt (Beta::parse (Haskell.fromInt 2) (Haskell.fromInt 4))
"#;
    write_files(
        &dir,
        &[
            ("emet.toml", manifest),
            ("src/main.emet", main_src),
            ("hs/Alpha.hs", alpha_hs),
            ("hs/Beta.hs", beta_hs),
        ],
    );

    // Directly verify I3 on HaskellExportBridge and lowered core symbols.
    let provider = OsSourceProvider::new();
    let empty_overlay = BTreeMap::new();
    let mut deps: BTreeMap<String, HaskellDepSources> = BTreeMap::new();
    let hs_src = collect_haskell_dep_sources(&dir, "hs_pkg", "hs", &provider, &empty_overlay)
        .expect("collect multi-module Haskell dep");
    deps.insert("hs_pkg".to_owned(), hs_src);
    let bundle = compile_haskell_deps(&deps, &[]).expect("compile multi-module Haskell dep");

    let primary = bundle.deps.get("hs_pkg").expect("primary hs_pkg dep");
    let beta = bundle
        .dep_submodules
        .get(&("hs_pkg".to_owned(), "Beta".to_owned()))
        .expect("Beta submodule");

    let a_render = assert_qualified_export(&primary.exports, "renderJson", "Alpha__renderJson");
    let a_parse = assert_qualified_export(&primary.exports, "parse", "Alpha__parse");
    let b_render = assert_qualified_export(&beta.exports, "renderJson", "Beta__renderJson");
    let b_parse = assert_qualified_export(&beta.exports, "parse", "Beta__parse");

    let unique_syms: std::collections::BTreeSet<&str> =
        [a_render, a_parse, b_render, b_parse].into_iter().collect();
    assert_eq!(unique_syms.len(), 4, "core symbols must not collide");
    for f in &primary.core.funcs {
        assert!(
            f.name != "renderJson"
                && f.name != "parse"
                && f.name != "__hs_hs_pkg__renderJson"
                && f.name != "__hs_hs_pkg__parse",
            "unexpected unqualified lowered symbol: {}",
            f.name
        );
    }

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:#?}",
        bag.resolve()
    );

    // Alpha::renderJson 3 = 31
    // Alpha::parse "hello" = 105
    // Beta::renderJson true = 200
    // Beta::parse 2 4 = 2028
    // total = 2364
    let native_out = compile_and_run_native(&dir);
    assert_eq!(native_out, "2364", "unexpected native output");

    if let Some(wasi_out) = compile_and_run_wasi_if_available(&dir) {
        assert_eq!(wasi_out, native_out, "native vs wasm32-wasip1 mismatch");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0127_i2_i3_a2_multi_dep_same_name_exports() {
    let dir = unique_temp_dir("i2_i3_a2_multi_dep");
    let manifest = r#"
[package]
name = "adr0127_multi_dep"
version = "0.1.0"

[dependencies]
dep_a = { path = "dep_a", lang = "haskell" }
dep_b = { path = "dep_b", lang = "haskell" }
"#;
    let mod_a_hs = r#"module ModA (renderJson, parse) where

renderJson :: Int -> Int
renderJson x = x * 11 + 2

parse :: String -> Int
parse s = length s * 10 + 5
"#;
    let mod_b_hs = r#"module ModB (renderJson, parse) where

renderJson :: Bool -> Int
renderJson flag = if flag then 400 else 500

parse :: Int -> Int -> Int
parse a b = a * 100 + b * 3
"#;
    let main_src = r#"
import std::Haskell
import dep_a
import dep_b

pub main :: Int
main =
  Haskell.toInt (dep_a::renderJson (Haskell.fromInt 4))
    + Haskell.toInt (dep_a::parse (Haskell.fromString "ab"))
    + Haskell.toInt (dep_b::renderJson (Haskell.fromBool False))
    + Haskell.toInt (dep_b::parse (Haskell.fromInt 7) (Haskell.fromInt 5))
"#;
    write_files(
        &dir,
        &[
            ("emet.toml", manifest),
            ("src/main.emet", main_src),
            ("dep_a/ModA.hs", mod_a_hs),
            ("dep_b/ModB.hs", mod_b_hs),
        ],
    );

    // Directly verify I3 across both Haskell dependencies.
    let provider = OsSourceProvider::new();
    let empty_overlay = BTreeMap::new();
    let mut deps: BTreeMap<String, HaskellDepSources> = BTreeMap::new();
    deps.insert(
        "dep_a".to_owned(),
        collect_haskell_dep_sources(&dir, "dep_a", "dep_a", &provider, &empty_overlay)
            .expect("collect dep_a"),
    );
    deps.insert(
        "dep_b".to_owned(),
        collect_haskell_dep_sources(&dir, "dep_b", "dep_b", &provider, &empty_overlay)
            .expect("collect dep_b"),
    );
    let bundle = compile_haskell_deps(&deps, &[]).expect("compile multi-dep Haskell bundle");

    let dep_a = bundle.deps.get("dep_a").expect("dep_a");
    let dep_b = bundle.deps.get("dep_b").expect("dep_b");

    let a_render = assert_qualified_export(&dep_a.exports, "renderJson", "ModA__renderJson");
    let a_parse = assert_qualified_export(&dep_a.exports, "parse", "ModA__parse");
    let b_render = assert_qualified_export(&dep_b.exports, "renderJson", "ModB__renderJson");
    let b_parse = assert_qualified_export(&dep_b.exports, "parse", "ModB__parse");

    let unique_syms: std::collections::BTreeSet<&str> =
        [a_render, a_parse, b_render, b_parse].into_iter().collect();
    assert_eq!(unique_syms.len(), 4, "core symbols must not collide");

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:#?}",
        bag.resolve()
    );

    // dep_a::renderJson 4 = 46
    // dep_a::parse "ab" = 25
    // dep_b::renderJson false = 500
    // dep_b::parse 7 5 = 715
    // total = 1286
    let native_out = compile_and_run_native(&dir);
    assert_eq!(native_out, "1286", "unexpected native output");

    if let Some(wasi_out) = compile_and_run_wasi_if_available(&dir) {
        assert_eq!(wasi_out, native_out, "native vs wasm32-wasip1 mismatch");
    }

    let _ = fs::remove_dir_all(&dir);
}
