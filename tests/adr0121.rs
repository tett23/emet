use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::haskell_import::{HsModuleInput, attribute_hs_compile_error, module_import_closure};
use emet::typesys::check_project_dir;

const EXPECTED_MIMOID_REV: &str = "d38130c131dd15429cbdf39ca9406aa52bee2ac6";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0121_{label}_{}_{}",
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

fn write_project(dir: &Path, emet_toml: &str, main_emet: &str, hs_files: &[(&str, &str)]) {
    fs::create_dir_all(dir.join("src")).expect("create src/");
    fs::write(dir.join("emet.toml"), emet_toml).expect("write emet.toml");
    fs::write(dir.join("src/main.emet"), main_emet).expect("write src/main.emet");
    for (rel, body) in hs_files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create hs parent dir");
        }
        fs::write(path, body).expect("write hs file");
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
fn adr0121_i1_a1_mimoid_rev_consistency() {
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
        for pkg in ["\"mimoid\"", "\"mimoid-hs\""] {
            let marker = format!("name = {pkg}");
            let section = lock
                .split(&marker)
                .nth(1)
                .unwrap_or_else(|| panic!("{lock_rel} missing package {pkg}"));
            let source_line = section
                .lines()
                .find(|l| l.trim_start().starts_with("source = "))
                .unwrap_or_else(|| panic!("{lock_rel} missing source for {pkg}"));
            assert!(
                source_line.contains(EXPECTED_MIMOID_REV),
                "{lock_rel} {pkg} must pin {EXPECTED_MIMOID_REV}: {source_line}"
            );
        }
    }

    for test_rel in [
        "tests/adr0027.rs",
        "tests/adr0038.rs",
        "tests/adr0113.rs",
        "tests/adr0116.rs",
        "tests/adr0117.rs",
        "tests/adr0119.rs",
        "tests/adr0120.rs",
    ] {
        let src = fs::read_to_string(root.join(test_rel))
            .unwrap_or_else(|e| panic!("read {test_rel}: {e}"));
        assert!(
            src.contains(EXPECTED_MIMOID_REV),
            "{test_rel} must reference {EXPECTED_MIMOID_REV}"
        );
    }
}

#[test]
fn adr0121_i2_prelude_scanl_parity() {
    let dir = unique_temp_dir("i2_scanl");
    let hs_src = r#"module ScanlCheck (checkScanlAll) where

bit :: Int -> Bool -> Int
bit n cond = if cond then n else 0

checkScanlAll :: Int -> Int
checkScanlAll _ =
  let cScanlEmpty = scanl (+) 0 [] == [0]
      cScanlFin = scanl (+) 0 [1, 2, 3] == [0, 1, 3, 6]
      cScanlInf = take 4 (scanl (+) 0 [1..]) == [0, 1, 3, 6]
      cScanl1Empty = scanl1 (+) ([] :: [Int]) == []
      cScanl1Fin = scanl1 (+) [1, 2, 3] == [1, 3, 6]
      cScanl1Inf = take 4 (scanl1 (+) [1..]) == [1, 3, 6, 10]
      cScanrEmpty = scanr (+) 0 [] == [0]
      cScanrFin = scanr (+) 0 [1, 2, 3] == [6, 5, 3, 0]
      cScanr1Empty = scanr1 (+) ([] :: [Int]) == []
      cScanr1Single = scanr1 (+) [7] == [7]
      cScanr1Fin = scanr1 (+) [1, 2, 3] == [6, 5, 3]
  in bit 1 cScanlEmpty
   + bit 2 cScanlFin
   + bit 4 cScanlInf
   + bit 8 cScanl1Empty
   + bit 16 cScanl1Fin
   + bit 32 cScanl1Inf
   + bit 64 cScanrEmpty
   + bit 128 cScanrFin
   + bit 256 cScanr1Empty
   + bit 512 cScanr1Single
   + bit 1024 cScanr1Fin
"#;
    let manifest = r#"
[package]
name = "adr0121_scanl_app"
version = "0.1.0"

[dependencies]
hs_scanl = { path = "hs", lang = "haskell" }
"#;
    let main_src = r#"
import std::Haskell
import hs_scanl::{checkScanlAll}

pub main :: Int
main = Haskell.toInt (checkScanlAll (Haskell.fromInt 0))
"#;
    write_project(&dir, manifest, main_src, &[("hs/ScanlCheck.hs", hs_src)]);
    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:#?}",
        bag.resolve()
    );

    let native_out = compile_and_run_native(&dir);
    assert_eq!(native_out, "2047", "unexpected native scanl result");
    if let Some(wasi_out) = compile_and_run_wasi_if_available(&dir) {
        assert_eq!(wasi_out, native_out, "native vs wasm32-wasip1 mismatch");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0121_i3_overloaded_strings_patterns_parity() {
    let dir = unique_temp_dir("i3_overloaded_strings_pats");
    let hs_src = r#"{-# LANGUAGE OverloadedStrings #-}
module OverloadedPatCheck (checkOverloadedPats) where

import qualified Data.ByteString as BS
import qualified Data.Text as T

bit :: Int -> Bool -> Int
bit n cond = if cond then n else 0

matchTextFn :: T.Text -> Int
matchTextFn "" = 1
matchTextFn "nomemo" = 2
matchTextFn _ = 3

matchTextCase :: T.Text -> Int
matchTextCase t = case t of
  "" -> 10
  "nomemo" -> 20
  _ -> 30

matchBsFn :: BS.ByteString -> Int
matchBsFn "" = 1
matchBsFn "nomemo" = 2
matchBsFn _ = 3

matchBsCase :: BS.ByteString -> Int
matchBsCase b = case b of
  "" -> 10
  "nomemo" -> 20
  _ -> 30

matchStrFn :: String -> Int
matchStrFn "" = 1
matchStrFn "nomemo" = 2
matchStrFn _ = 3

matchStrCase :: String -> Int
matchStrCase s = case s of
  "" -> 10
  "nomemo" -> 20
  _ -> 30

checkOverloadedPats :: Int -> Int
checkOverloadedPats _ =
  let ts = ["", "nomemo", "other", "nomemo"] :: [T.Text]
      bs = ["", "nomemo", "other", ""] :: [BS.ByteString]
      ss = ["", "nomemo", "other", "nomemo"] :: [String]
      cTextFn = matchTextFn "" == 1 && matchTextFn "nomemo" == 2 && matchTextFn "x" == 3
      cTextCase = matchTextCase "" == 10 && matchTextCase "nomemo" == 20 && matchTextCase "x" == 30
      cTextComp = length [() | "nomemo" <- ts] == 2 && length [() | "" <- ts] == 1
      cBsFn = matchBsFn "" == 1 && matchBsFn "nomemo" == 2 && matchBsFn "x" == 3
      cBsCase = matchBsCase "" == 10 && matchBsCase "nomemo" == 20 && matchBsCase "x" == 30
      cBsComp = length [() | "nomemo" <- bs] == 1 && length [() | "" <- bs] == 2
      cStrFn = matchStrFn "" == 1 && matchStrFn "nomemo" == 2 && matchStrFn "x" == 3
      cStrCase = matchStrCase "" == 10 && matchStrCase "nomemo" == 20 && matchStrCase "x" == 30
      cStrComp = length [() | "nomemo" <- ss] == 2 && length [() | "" <- ss] == 1
  in bit 1 cTextFn
   + bit 2 cTextCase
   + bit 4 cTextComp
   + bit 8 cBsFn
   + bit 16 cBsCase
   + bit 32 cBsComp
   + bit 64 cStrFn
   + bit 128 cStrCase
   + bit 256 cStrComp
"#;
    let manifest = r#"
[package]
name = "adr0121_overloaded_pats_app"
version = "0.1.0"

[dependencies]
hs_pats = { path = "hs", lang = "haskell" }
"#;
    let main_src = r#"
import std::Haskell
import hs_pats::{checkOverloadedPats}

pub main :: Int
main = Haskell.toInt (checkOverloadedPats (Haskell.fromInt 0))
"#;
    write_project(
        &dir,
        manifest,
        main_src,
        &[("hs/OverloadedPatCheck.hs", hs_src)],
    );
    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:#?}",
        bag.resolve()
    );

    let native_out = compile_and_run_native(&dir);
    assert_eq!(
        native_out, "511",
        "unexpected native overloaded string pattern result"
    );
    if let Some(wasi_out) = compile_and_run_wasi_if_available(&dir) {
        assert_eq!(wasi_out, native_out, "native vs wasm32-wasip1 mismatch");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0121_i4_i6_error_attribution_reports_real_module() {
    // 1. Unit-level checks for path prefix, module name, localize fallback, and empty input.
    let modules = vec![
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
            source: "module B where\nimport A\nb :: Int\nb = a\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("/proj/hs/C.hs"),
            rel_path: "hs/C.hs",
            module_name: "C".to_owned(),
            source: "module C where\nimport B\nimport MissingMod\nc :: Int\nc = b\n".to_owned(),
        },
    ];

    let (file_prefix, _) =
        attribute_hs_compile_error(&modules, "/proj/hs/C.hs:4:1: parse error", |_| {
            panic!("localize must not be called when with_source_path prefix matches")
        });
    assert_eq!(file_prefix, "hs/C.hs");

    let (file_cycle, _) =
        attribute_hs_compile_error(&modules, "import cycle through module 'B'", |_| {
            panic!("localize must not be called for unique cycle module")
        });
    assert_eq!(file_cycle, "hs/B.hs");

    let (file_unknown, _) =
        attribute_hs_compile_error(&modules, "unknown module 'MissingMod'", |_| {
            panic!("localize must not be called for unique unknown module importer")
        });
    assert_eq!(file_unknown, "hs/C.hs");

    let (file_loc, _) =
        attribute_hs_compile_error(&modules, "type mismatch: Int vs Bool", |cand| {
            if cand.iter().any(|m| m.module_name == "B") {
                Err("type mismatch: Int vs Bool".to_owned())
            } else {
                Ok(())
            }
        });
    assert_eq!(file_loc, "hs/B.hs");

    let (file_fallback, msg_fallback) =
        attribute_hs_compile_error(&modules, "opaque unattributed error", |_| Ok(()));
    assert_eq!(file_fallback, "hs/A.hs");
    assert_eq!(msg_fallback, "opaque unattributed error");

    let (file_empty, msg_empty) =
        attribute_hs_compile_error(&[], "opaque error on empty", |_| Ok(()));
    assert!(!file_empty.is_empty());
    assert_eq!(msg_empty, "opaque error on empty");

    // 2. End-to-end check: 3 files [A.hs, B.hs, C.hs] with parse error in C.hs.
    let syntax_dir = unique_temp_dir("i4_syntax_c");
    let manifest = r#"
[package]
name = "adr0121_diag_syntax"
version = "0.1.0"

[dependencies]
hs_pkg = { path = "hs", lang = "haskell" }
"#;
    let main_src = r#"
import hs_pkg::{aVal}

pub main :: Int
main = aVal
"#;
    write_project(
        &syntax_dir,
        manifest,
        main_src,
        &[
            ("hs/A.hs", "module A (aVal) where\naVal :: Int\naVal = 1\n"),
            ("hs/B.hs", "module B (bVal) where\nbVal :: Int\nbVal = 2\n"),
            ("hs/C.hs", "module C where\nbad = (\n"),
        ],
    );
    let syntax_bag = check_project_dir(&syntax_dir);
    assert!(
        syntax_bag.has_errors(false),
        "expected syntax error in C.hs"
    );
    let syntax_diags = syntax_bag.resolve();
    assert!(
        syntax_diags
            .iter()
            .any(|d| d.code().as_str() == "E03006" && d.span().file.ends_with("C.hs")),
        "expected E03006 attributed to C.hs, got: {syntax_diags:#?}"
    );
    let _ = fs::remove_dir_all(&syntax_dir);

    // 3. End-to-end check: 3 files [A.hs, B.hs, C.hs] with infer_module type error in B.hs.
    let type_dir = unique_temp_dir("i4_type_b");
    write_project(
        &type_dir,
        manifest,
        main_src,
        &[
            ("hs/A.hs", "module A (aVal) where\naVal :: Int\naVal = 1\n"),
            (
                "hs/B.hs",
                "module B (bVal) where\nimport A (aVal)\nbVal :: Int\nbVal = True\n",
            ),
            (
                "hs/C.hs",
                "module C (cVal) where\nimport B (bVal)\ncVal :: Int\ncVal = bVal + 1\n",
            ),
        ],
    );
    let type_bag = check_project_dir(&type_dir);
    assert!(type_bag.has_errors(false), "expected type error in B.hs");
    let type_diags = type_bag.resolve();
    assert!(
        type_diags
            .iter()
            .any(|d| d.code().as_str() == "E03006" && d.span().file.ends_with("B.hs")),
        "expected E03006 attributed to B.hs, got: {type_diags:#?}"
    );
    let _ = fs::remove_dir_all(&type_dir);
}

#[test]
fn adr0121_i5_import_closure_avoids_full_rotation() {
    let independent: Vec<HsModuleInput<'_>> = vec![
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/M0.hs"),
            rel_path: "hs/M0.hs",
            module_name: "M0".to_owned(),
            source: "module M0 where\nm0 = 0\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/M1.hs"),
            rel_path: "hs/M1.hs",
            module_name: "M1".to_owned(),
            source: "module M1 where\n-- import M0\nm1 = \"import M2\"\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/M2.hs"),
            rel_path: "hs/M2.hs",
            module_name: "M2".to_owned(),
            source: "module M2 where\n{- import M0 -}\nimportant = 2\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/M3.hs"),
            rel_path: "hs/M3.hs",
            module_name: "M3".to_owned(),
            source: "module M3 where\nm3 = 3\n".to_owned(),
        },
    ];
    for idx in 0..independent.len() {
        assert_eq!(
            module_import_closure(&independent, idx),
            vec![idx],
            "independent module M{idx} closure must contain only itself"
        );
    }

    let chain: Vec<HsModuleInput<'_>> = vec![
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/Top.hs"),
            rel_path: "hs/Top.hs",
            module_name: "Top".to_owned(),
            source: "module Top where\nimport qualified Mid as M\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/Mid.hs"),
            rel_path: "hs/Mid.hs",
            module_name: "Mid".to_owned(),
            source: "module Mid where\nimport {-# SOURCE #-} Leaf (leafVal)\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/Leaf.hs"),
            rel_path: "hs/Leaf.hs",
            module_name: "Leaf".to_owned(),
            source: "module Leaf (leafVal) where\nleafVal = 1\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/Unrelated.hs"),
            rel_path: "hs/Unrelated.hs",
            module_name: "Unrelated".to_owned(),
            source: "module Unrelated where\nu = 99\n".to_owned(),
        },
    ];
    let top_closure = module_import_closure(&chain, 0);
    assert_eq!(top_closure[0], 0, "entry module must remain first");
    assert_eq!(top_closure.len(), 3, "Top closure must be Top, Mid, Leaf");
    assert!(top_closure.contains(&1));
    assert!(top_closure.contains(&2));
    assert!(!top_closure.contains(&3), "must exclude Unrelated");

    assert_eq!(module_import_closure(&chain, 3), vec![3]);
    assert!(module_import_closure(&chain, 99).is_empty());

    // Mutual cycle terminates cleanly and excludes unrelated modules.
    let cyclic: Vec<HsModuleInput<'_>> = vec![
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/X.hs"),
            rel_path: "hs/X.hs",
            module_name: "X".to_owned(),
            source: "module X where\nimport Y\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/Y.hs"),
            rel_path: "hs/Y.hs",
            module_name: "Y".to_owned(),
            source: "module Y where\nimport X\n".to_owned(),
        },
        HsModuleInput {
            dep_name: "pkg",
            path: PathBuf::from("hs/Z.hs"),
            rel_path: "hs/Z.hs",
            module_name: "Z".to_owned(),
            source: "module Z where\nz = 0\n".to_owned(),
        },
    ];
    let x_closure = module_import_closure(&cyclic, 0);
    assert_eq!(x_closure, vec![0, 1]);
}
