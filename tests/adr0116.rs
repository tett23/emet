use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::haskell_import::validate_haskell_safe_sugar_source;
use emet::typesys::check_project_dir;

const EXPECTED_MIMOID_REV: &str = "fb775e01a6c0bed3d04fa6cf4c68834269005757";

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0116_{label}_{}_{}",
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

/// Runs `command`. On Linux a program that this process has just written is busy while a child
/// that another test forked still has the file open.
fn output(command: &mut Command) -> Output {
    for _ in 0..500 {
        match command.output() {
            Err(e) if e.kind() == ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(10));
            }
            output => return output.expect("run native exe"),
        }
    }
    panic!("the program stays busy: {command:?}");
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
    let out = output(&mut Command::new(&exe_path));
    assert!(
        out.status.success(),
        "native exe failed (status {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn adr0116_i1_pattern_guards_and_let_guards() {
    let dir = unique_temp_dir("i1_pattern_guards");
    let hs_src = r#"module GuardMod (runGuardChecks) where

classifyMaybe :: Maybe Int -> Int
classifyMaybe m
  | Just x <- m, x > 10 = x * 2
  | Just x <- m, x > 0  = x + 1
  | Just _ <- m         = 99
  | otherwise           = 0

caseGuard :: Either Int Int -> Int
caseGuard e = case e of
  Right n
    | n > 0, mod n 2 == 0 -> 10
    | n > 0               -> 20
  Left k
    | Just v <- (if k > 0 then Just (k + 1) else Nothing), v > 3 -> v
  _ -> 30

letGuard :: Int -> Int -> Int
letGuard a b
  | Just x <- (if a >= 0 then Just a else Nothing)
  , let d = x * 10 + b
  , let doubled = d * 2
  , doubled > 50 = doubled
  | let fallback = a + b
  , fallback > 0 = fallback
  | otherwise = 0

runGuardChecks :: Int -> Int
runGuardChecks seed =
  let c1 = classifyMaybe (Just (seed + 10))
      c2 = classifyMaybe (Just seed)
      c3 = classifyMaybe (Just 0)
      c4 = classifyMaybe Nothing
      k1 = caseGuard (Right 4)
      k2 = caseGuard (Right 3)
      k3 = caseGuard (Left 5)
      k4 = caseGuard (Left 0)
      l1 = letGuard 3 2
      l2 = letGuard 1 2
      l3 = letGuard 0 0
  in c1 * 1000000 + c2 * 10000 + c3 * 100 + c4
     + k1 + k2 + k3 + k4
     + l1 + l2 + l3
"#;

    let manifest = r#"
[package]
name = "pattern_guards_app"
version = "0.1.0"

[dependencies]
hs_guards = { path = "hs", lang = "haskell" }
"#;
    let main_src = r#"
import std::Haskell
import hs_guards::{runGuardChecks}

pub main :: Int
main = Haskell.toInt (runGuardChecks (Haskell.fromInt 2))
"#;

    assert!(
        validate_haskell_safe_sugar_source(hs_src, "GuardMod.hs").is_ok(),
        "GuardMod.hs should pass StrictHaskell2010SafeSugar"
    );
    write_project(&dir, manifest, main_src, &[("hs/GuardMod.hs", hs_src)]);
    let res = check_project_dir(&dir);
    assert!(
        !res.has_errors(false),
        "check_project_dir failed: {:#?}",
        res.resolve()
    );

    // c1 = classifyMaybe (Just 12) = 24
    // c2 = classifyMaybe (Just 2) = 3
    // c3 = classifyMaybe (Just 0) = 99 (fallback from x > 10 and x > 0)
    // c4 = classifyMaybe Nothing = 0
    // k1 = 10, k2 = 20, k3 = 6, k4 = 30 (sum = 66)
    // l1 = letGuard 3 2 -> d = 32, doubled = 64
    // l2 = letGuard 1 2 -> d = 12, doubled = 24 <= 50 -> fallback = 3
    // l3 = letGuard 0 0 -> 0 (sum = 67)
    // total = 24*1000000 + 3*10000 + 99*100 + 0 + 66 + 67 = 24040033
    let expected = (24 * 1_000_000 + 3 * 10_000 + 99 * 100 + 66 + 67).to_string();
    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, expected);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0116_i2_pattern_synonyms_and_view_patterns() {
    let dir = unique_temp_dir("i2_pat_syn_view");
    let hs_src = r#"{-# LANGUAGE PatternSynonyms #-}
{-# LANGUAGE ViewPatterns #-}
module SynViewMod (runSynViewChecks) where

data Part = Words Int | LineCol Int Int

data Diagnostic = DiagnosticWith Int [Part]

renderScore :: [Part] -> Int
renderScore [] = 0
renderScore (Words n : rest) = n + renderScore rest
renderScore (LineCol l c : rest) = l * 10 + c + renderScore rest

pattern Diagnostic :: Int -> Int -> Diagnostic
pattern Diagnostic {diagLoc, diagScore} <- DiagnosticWith diagLoc (renderScore -> diagScore)
  where Diagnostic loc score = DiagnosticWith loc [Words score]

pattern Pair :: a -> b -> (a, b)
pattern Pair x y = (x, y)

pattern Even :: Int
pattern Even <- ((\n -> mod n 2 == 0) -> True)

classifyNum :: Int -> Int
classifyNum Even = 2
classifyNum _    = 1

addOne :: Int -> Int
addOne x = x + 1

matchView :: Int -> Int
matchView (addOne -> 10) = 50
matchView (addOne -> n)  = n

runSynViewChecks :: Int -> Int
runSynViewChecks base =
  let d1 = DiagnosticWith base [Words 5, LineCol 2 3]
      d2 = Diagnostic 7 11
      s1 = case d1 of
        Diagnostic loc msg -> loc * 100 + msg
      s2 = case d2 of
        Diagnostic {diagLoc = l, diagScore = m} -> l * 10 + m
      p = case Pair 4 6 of
        Pair a b -> a * b
      e = classifyNum 8 * 10 + classifyNum 7
      v = matchView 9 + matchView 5
  in s1 + s2 + p + e + v
"#;

    let manifest = r#"
[package]
name = "pat_syn_view_app"
version = "0.1.0"

[dependencies]
hs_syn = { path = "hs", lang = "haskell" }
"#;
    let main_src = r#"
import std::Haskell
import hs_syn::{runSynViewChecks}

pub main :: Int
main = Haskell.toInt (runSynViewChecks (Haskell.fromInt 3))
"#;

    assert!(
        validate_haskell_safe_sugar_source(hs_src, "SynViewMod.hs").is_ok(),
        "SynViewMod.hs should pass StrictHaskell2010SafeSugar"
    );
    write_project(&dir, manifest, main_src, &[("hs/SynViewMod.hs", hs_src)]);
    let res = check_project_dir(&dir);
    assert!(
        !res.has_errors(false),
        "check_project_dir failed: {:#?}",
        res.resolve()
    );

    // d1 = DiagnosticWith 3 [Words 5, LineCol 2 3] -> renderScore = 5 + 23 = 28 -> s1 = 328
    // d2 = Diagnostic 7 11 -> s2 = 7 * 10 + 11 = 81
    // p = 4 * 6 = 24
    // e = 2 * 10 + 1 = 21
    // v = matchView 9 (50) + matchView 5 (6) = 56
    // total = 328 + 81 + 24 + 21 + 56 = 510
    let native_out = run_native_exe_stdout(&dir);
    assert_eq!(native_out, "510");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0116_i3_mimoid_revision_consistency() {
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
        let lock_src = fs::read_to_string(root.join(lock_rel)).expect("read lockfile");
        let mimoid_sources: Vec<&str> = lock_src
            .lines()
            .filter(|l| l.contains("mimoid.git"))
            .collect();
        assert!(
            !mimoid_sources.is_empty(),
            "{lock_rel} must reference mimoid.git"
        );
        for line in mimoid_sources {
            assert!(
                line.contains(EXPECTED_MIMOID_REV),
                "{lock_rel} must pin {EXPECTED_MIMOID_REV}: {line}"
            );
        }
    }
}
