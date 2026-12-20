use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};

const EXPECTED_MIMOID_REV: &str = "c5ebc2cf3b55b995f41cc0879801c078f1d4a6db";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0128_{label}_{}_{}",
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

fn find_peg_hs_root() -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os("EMET_PEG_HS_DIR") {
        let p = PathBuf::from(env_dir);
        if p.join("packages/peg-runtime/src").is_dir() {
            return Some(p);
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for rel in ["../peg-hs", "../../../peg-hs"] {
        let candidate = manifest_dir.join(rel);
        if candidate.join("packages/peg-runtime/src").is_dir() {
            return Some(candidate);
        }
    }
    None
}

fn find_peg_hs_bin() -> Option<PathBuf> {
    if let Some(bin) = std::env::var_os("PEG_HS") {
        let p = PathBuf::from(bin);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let p = PathBuf::from(home).join(".local/opt/emet-peg-hs-758ba17/bin/peg-hs");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn wasmtime_bin() -> Option<PathBuf> {
    let bin = std::env::var_os("EMET_WASMTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("wasmtime"));
    let probe = Command::new(&bin).arg("--version").output().ok()?;
    probe.status.success().then_some(bin)
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dst dir");
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy file");
        }
    }
}

fn copy_peg_hs_package(peg_hs_root: &Path, pkg: &str, dst_root: &Path) {
    let src_pkg = peg_hs_root.join("packages").join(pkg);
    let dst_pkg = dst_root.join(pkg);
    fs::create_dir_all(&dst_pkg).expect("create pkg dir");
    let cabal = src_pkg.join(format!("{pkg}.cabal"));
    if cabal.is_file() {
        fs::copy(&cabal, dst_pkg.join(format!("{pkg}.cabal"))).expect("copy cabal");
    }
    if src_pkg.join("src").is_dir() {
        copy_dir_recursive(&src_pkg.join("src"), &dst_pkg.join("src"));
    }
}

fn copy_peg_lsp_pure_package(peg_hs_root: &Path, dst_root: &Path) {
    let src_pkg = peg_hs_root.join("packages/peg-lsp");
    let dst_pkg = dst_root.join("peg-lsp-pure");
    fs::create_dir_all(dst_pkg.join("src/Peg/Lsp")).expect("create peg-lsp-pure dir");
    fs::copy(src_pkg.join("peg-lsp.cabal"), dst_pkg.join("peg-lsp.cabal"))
        .expect("copy peg-lsp.cabal");
    for file in ["Interpret.hs", "Json.hs", "JsonParser.hs", "Rpc.hs"] {
        fs::copy(
            src_pkg.join("src/Peg/Lsp").join(file),
            dst_pkg.join("src/Peg/Lsp").join(file),
        )
        .expect("copy pure peg-lsp module");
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

fn normalize_generated_hs(src: &str, source_name: &str) -> String {
    src.replace(source_name, "<SRC>")
}

#[test]
fn adr0128_i1_a1_mimoid_rev_pinned() {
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
    ] {
        let src = fs::read_to_string(root.join(test_rel)).expect("read test");
        assert!(
            src.contains(EXPECTED_MIMOID_REV),
            "{test_rel} must pin {EXPECTED_MIMOID_REV}"
        );
    }
}

#[test]
fn adr0128_i2_a2_deep_list_and_text_default_stack() {
    let dir = unique_temp_dir("i2_a2_deep_list_text");
    let manifest = r#"
[package]
name = "adr0128_deep_list_text"
version = "0.1.0"

[dependencies]
deep = { path = "deep", lang = "haskell" }
"#;
    let deep_hs = r#"{-# LANGUAGE OverloadedStrings #-}
module DeepStack (report, reportCode) where

import qualified Data.Text as T

strictLen :: Int -> [Int] -> Int
strictLen acc [] = acc
strictLen acc (x:xs) =
  let acc' = acc + 1
  in x `seq` (acc' `seq` strictLen acc' xs)

caseLine :: Int -> T.Text
caseLine n =
  T.intercalate ","
    [ T.pack (show n)
    , T.pack (show (T.length (T.unlines (replicate n "line"))))
    , T.pack (show (T.length (T.concat (replicate n "abcd"))))
    , T.pack (show (T.length (T.intercalate "," (replicate n "ab"))))
    , T.pack (show (length (replicate n (1 :: Int))))
    , T.pack (show (strictLen 0 (map (+ 1) (replicate n 1))))
    ]

report :: T.Text
report = T.intercalate "\n" [caseLine 0, caseLine 1, caseLine 20000]

checkCase :: Int -> Int -> Int -> Int -> Int -> Int -> Int
checkCase n expUnlines expConcat expInter expLen expStrict =
  (if T.length (T.unlines (replicate n "line")) == expUnlines then 1 else 0)
    + (if T.length (T.concat (replicate n "abcd")) == expConcat then 2 else 0)
    + (if T.length (T.intercalate "," (replicate n "ab")) == expInter then 4 else 0)
    + (if length (replicate n (1 :: Int)) == expLen then 8 else 0)
    + (if strictLen 0 (map (+ 1) (replicate n 1)) == expStrict then 16 else 0)

-- Return an Int bitmask because mimoid's native exe entry `__mimoid_is_string`
-- checks only a single `[heap_base, heap_cur)` range and misclassifies heap
-- strings as Int pointers on x86_64-unknown-linux-gnu when mmap allocates a
-- second arena below the first arena (mimoid x86_64.rs:1450-1461).
reportCode :: Int
reportCode =
  let expected = "0,0,0,0,0,0\n1,5,4,2,1,1\n20000,100000,80000,59999,20000,20000"
      bits =
        checkCase 0 0 0 0 0 0 * 10000
          + checkCase 1 5 4 2 1 1 * 100
          + checkCase 20000 100000 80000 59999 20000 20000
   in if report == expected then bits else -bits
"#;
    let main_src = "import deep\npub main :: Int\nmain = deep::reportCode\n";
    write_files(
        &dir,
        &[
            ("emet.toml", manifest),
            ("deep/DeepStack.hs", deep_hs),
            ("src/main.emet", main_src),
        ],
    );

    let expected = "313131";

    let t_nat = Instant::now();
    let native_out = compile_and_run_native(&dir);
    let nat_ms = t_nat.elapsed().as_millis();
    assert_eq!(
        native_out.trim(),
        expected,
        "unexpected native output for deep list/text cases"
    );

    let t_wasm = Instant::now();
    if let Some(wasi_out) = compile_and_run_wasi_default_stack(&dir, "deep.wasm") {
        let wasm_ms = t_wasm.elapsed().as_millis();
        assert_eq!(
            wasi_out.trim(),
            native_out.trim(),
            "native vs wasmtime (default stack) mismatch for deep list/text cases"
        );
        eprintln!(
            "adr0128 deep list/text: native={nat_ms}ms wasm={wasm_ms}ms out={}",
            native_out.trim().replace('\n', " | ")
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0128_i3_a3_peg_hs_codegen_default_stack() {
    let Some(peg_hs_root) = find_peg_hs_root() else {
        eprintln!("skipping real peg-hs codegen default-stack test (../peg-hs not present)");
        return;
    };

    let dir = unique_temp_dir("i3_a3_peg_hs_codegen");
    copy_peg_hs_package(&peg_hs_root, "peg-runtime", &dir);
    copy_peg_hs_package(&peg_hs_root, "peg-grammar", &dir);
    copy_peg_hs_package(&peg_hs_root, "peg-codegen", &dir);
    copy_peg_lsp_pure_package(&peg_hs_root, &dir);

    let sample_grammar = "%module CalcSample\n%entry Expr\nExpr <- Num ('+' Num)*\nNum <- [0-9]+\n";
    fs::write(dir.join("calc_sample.hpeg"), sample_grammar).expect("write sample grammar");

    let manifest = r#"
[package]
name = "adr0128_peg_hs_codegen"
version = "0.1.0"

[dependencies]
peg_runtime = { path = "peg-runtime/src", lang = "haskell" }
peg_grammar = { path = "peg-grammar/src", lang = "haskell" }
peg_codegen = { path = "peg-codegen/src", lang = "haskell" }
peg_lsp = { path = "peg-lsp-pure/src", lang = "haskell" }
harness = { path = "harness", lang = "haskell" }
"#;
    let harness_hs = r#"{-# LANGUAGE OverloadedStrings #-}
module CodegenStackHarness (emitHs, emitRust) where

import qualified Data.Text as T
import qualified Peg.Codegen as CG
import qualified Peg.Codegen.Rust as CGR

sampleGrammar :: T.Text
sampleGrammar = "%module CalcSample\n%entry Expr\nExpr <- Num ('+' Num)*\nNum <- [0-9]+\n"

miniRustGrammar :: T.Text
miniRustGrammar = "%module MiniRust\n%entry A\nA <- 'a'\n"

emitHs :: T.Text
emitHs =
  case CG.generateFromSource (CG.defaultOptions { CG.optSourceName = "calc_sample.hpeg", CG.optOutputName = "CalcSample.hs" }) sampleGrammar of
    Right code -> code
    Left ds -> T.pack ("HS_ERROR:" ++ show (length ds))

emitRust :: T.Text
emitRust =
  case CGR.generateRustFromSource CGR.defaultRustOptions miniRustGrammar of
    Right code -> code
    Left ds -> T.pack ("RUST_ERROR:" ++ show (length ds))
"#;

    let run_case = |sub: &str, entry_fn: &str, wasm_name: &str| -> (String, Option<String>) {
        let case_dir = dir.join(sub);
        copy_dir_recursive(&dir.join("peg-runtime"), &case_dir.join("peg-runtime"));
        copy_dir_recursive(&dir.join("peg-grammar"), &case_dir.join("peg-grammar"));
        copy_dir_recursive(&dir.join("peg-codegen"), &case_dir.join("peg-codegen"));
        copy_dir_recursive(&dir.join("peg-lsp-pure"), &case_dir.join("peg-lsp-pure"));
        let main_src = format!(
            "import std::Data::Text\nimport harness\npub main :: String\nmain = Text.unpack harness::{entry_fn}\n"
        );
        write_files(
            &case_dir,
            &[
                ("emet.toml", manifest),
                ("harness/CodegenStackHarness.hs", harness_hs),
                ("src/main.emet", &main_src),
            ],
        );
        let t_nat = Instant::now();
        let nat = compile_and_run_native(&case_dir);
        let nat_ms = t_nat.elapsed().as_millis();
        let t_wasm = Instant::now();
        let wasi = compile_and_run_wasi_default_stack(&case_dir, wasm_name);
        let wasm_ms = t_wasm.elapsed().as_millis();
        eprintln!(
            "adr0128 {entry_fn}: native={}B ({nat_ms}ms) wasm={} ({wasm_ms}ms)",
            nat.len(),
            wasi.as_ref()
                .map_or_else(|| "skipped".to_owned(), |s| format!("{}B", s.len()))
        );
        (nat, wasi)
    };

    let (nat_hs, wasi_hs) = run_case("case_hs", "emitHs", "emit_hs.wasm");
    assert!(
        nat_hs.contains("module CalcSample"),
        "expected CalcSample module, got len={}: {}",
        nat_hs.len(),
        &nat_hs[..nat_hs.len().min(200)]
    );
    if let Some(w_hs) = wasi_hs {
        assert_eq!(
            w_hs.trim_end_matches('\n'),
            nat_hs.trim_end_matches('\n'),
            "generateFromSource native vs wasmtime (default stack) mismatch"
        );
    }
    if let Some(peg_hs_bin) = find_peg_hs_bin() {
        let gen_out_path = dir.join("peg_hs_gen_CalcSample.hs");
        let status = Command::new(&peg_hs_bin)
            .args(["gen", "calc_sample.hpeg", "-o"])
            .arg(&gen_out_path)
            .current_dir(&dir)
            .status()
            .expect("run real peg-hs gen");
        assert!(status.success(), "real peg-hs gen failed");
        let cli_generated = fs::read_to_string(&gen_out_path).expect("read peg-hs gen output");
        assert_eq!(
            normalize_generated_hs(nat_hs.trim_end(), "calc_sample.hpeg"),
            normalize_generated_hs(cli_generated.trim_end(), "calc_sample.hpeg"),
            "generateFromSource output differs from real `peg-hs gen`"
        );
    }

    let (nat_rust, wasi_rust) = run_case("case_rust", "emitRust", "emit_rust.wasm");
    assert!(
        !nat_rust.starts_with("RUST_ERROR:"),
        "generateRustFromSource returned error: {nat_rust}"
    );
    assert!(
        nat_rust.contains("fn parse"),
        "expected generated Rust parser code, got len={}",
        nat_rust.len()
    );
    if let Some(w_rust) = wasi_rust {
        assert_eq!(
            w_rust.trim_end_matches('\n'),
            nat_rust.trim_end_matches('\n'),
            "generateRustFromSource native vs wasmtime (default stack) mismatch"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
