#[path = "support/native_exe.rs"]
mod native_exe;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::manifest::EmetManifest;
use emet::typesys::check_project_dir;

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0112_{label}_{}_{}",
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

fn run_native_exe_stdout(dir: &Path) -> String {
    let cfg = BuildConfig {
        target: host_target(),
        emit: EmitKind::Exe,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(dir, &cfg).expect("compile native exe");
    let exe_path = dir.join("out_exe");
    fs::write(&exe_path, &art.wasm).expect("write exe");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&exe_path).expect("stat exe").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&exe_path, perms).expect("chmod +x");
    }
    let out = native_exe::output(&mut Command::new(&exe_path)).expect("run native exe");
    assert!(
        out.status.success(),
        "native exe failed (status {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn adr0112_i1_hs_std_import_without_manifest_dep() {
    let dir = unique_temp_dir("i1_hs_std");
    let manifest_toml = r#"
[package]
name = "hs_std_basic"
version = "0.1.0"
"#;
    let main_emet = r#"
import std::Haskell
import std::List
import hs::Data::List::{intersperse}
import hs::Data::Set::{singleton, size}

sumList :: List Int -> Int
sumList xs = case xs of {
  [] -> 0;
  h : t -> h + sumList t
}

pub main :: Int
main = sumList (List.map Haskell.toInt (Haskell.toList spread)) + Haskell.toInt (size (singleton (Haskell.fromInt 99)))
  where {
    spread = intersperse (Haskell.fromInt 1) (Haskell.fromList (List.map Haskell.fromInt [10, 20]))
  }
"#;
    write_project(&dir, manifest_toml, main_emet, &[]);

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "32");
    let _ = fs::remove_dir_all(&dir);

    // Unresolved hs:: module must fail with a diagnostic error.
    let bad_dir = unique_temp_dir("i1_bad_mod");
    let bad_main = r#"
import hs::No::Such::Module

pub main :: Int
main = 0
"#;
    write_project(&bad_dir, manifest_toml, bad_main, &[]);
    let bad_bag = check_project_dir(&bad_dir);
    assert!(
        bad_bag.has_errors(false),
        "hs::No::Such::Module must be rejected"
    );
    let _ = fs::remove_dir_all(&bad_dir);
}

#[test]
fn adr0112_i2_separate_hs_std_from_emet_types_and_reserve_hs_name() {
    // 1. Reserved package/dependency name "hs" in emet.toml must be rejected.
    let bad_pkg_toml = r#"
[package]
name = "hs"
version = "0.1.0"
"#;
    assert!(
        EmetManifest::parse("emet.toml", bad_pkg_toml).is_err(),
        "`[package].name = \"hs\"` must be rejected"
    );

    let bad_dep_toml = r#"
[package]
name = "my_app"
version = "0.1.0"

[dependencies]
hs = { path = "hs", lang = "haskell" }
"#;
    assert!(
        EmetManifest::parse("emet.toml", bad_dep_toml).is_err(),
        "`[dependencies] hs = ...` must be rejected"
    );

    // 2. Emet local/std type `ByteString` and `hs::Data::ByteString::ByteString` coexist and are distinct.
    let dir = unique_temp_dir("i2_distinct_bs");
    let manifest_toml = r#"
[package]
name = "hs_std_bs_distinct"
version = "0.1.0"
"#;
    let main_emet = r#"
import std::Haskell
import hs::Data::ByteString::{ByteString, length}
import hs::Data::ByteString::Char8::{pack}

data ByteString = LocalBS Int

mkLocal :: ByteString
mkLocal = LocalBS 10

localVal :: ByteString -> Int
localVal b = case b of {
  LocalBS n -> n
}

mkHs :: hs::Data::ByteString::ByteString
mkHs = pack (Haskell.fromString "ABC")

pub main :: Int
main = localVal mkLocal + Haskell.toInt (length mkHs)
"#;
    write_project(&dir, manifest_toml, main_emet, &[]);

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "13");
    let _ = fs::remove_dir_all(&dir);

    // 3. Passing Emet ByteString where hs::Data::ByteString::ByteString is expected must fail typechecking.
    let mismatch_dir = unique_temp_dir("i2_mismatch_bs");
    let mismatch_main = r#"
import hs::Data::ByteString::{ByteString, length}

data ByteString = LocalBS Int

badLen :: ByteString -> Int
badLen b = length b

pub main :: Int
main = badLen (LocalBS 1)
"#;
    write_project(&mismatch_dir, manifest_toml, mismatch_main, &[]);
    let mismatch_bag = check_project_dir(&mismatch_dir);
    assert!(
        mismatch_bag.has_errors(false),
        "passing Emet ByteString to hs::Data::ByteString::length must fail typechecking"
    );
    let _ = fs::remove_dir_all(&mismatch_dir);
}

#[test]
fn adr0112_i2_separate_hs_std_text_from_emet_std_text() {
    let dir = unique_temp_dir("i2_distinct_text");
    let manifest_toml = r#"
[package]
name = "hs_std_text"
version = "0.1.0"
"#;
    let main_emet = r#"
import std::Haskell
import std::Text
import hs::Data::Text::{Text, pack, length}

mkStdText :: Text
mkStdText = Text.empty

mkHsText :: hs::Data::Text::Text
mkHsText = pack (Haskell.fromString "hello")

pub main :: Int
main = Text.length mkStdText + Haskell.toInt (length mkHsText)
"#;
    write_project(&dir, manifest_toml, main_emet, &[]);

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "5");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0112_i3_share_boundary_type_with_haskell_dep() {
    let dir = unique_temp_dir("i3_share_types");
    let manifest_toml = r#"
[package]
name = "hs_std_share"
version = "0.1.0"

[dependencies]
hs_bridge = { path = "hs", lang = "haskell" }
"#;
    let main_emet = r#"
import std::Haskell
import hs::Data::Map::Strict::{Map, singleton}
import std::Data::ByteString
import hs_bridge::{lookupMapOrZero, bsLen}

k7 :: Int
k7 = 7

v39 :: Int
v39 = 39

mkMap :: hs::Data::Map::Strict::Map hs::Prelude::Int hs::Prelude::Int
mkMap = singleton (Haskell.fromInt k7) (Haskell.fromInt v39)

mkBs :: ByteString
mkBs = ByteString.pack [65, 66, 67]

pub main :: Int
main = Haskell.toInt (lookupMapOrZero (Haskell.fromInt 7) mkMap)
  + Haskell.toInt (bsLen (Haskell.fromByteString mkBs))
"#;
    let hs_src = r#"module Bridge (lookupMapOrZero, bsLen) where

import qualified Data.Map.Strict as M
import qualified Data.ByteString as B

lookupMapOrZero :: Int -> M.Map Int Int -> Int
lookupMapOrZero k m = case M.lookup k m of
  Nothing -> 0
  Just v -> v

bsLen :: B.ByteString -> Int
bsLen b = B.length b
"#;
    write_project(&dir, manifest_toml, main_emet, &[("hs/Bridge.hs", hs_src)]);

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "42");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0112_a2_hs_std_mcor_prefix_and_native_run() {
    let dir = unique_temp_dir("a2_mcor_prefix");
    let manifest_toml = r#"
[package]
name = "hs_std_mcor"
version = "0.1.0"
"#;
    let main_emet = r#"
import std::Haskell
import hs::Data::ByteString::{length}
import hs::Data::ByteString::Char8::{pack}

pub main :: Int
main = Haskell.toInt (length (pack (Haskell.fromString "ABC")))
"#;
    write_project(&dir, manifest_toml, main_emet, &[]);

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    let mut hs_std_set = std::collections::BTreeSet::new();
    hs_std_set.insert("Data.ByteString".to_owned());
    let bundle = emet::haskell_import::compile_haskell_deps_and_std(
        &std::collections::BTreeMap::new(),
        &hs_std_set,
        &[],
    )
    .expect("compile hs_std Data.ByteString");
    let bs_dep = bundle
        .hs_std_modules
        .get("Data.ByteString")
        .expect("Data.ByteString in hs_std_modules");
    assert!(
        bs_dep.prefix.starts_with("__hs_std__"),
        "expected `__hs_std__` prefix, got: {}",
        bs_dep.prefix
    );
    assert!(
        bs_dep
            .core
            .funcs
            .iter()
            .any(|f| f.name.starts_with("__hs_std__")),
        "MCOR module must contain `__hs_std__` prefixed functions"
    );

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "3");
    let _ = fs::remove_dir_all(&dir);
}
