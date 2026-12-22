use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};

const EXPECTED_MIMOID_REV: &str = "d38130c131dd15429cbdf39ca9406aa52bee2ac6";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0133_{label}_{}_{}",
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

fn wasmtime_bin() -> Option<PathBuf> {
    let bin = std::env::var_os("EMET_WASMTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("wasmtime"));
    let probe = Command::new(&bin).arg("--version").output().ok()?;
    probe.status.success().then_some(bin)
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
        "native exe failed (status {:?}): stderr={} stdout={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout),
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn compile_and_run_wasi_default_stack(dir: &Path, wasm_name: &str) -> Option<String> {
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
    let wasm_path = dir.join(wasm_name);
    fs::write(&wasm_path, &art.wasm).expect("write wasm");

    let bin = wasmtime_bin()?;
    let out = Command::new(&bin)
        .arg("run")
        .arg(&wasm_path)
        .output()
        .expect("run wasmtime on default stack");
    assert!(
        out.status.success(),
        "wasmtime (default stack) failed (status {:?}): stderr={} stdout={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout),
    );
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn adr0133_i1_a1_mimoid_rev_pinned() {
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
        "tests/adr0127.rs",
        "tests/adr0128.rs",
        "tests/adr0131.rs",
    ] {
        let src = fs::read_to_string(root.join(test_rel)).expect("read test");
        assert!(
            src.contains(EXPECTED_MIMOID_REV),
            "{test_rel} must pin {EXPECTED_MIMOID_REV}"
        );
    }
}

#[test]
fn adr0133_i2_a2_unforced_strict_len_default_stack() {
    let dir = unique_temp_dir("i2_a2_unforced_strict_len");
    let manifest = r#"
[package]
name = "adr0133_unforced_strict_len"
version = "0.1.0"

[dependencies]
deep = { path = "deep", lang = "haskell" }
"#;
    // `acc'` is not forced with `seq`, so each step builds `Add(Force(acc), 1)`;
    // mimoid ADR 0160 evaluates that chain on its continuation stack.
    let deep_hs = r#"{-# LANGUAGE OverloadedStrings #-}
module UnforcedStrictLen (report) where

import qualified Data.Text as T

strictLen :: Int -> [Int] -> Int
strictLen acc [] = acc
strictLen acc (x:xs) =
  let acc' = acc + 1
   in x `seq` strictLen acc' xs

report :: T.Text
report =
  T.intercalate ","
    [T.pack (show (strictLen 0 (map (+ 1) (replicate n 1)))) | n <- [0, 1, 20000]]
"#;
    let main_src = "import std::Haskell\nimport std::Data::Text\nimport deep\npub main :: String\nmain = Text.unpack (Haskell.toText deep::report)\n";
    write_files(
        &dir,
        &[
            ("emet.toml", manifest),
            ("deep/UnforcedStrictLen.hs", deep_hs),
            ("src/main.emet", main_src),
        ],
    );

    let expected = "0,1,20000";

    let native_out = compile_and_run_native(&dir);
    assert_eq!(
        native_out.trim(),
        expected,
        "unexpected native output for unforced strictLen"
    );

    if let Some(wasi_out) = compile_and_run_wasi_default_stack(&dir, "deep.wasm") {
        assert_eq!(
            wasi_out.trim(),
            native_out.trim(),
            "native vs wasmtime output mismatch for unforced strictLen"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
