use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::typesys::check_project_dir;

const EXPECTED_MIMOID_REV: &str = "cf3770237104445c85b99651a9b9874612c142fd";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0120_{label}_{}_{}",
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

fn host_target_str() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "linux", target_env = "musl")) {
        "x86_64-unknown-linux-musl"
    } else if cfg!(all(target_os = "windows", target_env = "gnu")) {
        "x86_64-pc-windows-gnu"
    } else if cfg!(target_os = "windows") {
        "x86_64-pc-windows-msvc"
    } else {
        "x86_64-unknown-linux-gnu"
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

fn hs_string_literal(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn adr0120_i1_a1_native_exe_directory_and_bytestring_io() {
    let dir = unique_temp_dir("i1_a1_native_io");
    let regular_file = dir.join("sample.txt");
    let empty_file = dir.join("empty.txt");
    let missing_file = dir.join("does_not_exist.txt");
    let symlink_path = dir.join("sample.link");

    fs::write(&regular_file, b"hello").expect("write regular file");
    fs::write(&empty_file, b"").expect("write empty file");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&regular_file, &symlink_path).expect("create symlink");

    let reg_lit = hs_string_literal(&regular_file);
    let empty_lit = hs_string_literal(&empty_file);
    let missing_lit = hs_string_literal(&missing_file);
    let link_lit = hs_string_literal(&symlink_path);

    let hs_src = format!(
        r#"module IoCheck (runChecks) where

import Control.Exception (try)
import qualified Data.ByteString as BS
import System.Directory (doesFileExist, pathIsSymbolicLink)
import System.IO (stdin, stdout)
import System.IO.Error (IOError, isDoesNotExistError)
import System.IO.Unsafe (unsafePerformIO)

runChecks :: Int -> Int
runChecks _ = unsafePerformIO $ do
  eReg <- doesFileExist {reg_lit}
  eEmpty <- doesFileExist {empty_lit}
  eMissing <- doesFileExist {missing_lit}
  lReg <- try (pathIsSymbolicLink {reg_lit}) :: IO (Either IOError Bool)
  lLink <- try (pathIsSymbolicLink {link_lit}) :: IO (Either IOError Bool)
  lMissing <- try (pathIsSymbolicLink {missing_lit}) :: IO (Either IOError Bool)
  rReg <- try (BS.readFile {reg_lit}) :: IO (Either IOError BS.ByteString)
  rEmpty <- try (BS.readFile {empty_lit}) :: IO (Either IOError BS.ByteString)
  rMissing <- try (BS.readFile {missing_lit}) :: IO (Either IOError BS.ByteString)
  gotEof <- try (BS.hGetSome stdin 16) :: IO (Either IOError BS.ByteString)
  putEmpty <- try (BS.hPut stdout BS.empty) :: IO (Either IOError ())
  putData <- try (BS.hPut stdout (BS.pack [79, 75, 58])) :: IO (Either IOError ())
  let s1 = if eReg then 1 else 0
      s2 = if eEmpty then 2 else 0
      s3 = if not eMissing then 4 else 0
      s4 = case lReg of
             Right False -> 8
             _ -> 0
      s5 = case lLink of
             Right True -> 16
             _ -> 0
      s6 = case lMissing of
             Left err -> if isDoesNotExistError err then 32 else 0
             _ -> 0
      s7 = case rReg of
             Right bs -> if BS.unpack bs == [104, 101, 108, 108, 111] then 64 else 0
             _ -> 0
      s8 = case rEmpty of
             Right bs -> if BS.null bs then 128 else 0
             _ -> 0
      s9 = case rMissing of
             Left err -> if isDoesNotExistError err then 256 else 0
             _ -> 0
      s10 = case gotEof of
              Right bs -> if BS.null bs then 512 else 0
              _ -> 0
      s11 = case putEmpty of
              Right () -> 1024
              _ -> 0
      s12 = case putData of
              Right () -> 2048
              _ -> 0
  return (s1 + s2 + s3 + s4 + s5 + s6 + s7 + s8 + s9 + s10 + s11 + s12)
"#
    );

    let manifest = r#"
[package]
name = "adr0120_io_check"
version = "0.1.0"

[dependencies]
hs_io = { path = "hs", lang = "haskell" }
"#;
    let main_src = r#"
import std::Haskell
import hs_io::{runChecks}

pub main :: Int
main = Haskell.toInt (runChecks (Haskell.fromInt 0))
"#;
    write_project(&dir, manifest, main_src, &[("hs/IoCheck.hs", &hs_src)]);
    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:#?}",
        bag.resolve()
    );

    let exe_path = dir.join(if cfg!(windows) {
        "out_exe.exe"
    } else {
        "out_exe"
    });
    let build_out = Command::new(env!("CARGO_BIN_EXE_emet"))
        .current_dir(&dir)
        .args([
            "build",
            "--target",
            host_target_str(),
            "--emit",
            "exe",
            "-o",
            exe_path.to_str().expect("utf-8 exe path"),
        ])
        .output()
        .expect("run emet build");
    assert!(
        build_out.status.success(),
        "emet build failed: stdout={} stderr={}",
        String::from_utf8_lossy(&build_out.stdout),
        String::from_utf8_lossy(&build_out.stderr)
    );

    // Run directly without chmod to confirm ADR 0120 executable bit and host dispatch together.
    let run_out = Command::new(&exe_path)
        .stdin(Stdio::null())
        .output()
        .expect("run native exe without chmod");
    assert!(
        run_out.status.success(),
        "native exe trapped or failed: status={:?} stdout={:?} stderr={:?}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );

    #[cfg(unix)]
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout).trim(),
        "OK:4095",
        "unexpected stdout from native Directory + ByteString I/O check"
    );
    #[cfg(windows)]
    // On Windows x86_64 standalone stub, only `not eMissing` (bit 4) succeeds as expected;
    // the remaining operations return UnsupportedOperation (-3) without trapping.
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout).trim(),
        "4",
        "unexpected stdout from Windows standalone stub check"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0120_i2_a2_hs_std_system_directory_uses_is_lib_and_user_prim_rejected() {
    use std::collections::{BTreeMap, BTreeSet};

    // 1. Direct compilation of hs::System::Directory succeeds via is_lib: true.
    let mut std_mods = BTreeSet::new();
    std_mods.insert("System.Directory".to_owned());
    let bundle =
        emet::haskell_import::compile_haskell_deps_and_std(&BTreeMap::new(), &std_mods, &[])
            .expect("compile hs::System::Directory with is_lib: true");
    assert!(
        bundle.hs_std_modules.contains_key("System.Directory"),
        "expected compiled System.Directory in hs_std_modules"
    );

    // 2. Importing hs::System::Directory without crossing an IO value compiles cleanly with zero errors.
    let dir = unique_temp_dir("i2_a2_hs_std_dir");
    let manifest = r#"
[package]
name = "hs_std_dir_ok"
version = "0.1.0"
"#;
    let main_src = r#"
import hs::System::Directory

pub main :: Int
main = 42
"#;
    write_project(&dir, manifest, main_src, &[]);
    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "import hs::System::Directory check failed: {:#?}",
        bag.resolve()
    );

    let cfg = BuildConfig {
        target: host_target(),
        emit: EmitKind::Exe,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(&dir, &cfg).expect("compile hs::System::Directory exe");
    assert!(
        !art.wasm.is_empty(),
        "expected non-empty native artifact for hs::System::Directory"
    );
    let _ = fs::remove_dir_all(&dir);

    // 3. Explicitly importing `doesFileExist :: FilePath -> IO Bool` no longer fails with
    //    `reserved name 'prim'doesFileExist'`; it only triggers ADR 0115's Prelude.IO boundary check.
    let io_ref_dir = unique_temp_dir("i2_a2_hs_std_dir_io_ref");
    let io_ref_main = r#"
import hs::System::Directory::{doesFileExist}

pub main :: Int
main = 42
"#;
    write_project(&io_ref_dir, manifest, io_ref_main, &[]);
    let io_ref_bag = check_project_dir(&io_ref_dir);
    let io_ref_msgs: String = io_ref_bag
        .resolve()
        .iter()
        .map(|d| d.message().to_owned())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !io_ref_msgs.contains("reserved name 'prim'"),
        "hs::System::Directory must not trigger prim' reserved-name error: {io_ref_msgs}"
    );
    assert!(
        io_ref_msgs.contains("cannot cross the Emet boundary")
            && io_ref_msgs.contains("Prelude.IO"),
        "expected ADR 0115 Prelude.IO boundary rejection, got: {io_ref_msgs}"
    );
    let _ = fs::remove_dir_all(&io_ref_dir);

    // 4. User-provided Haskell modules remain is_lib: false, so `prim'` declarations are still E03006.
    let bad_dir = unique_temp_dir("i2_a2_user_prim_rejected");
    let bad_manifest = r#"
[package]
name = "user_prim_bad"
version = "0.1.0"

[dependencies]
hs_bad = { path = "hs", lang = "haskell" }
"#;
    let bad_hs = r#"module BadPrim (prim'foo) where

prim'foo :: Int
prim'foo = 1
"#;
    let bad_main = r#"
import hs_bad::{prim'foo}

pub main :: Int
main = prim'foo
"#;
    write_project(
        &bad_dir,
        bad_manifest,
        bad_main,
        &[("hs/BadPrim.hs", bad_hs)],
    );
    let bad_bag = check_project_dir(&bad_dir);
    assert!(
        bad_bag.has_errors(false),
        "user-defined prim' declaration must still be rejected"
    );
    let diags = bad_bag.resolve();
    assert!(
        diags
            .iter()
            .any(|d| d.code().as_str() == "E03006"
                && d.message().contains("reserved name 'prim'foo'")),
        "expected E03006 reserved name 'prim'foo', got: {diags:#?}"
    );
    let _ = fs::remove_dir_all(&bad_dir);
}

#[cfg(unix)]
#[test]
fn adr0120_i3_a3_cli_emit_exe_sets_executable_bit_only_for_exe() {
    use std::os::unix::fs::PermissionsExt;

    let dir = unique_temp_dir("i3_a3_exec_bits");
    let manifest = r#"
[package]
name = "exec_bit_app"
version = "0.1.0"
"#;
    let main_src = r#"
pub main :: Int
main = 7
"#;
    write_project(&dir, manifest, main_src, &[]);
    let target = host_target_str();

    let exe_out = dir.join("out_exe");
    let auto_out = dir.join("out_auto");
    let wasm_out = dir.join("out.wasm");
    let obj_out = dir.join("out.o");
    let mcor_out = dir.join("out.mcore");

    for (tgt, emit, out_path) in [
        (target, "exe", &exe_out),
        (target, "auto", &auto_out),
        ("wasm32-wasip1", "wasm", &wasm_out),
        (target, "obj", &obj_out),
        (target, "mcore-ir", &mcor_out),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_emet"))
            .current_dir(&dir)
            .args([
                "build",
                "--target",
                tgt,
                "--emit",
                emit,
                "-o",
                out_path.to_str().expect("utf-8 output path"),
            ])
            .output()
            .unwrap_or_else(|e| panic!("run emet build --emit {emit}: {e}"));
        assert!(
            out.status.success(),
            "emet build --target {tgt} --emit {emit} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let exe_mode = fs::metadata(&exe_out)
        .expect("stat exe")
        .permissions()
        .mode();
    assert_eq!(
        exe_mode & 0o777,
        0o755,
        "expected 0o755 for --emit exe, got {exe_mode:#o}"
    );
    let auto_mode = fs::metadata(&auto_out)
        .expect("stat auto")
        .permissions()
        .mode();
    assert_eq!(
        auto_mode & 0o777,
        0o755,
        "expected 0o755 for native --emit auto, got {auto_mode:#o}"
    );

    let run_exe = Command::new(&exe_out)
        .output()
        .expect("execute out_exe directly without chmod");
    assert!(
        run_exe.status.success(),
        "out_exe failed: status={:?} stderr={}",
        run_exe.status,
        String::from_utf8_lossy(&run_exe.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_exe.stdout).trim(), "7");

    for (label, path) in [
        ("wasm", &wasm_out),
        ("obj", &obj_out),
        ("mcore-ir", &mcor_out),
    ] {
        let mode = fs::metadata(path)
            .unwrap_or_else(|e| panic!("stat {label}: {e}"))
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o111,
            0,
            "expected no executable bit on --emit {label}, got {mode:#o}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0120_i4_a5_wasm_host_import_contract_pure_vs_io() {
    let manifest = r#"
[package]
name = "wasi_contract_app"
version = "0.1.0"

[dependencies]
hs_io = { path = "hs", lang = "haskell" }
"#;
    let hs_src = r#"module WasiContract (pureFn, ioFn) where

import qualified Data.ByteString as BS
import System.Directory (doesFileExist, pathIsSymbolicLink)
import System.IO (stdin, stdout)
import System.IO.Unsafe (unsafePerformIO)

pureFn :: Int -> Int
pureFn n = n + 1

ioFn :: Int -> Int
ioFn n = unsafePerformIO $ do
  e <- doesFileExist "/etc/hosts"
  s <- pathIsSymbolicLink "/etc/hosts"
  b <- BS.readFile "/etc/hosts"
  g <- BS.hGetSome stdin 4
  BS.hPut stdout g
  return (n + (if e then 1 else 0) + (if s then 2 else 0) + BS.length b)
"#;
    let host_ops = [
        b"rt_does_file_exist".as_slice(),
        b"rt_path_is_symlink".as_slice(),
        b"rt_file_size".as_slice(),
        b"rt_read_file_into".as_slice(),
        b"rt_hget_some_into".as_slice(),
        b"rt_hput_bytes".as_slice(),
    ];

    let pure_dir = unique_temp_dir("i4_wasi_pure");
    let pure_main = r#"
import std::Haskell
import hs_io::{pureFn}

pub main :: Int
main = Haskell.toInt (pureFn (Haskell.fromInt 41))
"#;
    write_project(
        &pure_dir,
        manifest,
        pure_main,
        &[("hs/WasiContract.hs", hs_src)],
    );
    let wasi_cfg = BuildConfig {
        target: TargetTriple::Wasm32WasiP1,
        emit: EmitKind::Auto,
        ..BuildConfig::default()
    };
    let pure_art = compile_package_to_artifacts(&pure_dir, &wasi_cfg).expect("compile pure wasi");
    assert!(
        !contains_bytes(&pure_art.wasm, b"golem_host"),
        "pure wasm32-wasip1 module must not import golem_host"
    );
    for op in host_ops {
        assert!(
            !contains_bytes(&pure_art.wasm, op),
            "pure wasm32-wasip1 module must not import {}",
            String::from_utf8_lossy(op)
        );
    }
    let _ = fs::remove_dir_all(&pure_dir);

    let io_dir = unique_temp_dir("i4_wasi_io");
    let io_main = r#"
import std::Haskell
import hs_io::{ioFn}

pub main :: Int
main = Haskell.toInt (ioFn (Haskell.fromInt 0))
"#;
    write_project(
        &io_dir,
        manifest,
        io_main,
        &[("hs/WasiContract.hs", hs_src)],
    );
    let io_art = compile_package_to_artifacts(&io_dir, &wasi_cfg).expect("compile io wasi");
    assert!(
        contains_bytes(&io_art.wasm, b"golem_host"),
        "IO-reachable wasm32-wasip1 module must import golem_host"
    );
    for op in host_ops {
        assert!(
            contains_bytes(&io_art.wasm, op),
            "IO-reachable wasm32-wasip1 module must import {}",
            String::from_utf8_lossy(op)
        );
    }
    let _ = fs::remove_dir_all(&io_dir);
}

#[test]
fn adr0120_mimoid_revision_consistency() {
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
}
