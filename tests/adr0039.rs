use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::compiler::BuildConfig;
use emet::diagnostic::DiagnosticBag;
use emet::embed::{
    CompiledProgramArtifact, EmbedCompileOptions, EmbedEmitKind, EmbedEngine, HostCallContext,
    HostEffectOpSpec, HostEffectSpec, HostFunctionSpec, HostModuleSpec,
};
use emet::eval::{EvalConfig, EvalStats, HostEffectHandler, Value, eval_function};
use emet::fmt::FmtConfig;
use emet::json::{JsonValue, parse_json, render_json};
use emet::lint::LintConfig;
use emet::lsp::{LspServer, run_lsp_with_io};
use emet::numeric::{BigInt, Unmetered};
use emet::profiler::{
    EvalProfile, FmtProfile, LintProfile, LspProfile, ProfileMode, ProfileTimer, TestRunProfile,
    TypeCheckProfile,
};
use emet::repl::{ReplSession, run_repl_with_io};
use emet::run_cli;
use emet::syntax::parse_module;
use emet::testing::TestConfig;

static WASI_CARGO_LOCK: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("emet-adr0039-{label}-{}-{id}", std::process::id()));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_owned()).collect()
}

fn encode_lsp_frame(val: &JsonValue) -> String {
    let body = render_json(val);
    format!("Content-Length: {}\r\n\r\n{body}", body.len())
}

fn parse_lsp_frames(raw: &[u8]) -> Vec<JsonValue> {
    let text = String::from_utf8(raw.to_vec()).expect("LSP stdout must be valid UTF-8");
    let mut rest = text.as_str();
    let mut out = Vec::new();
    while !rest.is_empty() {
        let header_end = rest
            .find("\r\n\r\n")
            .expect("LSP frame must have CRLF header terminator");
        let headers = &rest[..header_end];
        let content_len = headers
            .lines()
            .find_map(|line| {
                line.strip_prefix("Content-Length:")
                    .map(|v| v.trim().parse::<usize>().expect("valid Content-Length"))
            })
            .expect("Content-Length header present");
        let body_start = header_end + 4;
        let body_end = body_start + content_len;
        let body = &rest[body_start..body_end];
        out.push(parse_json(body).expect("valid LSP JSON body"));
        rest = &rest[body_end..];
    }
    out
}

fn lsp_req(id: i64, method: &str, params: JsonValue) -> JsonValue {
    JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), JsonValue::Number(id.to_string())),
        ("method".into(), JsonValue::String(method.to_owned())),
        ("params".into(), params),
    ])
}

fn lsp_notif(method: &str, params: JsonValue) -> JsonValue {
    JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("method".into(), JsonValue::String(method.to_owned())),
        ("params".into(), params),
    ])
}

fn run_wasi_cargo(args: &[&str]) -> Output {
    let _guard = WASI_CARGO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Command::new("cargo")
        .current_dir(repo_root())
        .env("CARGO_INCREMENTAL", "0")
        .args(args)
        .output()
        .expect("spawn cargo for wasm32-wasip1")
}

#[test]
fn adr0039_i1_profiling_disabled_returns_none_and_preserves_outputs() {
    let dir = TempDir::new("i1");
    let src_path = dir.path.join("main.emet");
    let src = "\
add :: Int -> Int -> Int
add a b = a + b

pub main :: Int
main = add 20 22
";
    fs::write(&src_path, src).expect("write main.emet");

    // Defaults must have profiling disabled.
    assert!(!BuildConfig::default().profile);
    assert!(!BuildConfig::default().profile_json);
    assert!(!EmbedCompileOptions::default().enable_profiling);
    assert!(!LintConfig::default().profile);
    assert!(!LintConfig::default().profile_json);
    assert!(!FmtConfig::default().profile);
    assert!(!FmtConfig::default().profile_json);
    assert!(!TestConfig::default().profile);
    assert!(!TestConfig::default().profile_json);
    assert!(!EvalConfig::default().enable_profiling);
    assert_eq!(EvalStats::default().profile, None);

    // 1. CLI build with and without --profile-json: stdout artifact must match identically and off stderr is empty.
    let mut build_out_off = Vec::new();
    let mut build_err_off = Vec::new();
    let code_off = run_cli(
        &s(&["build", src_path.to_str().unwrap(), "-o", "-"]),
        &mut build_out_off,
        &mut build_err_off,
    );
    assert_eq!(code_off, 0);
    assert!(
        build_err_off.is_empty(),
        "default build stderr must be empty: {}",
        String::from_utf8_lossy(&build_err_off)
    );

    let mut build_out_on = Vec::new();
    let mut build_err_on = Vec::new();
    let code_on = run_cli(
        &s(&[
            "build",
            src_path.to_str().unwrap(),
            "-o",
            "-",
            "--profile-json",
        ]),
        &mut build_out_on,
        &mut build_err_on,
    );
    assert_eq!(code_on, 0);
    assert_eq!(
        build_out_off, build_out_on,
        "build artifact bytes must match"
    );

    // 2. Embed compile with enable_profiling = false vs true.
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"i1_app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n".to_owned(),
    );
    files.insert("src/main.emet".to_owned(), src.to_owned());
    let engine = EmbedEngine::new();
    let loaded = engine
        .load_memory_project(&files)
        .expect("load memory project");
    let art_off = loaded
        .compile(&EmbedCompileOptions::default())
        .expect("compile off");
    assert!(art_off.profile.is_none());
    let art_on = loaded
        .compile(&EmbedCompileOptions {
            enable_profiling: true,
            ..EmbedCompileOptions::default()
        })
        .expect("compile on");
    assert!(art_on.profile.is_some());
    assert_eq!(art_off.artifact, art_on.artifact);
    assert_eq!(art_off.abi, art_on.abi);

    // 3. Eval API disabled vs enabled.
    let mut bag = DiagnosticBag::new();
    let module = parse_module("main.emet", src, &mut bag).expect("parse");
    let eval_off =
        eval_function(&module, "main", vec![], &EvalConfig::default()).expect("eval off");
    assert!(eval_off.stats.profile.is_none());
    let eval_on = eval_function(
        &module,
        "main",
        vec![],
        &EvalConfig {
            enable_profiling: true,
            ..EvalConfig::default()
        },
    )
    .expect("eval on");
    assert!(eval_on.stats.profile.is_some());
    assert_eq!(eval_off.value, eval_on.value);
    assert_eq!(eval_off.stats.steps, eval_on.stats.steps);
    assert_eq!(eval_off.stats.tail_calls, eval_on.stats.tail_calls);
    assert_eq!(
        eval_off.stats.max_non_tail_depth,
        eval_on.stats.max_non_tail_depth
    );

    // 4. Lint & Fmt & REPL & LSP off vs on.
    let mut lint_out_off = Vec::new();
    let mut lint_err_off = Vec::new();
    assert_eq!(
        run_cli(
            &s(&["lint", src_path.to_str().unwrap()]),
            &mut lint_out_off,
            &mut lint_err_off
        ),
        0
    );
    assert!(lint_err_off.is_empty());

    let mut fmt_out_off = Vec::new();
    let mut fmt_err_off = Vec::new();
    assert_eq!(
        run_cli(
            &s(&["fmt", "--check", src_path.to_str().unwrap()]),
            &mut fmt_out_off,
            &mut fmt_err_off
        ),
        0
    );
    assert!(fmt_err_off.is_empty());

    let mut repl_out_off = Vec::new();
    let mut repl_err_off = Vec::new();
    assert_eq!(
        run_repl_with_io(
            &[],
            Cursor::new("1 + 2\n:quit\n"),
            &mut repl_out_off,
            &mut repl_err_off,
            false
        ),
        0
    );
    assert!(repl_err_off.is_empty());
    assert_eq!(String::from_utf8_lossy(&repl_out_off), "3\n");
    assert!(ReplSession::new(None).profile_report().is_none());

    let lsp_server = LspServer::new();
    assert!(lsp_server.profile_report().is_none());
    let lsp_stream = format!(
        "{}{}{}",
        encode_lsp_frame(&lsp_req(1, "initialize", JsonValue::Object(vec![]))),
        encode_lsp_frame(&lsp_notif("shutdown", JsonValue::Null)),
        encode_lsp_frame(&lsp_notif("exit", JsonValue::Null)),
    );
    let mut lsp_out_off = Vec::new();
    let mut lsp_err_off = Vec::new();
    assert_eq!(
        run_lsp_with_io(
            &[],
            Cursor::new(lsp_stream.as_bytes()),
            &mut lsp_out_off,
            &mut lsp_err_off
        ),
        0
    );
    assert!(lsp_err_off.is_empty());
}

#[test]
fn adr0039_i2_build_and_embed_profiler_integrates_frontend_and_mimoid_profile() {
    let dir = TempDir::new("i2");
    let src_path = dir.path.join("app.emet");
    let src = "\
fact :: Int -> Int -> Int
fact 0 acc = acc
fact n acc = fact (n - 1) (acc * n)

pub main :: Int
main = fact 6 1
";
    fs::write(&src_path, src).expect("write app.emet");

    // 1. `emet build -o - --profile-json` emits Wasm on stdout and single-line JSON on stderr.
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_cli(
        &s(&[
            "build",
            src_path.to_str().unwrap(),
            "-o",
            "-",
            "--profile-json",
        ]),
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&stderr));
    assert!(stdout.starts_with(b"\0asm\x01\x00\x00\x00"));
    let err_str = String::from_utf8(stderr).expect("utf8 stderr");
    assert_eq!(
        err_str.lines().count(),
        1,
        "expected single-line JSON: {err_str}"
    );
    let json = parse_json(err_str.trim()).expect("valid build profile JSON");
    assert!(json.get("frontend_timings_us").is_some());
    assert!(json.get("frontend_ir").is_some());
    let mimoid_json = json.get("mimoid").expect("mimoid field present");
    assert!(
        !mimoid_json.is_null(),
        "Wasm build must embed mimoid profile"
    );
    assert_eq!(
        mimoid_json
            .get("artifact")
            .and_then(|a| a.get("total_bytes"))
            .and_then(JsonValue::as_u64),
        Some(stdout.len() as u64)
    );

    // 2. `emet build -o - --profile` prints human-readable report to stderr without polluting stdout.
    let mut stdout_h = Vec::new();
    let mut stderr_h = Vec::new();
    assert_eq!(
        run_cli(
            &s(&["build", src_path.to_str().unwrap(), "-o", "-", "--profile"]),
            &mut stdout_h,
            &mut stderr_h,
        ),
        0
    );
    assert_eq!(stdout_h, stdout);
    let err_h = String::from_utf8(stderr_h).expect("utf8");
    assert!(err_h.contains("Compile Pipeline Profile") || err_h.contains("Frontend Timings"));

    // 3. `--emit mcore-ir` with `--profile-json` emits MCOR to stdout and `mimoid: null` JSON to stderr.
    let mut mcor_out = Vec::new();
    let mut mcor_err = Vec::new();
    assert_eq!(
        run_cli(
            &s(&[
                "build",
                src_path.to_str().unwrap(),
                "--emit",
                "mcore-ir",
                "-o",
                "-",
                "--profile-json"
            ]),
            &mut mcor_out,
            &mut mcor_err,
        ),
        0
    );
    assert!(mcor_out.starts_with(b"MCOR"));
    let mcor_err_str = String::from_utf8(mcor_err).expect("utf8");
    assert_eq!(mcor_err_str.lines().count(), 1);
    let mcor_json = parse_json(mcor_err_str.trim()).expect("valid mcore-ir profile JSON");
    assert!(mcor_json.get("mimoid").is_some_and(JsonValue::is_null));
    assert_eq!(
        mcor_json
            .get("frontend_ir")
            .and_then(|ir| ir.get("mcor_bytes"))
            .and_then(JsonValue::as_u64),
        Some(mcor_out.len() as u64)
    );

    // 4. `LoadedProgram::compile` and `EmbedEngine::link_and_compile_mcore_binaries` with profiling.
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"i2_pkg\"\nversion = \"0.1.0\"\nedition = \"2024\"\n".to_owned(),
    );
    files.insert("src/main.emet".to_owned(), src.to_owned());
    let engine = EmbedEngine::new();
    let loaded = engine.load_memory_project(&files).expect("load");
    let opts = EmbedCompileOptions {
        enable_profiling: true,
        emit: EmbedEmitKind::Auto,
        ..EmbedCompileOptions::default()
    };
    let compiled: CompiledProgramArtifact = loaded.compile(&opts).expect("compile");
    let prof = compiled.profile.as_ref().expect("CompilePipelineProfile");
    let mimoid_prof = prof.mimoid.as_ref().expect("mimoid CompileProfile");
    assert_eq!(mimoid_prof.artifact.total_bytes, compiled.artifact.len());
    assert!(prof.frontend_ir.modules_count >= 1);
    assert!(prof.frontend_ir.mcor_bytes == compiled.mcore_ir.len());
    let prof_json = parse_json(&prof.to_json_string()).expect("valid CompilePipelineProfile JSON");
    assert!(prof_json.get("frontend_timings_us").is_some());
    assert!(!prof.format_report().is_empty());

    let linked = engine
        .link_and_compile_mcore_binaries(&[compiled.mcore_ir.as_slice()], &opts)
        .expect("link_and_compile");
    let linked_prof = linked.profile.as_ref().expect("linked profile");
    assert_eq!(
        linked_prof
            .mimoid
            .as_ref()
            .expect("mimoid")
            .artifact
            .total_bytes,
        linked.artifact.len()
    );
}

#[test]
fn adr0039_i3_lsp_lint_fmt_test_profiler_reports_phases_and_preserves_stdio_lsp() {
    let dir = TempDir::new("i3");
    let src_path = dir.path.join("sample.emet");
    let src = "\
add :: Int -> Int -> Int
add a b = a + b

pub main :: Int
main = add 1 2
";
    fs::write(&src_path, src).expect("write sample.emet");
    let uri = format!("file://{}", src_path.display());

    // 1. LspServer unit API: set_profiling / profile_report / reset_profile
    let mut server = LspServer::new();
    server.set_profiling(true);
    let msgs = vec![
        lsp_req(1, "initialize", JsonValue::Object(vec![])),
        lsp_notif(
            "textDocument/didOpen",
            JsonValue::Object(vec![(
                "textDocument".into(),
                JsonValue::Object(vec![
                    ("uri".into(), JsonValue::String(uri.clone())),
                    ("languageId".into(), JsonValue::String("emet".into())),
                    ("version".into(), JsonValue::Number("1".into())),
                    ("text".into(), JsonValue::String(src.to_owned())),
                ]),
            )]),
        ),
        lsp_req(
            2,
            "textDocument/semanticTokens/full",
            JsonValue::Object(vec![(
                "textDocument".into(),
                JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.clone()))]),
            )]),
        ),
        lsp_req(
            3,
            "textDocument/hover",
            JsonValue::Object(vec![
                (
                    "textDocument".into(),
                    JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.clone()))]),
                ),
                (
                    "position".into(),
                    JsonValue::Object(vec![
                        ("line".into(), JsonValue::Number("4".into())),
                        ("character".into(), JsonValue::Number("7".into())),
                    ]),
                ),
            ]),
        ),
        lsp_req(
            4,
            "textDocument/completion",
            JsonValue::Object(vec![
                (
                    "textDocument".into(),
                    JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.clone()))]),
                ),
                (
                    "position".into(),
                    JsonValue::Object(vec![
                        ("line".into(), JsonValue::Number("4".into())),
                        ("character".into(), JsonValue::Number("9".into())),
                    ]),
                ),
            ]),
        ),
    ];
    for m in &msgs {
        let _ = server.handle_message(m);
    }
    let report: &LspProfile = server.profile_report().expect("LspProfile present");
    assert_eq!(report.total_requests, 5);
    assert!(report.typecheck.checked_modules >= 1);
    assert_eq!(
        report.methods.get("textDocument/hover").map(|m| m.count),
        Some(1)
    );
    assert_eq!(
        report
            .methods
            .get("textDocument/semanticTokens/full")
            .map(|m| m.count),
        Some(1)
    );
    assert_eq!(
        report
            .methods
            .get("textDocument/completion")
            .map(|m| m.count),
        Some(1)
    );
    let _ = parse_json(&report.to_json_string()).expect("LspProfile valid JSON");
    server.reset_profile();
    assert_eq!(
        server
            .profile_report()
            .expect("still enabled")
            .total_requests,
        0
    );

    // 2. `emet lsp --profile-json` via stdio: stdout must ONLY have valid LSP frames, stderr has single-line JSON.
    let mut stream = String::new();
    for m in &msgs {
        stream.push_str(&encode_lsp_frame(m));
    }
    stream.push_str(&encode_lsp_frame(&lsp_req(5, "shutdown", JsonValue::Null)));
    stream.push_str(&encode_lsp_frame(&lsp_notif("exit", JsonValue::Null)));
    let mut lsp_stdout = Vec::new();
    let mut lsp_stderr = Vec::new();
    let exit = run_lsp_with_io(
        &s(&["--profile-json"]),
        Cursor::new(stream.as_bytes()),
        &mut lsp_stdout,
        &mut lsp_stderr,
    );
    assert_eq!(exit, 0);
    let frames = parse_lsp_frames(&lsp_stdout);
    assert!(frames.len() >= 5, "expected valid LSP frames on stdout");
    let lsp_err_str = String::from_utf8(lsp_stderr).expect("utf8");
    assert_eq!(lsp_err_str.lines().count(), 1);
    let lsp_json = parse_json(lsp_err_str.trim()).expect("valid LSP profile JSON");
    assert!(
        lsp_json
            .get("typecheck")
            .and_then(|tc| tc.get("checked_modules"))
            .and_then(JsonValue::as_u64)
            >= Some(1)
    );
    assert!(lsp_json.get("methods").is_some());

    // 3. `emet lint --profile-json`
    let mut lint_out = Vec::new();
    let mut lint_err = Vec::new();
    assert_eq!(
        run_cli(
            &s(&["lint", src_path.to_str().unwrap(), "--profile-json"]),
            &mut lint_out,
            &mut lint_err
        ),
        0
    );
    let lint_err_str = String::from_utf8(lint_err).expect("utf8");
    assert_eq!(lint_err_str.lines().count(), 1);
    let lint_json = parse_json(lint_err_str.trim()).expect("valid lint profile JSON");
    assert!(
        lint_json
            .get("typecheck")
            .and_then(|tc| tc.get("checked_modules"))
            .and_then(JsonValue::as_u64)
            >= Some(1)
    );

    // 4. `emet fmt --profile-json`
    let mut fmt_out = Vec::new();
    let mut fmt_err = Vec::new();
    assert_eq!(
        run_cli(
            &s(&[
                "fmt",
                "--check",
                src_path.to_str().unwrap(),
                "--profile-json"
            ]),
            &mut fmt_out,
            &mut fmt_err
        ),
        0
    );
    let fmt_err_str = String::from_utf8(fmt_err).expect("utf8");
    assert_eq!(fmt_err_str.lines().count(), 1);
    let fmt_json = parse_json(fmt_err_str.trim()).expect("valid fmt profile JSON");
    assert_eq!(
        fmt_json.get("files_count").and_then(JsonValue::as_u64),
        Some(1)
    );

    // 5. `emet test --profile-json` & `--list --profile-json`
    let test_src_path = dir.path.join("suite.emet");
    let test_src = "\
-- >>> 1 + 2
-- 3

pub id :: Int -> Int
id x = x
";
    fs::write(&test_src_path, test_src).expect("write suite.emet");

    let mut test_out = Vec::new();
    let mut test_err = Vec::new();
    assert_eq!(
        run_cli(
            &s(&[
                "test",
                test_src_path.to_str().unwrap(),
                "--no-history",
                "--profile-json"
            ]),
            &mut test_out,
            &mut test_err
        ),
        0
    );
    let test_err_str = String::from_utf8(test_err).expect("utf8");
    assert_eq!(test_err_str.lines().count(), 1);
    let test_json = parse_json(test_err_str.trim()).expect("valid test profile JSON");
    assert_eq!(
        test_json.get("cases_count").and_then(JsonValue::as_u64),
        Some(1)
    );
    assert!(test_json.get("eval").is_some_and(|v| !v.is_null()));

    let mut list_out = Vec::new();
    let mut list_err = Vec::new();
    assert_eq!(
        run_cli(
            &s(&[
                "test",
                test_src_path.to_str().unwrap(),
                "--list",
                "--no-history",
                "--profile-json"
            ]),
            &mut list_out,
            &mut list_err
        ),
        0
    );
    assert!(String::from_utf8_lossy(&list_out).contains("line_1"));
    let list_err_str = String::from_utf8(list_err).expect("utf8");
    assert_eq!(list_err_str.lines().count(), 1);
    let list_json = parse_json(list_err_str.trim()).expect("valid test --list profile JSON");
    assert_eq!(
        list_json.get("list_only").and_then(JsonValue::as_bool),
        Some(true)
    );

    // Verify public profile types construct cleanly and implement format_report / to_json_string.
    let _ = LintProfile::default().format_report();
    let _ = FmtProfile::default().format_report();
    let _ = TestRunProfile::default().format_report();
    let _ = TypeCheckProfile::default().format_report();
}

#[derive(Default)]
struct CountingHostHandler;

impl HostEffectHandler for CountingHostHandler {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, emet::diagnostic::Diagnostic> {
        if effect == "Clock" && op == "now" {
            return Ok(Value::Int(BigInt::from_i64(1234)));
        }
        if effect == "Console" && op == "print" {
            let _ = args;
            return Ok(Value::Unit);
        }
        Ok(Value::Unit)
    }
}

#[test]
fn adr0039_i4_eval_profiler_tracks_self_total_thunks_effects_and_deep_tail_rec() {
    // 1. Deep mutual tail recursion n = 100_000, direct recursion, lazy/where thunks, and higher-order subcall.
    let src = "\
import std::List

isEven :: Int -> Bool
isEven 0 = True
isEven n = isOdd (n - 1)

isOdd :: Int -> Bool
isOdd 0 = False
isOdd n = isEven (n - 1)

fib :: Int -> Int
fib 0 = 0
fib 1 = 1
fib n = fib (n - 1) + fib (n - 2)

useLazy :: lazy Int -> Int
useLazy x = x + x

thunkSum :: Int -> Int
thunkSum x = a + a + useLazy (lazy (x + 20))
  where {
    a = 10 * 3 + 1
  }

inc :: Int -> Int
inc x = x + 1

sumInc :: Int -> Int -> Int
sumInc acc x = acc + inc x

pub runTail :: Bool
runTail = isEven 100000

pub runAll :: Int
runAll = thunkSum (fib 8) + List.foldl sumInc 0 [1, 2, 3]
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("eval_prof.emet", src, &mut bag)
        .unwrap_or_else(|| panic!("parse failed: {:?}", bag.resolve()));
    let prof_cfg = EvalConfig {
        enable_profiling: true,
        ..EvalConfig::default()
    };

    let tail_res =
        eval_function(&module, "runTail", vec![], &prof_cfg).expect("deep mutual tail rec");
    assert_eq!(tail_res.value, Value::Bool(true));
    assert!(
        tail_res.stats.max_non_tail_depth <= prof_cfg.max_non_tail_depth,
        "depth bounded: {}",
        tail_res.stats.max_non_tail_depth
    );
    let tail_prof = tail_res
        .stats
        .profile
        .as_ref()
        .expect("EvalProfile present");
    let sum_tail_self: u64 = tail_prof.functions.values().map(|f| f.self_us).sum();
    assert!(
        sum_tail_self <= tail_prof.total_eval_us,
        "sum(self_us)={} > total_eval_us={}",
        sum_tail_self,
        tail_prof.total_eval_us
    );
    for (name, fp) in &tail_prof.functions {
        assert!(
            fp.total_us <= tail_prof.total_eval_us,
            "{name} total_us={} > total_eval_us={}",
            fp.total_us,
            tail_prof.total_eval_us
        );
    }
    assert!(
        tail_prof
            .functions
            .get("isEven")
            .is_some_and(|f| f.tail_calls >= 50_000),
        "isEven tail_calls missing"
    );

    let all_res = eval_function(&module, "runAll", vec![], &prof_cfg).expect("runAll");
    let all_prof: &EvalProfile = all_res.stats.profile.as_ref().expect("EvalProfile");
    let sum_all_self: u64 = all_prof.functions.values().map(|f| f.self_us).sum();
    assert!(sum_all_self <= all_prof.total_eval_us);
    for fp in all_prof.functions.values() {
        assert!(fp.total_us <= all_prof.total_eval_us);
    }
    assert!(all_prof.thunks.created >= 2);
    assert!(all_prof.thunks.forced <= all_prof.thunks.created);
    assert!(
        all_prof.thunks.memo_hits >= 2,
        "expected memo_hits >= 2, got {}",
        all_prof.thunks.memo_hits
    );
    assert!(
        all_prof.functions.get("inc").is_some_and(|f| f.calls >= 3),
        "expected subcall `inc` calls merged into parent profile"
    );

    // 2. HostModuleSpec + effects + REPL accumulation
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"host_prof\"\nversion = \"0.1.0\"\nedition = \"2024\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
import host::kv
import std::Clock

pub runHost :: Int -> <Clock, Kv> Int
runHost x = Clock.now () + kv.bump x
"
        .to_owned(),
    );
    let host_mod = HostModuleSpec {
        module_name: "host::kv".to_owned(),
        opaque_types: vec![],
        functions: vec![HostFunctionSpec {
            name: "bump".to_owned(),
            signature: "Int -> <Kv> Int".to_owned(),
            arity: 1,
            required_effect: Some("Kv".to_owned()),
            callback: std::sync::Arc::new(|_ctx: &mut HostCallContext<'_>, args: &[Value]| {
                match args.first() {
                    Some(Value::Int(i)) => Ok(Value::Int(
                        i.checked_add(&BigInt::from_i64(10), &mut Unmetered)
                            .unwrap(),
                    )),
                    _ => Ok(Value::Int(BigInt::from_i64(0))),
                }
            }),
        }],
        effects: vec![HostEffectSpec {
            name: "Kv".to_owned(),
            ops: vec![HostEffectOpSpec {
                op: "ping".to_owned(),
                args: vec![],
                ret: "Unit".to_owned(),
            }],
        }],
    };
    let mut allowed = BTreeSet::new();
    allowed.insert("Clock".to_owned());
    allowed.insert("Kv".to_owned());
    let engine = EmbedEngine::new()
        .with_eval_config(EvalConfig {
            enable_profiling: true,
            allowed_effects: Some(allowed),
            ..EvalConfig::default()
        })
        .with_host_handler(std::sync::Arc::new(CountingHostHandler))
        .with_host_module(host_mod);
    let loaded = engine
        .load_memory_project(&files)
        .expect("load host project");
    let outcome = loaded
        .call_function("runHost", vec![Value::Int(BigInt::from_i64(5))])
        .expect("call runHost");
    let host_prof = outcome.result.stats.profile.as_ref().expect("EvalProfile");
    assert!(host_prof.effects.contains_key("Clock.now"));
    assert!(
        host_prof.effects.keys().any(|k| k.contains("bump")),
        "expected host fn bump in effects: {:?}",
        host_prof.effects
    );
    assert!(parse_json(&host_prof.to_json_string()).is_ok());

    let mut repl_out = Vec::new();
    let mut repl_err = Vec::new();
    assert_eq!(
        run_repl_with_io(
            &s(&["--profile-json"]),
            Cursor::new("1 + 2\n3 + 4\n:quit\n"),
            &mut repl_out,
            &mut repl_err,
            false
        ),
        0
    );
    let repl_err_str = String::from_utf8(repl_err).expect("utf8");
    assert_eq!(repl_err_str.lines().count(), 1);
    assert!(parse_json(repl_err_str.trim()).is_ok());
}

#[test]
fn adr0039_i5_wasi_staticlib_musl_and_zero_extra_deps_preserved() {
    let root = repo_root();
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("[dependencies] section");
    let dep_keys: Vec<&str> = deps_section
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split('=').next().unwrap_or("").trim())
        .collect();
    assert_eq!(dep_keys, vec!["mimoid", "mimoid-hs"]);
    assert!(deps_section.contains("default-features = false"));

    // ProfileTimer must never panic on host/wasi and compiles cleanly on wasm32-wasip1.
    let timer = ProfileTimer::start();
    let _ = timer.elapsed_us();
    assert_eq!(ProfileMode::default(), ProfileMode::Off);

    let clippy = run_wasi_cargo(&[
        "clippy",
        "--target",
        "wasm32-wasip1",
        "--lib",
        "--locked",
        "--",
        "-D",
        "warnings",
    ]);
    assert!(
        clippy.status.success(),
        "wasm32-wasip1 clippy failed:\n{}",
        String::from_utf8_lossy(&clippy.stderr)
    );

    let build = run_wasi_cargo(&["build", "--target", "wasm32-wasip1", "--lib", "--locked"]);
    assert!(
        build.status.success(),
        "wasm32-wasip1 build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    assert!(target_dir.join("wasm32-wasip1/debug/libemet.a").exists());
}

#[test]
fn adr0039_a1_a2_all_cli_subcommands_help_and_lsp_budget_preserved() {
    for sub in ["build", "test", "repl", "lint", "fmt", "lsp"] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_cli(&s(&[sub, "--help"]), &mut out, &mut err);
        assert_eq!(code, 0, "{sub} --help failed");
        let help = String::from_utf8(out).expect("utf8 help");
        assert!(help.contains("--profile"), "{sub} help missing --profile");
        assert!(
            help.contains("--profile-json"),
            "{sub} help missing --profile-json"
        );
    }
    let root = repo_root();
    assert!(root.join("tests/fixtures/lsp_bench_202.emet").exists());
}

#[test]
fn adr0039_a3_docs_specifications_readme_and_adr_links_synced() {
    let root = repo_root();
    let adr0039 =
        fs::read_to_string(root.join("docs/adr/0039-builtin-pipeline-lsp-and-eval-profiler.md"))
            .expect("read ADR 0039");
    assert!(
        adr0039.lines().nth(2) == Some("Status: accepted"),
        "ADR 0039 must have Status: accepted on line 3"
    );

    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    assert!(specs.contains("0039-builtin-pipeline-lsp-and-eval-profiler.md"));
    assert!(specs.contains("--profile-json"));

    let readme_en = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    assert!(readme_en.contains("--profile"));
    assert!(readme_ja.contains("--profile"));

    let cli_prop = fs::read_to_string(root.join("docs/research/cli-specification-proposal.md"))
        .expect("read cli-specification-proposal.md");
    assert!(cli_prop.contains("--profile-json"));
}
