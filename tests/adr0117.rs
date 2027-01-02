#[path = "support/native_exe.rs"]
mod native_exe;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::typesys::check_project_dir;

const EXPECTED_MIMOID_REV: &str = "fb775e01a6c0bed3d04fa6cf4c68834269005757";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0117_{label}_{}_{}",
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

fn compile_and_run_native(dir: &Path) -> std::process::Output {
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
    native_exe::output(&mut Command::new(&exe_path)).expect("run native exe")
}

#[test]
fn adr0117_i1_system_directory_and_io_error_compile_and_wasi_imports() {
    let dir = unique_temp_dir("i1_compile_wasi");
    let hs_src = r#"module DirMod (checkPermissionErr, checkTryIoError, checkFileExist, checkSymlink) where

import Control.Exception (IOErrorType (..), try)
import System.Directory (doesFileExist, pathIsSymbolicLink)
import System.IO.Error (IOError, ioError, isDoesNotExistError, isPermissionError, mkIOError)
import System.IO.Unsafe (unsafePerformIO)

checkPermissionErr :: Int -> Int
checkPermissionErr n =
  let e1 = mkIOError PermissionError "denied" Nothing (Just "a.peg")
      e2 = mkIOError DoesNotExistError "missing" Nothing Nothing
      e3 = mkIOError UnsupportedOperation "unsupported" Nothing Nothing
      e4 = mkIOError UserError "user" Nothing Nothing
      b1 = if isPermissionError e1 then 1 else 0
      b2 = if isPermissionError e2 then 1 else 0
      b3 = if isPermissionError e3 then 1 else 0
      b4 = if isPermissionError e4 then 1 else 0
      b5 = if isDoesNotExistError e2 then 1 else 0
  in n + b1 * 10000 + b2 * 1000 + b3 * 100 + b4 * 10 + b5

checkTryIoError :: Int -> Int
checkTryIoError _ =
  let res = unsafePerformIO (try (ioError (mkIOError PermissionError "denied" Nothing (Just "b.peg"))) :: IO (Either IOError Int))
  in case res of
       Left e -> if isPermissionError e then 7 else 2
       Right v -> v

checkFileExist :: Int -> Int
checkFileExist _ =
  if unsafePerformIO (doesFileExist "/etc/hosts") then 1 else 0

checkSymlink :: Int -> Int
checkSymlink _ =
  let res = unsafePerformIO (try (pathIsSymbolicLink "/nonexistent_emet_adr0117") :: IO (Either IOError Bool))
  in case res of
       Left e -> if isDoesNotExistError e then 2 else 3
       Right True -> 1
       Right False -> 0
"#;
    let manifest = r#"
[package]
name = "dir_io_err_app"
version = "0.1.0"

[dependencies]
hs_dir = { path = "hs", lang = "haskell" }
"#;
    let main_src = r#"
import std::Haskell
import hs_dir::{checkPermissionErr, checkTryIoError, checkFileExist, checkSymlink}

pub main :: Int
main = run checkPermissionErr + run checkTryIoError * 100 + run checkFileExist + run checkSymlink

run :: (hs::Prelude::Int -> hs::Prelude::Int) -> Int
run check = Haskell.toInt (check (Haskell.fromInt 0))
"#;
    write_project(&dir, manifest, main_src, &[("hs/DirMod.hs", hs_src)]);
    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:#?}",
        bag.resolve()
    );

    let wasi_cfg = BuildConfig {
        target: TargetTriple::Wasm32WasiP1,
        emit: EmitKind::Auto,
        ..BuildConfig::default()
    };
    let wasi_art = compile_package_to_artifacts(&dir, &wasi_cfg).expect("compile wasm32-wasip1");
    assert!(
        wasi_art.wasm.windows(10).any(|w| w == b"golem_host"),
        "wasm32-wasip1 artifact must import golem_host"
    );
    assert!(
        wasi_art
            .wasm
            .windows(18)
            .any(|w| w == b"rt_does_file_exist"),
        "wasm32-wasip1 artifact must import rt_does_file_exist"
    );
    assert!(
        wasi_art
            .wasm
            .windows(18)
            .any(|w| w == b"rt_path_is_symlink"),
        "wasm32-wasip1 artifact must import rt_path_is_symlink"
    );

    // Per ADR 0120, standalone native EmitKind::Exe registers __mimoid_standalone_host_dispatch,
    // so executing rt_does_file_exist / rt_path_is_symlink succeeds without trapping.
    let out = compile_and_run_native(&dir);
    assert!(
        out.status.success(),
        "expected standalone native exe to succeed with host dispatch (ADR 0120), got {:?} stdout={:?} stderr={:?}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let expected = if cfg!(unix) {
        // checkPermissionErr(10001) + checkTryIoError(7)*100 + doesFileExist("/etc/hosts")(1) + pathIsSymbolicLink(missing->DoesNotExistError=2)
        "10704"
    } else {
        // On Windows x86_64 standalone stub: doesFileExist -> False(0), pathIsSymbolicLink -> UnsupportedOperation(3)
        "10704"
    };
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        expected,
        "unexpected stdout from standalone native exe"
    );
    let _ = fs::remove_dir_all(&dir);

    // Pure System.IO.Error + Control.Exception (try/ioError) without System.Directory runs on native.
    let io_dir = unique_temp_dir("i1_io_error_runtime");
    let io_main = r#"
import std::Haskell
import hs_dir::{checkPermissionErr, checkTryIoError}

pub main :: Int
main = run checkPermissionErr + run checkTryIoError * 10

run :: (hs::Prelude::Int -> hs::Prelude::Int) -> Int
run check = Haskell.toInt (check (Haskell.fromInt 0))
"#;
    write_project(&io_dir, manifest, io_main, &[("hs/DirMod.hs", hs_src)]);
    let io_bag = check_project_dir(&io_dir);
    assert!(
        !io_bag.has_errors(false),
        "check_project_dir failed for io_error_runtime: {:#?}",
        io_bag.resolve()
    );
    let io_out = compile_and_run_native(&io_dir);
    assert!(
        io_out.status.success(),
        "native exe failed (status {:?}): {}",
        io_out.status.code(),
        String::from_utf8_lossy(&io_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&io_out.stdout).trim(), "10071");
    let _ = fs::remove_dir_all(&io_dir);
}

#[test]
fn adr0117_i2_hs_std_io_error_and_directory_base_library() {
    assert!(
        mimoid_hs::program::BASE_LIBRARY
            .iter()
            .any(|(name, _)| *name == "System.Directory"),
        "BASE_LIBRARY must include System.Directory"
    );
    assert!(
        mimoid_hs::program::BASE_LIBRARY
            .iter()
            .any(|(name, _)| *name == "System.IO.Error"),
        "BASE_LIBRARY must include System.IO.Error"
    );

    let dir = unique_temp_dir("i2_hs_std_io_error");
    let manifest = r#"
[package]
name = "hs_std_io_error_app"
version = "0.1.0"
"#;
    let main_src = r#"
import hs::System::IO::Error::{isPermissionError, isDoesNotExistError, isUserError}

pub main :: Int
main = 42
"#;
    write_project(&dir, manifest, main_src, &[]);
    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "hs::System::IO::Error check failed: {:#?}",
        bag.resolve()
    );
    let out = compile_and_run_native(&dir);
    assert!(
        out.status.success(),
        "hs::System::IO::Error native exe failed (status {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");
    let _ = fs::remove_dir_all(&dir);

    // Per ADR 0120, hs::System::Directory is compiled via compile_base_library_module_with_parser_and_options
    // (is_lib: true), so prim'doesFileExist is no longer rejected as a reserved name.
    // Explicitly referencing `doesFileExist :: FilePath -> IO Bool` still hits ADR 0115's
    // Prelude.IO boundary check rather than the old prim' reserved-name error.
    let mut std_mods = std::collections::BTreeSet::new();
    std_mods.insert("System.Directory".to_owned());
    let bundle = emet::haskell_import::compile_haskell_deps_and_std(
        &std::collections::BTreeMap::new(),
        &std_mods,
        &[],
    )
    .expect("hs::System::Directory must compile under ADR 0120 is_lib: true");
    assert!(
        bundle.hs_std_modules.contains_key("System.Directory"),
        "expected compiled System.Directory module in bundle"
    );

    let sym_dir = unique_temp_dir("i2_hs_std_dir_io_boundary");
    let sym_main = r#"
import hs::System::Directory::{doesFileExist}

pub main :: Int
main = 0
"#;
    write_project(&sym_dir, manifest, sym_main, &[]);
    let sym_bag = check_project_dir(&sym_dir);
    let sym_msgs: String = sym_bag
        .resolve()
        .iter()
        .map(|d| d.message().to_owned())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !sym_msgs.contains("reserved name 'prim'"),
        "hs::System::Directory must not fail with prim' reserved-name error under ADR 0120: {sym_msgs}"
    );
    assert!(
        sym_msgs.contains("cannot cross the Emet boundary") && sym_msgs.contains("Prelude.IO"),
        "expected ADR 0115 Prelude.IO boundary rejection for explicit doesFileExist import, got: {sym_msgs}"
    );
    let _ = fs::remove_dir_all(&sym_dir);
}

#[test]
fn adr0117_i3_mimoid_revision_consistency() {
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
        let mut seen = 0usize;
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
            seen += 1;
        }
        assert_eq!(seen, 2);
    }
}
