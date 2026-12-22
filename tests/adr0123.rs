use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::mcore_ir::{
    FrontendCoreModule, FrontendExpr, FrontendFunc, FrontendInlineHint, FrontendValType,
    MCORE_BIN_FLAG_HOST_CALL_V2, MCORE_BIN_KNOWN_FLAGS_V2, MCORE_IR_SCHEMA_VERSION,
    MCORE_IR_SCHEMA_VERSION_V2,
};
use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::diagnostic::DiagnosticCode;
use emet::haskell_import::{
    HsModuleInput, attribute_hs_compile_error, collect_haskell_dep_sources,
};
use emet::typesys::check_project_dir;
use emet::vfs::OsSourceProvider;

const EXPECTED_MIMOID_REV: &str = "d38130c131dd15429cbdf39ca9406aa52bee2ac6";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0123_{label}_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn has_diag_code(err: &emet::diagnostic::DiagnosticBag, code: &'static str) -> bool {
    let expected = DiagnosticCode::from_static(code);
    err.resolve().iter().any(|d| d.code() == expected)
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

#[test]
fn adr0123_i1_a1_mimoid_rev_pinned() {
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
    ] {
        let src = fs::read_to_string(root.join(test_rel)).expect("read test");
        assert!(
            src.contains(EXPECTED_MIMOID_REV),
            "{test_rel} must pin {EXPECTED_MIMOID_REV}"
        );
    }
}

#[test]
fn adr0123_i2_cabal_library_source_dirs_excludes_test_suite() {
    let dir = unique_temp_dir("i2_cabal_src_dirs");
    let cabal = r#"
cabal-version: 2.4
name: peg-grammar-sim
version: 0.1.0

library
  hs-source-dirs: src
  default-language: Haskell2010
  exposed-modules: Lib

test-suite peg-grammar-test
  type: exitcode-stdio-1.0
  hs-source-dirs:
    test
    test/generated
  default-language: Haskell2010
"#;
    write_files(
        &dir,
        &[
            ("pkg/pkg.cabal", cabal),
            ("pkg/src/Lib.hs", "module Lib where\nval :: Int\nval = 1\n"),
            (
                "pkg/test/Recover.hs",
                "{-# LANGUAGE NumericUnderscores #-}\nmodule Recover where\nn :: Int\nn = 1_000\n",
            ),
            (
                "pkg/test/generated/Gen.hs",
                "{-# LANGUAGE NumericUnderscores #-}\nmodule Gen where\ng :: Int\ng = 2_000\n",
            ),
        ],
    );

    let provider = OsSourceProvider::new();
    let canon = fs::canonicalize(&dir).expect("canonicalize temp dir");
    let mut overlay = BTreeMap::new();
    overlay.insert(
        canon.join("pkg/src/OverlayLib.hs"),
        "module OverlayLib where\nov :: Int\nov = 2\n".to_owned(),
    );
    overlay.insert(
        canon.join("pkg/test/OverlayTest.hs"),
        "{-# LANGUAGE NumericUnderscores #-}\nmodule OverlayTest where\nbad :: Int\nbad = 3_000\n"
            .to_owned(),
    );

    let collected = collect_haskell_dep_sources(&dir, "pkg", "pkg", &provider, &overlay)
        .expect("library hs-source-dirs must exclude test-suite sources");
    let rels: Vec<&str> = collected
        .files
        .iter()
        .map(|f| f.rel_path.as_str())
        .collect();
    assert_eq!(rels, vec!["pkg/src/Lib.hs", "pkg/src/OverlayLib.hs"]);

    // Verify full package check also ignores NumericUnderscores under test/.
    let project_dir = unique_temp_dir("i2_cabal_project_check");
    write_files(
        &project_dir,
        &[
            (
                "emet.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\npkg = { path = \"pkg\", lang = \"haskell\" }\n",
            ),
            (
                "src/main.emet",
                "import std::Haskell\nimport pkg::{val}\n\npub main :: Int\nmain = Haskell.toInt val\n",
            ),
            ("pkg/pkg.cabal", cabal),
            (
                "pkg/src/Lib.hs",
                "module Lib (val) where\nval :: Int\nval = 7\n",
            ),
            (
                "pkg/test/BadTest.hs",
                "{-# LANGUAGE NumericUnderscores #-}\nmodule BadTest where\nn :: Int\nn = 1_000\n",
            ),
        ],
    );
    let bag = check_project_dir(&project_dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir must succeed when NumericUnderscores is only in test/: {:#?}",
        bag.resolve()
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&project_dir);
}

#[test]
fn adr0123_i2_cabal_library_default_source_dir() {
    let dir = unique_temp_dir("i2_cabal_default_dir");
    write_files(
        &dir,
        &[
            (
                "pkg/pkg.cabal",
                "cabal-version: 2.4\nname: pkg\nversion: 0.1.0\n\nlibrary\n  default-language: Haskell2010\n",
            ),
            ("pkg/RootMod.hs", "module RootMod where\nr :: Int\nr = 1\n"),
            (
                "pkg/sub/SubMod.hs",
                "module SubMod where\ns :: Int\ns = 2\n",
            ),
        ],
    );

    let provider = OsSourceProvider::new();
    let collected = collect_haskell_dep_sources(&dir, "pkg", "pkg", &provider, &BTreeMap::new())
        .expect("library without hs-source-dirs should scan `.`");
    let rels: Vec<&str> = collected
        .files
        .iter()
        .map(|f| f.rel_path.as_str())
        .collect();
    assert_eq!(rels, vec!["pkg/RootMod.hs", "pkg/sub/SubMod.hs"]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0123_i3_cabal_fallback_without_library_or_subdir_or_no_cabal() {
    let dir = unique_temp_dir("i3_cabal_fallback");
    write_files(
        &dir,
        &[
            // 1. No .cabal file at all.
            ("plain/A.hs", "module A where\na :: Int\na = 1\n"),
            ("plain/sub/B.hs", "module B where\nb :: Int\nb = 2\n"),
            // 2. .cabal with executable only (no unnamed main library stanza).
            (
                "exeonly/exeonly.cabal",
                "cabal-version: 2.4\nname: exeonly\nversion: 0.1.0\n\nlibrary sublib\n  hs-source-dirs: sub\n  default-language: Haskell2010\n\nexecutable tool\n  hs-source-dirs: app\n  default-language: Haskell2010\n",
            ),
            (
                "exeonly/app/Main.hs",
                "module Main where\nm :: Int\nm = 1\n",
            ),
            ("exeonly/sub/S.hs", "module S where\ns :: Int\ns = 2\n"),
            // 3. .cabal in parent directory, dependency points to subdirectory `parent/src`.
            (
                "parent/parent.cabal",
                "cabal-version: 2.4\nname: parent\nversion: 0.1.0\n\nlibrary\n  hs-source-dirs: lib\n  default-language: Haskell2010\n",
            ),
            ("parent/src/Mod.hs", "module Mod where\nm :: Int\nm = 3\n"),
            (
                "parent/lib/Other.hs",
                "module Other where\no :: Int\no = 4\n",
            ),
        ],
    );

    let provider = OsSourceProvider::new();
    let plain = collect_haskell_dep_sources(&dir, "plain", "plain", &provider, &BTreeMap::new())
        .expect("no .cabal fallback");
    assert_eq!(
        plain
            .files
            .iter()
            .map(|f| f.rel_path.as_str())
            .collect::<Vec<_>>(),
        vec!["plain/A.hs", "plain/sub/B.hs"]
    );

    let exe_only =
        collect_haskell_dep_sources(&dir, "exeonly", "exeonly", &provider, &BTreeMap::new())
            .expect("no main library stanza fallback");
    assert_eq!(
        exe_only
            .files
            .iter()
            .map(|f| f.rel_path.as_str())
            .collect::<Vec<_>>(),
        vec!["exeonly/app/Main.hs", "exeonly/sub/S.hs"]
    );

    let subdir =
        collect_haskell_dep_sources(&dir, "parent", "parent/src", &provider, &BTreeMap::new())
            .expect("subdir target keeps subdir scan");
    assert_eq!(
        subdir
            .files
            .iter()
            .map(|f| f.rel_path.as_str())
            .collect::<Vec<_>>(),
        vec!["parent/src/Mod.hs"]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0123_i4_cabal_invalid_source_dirs_rejected() {
    let provider = OsSourceProvider::new();
    for (label, bad_dir) in [
        ("parent_escape", "../outside"),
        ("abs_path", "/abs/src"),
        ("backslash", "src\\sub"),
    ] {
        let dir = unique_temp_dir(&format!("i4_{label}"));
        write_files(
            &dir,
            &[
                (
                    "pkg/pkg.cabal",
                    &format!(
                        "cabal-version: 2.4\nname: pkg\nversion: 0.1.0\n\nlibrary\n  hs-source-dirs: {bad_dir}\n  default-language: Haskell2010\n"
                    ),
                ),
                ("pkg/src/Lib.hs", "module Lib where\nx :: Int\nx = 1\n"),
            ],
        );
        let err = collect_haskell_dep_sources(&dir, "pkg", "pkg", &provider, &BTreeMap::new())
            .expect_err("invalid hs-source-dirs must be rejected");
        assert!(
            has_diag_code(&err, "E03006"),
            "expected E03006 for `{bad_dir}`, got: {:#?}",
            err.resolve()
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn adr0123_i5_attribute_error_matches_original_signature() {
    let dag_modules = vec![
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("/proj/hs/A.hs"),
            rel_path: "hs/A.hs",
            module_name: "A".to_owned(),
            source: "module A where\na :: Int\na = 1\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("/proj/hs/B.hs"),
            rel_path: "hs/B.hs",
            module_name: "B".to_owned(),
            source: "module B where\nb :: Int\nb = 2\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("/proj/hs/C.hs"),
            rel_path: "hs/C.hs",
            module_name: "C".to_owned(),
            source: "module C where\nc :: Int\nc = 3\n".to_owned(),
        },
    ];

    // 1. Binary search sees an unrelated error on [A] and [A, B], so it falls back to
    // closure scan and attributes the matching error to C.
    let orig_ord_err = "no instance for 'Ord (Text, [(Int, Int)], Mode, CharSet, Text)'";
    let (file_c, _) = attribute_hs_compile_error(&dag_modules, orig_ord_err, |cand| {
        if cand.len() == 1 && cand[0].module_name == "C" {
            Err(format!("src/Peg/Grammar/Labels.hs:327:5: {orig_ord_err}"))
        } else {
            Err("invalid Haskell escape sequence '\\D'".to_owned())
        }
    });
    assert_eq!(file_c, "hs/C.hs");

    // 2. When every subset returns a different error, fall back to first module (A).
    let (file_fallback, _) = attribute_hs_compile_error(&dag_modules, orig_ord_err, |_| {
        Err("completely unrelated error".to_owned())
    });
    assert_eq!(file_fallback, "hs/A.hs");

    // 3. Cycle graph: A's closure returns "err A", B's closure returns "err B".
    let cycle_modules = vec![
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("/proj/hs/A.hs"),
            rel_path: "hs/A.hs",
            module_name: "A".to_owned(),
            source: "module A where\nimport B\na :: Int\na = b\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("/proj/hs/B.hs"),
            rel_path: "hs/B.hs",
            module_name: "B".to_owned(),
            source: "module B where\nimport A\nb :: Int\nb = a\n".to_owned(),
        },
    ];
    let (file_b, _) = attribute_hs_compile_error(&cycle_modules, "err B", |cand| {
        if cand.first().map(|m| m.module_name.as_str()) == Some("B") {
            Err("err B".to_owned())
        } else {
            Err("err A".to_owned())
        }
    });
    assert_eq!(file_b, "hs/B.hs");

    // 4. `error[E03006]:` prefix is preserved (must not match `error[E03007]:`).
    let (file_code_fallback, _) =
        attribute_hs_compile_error(&dag_modules, "error[E03006]: boom", |_| {
            Err("error[E03007]: boom".to_owned())
        });
    assert_eq!(file_code_fallback, "hs/A.hs");
}

#[test]
fn adr0123_a3_tuple_5_ord_and_del_escape_native_and_wasi() {
    let dir = unique_temp_dir("a3_tuple5_del");
    let manifest = r#"
[package]
name = "adr0123_tuple5_del"
version = "0.1.0"

[dependencies]
hs_pkg = { path = "hs", lang = "haskell" }
"#;
    let hs_src = r#"module Tuple5Del (checkAll) where
import qualified Data.Set as Set
import qualified Data.Text as T

checkAll :: Int
checkAll =
  let t1 = (T.pack "a", [(1 :: Int, 2 :: Int)], (3 :: Int), (4 :: Int), T.pack "z")
      t2 = (T.pack "b", [(1 :: Int, 2 :: Int)], (3 :: Int), (4 :: Int), T.pack "z")
      t3 = (T.pack "a", [(1 :: Int, 2 :: Int)], (3 :: Int), (4 :: Int), T.pack "z")
      s  = Set.fromList [t1, t2, t3]
      delCode = fromEnum '\DEL'
      sz = Set.size s
  in sz * 1000 + delCode
"#;
    let main_src = r#"
import std::Haskell
import hs_pkg::{checkAll}

pub main :: Int
main = Haskell.toInt checkAll
"#;
    write_files(
        &dir,
        &[
            ("emet.toml", manifest),
            ("src/main.emet", main_src),
            ("hs/Tuple5Del.hs", hs_src),
        ],
    );

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:#?}",
        bag.resolve()
    );

    let native_out = compile_and_run_native(&dir);
    assert_eq!(
        native_out, "2127",
        "expected Set.size=2 and ord('\\DEL')=127 -> 2127"
    );
    if let Some(wasi_out) = compile_and_run_wasi_if_available(&dir) {
        assert_eq!(wasi_out, native_out, "native vs wasm32-wasip1 mismatch");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0123_host_call_v2_roundtrip_and_flag_guard() {
    assert_eq!(MCORE_BIN_FLAG_HOST_CALL_V2, 0x0080);
    // Emet ADR 0135 adds the origins (0x0100) and CAF (0x0200) tables.
    assert_eq!(MCORE_BIN_KNOWN_FLAGS_V2, 0x03FF);

    let module = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION_V2,
        source_lang: Some("emet".to_owned()),
        ctors: Vec::new(),
        builtins: Vec::new(),
        host_effects: Vec::new(),
        funcs: vec![FrontendFunc {
            name: "call_host".to_owned(),
            is_pub: true,
            params: vec!["x".to_owned()],
            param_types: vec![FrontendValType::Unknown],
            ret_type: FrontendValType::Unknown,
            constraints: Vec::new(),
            erased_params: Default::default(),
            unique_params: Default::default(),
            assumes: Vec::new(),
            inline_hint: FrontendInlineHint::None,
            body: FrontendExpr::HostCall {
                eff: Some("IO".to_owned()),
                op: "rt_print".to_owned(),
                args: vec![FrontendExpr::Var("x".to_owned())],
            },
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };
    let bytes = module.to_binary_bytes().expect("encode HostCall v2");
    assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 2);
    assert_eq!(
        u16::from_le_bytes([bytes[6], bytes[7]]),
        MCORE_BIN_FLAG_HOST_CALL_V2
    );
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode HostCall v2");
    assert_eq!(decoded, module);

    // Stripping MCORE_BIN_FLAG_HOST_CALL_V2 must reject opcode 33 with E09006.
    let mut missing_flag = bytes.clone();
    missing_flag[6] = 0;
    missing_flag[7] = 0;
    let err = FrontendCoreModule::from_binary_bytes(&missing_flag)
        .expect_err("HostCall opcode 33 without 0x0080 flag must fail");
    assert!(has_diag_code(&err, "E09006"));

    // v1 schema must reject HostCall opcode 33 with E09006.
    let mut v1_bytes = bytes;
    v1_bytes[4] = MCORE_IR_SCHEMA_VERSION as u8;
    v1_bytes[5] = 0;
    v1_bytes[6] = 0;
    v1_bytes[7] = 0;
    let err_v1 = FrontendCoreModule::from_binary_bytes(&v1_bytes)
        .expect_err("HostCall opcode 33 in v1 must fail");
    assert!(has_diag_code(&err_v1, "E09006"));
}
