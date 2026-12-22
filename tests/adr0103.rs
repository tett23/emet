use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::manifest::{DependencyLang, EmetManifest};
use emet::typesys::check_project_dir;

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0103_{label}_{}_{}",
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
    let out = Command::new(&exe_path).output().expect("run native exe");
    assert!(
        out.status.success(),
        "native exe failed (status {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn run_wasm_main_if_available(dir: &Path) -> Option<String> {
    let wasmtime_bin = std::env::var_os("EMET_WASMTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("wasmtime"));
    let probe = Command::new(&wasmtime_bin).arg("--version").output().ok()?;
    if !probe.status.success() {
        return None;
    }
    let cfg = BuildConfig {
        target: TargetTriple::Wasm32UnknownUnknown,
        emit: EmitKind::Auto,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(dir, &cfg).expect("compile wasm");
    let wasm_path = dir.join("out.wasm");
    fs::write(&wasm_path, &art.wasm).expect("write wasm");
    let out = Command::new(&wasmtime_bin)
        .arg("run")
        .arg("--invoke")
        .arg("main")
        .arg(&wasm_path)
        .output()
        .expect("run wasmtime");
    assert!(
        out.status.success(),
        "wasmtime failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[test]
fn adr0103_i1_haskell2010_polymorphic_import_without_annotations() {
    let dir = unique_temp_dir("i1_poly");
    let manifest_toml = r#"
[package]
name = "hs_poly"
version = "0.1.0"

[dependencies]
hs_utils = { path = "hs", lang = "haskell" }
"#;
    let parsed_manifest = EmetManifest::parse("emet.toml", manifest_toml).expect("parse manifest");
    assert_eq!(
        parsed_manifest.dependencies["hs_utils"].lang,
        Some(DependencyLang::Haskell)
    );

    let main_emet = r#"
import std::Haskell
import hs_utils::{len, idPoly, Box, unbox}

pub main :: Int
main = n1 + n2 + x + y
  where {
    n1 = Haskell.toInt (len (Haskell.fromList [Haskell.fromInt 1, Haskell.fromInt 2, Haskell.fromInt 3]))
    n2 = Haskell.toInt (len (Haskell.fromList [Haskell.fromBool True, Haskell.fromBool False]))
    x = Haskell.toInt (idPoly (Haskell.fromInt 40))
    y = Haskell.toInt (unbox (Box (Haskell.fromInt 2)))
  }
"#;
    let hs_src = r#"module Utils (len, idPoly, Box(..), unbox) where

data Box a = Box a

len :: [a] -> Int
len [] = 0
len (_:xs) = 1 + len xs

idPoly :: a -> a
idPoly x = x

unbox :: Box a -> a
unbox (Box x) = x
"#;

    write_project(&dir, manifest_toml, main_emet, &[("hs/Utils.hs", hs_src)]);

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    if let Some(wasm_out) = run_wasm_main_if_available(&dir) {
        assert_eq!(wasm_out, "47");
    }

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "47");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0103_i2_reject_ghc_extensions_and_c_ffi() {
    let dir_ext = unique_temp_dir("i2_ext");
    let manifest_toml = r#"
[package]
name = "hs_bad_ext"
version = "0.1.0"

[dependencies]
hs_bad = { path = "hs", lang = "haskell" }
"#;
    let main_emet = r#"
import hs_bad::{f}

pub main :: Int
main = f 1
"#;
    let bad_ext_hs = r#"{-# LANGUAGE TypeFamilies #-}
module BadExt (f) where

f :: Int -> Int
f x = x + 1
"#;
    write_project(
        &dir_ext,
        manifest_toml,
        main_emet,
        &[("hs/BadExt.hs", bad_ext_hs)],
    );

    let bag_ext = check_project_dir(&dir_ext);
    assert!(
        bag_ext.has_errors(false),
        "LANGUAGE TypeFamilies must be rejected during check"
    );
    let msg_ext: String = bag_ext
        .resolve()
        .iter()
        .map(|d| d.message())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        msg_ext.contains("StrictHaskell2010") || msg_ext.contains("LANGUAGE"),
        "expected StrictHaskell2010 diagnostic, got: {msg_ext}"
    );
    assert!(
        compile_package_to_artifacts(&dir_ext, &BuildConfig::default()).is_err(),
        "compile_package_to_artifacts must reject LANGUAGE TypeFamilies"
    );
    let _ = fs::remove_dir_all(&dir_ext);

    let dir_ffi = unique_temp_dir("i2_ffi");
    let bad_ffi_hs = r#"module BadFfi (c_sin, f) where

foreign import ccall "c_sin" c_sin :: Double -> Double

f :: Int -> Int
f x = x
"#;
    write_project(
        &dir_ffi,
        manifest_toml,
        main_emet,
        &[("hs/BadFfi.hs", bad_ffi_hs)],
    );
    let bag_ffi = check_project_dir(&dir_ffi);
    assert!(
        bag_ffi.has_errors(false),
        "foreign import ccall must be rejected during check"
    );
    let msg_ffi: String = bag_ffi
        .resolve()
        .iter()
        .map(|d| d.message())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        msg_ffi.contains("StrictHaskell2010") || msg_ffi.contains("foreign import"),
        "expected StrictHaskell2010 FFI diagnostic, got: {msg_ffi}"
    );
    assert!(
        compile_package_to_artifacts(&dir_ffi, &BuildConfig::default()).is_err(),
        "compile_package_to_artifacts must reject foreign import ccall"
    );
    let _ = fs::remove_dir_all(&dir_ffi);
}

#[test]
fn adr0103_i3_transparent_thunk_lazy_list_termination() {
    let dir = unique_temp_dir("i3_thunk");
    let manifest_toml = r#"
[package]
name = "hs_thunk"
version = "0.1.0"

[dependencies]
hs_lazy = { path = "hs", lang = "haskell" }
"#;
    let main_emet = r#"
import std::Haskell
import std::List
import hs_lazy::{takeRepeatOne, hsRepeat, hsTake}

toInts :: hs::Prelude::List hs::Prelude::Int -> List Int
toInts xs = List.map Haskell.toInt (Haskell.toList xs)

sumList :: List Int -> Int
sumList xs = case xs of {
  [] -> 0;
  h : t -> h + sumList t
}

eqList :: List Int -> List Int -> Bool
eqList xs ys = case xs of {
  [] -> case ys of {
    [] -> True;
    _ : _ -> False
  };
  x : xt -> case ys of {
    [] -> False;
    y : yt -> (x == y) && eqList xt yt
  }
}

pub main :: Int
main = ok ? (sumList a + sumList b) : 99
  where {
    a = toInts (takeRepeatOne (Haskell.fromInt 5))
    b = toInts (hsTake (Haskell.fromInt 5) (hsRepeat (Haskell.fromInt 1)))
    ok = eqList a [1, 1, 1, 1, 1] && eqList b [1, 1, 1, 1, 1]
  }
"#;
    let hs_src = r#"module LazyList (takeRepeatOne, hsRepeat, hsTake) where

takeRepeatOne :: Int -> [Int]
takeRepeatOne n = take n (repeat 1)

hsRepeat :: a -> [a]
hsRepeat x = repeat x

hsTake :: Int -> [a] -> [a]
hsTake n xs = take n xs
"#;
    write_project(
        &dir,
        manifest_toml,
        main_emet,
        &[("hs/LazyList.hs", hs_src)],
    );

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    if let Some(wasm_out) = run_wasm_main_if_available(&dir) {
        assert_eq!(wasm_out, "10");
    }

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "10");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0103_i4_mutual_recursion_emet_and_haskell() {
    let dir = unique_temp_dir("i4_mutual");
    let manifest_toml = r#"
[package]
name = "hs_mutual"
version = "0.1.0"

[dependencies]
hs_parity = { path = "hs", lang = "haskell" }
"#;
    let main_emet = r#"
import std::Haskell
import hs_parity::{oddHs}

pub evenEm :: hs::Prelude::Int -> hs::Prelude::Bool
evenEm n = Haskell.toInt n == 0
  ? Haskell.fromBool True
  : oddHs (Haskell.fromInt (Haskell.toInt n - 1))

even :: Int -> Bool
even n = Haskell.toBool (evenEm (Haskell.fromInt n))

odd :: Int -> Bool
odd n = Haskell.toBool (oddHs (Haskell.fromInt n))

pub main :: Int
main = (even 6 && not (even 5) && odd 5 && not (odd 4)) ? 1 : 0
"#;
    let hs_src = r#"module Parity (oddHs) where
import Prelude hiding (even, odd)
import Main (evenEm)

oddHs :: Int -> Bool
oddHs n = if n == 0 then False else evenEm (n - 1)
"#;
    write_project(&dir, manifest_toml, main_emet, &[("hs/Parity.hs", hs_src)]);

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:?}",
        bag.resolve()
    );

    if let Some(wasm_out) = run_wasm_main_if_available(&dir) {
        assert_eq!(wasm_out, "1");
    }

    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "1");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0103_a2_no_ghc_rts_in_outputs() {
    let dir = unique_temp_dir("a2_no_rts");
    let manifest_toml = r#"
[package]
name = "hs_clean_bin"
version = "0.1.0"

[dependencies]
hs_utils = { path = "hs", lang = "haskell" }
"#;
    let main_emet = r#"
import std::Haskell
import hs_utils::{incHs}

pub main :: Int
main = Haskell.toInt (incHs (Haskell.fromInt 41))
"#;
    let hs_src = r#"module Utils (incHs) where

incHs :: Int -> Int
incHs x = x + 1
"#;
    write_project(&dir, manifest_toml, main_emet, &[("hs/Utils.hs", hs_src)]);

    // 1. wasm32-wasip1 output has no hs_init / libHSrts / libc
    let wasi_cfg = BuildConfig {
        target: TargetTriple::Wasm32WasiP1,
        emit: EmitKind::Auto,
        ..BuildConfig::default()
    };
    let wasi_art = compile_package_to_artifacts(&dir, &wasi_cfg).expect("compile wasm32-wasip1");
    assert!(wasi_art.wasm.starts_with(b"\0asm"));
    for forbidden in ["hs_init", "libHSrts", "libc.so", "libc.dylib"] {
        assert!(
            !wasi_art
                .wasm
                .windows(forbidden.len())
                .any(|w| w == forbidden.as_bytes()),
            "wasm32-wasip1 output must not contain `{forbidden}`"
        );
    }

    // 2. x86_64-unknown-linux-musl static executable has no hs_init / libHSrts / libc
    let musl_cfg = BuildConfig {
        target: TargetTriple::X86_64UnknownLinuxMusl,
        emit: EmitKind::Exe,
        ..BuildConfig::default()
    };
    let musl_art = compile_package_to_artifacts(&dir, &musl_cfg).expect("compile static musl");
    assert!(musl_art.wasm.starts_with(b"\x7fELF"));
    for forbidden in ["hs_init", "libHSrts", "libc.so", "/lib/ld-musl"] {
        assert!(
            !musl_art
                .wasm
                .windows(forbidden.len())
                .any(|w| w == forbidden.as_bytes()),
            "static musl output must not contain `{forbidden}`"
        );
    }

    // 3. Host native executable has no hs_init / libHSrts
    let host_cfg = BuildConfig {
        target: host_target(),
        emit: EmitKind::Exe,
        ..BuildConfig::default()
    };
    let host_art = compile_package_to_artifacts(&dir, &host_cfg).expect("compile host exe");
    for forbidden in ["hs_init", "libHSrts"] {
        assert!(
            !host_art
                .wasm
                .windows(forbidden.len())
                .any(|w| w == forbidden.as_bytes()),
            "host native output must not contain `{forbidden}`"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
