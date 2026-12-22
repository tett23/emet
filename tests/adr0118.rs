use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use emet::compiler::{BuildConfig, EmitKind, TargetTriple, compile_package_to_artifacts};
use emet::haskell_import::{HaskellDepSources, collect_haskell_dep_sources, compile_haskell_deps};
use emet::typesys::check_project_dir;
use emet::vfs::OsSourceProvider;

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0118_{label}_{}_{}",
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

fn run_native_exe(dir: &Path) -> (String, u64) {
    let cfg = BuildConfig {
        target: host_target(),
        emit: EmitKind::Exe,
        ..BuildConfig::default()
    };
    let art = compile_package_to_artifacts(dir, &cfg).expect("compile native exe");
    let size = art.wasm.len() as u64;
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
    (String::from_utf8_lossy(&out.stdout).into_owned(), size)
}

fn compile_wasm_artifact(dir: &Path) -> Vec<u8> {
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
    art.wasm
}

fn assert_no_ghc_rts(wasm_bytes: &[u8]) {
    for forbidden in ["hs_init", "libHSrts", "libc.so", "libc.dylib"] {
        assert!(
            !wasm_bytes
                .windows(forbidden.len())
                .any(|w| w == forbidden.as_bytes()),
            "wasm32-wasip1 output must not contain `{forbidden}`"
        );
    }
}

fn run_wasmtime(wasm_path: &Path, extra_args: &[&str]) -> Option<String> {
    let bin = wasmtime_bin()?;
    let out = Command::new(&bin)
        .arg("run")
        .args(extra_args)
        .arg(wasm_path)
        .output()
        .expect("run wasmtime on wasm32-wasip1");
    assert!(
        out.status.success(),
        "wasmtime failed (status {:?}, args {:?}): stderr={} stdout={}",
        out.status.code(),
        extra_args,
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout),
    );
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn normalize_generated_hs(src: &str, source_name: &str) -> String {
    src.replace(source_name, "<SRC>")
}

#[test]
fn adr0118_i1_a2_cross_package_peg_hs_core_resolution() {
    let dir = unique_temp_dir("i1_a2_core_resolution");
    if let Some(peg_hs_root) = find_peg_hs_root() {
        copy_peg_hs_package(&peg_hs_root, "peg-runtime", &dir);
        copy_peg_hs_package(&peg_hs_root, "peg-grammar", &dir);
        copy_peg_hs_package(&peg_hs_root, "peg-codegen", &dir);
        copy_peg_lsp_pure_package(&peg_hs_root, &dir);

        let manifest = r#"
[package]
name = "peg_hs_core_e2e"
version = "0.1.0"

[dependencies]
peg_runtime = { path = "peg-runtime/src", lang = "haskell" }
peg_grammar = { path = "peg-grammar/src", lang = "haskell" }
peg_codegen = { path = "peg-codegen/src", lang = "haskell" }
peg_lsp = { path = "peg-lsp-pure/src", lang = "haskell" }
harness = { path = "harness", lang = "haskell" }
"#;
        let harness_hs = r#"{-# LANGUAGE OverloadedStrings #-}
module EmetHarness
  ( runChecks
  , checkRenderJsonBoth
  , checkCodegenHs
  , checkCodegenRust
  ) where

import qualified Data.Text as T
import qualified Peg.Codegen as CG
import qualified Peg.Codegen.Rust as CGR
import Peg.Grammar.Check (check)
import Peg.Grammar.Parser (parseGrammar)
import Peg.Lsp.Interpret (Predicates (..), interpreted)
import qualified Peg.Lsp.Json as LJ
import Peg.Lsp.Rpc (maxContentLength)
import qualified Peg.Runtime.Json as RJ

sampleGrammar :: T.Text
sampleGrammar = "%module CalcSample\n%entry Expr\nExpr <- Num ('+' Num)*\nNum <- [0-9]+\n"

miniRustGrammar :: T.Text
miniRustGrammar = "%entry A\nA <- 'a'\n"

checkRenderJsonBoth :: Int
checkRenderJsonBoth =
  let lspJson = LJ.renderJson (LJ.object [("k", LJ.int 1), ("s", LJ.String "ok"), ("b", LJ.Bool True), ("n", LJ.Null), ("arr", LJ.Array [LJ.int 2, LJ.int 3])])
      rtJson = RJ.renderJson (RJ.JObject [("k", RJ.JNumber 1), ("s", RJ.JString "ok"), ("b", RJ.JBool True), ("n", RJ.JNull), ("arr", RJ.JArray [RJ.JNumber 2, RJ.JNumber 3])])
      expected = "{\"k\":1,\"s\":\"ok\",\"b\":true,\"n\":null,\"arr\":[2,3]}"
   in if lspJson == expected && rtJson == expected then 1 else 0

checkCodegenHs :: Int
checkCodegenHs =
  case CG.generateFromSource CG.defaultOptions sampleGrammar of
    Right code -> T.length code
    Left _ -> -1

checkCodegenRust :: Int
checkCodegenRust =
  case CGR.generateRustFromSource CGR.defaultRustOptions miniRustGrammar of
    Right code -> T.length code
    Left _ -> -1

runChecks :: Int
runChecks =
  let parseValid = case parseGrammar sampleGrammar of { Right _ -> 1; Left _ -> 0 }
      parseEmpty = case parseGrammar "" of { Left _ -> 1; Right _ -> 0 }
      checkValid = case parseGrammar sampleGrammar >>= check of { Right _ -> 1; Left _ -> 0 }
      interpOk = case interpreted RejectPredicates [] sampleGrammar Nothing of { Right _ -> 1; Left _ -> 0 }
      jsonBoth = checkRenderJsonBoth
      rpcMax = maxContentLength
   in parseValid * 100000000
      + parseEmpty * 10000000
      + checkValid * 1000000
      + interpOk * 100000
      + jsonBoth * 10000
      + (if rpcMax == 67108864 then 1 else 0)
"#;
        let main_src = r#"
import std::Haskell
import harness

pub main :: Int
main = Haskell.toInt harness::runChecks
"#;
        write_files(
            &dir,
            &[
                ("emet.toml", manifest),
                ("harness/EmetHarness.hs", harness_hs),
                ("src/main.emet", main_src),
            ],
        );

        let provider = OsSourceProvider::new();
        let empty_overlay = BTreeMap::new();
        let mut deps: BTreeMap<String, HaskellDepSources> = BTreeMap::new();
        for (name, rel) in [
            ("peg_runtime", "peg-runtime/src"),
            ("peg_grammar", "peg-grammar/src"),
            ("peg_codegen", "peg-codegen/src"),
            ("peg_lsp", "peg-lsp-pure/src"),
            ("harness", "harness"),
        ] {
            deps.insert(
                name.to_owned(),
                collect_haskell_dep_sources(&dir, name, rel, &provider, &empty_overlay)
                    .expect("collect core dep"),
            );
        }

        let t0 = Instant::now();
        let bundle = compile_haskell_deps(&deps, &[]).expect("compile 4-package peg-hs bundle");
        let hs_compile_ms = t0.elapsed().as_millis();

        // Confirm ADR 0127 A3: renderJson in Peg.Runtime.Json and Peg.Lsp.Json stay distinct.
        let mut render_json_syms: Vec<String> = Vec::new();
        for dep in bundle.all_deps() {
            for exp in &dep.exports {
                if exp.name == "renderJson" {
                    render_json_syms.push(exp.prefixed_core_symbol.clone());
                }
            }
        }
        let unique_render_json: std::collections::BTreeSet<&str> =
            render_json_syms.iter().map(String::as_str).collect();
        assert!(
            unique_render_json.len() >= 2,
            "expected distinct qualified renderJson symbols for Peg.Runtime.Json and Peg.Lsp.Json, got: {render_json_syms:?}"
        );
        assert!(
            render_json_syms
                .iter()
                .any(|s| s.contains("Peg__Runtime__Json__renderJson")),
            "missing Peg__Runtime__Json__renderJson in {render_json_syms:?}"
        );
        assert!(
            render_json_syms
                .iter()
                .any(|s| s.contains("Peg__Lsp__Json__renderJson")),
            "missing Peg__Lsp__Json__renderJson in {render_json_syms:?}"
        );

        let bag = check_project_dir(&dir);
        assert!(
            !bag.has_errors(false),
            "check_project_dir failed: {:#?}",
            bag.resolve()
        );

        let t_nat = Instant::now();
        let (native_out, native_size) = run_native_exe(&dir);
        let native_ms = t_nat.elapsed().as_millis();
        assert_eq!(
            native_out.trim(),
            "111110001",
            "expected parseValid+parseEmpty+checkValid+interpOk+renderJsonBoth+rpcMax all passing"
        );

        let t_wasm = Instant::now();
        let wasm_bytes = compile_wasm_artifact(&dir);
        let wasm_ms = t_wasm.elapsed().as_millis();
        assert_no_ghc_rts(&wasm_bytes);
        let wasm_path = dir.join("out.wasm");
        fs::write(&wasm_path, &wasm_bytes).expect("write wasm");
        if let Some(wasi_out) = run_wasmtime(&wasm_path, &[]) {
            assert_eq!(
                wasi_out.trim(),
                native_out.trim(),
                "native vs wasm parity mismatch"
            );
        }
        eprintln!(
            "adr0118 core: hs_compile={hs_compile_ms}ms native_build_run={native_ms}ms ({native_size}B) wasm_build={wasm_ms}ms ({}B) renderJson_syms={render_json_syms:?}",
            wasm_bytes.len()
        );
    } else {
        // Fallback synthetic 4-package cross-dependency check for CI without ../peg-hs.
        let manifest = r#"
[package]
name = "peg_hs_core_fallback"
version = "0.1.0"

[dependencies]
peg_runtime = { path = "peg-runtime/src", lang = "haskell" }
peg_grammar = { path = "peg-grammar/src", lang = "haskell" }
peg_codegen = { path = "peg-codegen/src", lang = "haskell" }
peg_lsp = { path = "peg-lsp/src", lang = "haskell" }
"#;
        let rt_hs = "module Peg.Runtime.Json (renderJson) where\nrenderJson :: Int -> Int\nrenderJson x = x + 10\n";
        let gr_hs = "module Peg.Grammar.Core (checkLen) where\nimport qualified Peg.Runtime.Json as RJ\ncheckLen :: Int -> Int\ncheckLen x = RJ.renderJson x + 20\n";
        let cg_hs = "module Peg.Codegen (genScore) where\nimport Peg.Grammar.Core (checkLen)\ngenScore :: Int -> Int\ngenScore x = checkLen x + 30\n";
        let lsp_hs = "module Peg.Lsp.Json (renderJson) where\nimport Peg.Codegen (genScore)\nrenderJson :: Int -> Int\nrenderJson x = genScore x + 40\n";
        let main_src = "import std::Haskell\nimport peg_runtime\nimport peg_lsp\npub main :: Int\nmain = Haskell.toInt (peg_runtime::renderJson (Haskell.fromInt 1)) + Haskell.toInt (peg_lsp::renderJson (Haskell.fromInt 2))\n";
        write_files(
            &dir,
            &[
                ("emet.toml", manifest),
                ("peg-runtime/src/Peg/Runtime/Json.hs", rt_hs),
                ("peg-grammar/src/Peg/Grammar/Core.hs", gr_hs),
                ("peg-codegen/src/Peg/Codegen.hs", cg_hs),
                ("peg-lsp/src/Peg/Lsp/Json.hs", lsp_hs),
                ("src/main.emet", main_src),
            ],
        );
        let bag = check_project_dir(&dir);
        assert!(
            !bag.has_errors(false),
            "fallback check failed: {:#?}",
            bag.resolve()
        );
        let (native_out, _) = run_native_exe(&dir);
        assert_eq!(native_out.trim(), "113");
        let wasm_bytes = compile_wasm_artifact(&dir);
        assert_no_ghc_rts(&wasm_bytes);
        let wasm_path = dir.join("out.wasm");
        fs::write(&wasm_path, &wasm_bytes).expect("write wasm");
        if let Some(wasi_out) = run_wasmtime(&wasm_path, &[]) {
            assert_eq!(wasi_out.trim(), native_out.trim());
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0118_i2_i3_a3_a4_hpeg_parse_check_codegen_e2e_parity() {
    let Some(peg_hs_root) = find_peg_hs_root() else {
        eprintln!("skipping real peg-hs codegen parity (../peg-hs not present)");
        return;
    };

    // Part A: Run Peg.Codegen.generateFromSource (byte-parity with `peg-hs gen`)
    // and Peg.Codegen.Rust.generateRustFromSource inside the combined 4-package build.
    let dir = unique_temp_dir("i2_i3_a3_a4_codegen");
    copy_peg_hs_package(&peg_hs_root, "peg-runtime", &dir);
    copy_peg_hs_package(&peg_hs_root, "peg-grammar", &dir);
    copy_peg_hs_package(&peg_hs_root, "peg-codegen", &dir);
    copy_peg_lsp_pure_package(&peg_hs_root, &dir);

    let sample_grammar = "%module CalcSample\n%entry Expr\nExpr <- Num ('+' Num)*\nNum <- [0-9]+\n";
    fs::write(dir.join("calc_sample.hpeg"), sample_grammar).expect("write sample grammar");

    let manifest = r#"
[package]
name = "peg_hs_codegen_e2e"
version = "0.1.0"

[dependencies]
peg_runtime = { path = "peg-runtime/src", lang = "haskell" }
peg_grammar = { path = "peg-grammar/src", lang = "haskell" }
peg_codegen = { path = "peg-codegen/src", lang = "haskell" }
peg_lsp = { path = "peg-lsp-pure/src", lang = "haskell" }
harness = { path = "harness", lang = "haskell" }
"#;
    let harness_hs = r#"{-# LANGUAGE OverloadedStrings #-}
module CodegenHarness (emitReport, emitRustLen) where

import qualified Data.Text as T
import qualified Peg.Codegen as CG
import qualified Peg.Codegen.Rust as CGR
import qualified Peg.Lsp.Json as LJ
import qualified Peg.Runtime.Json as RJ

sampleGrammar :: T.Text
sampleGrammar = "%module CalcSample\n%entry Expr\nExpr <- Num ('+' Num)*\nNum <- [0-9]+\n"

miniRustGrammar :: T.Text
miniRustGrammar = "%module MiniRust\n%entry A\nA <- 'a'\n"

emitReport :: T.Text
emitReport =
  let lspJson = LJ.renderJson (LJ.object [("src", LJ.String "lsp"), ("n", LJ.int 42)])
      rtJson = RJ.renderJson (RJ.JObject [("src", RJ.JString "rt"), ("n", RJ.JNumber 42)])
      hsCode = case CG.generateFromSource (CG.defaultOptions { CG.optSourceName = "calc_sample.hpeg", CG.optOutputName = "CalcSample.hs" }) sampleGrammar of
        Right code -> code
        Left ds -> T.pack ("HS_ERROR:" ++ show (length ds))
   in T.intercalate "\n"
        [ "LSP_JSON=" <> lspJson
        , "RT_JSON=" <> rtJson
        , "HS_CODE_BEGIN"
        , hsCode
        ]

emitRustLen :: Int
emitRustLen =
  case CGR.generateRustFromSource CGR.defaultRustOptions miniRustGrammar of
    Right code -> T.length code
    Left _ -> -1
"#;
    let main_hs_gen = "import std::Haskell\nimport std::Data::Text\nimport harness\npub main :: String\nmain = Text.unpack (Haskell.toText harness::emitReport)\n";
    write_files(
        &dir,
        &[
            ("emet.toml", manifest),
            ("harness/CodegenHarness.hs", harness_hs),
            ("src/main.emet", main_hs_gen),
        ],
    );

    let parse_report = |raw: &str| -> (String, String, String) {
        let (head, body) = raw
            .split_once("\nHS_CODE_BEGIN\n")
            .unwrap_or_else(|| panic!("missing HS_CODE_BEGIN marker in report:\n{raw}"));
        let mut lsp = String::new();
        let mut rt = String::new();
        for line in head.lines() {
            if let Some(v) = line.strip_prefix("LSP_JSON=") {
                lsp = v.to_owned();
            } else if let Some(v) = line.strip_prefix("RT_JSON=") {
                rt = v.to_owned();
            }
        }
        let hs = body.trim_end_matches('\n').to_owned() + "\n";
        (lsp, rt, hs)
    };

    let t_nat = Instant::now();
    let (native_raw, native_size) = run_native_exe(&dir);
    let nat_ms = t_nat.elapsed().as_millis();
    let (nat_lsp, nat_rt, native_hs_code) = parse_report(&native_raw);
    assert_eq!(
        nat_lsp, "{\"src\":\"lsp\",\"n\":42}",
        "unexpected Peg.Lsp.Json.renderJson output"
    );
    assert_eq!(
        nat_rt, "{\"src\":\"rt\",\"n\":42}",
        "unexpected Peg.Runtime.Json.renderJson output"
    );
    assert!(
        native_hs_code.contains("module CalcSample"),
        "expected generated CalcSample module, got: {native_hs_code}"
    );

    let t_wasm = Instant::now();
    let wasm_bytes = compile_wasm_artifact(&dir);
    let wasm_ms = t_wasm.elapsed().as_millis();
    assert_no_ghc_rts(&wasm_bytes);
    let has_raw_libc = wasm_bytes.windows(4).any(|w| w == b"libc");
    let wasm_path = dir.join("codegen_report.wasm");
    fs::write(&wasm_path, &wasm_bytes).expect("write codegen_report.wasm");
    if let Some(wasi_raw) = run_wasmtime(&wasm_path, &[]) {
        let (wasi_lsp, wasi_rt, wasi_hs_code) = parse_report(&wasi_raw);
        assert_eq!(
            wasi_lsp, nat_lsp,
            "Peg.Lsp.Json.renderJson native vs wasm mismatch"
        );
        assert_eq!(
            wasi_rt, nat_rt,
            "Peg.Runtime.Json.renderJson native vs wasm mismatch"
        );
        assert_eq!(
            wasi_hs_code, native_hs_code,
            "generateFromSource native vs wasm mismatch"
        );
        eprintln!(
            "adr0118 report raw_len: native={}B wasm={}B",
            native_raw.len(),
            wasi_raw.len()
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
            normalize_generated_hs(native_hs_code.trim_end(), "calc_sample.hpeg"),
            normalize_generated_hs(cli_generated.trim_end(), "calc_sample.hpeg"),
            "Peg.Codegen.generateFromSource output differs from real `peg-hs gen`"
        );
    }

    eprintln!(
        "adr0118 codegen: hs_len={} lsp_json={nat_lsp} rt_json={nat_rt} native={nat_ms}ms ({native_size}B) wasm={wasm_ms}ms ({}B) raw_libc={has_raw_libc}",
        native_hs_code.trim_end().len(),
        wasm_bytes.len()
    );

    // Part B: Compile and run the generated CalcSample.hs together with unmodified peg-runtime
    // on both native and wasm32-wasip1 (valid + invalid input parity).
    let run_dir = unique_temp_dir("i3_a4_run_generated");
    copy_peg_hs_package(&peg_hs_root, "peg-runtime", &run_dir);
    let run_manifest = r#"
[package]
name = "run_generated_calc"
version = "0.1.0"

[dependencies]
peg_runtime = { path = "peg-runtime/src", lang = "haskell" }
calc_parser = { path = "gen", lang = "haskell" }
"#;
    let driver_hs = r#"{-# LANGUAGE OverloadedStrings #-}
module CalcDriver (runCalc) where

import CalcSample (parse)

runCalc :: Int
runCalc =
  let ok = case parse "12+34+5" of { Right () -> 1; Left _ -> 0 }
      bad = case parse "12+" of { Left _ -> 1; Right () -> 0 }
      empty = case parse "" of { Left _ -> 1; Right () -> 0 }
   in ok * 100 + bad * 10 + empty
"#;
    let run_main = "import std::Haskell\nimport calc_parser\npub main :: Int\nmain = Haskell.toInt calc_parser::runCalc\n";
    write_files(
        &run_dir,
        &[
            ("emet.toml", run_manifest),
            ("gen/CalcSample.hs", &native_hs_code),
            ("gen/CalcDriver.hs", driver_hs),
            ("src/main.emet", run_main),
        ],
    );
    let (gen_nat_out, gen_nat_size) = run_native_exe(&run_dir);
    assert_eq!(
        gen_nat_out.trim(),
        "111",
        "generated CalcSample parser checks failed"
    );
    let gen_wasm = compile_wasm_artifact(&run_dir);
    assert_no_ghc_rts(&gen_wasm);
    let gen_wasm_path = run_dir.join("calc.wasm");
    fs::write(&gen_wasm_path, &gen_wasm).expect("write calc.wasm");
    if let Some(gen_wasi_out) = run_wasmtime(&gen_wasm_path, &[]) {
        assert_eq!(
            gen_wasi_out.trim(),
            gen_nat_out.trim(),
            "generated parser native vs wasm mismatch"
        );
    }
    eprintln!(
        "adr0118 generated CalcSample: native={gen_nat_size}B wasm={}B out={}",
        gen_wasm.len(),
        gen_nat_out.trim()
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&run_dir);
}

#[test]
fn adr0118_i4_wasm_contains_no_ghc_rts() {
    let dir = unique_temp_dir("i4_wasm_no_rts");
    let manifest = r#"
[package]
name = "adr0118_no_rts"
version = "0.1.0"

[dependencies]
dep_a = { path = "dep_a", lang = "haskell" }
dep_b = { path = "dep_b", lang = "haskell" }
"#;
    write_files(
        &dir,
        &[
            ("emet.toml", manifest),
            (
                "dep_a/A.hs",
                "module A (baseVal) where\nbaseVal :: Int -> Int\nbaseVal x = x + 40\n",
            ),
            (
                "dep_b/B.hs",
                "module B (useBase) where\nimport A (baseVal)\nuseBase :: Int -> Int\nuseBase x = baseVal x + 2\n",
            ),
            (
                "src/main.emet",
                "import std::Haskell\nimport dep_b\npub main :: Int\nmain = Haskell.toInt (dep_b::useBase (Haskell.fromInt 0))\n",
            ),
        ],
    );
    let wasm_bytes = compile_wasm_artifact(&dir);
    assert_no_ghc_rts(&wasm_bytes);
    let wasm_path = dir.join("out.wasm");
    fs::write(&wasm_path, &wasm_bytes).expect("write wasm");
    if let Some(out) = run_wasmtime(&wasm_path, &[]) {
        assert_eq!(out.trim(), "42");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0118_i5_a5_rejects_duplicate_modules_and_excluded_packages() {
    // 1. Duplicate module across two dependencies must fail with E03006.
    let dup_dir = unique_temp_dir("i5_dup_module");
    let dup_manifest = r#"
[package]
name = "adr0118_dup"
version = "0.1.0"

[dependencies]
dep_a = { path = "dep_a", lang = "haskell" }
dep_b = { path = "dep_b", lang = "haskell" }
"#;
    write_files(
        &dup_dir,
        &[
            ("emet.toml", dup_manifest),
            (
                "dep_a/Shared.hs",
                "module Shared (val) where\nval :: Int\nval = 1\n",
            ),
            (
                "dep_b/Shared.hs",
                "module Shared (val) where\nval :: Int\nval = 2\n",
            ),
            ("src/main.emet", "pub main :: Int\nmain = 0\n"),
        ],
    );
    let dup_bag = check_project_dir(&dup_dir);
    assert!(
        dup_bag
            .resolve()
            .iter()
            .any(|d| d.code().as_str() == "E03006"
                && d.message().contains("duplicate Haskell module")),
        "expected E03006 duplicate module diagnostic, got: {:#?}",
        dup_bag.resolve()
    );
    let _ = fs::remove_dir_all(&dup_dir);

    // 2. Excluded packages (peg-clib, peg-hooks, peg-cli) must fail with E03006.
    if let Some(peg_hs_root) = find_peg_hs_root() {
        for excluded in ["peg-clib", "peg-hooks", "peg-cli"] {
            let ex_dir = unique_temp_dir(&format!("i5_excluded_{excluded}"));
            copy_peg_hs_package(&peg_hs_root, excluded, &ex_dir);
            let rel_src = if excluded == "peg-cli" {
                format!("{excluded}/app")
            } else {
                format!("{excluded}/src")
            };
            let manifest = format!(
                "[package]\nname = \"adr0118_excl\"\nversion = \"0.1.0\"\n\n[dependencies]\nexcl = {{ path = \"{rel_src}\", lang = \"haskell\" }}\n"
            );
            write_files(
                &ex_dir,
                &[
                    ("emet.toml", &manifest),
                    ("src/main.emet", "pub main :: Int\nmain = 0\n"),
                ],
            );
            let bag = check_project_dir(&ex_dir);
            assert!(
                bag.resolve().iter().any(|d| d.code().as_str() == "E03006"),
                "expected excluded package `{excluded}` to be rejected with E03006, got: {:#?}",
                bag.resolve()
            );
            let _ = fs::remove_dir_all(&ex_dir);
        }
    } else {
        for (label, src) in [
            (
                "peg-clib",
                "{-# LANGUAGE ForeignFunctionInterface #-}\nmodule Peg.CLib where\nforeign export ccall foo :: Int\nfoo :: Int\nfoo = 1\n",
            ),
            (
                "peg-hooks",
                "{-# LANGUAGE StaticPointers #-}\nmodule Peg.Hooks where\nx :: Int\nx = 1\n",
            ),
            (
                "peg-cli",
                "{-# LANGUAGE CPP #-}\nmodule WorkDir where\nx :: Int\nx = 1\n",
            ),
        ] {
            let ex_dir = unique_temp_dir(&format!("i5_excl_fallback_{label}"));
            let manifest = "[package]\nname = \"adr0118_excl\"\nversion = \"0.1.0\"\n\n[dependencies]\nexcl = { path = \"excl\", lang = \"haskell\" }\n";
            write_files(
                &ex_dir,
                &[
                    ("emet.toml", manifest),
                    ("excl/Mod.hs", src),
                    ("src/main.emet", "pub main :: Int\nmain = 0\n"),
                ],
            );
            let bag = check_project_dir(&ex_dir);
            assert!(
                bag.resolve().iter().any(|d| d.code().as_str() == "E03006"),
                "expected fallback excluded `{label}` to fail with E03006, got: {:#?}",
                bag.resolve()
            );
            let _ = fs::remove_dir_all(&ex_dir);
        }
    }
}
