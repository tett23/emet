use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::typesys::check_project_dir;

const EXPECTED_MIMOID_REV: &str = "d38130c131dd15429cbdf39ca9406aa52bee2ac6";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0124_{label}_{}_{}",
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

#[test]
fn adr0124_i1_a1_mimoid_rev_pinned() {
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
    ] {
        let src = fs::read_to_string(root.join(test_rel)).expect("read test");
        assert!(
            src.contains(EXPECTED_MIMOID_REV),
            "{test_rel} must pin {EXPECTED_MIMOID_REV}"
        );
    }
}

#[test]
fn adr0124_i2_a2_traverse_pair_functor_map_text_native_and_wasi() {
    let dir = unique_temp_dir("i2_a2_helpers");
    let manifest = r#"
[package]
name = "adr0124_helpers"
version = "0.1.0"

[dependencies]
hs_pkg = { path = "hs", lang = "haskell" }
"#;
    let hs_src = r#"module Helpers (checkAll) where
import qualified Data.Map.Strict as M
import qualified Data.Map as ML
import qualified Data.Text as T

checkAll :: Int
checkAll =
  let -- 1. Prelude.traverse on list (without importing Data.Traversable)
      listSum = case traverse (\x -> Just (x + 1)) [1 :: Int, 2, 3] of
        Just xs -> sum xs
        Nothing -> -1
      -- 2. Functor ((,) a)
      (pFst, pSnd) = (+ 1) <$> (10 :: Int, 41 :: Int)
      -- 3. Traversable (Map k) via Prelude.traverse, plus Functor/Foldable (Map k)
      m = M.fromList [(1 :: Int, 10 :: Int), (2, 20), (3, 30)]
      ml = ML.fromList [(1 :: Int, 1 :: Int), (2, 2)]
      travMapSum = case traverse (\x -> Just (x * 2)) m of
        Just m' -> foldr (+) 0 m'
        Nothing -> -1
      functorFoldSum = foldr (+) 0 (fmap (+ 1) ml)
      -- 4. Data.Map.Strict.mapMaybe
      kept = M.mapMaybe (\x -> if x > 10 then Just (x `div` 10) else Nothing) m
      keptSum = foldr (+) 0 kept
      -- 5. Data.Map.Strict.(!)
      atTwo = m M.! 2
      -- 6. Data.Text.map
      mapped = T.map (\c -> if c == 'a' then 'z' else c) (T.pack "aba")
      textScore = if mapped == T.pack "zbz" then T.length mapped else -1
  in listSum + pFst + pSnd + travMapSum + functorFoldSum + keptSum + atTwo + textScore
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
            ("hs/Helpers.hs", hs_src),
        ],
    );

    let bag = check_project_dir(&dir);
    assert!(
        !bag.has_errors(false),
        "check_project_dir failed: {:#?}",
        bag.resolve()
    );

    // listSum = 2+3+4 = 9
    // pFst + pSnd = 10 + 42 = 52
    // travMapSum = 20+40+60 = 120
    // functorFoldSum = 2+3 = 5
    // keptSum = 2+3 = 5
    // atTwo = 20
    // textScore = 3
    // total = 9 + 52 + 120 + 5 + 5 + 20 + 3 = 214
    let native_out = compile_and_run_native(&dir);
    assert_eq!(native_out, "214", "unexpected native output");

    if let Some(wasi_out) = compile_and_run_wasi_if_available(&dir) {
        assert_eq!(wasi_out, native_out, "native vs wasm32-wasip1 mismatch");
    }

    let _ = fs::remove_dir_all(&dir);
}
