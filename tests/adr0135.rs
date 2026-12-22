//! Emet ADR 0135: a 0-arity binding that certainly demands itself before it
//! produces a value is the compile-time error `E02126`, reported by
//! `emet check`, `emet build`, `emet test`, and the LSP. A cycle the static
//! check cannot prove stays the run-time error `E04102`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emet::check::check_module;
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::{Diagnostic, DiagnosticBag, SourceMap, format_human};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::json::{JsonValue, parse_json, render_json};
use emet::lsp::LspServer;
use emet::numeric::BigInt;
use emet::run_cli;
use emet::syntax::parse_module;

/// Self-written list helpers, so that the native and wasm runs do not depend
/// on the standard library.
const PRELUDE: &str = "\
tk :: Int -> List Int -> List Int
tk 0 _ = []
tk n [] = []
tk n (x : r) = x : tk (n - 1) r

tl :: List Int -> List Int
tl [] = []
tl (_ : r) = r

enc :: List Int -> Int
enc [] = 0
enc (x : r) = (x + 1) + 37 * enc r

";

const FILE: &str = "adr0135.emet";

const LIMIT: Duration = Duration::from_secs(10);

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn source(decls: &str) -> String {
    format!("{PRELUDE}{decls}")
}

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

fn enc(xs: &[i64]) -> i64 {
    xs.iter().rev().fold(0, |acc, x| (x + 1) + 37 * acc)
}

fn check_diags(src: &str) -> Vec<Diagnostic> {
    let mut bag = DiagnosticBag::new();
    let module = parse_module(FILE, src, &mut bag).expect("parse");
    check_module(FILE, src, &module, &mut bag);
    bag.resolve()
}

fn cycle_diags(src: &str) -> Vec<Diagnostic> {
    check_diags(src)
        .into_iter()
        .filter(|d| d.code().as_str() == "E02126")
        .collect()
}

fn codes(bag: &DiagnosticBag) -> Vec<String> {
    bag.resolve().iter().map(|d| d.code().to_string()).collect()
}

fn tree_eval(src: &str, fn_name: &str) -> Result<Value, DiagnosticBag> {
    compile_and_eval(FILE, src, fn_name, vec![], &EvalConfig::default()).map(|r| r.value)
}

fn vm_eval(src: &str, fn_name: &str) -> Result<Value, DiagnosticBag> {
    compile_and_run_compiled(
        FILE,
        src,
        fn_name,
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map(|r| r.value)
}

fn unique_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("emet_adr0135_{label}_{}_{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn emet(args: &[&str], dir: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_emet"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run emet")
}

/// The inputs that must receive `E02126` (I2), with the cycle path of I6.
fn flagged_inputs() -> Vec<(&'static str, String, &'static str)> {
    vec![
        (
            "where_int_self",
            "pub main :: Int\nmain = x\n  where {\n    x = x + 1\n  }\n".to_owned(),
            "x -> x",
        ),
        (
            "where_self",
            "pub main :: List Int\nmain = xs\n  where {\n    xs = xs\n  }\n".to_owned(),
            "xs -> xs",
        ),
        (
            "where_tail_self",
            "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    xs = tl xs\n  }\n".to_owned(),
            "xs -> xs",
        ),
        (
            "where_two_bindings",
            "pub main :: Int\nmain = a\n  where {\n    a = b\n    b = a\n  }\n".to_owned(),
            "a -> b -> a",
        ),
        (
            "where_strict_cons_self",
            "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    xs = 1 : xs\n  }\n".to_owned(),
            "xs -> xs",
        ),
        (
            "where_lazy_binding_strict_cons_self",
            "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    lazy xs = 1 : xs\n  }\n"
                .to_owned(),
            "xs -> xs",
        ),
        (
            "where_unreferenced",
            "pub main :: Int\nmain = 1\n  where {\n    x = x + 1\n  }\n".to_owned(),
            "x -> x",
        ),
        (
            "top_level_int_self",
            "x :: Int\nx = x + 1\n\npub main :: Int\nmain = x\n".to_owned(),
            "x -> x",
        ),
        (
            "top_level_self",
            "xs :: List Int\nxs = xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n".to_owned(),
            "xs -> xs",
        ),
        (
            "top_level_tail_self",
            "xs :: List Int\nxs = tl xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n".to_owned(),
            "xs -> xs",
        ),
        (
            "top_level_two_bindings",
            "a :: Int\na = b\n\nb :: Int\nb = a\n\npub main :: Int\nmain = a\n".to_owned(),
            "a -> b -> a",
        ),
        (
            "top_level_strict_cons_self",
            "xs :: List Int\nxs = 1 : xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n".to_owned(),
            "xs -> xs",
        ),
        (
            "top_level_lazy_binding_strict_cons_self",
            "lazy xs :: List Int\nlazy xs = 1 : xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n"
                .to_owned(),
            "xs -> xs",
        ),
        (
            "top_level_unreferenced",
            "x :: Int\nx = x + 1\n\npub main :: Int\nmain = 1\n".to_owned(),
            "x -> x",
        ),
        (
            "where_and_top_level",
            "x :: Int\nx = y\n  where {\n    y = x + 1\n  }\n\npub main :: Int\nmain = x\n"
                .to_owned(),
            "x -> y -> x",
        ),
        // The inputs of `tests/adr0001.rs` that ADR 0135 moves from the
        // run-time `E04102` to `E02126`.
        (
            "adr0001_where_loop",
            "pub main :: Int\nmain = loop\n  where {\n    loop = loop\n  }\n".to_owned(),
            "loop -> loop",
        ),
        (
            "adr0001_lazy_bindings",
            "pub main :: Int\nmain = x\n  where {\n    lazy x = y\n    lazy y = x\n  }\n"
                .to_owned(),
            "x -> y -> x",
        ),
    ]
}

#[test]
fn adr0135_i1_i2_flagged_cycles() {
    let mut failures = Vec::new();
    for (name, decls, path) in flagged_inputs() {
        let src = source(&decls);
        let diags = cycle_diags(&src);
        if diags.len() != 1 {
            failures.push(format!("{name}: check gave {diags:?}"));
            continue;
        }
        let want = format!("non-productive cycle: `{path}`");
        if diags[0].message() != want {
            failures.push(format!(
                "{name}: message {:?}, want {want:?}",
                diags[0].message()
            ));
        }
        // I1: the tree evaluator and the mSSA VM refuse the program before
        // running it.
        for (backend, res) in [
            ("tree", tree_eval(&src, "main")),
            ("vm", vm_eval(&src, "main")),
        ] {
            match res {
                Err(bag) if codes(&bag).contains(&"E02126".to_owned()) => {}
                other => failures.push(format!("{name} on {backend}: {other:?}")),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn adr0135_i1_cli_check_build_and_test_report_e02126() {
    let dir = unique_dir("cli");
    let src = source("xs :: List Int\nxs = 1 : xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n");
    std::fs::write(dir.join("main.emet"), &src).expect("write source");

    let check = emet(&["check", "main.emet"], &dir);
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(!check.status.success(), "emet check must fail:\n{stderr}");
    assert!(
        stderr.contains("error[E02126]: non-productive cycle: `xs -> xs`"),
        "{stderr}"
    );
    assert!(stderr.contains("main.emet:"), "{stderr}");
    assert!(
        stderr.contains("help: delay the reference with `lazy`: `1 : lazy xs`"),
        "{stderr}"
    );

    let mut targets = vec![("wasm", "wasm32-wasip1", "main.wasm")];
    if let Some(host) = host_target() {
        targets.push(("exe", host, "main.bin"));
    }
    for (emit, target, out) in targets {
        let build = emet(
            &[
                "build",
                "main.emet",
                "--emit",
                emit,
                "--target",
                target,
                "-o",
                out,
            ],
            &dir,
        );
        let stderr = String::from_utf8_lossy(&build.stderr);
        assert!(
            !build.status.success(),
            "emet build --emit {emit} must fail"
        );
        assert!(stderr.contains("E02126"), "build --emit {emit}:\n{stderr}");
        assert!(!stderr.contains("E09008"), "build --emit {emit}:\n{stderr}");
    }

    let suite = "\
import std::Test::Spec
import std::Test::Assert

ones :: List Int
ones = 1 : ones

testOne :: Unit -> <Fail> Unit
testOne () = assertEqual \"one\" 2 (1 + 1)

tests :: TestTree
tests = describe \"cycle\" [
  it \"one\" testOne
]
";
    std::fs::write(dir.join("suite.emet"), suite).expect("write suite");
    let test = emet(&["test", "suite.emet"], &dir);
    let out = format!(
        "{}{}",
        String::from_utf8_lossy(&test.stdout),
        String::from_utf8_lossy(&test.stderr)
    );
    assert!(!test.status.success(), "emet test must fail:\n{out}");
    assert!(out.contains("E02126"), "emet test:\n{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adr0135_i3_productive_definitions_not_flagged() {
    let cases: Vec<(&str, String, Option<Value>)> = vec![
        (
            "where_self_lazy_tail",
            "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    xs = 1 : lazy xs\n  }\n".to_owned(),
            Some(int(enc(&[1, 1, 1]))),
        ),
        (
            "top_level_self_lazy_tail",
            "xs :: List Int\nxs = 1 : lazy xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n".to_owned(),
            Some(int(enc(&[1, 1, 1]))),
        ),
        (
            "where_mutual_lazy_tails",
            "pub main :: Int\nmain = enc (tk 4 xs)\n  where {\n    xs = 1 : lazy ys\n    ys = 2 : lazy xs\n  }\n"
                .to_owned(),
            Some(int(enc(&[1, 2, 1, 2]))),
        ),
        (
            "lambda",
            "f :: Int -> Int\nf = \\n -> n < 1 ? 0 : f (n - 1)\n\npub main :: Int\nmain = f 3\n"
                .to_owned(),
            Some(int(0)),
        ),
        (
            "lazy_parameter",
            "k :: Int -> Int -> Int\nk a (lazy b) = a\n\ny :: Int\ny = k 5 y\n\npub main :: Int\nmain = y\n"
                .to_owned(),
            Some(int(5)),
        ),
        (
            "where_lazy_self",
            "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    xs = lazy xs\n  }\n".to_owned(),
            None,
        ),
        (
            "top_level_lazy_self",
            "xs :: List Int\nxs = lazy xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n".to_owned(),
            None,
        ),
    ];
    let mut failures = Vec::new();
    for (name, decls, expected) in cases {
        let src = source(&decls);
        let diags = check_diags(&src);
        if !diags.is_empty() {
            failures.push(format!("{name}: check gave {diags:?}"));
            continue;
        }
        let mut runs = vec![("tree", tree_eval(&src, "main"))];
        // The mSSA VM evaluates a `lazy` parameter at the call, so it reports
        // `y = k 5 y` as `E04102`; only the static check and the tree
        // evaluator are compared for that row.
        if name != "lazy_parameter" {
            runs.push(("vm", vm_eval(&src, "main")));
        }
        for (backend, res) in runs {
            let ok = match (&expected, &res) {
                (Some(want), Ok(got)) => want == got,
                (None, Err(bag)) => codes(bag).first().map(String::as_str) == Some("E04102"),
                _ => false,
            };
            if !ok {
                failures.push(format!("{name} on {backend}: {res:?}, want {expected:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn adr0135_i4_conditional_cycle_runtime_only() {
    let decls = |c: &str| {
        source(&format!(
            "c :: Bool\nc = {c}\n\nx :: Int\nx = c ? 1 : x\n\npub main :: Int\nmain = x\n"
        ))
    };
    let taken = decls("True");
    let looping = decls("False");
    assert!(check_diags(&taken).is_empty(), "{:?}", check_diags(&taken));
    assert!(
        check_diags(&looping).is_empty(),
        "{:?}",
        check_diags(&looping)
    );
    assert_eq!(tree_eval(&taken, "main").expect("tree"), int(1));
    assert_eq!(vm_eval(&taken, "main").expect("vm"), int(1));
    for (backend, res) in [
        ("tree", tree_eval(&looping, "main")),
        ("vm", vm_eval(&looping, "main")),
    ] {
        let bag = res.expect_err("the false branch demands `x` again");
        assert_eq!(codes(&bag)[0], "E04102", "{backend}");
    }
}

#[test]
fn adr0135_i6_cycle_path_and_spans() {
    let src = source("pub main :: Int\nmain = a\n  where {\n    a = b\n    b = a\n  }\n");
    let diags = cycle_diags(&src);
    assert_eq!(diags.len(), 1, "{diags:?}");
    let d = &diags[0];
    assert_eq!(d.message(), "non-productive cycle: `a -> b -> a`");
    let line_of = |needle: &str| {
        src.lines()
            .position(|l| l.trim_start().starts_with(needle))
            .map(|i| i + 1)
            .expect("line")
    };
    let a_line = line_of("a = b");
    let b_line = line_of("b = a");
    assert_eq!((d.span().line, d.span().column), (a_line, 5));
    let related: Vec<(usize, usize, &str)> = d
        .related()
        .iter()
        .map(|r| (r.span.line, r.span.column, r.message.as_str()))
        .collect();
    assert!(
        related.contains(&(b_line, 5, "`b` is defined here")),
        "{related:?}"
    );
    assert!(
        related.contains(&(
            a_line,
            9,
            "`b` is demanded here while `a` is being evaluated"
        )),
        "{related:?}"
    );
    assert!(
        related.contains(&(
            b_line,
            9,
            "`a` is demanded here while `b` is being evaluated"
        )),
        "{related:?}"
    );
    assert_eq!(d.help(), None);

    let cons = source("xs :: List Int\nxs = 1 : xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n");
    let diags = cycle_diags(&cons);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(
        diags[0].help(),
        Some("delay the reference with `lazy`: `1 : lazy xs`")
    );
    let ctor =
        source("data S = SCons Int S\n\ns :: S\ns = SCons 1 s\n\npub main :: Int\nmain = 1\n");
    let ctor_diags = cycle_diags(&ctor);
    assert_eq!(ctor_diags.len(), 1, "{ctor_diags:?}");
    assert_eq!(
        ctor_diags[0].help(),
        Some("delay the reference with `lazy`: `SCons 1 (lazy s)`")
    );
    let rendered = format_human(&diags, &SourceMap::new().with(FILE, cons.as_str()), false);
    let xs_line = line_of_in(&cons, "xs = 1 : xs");
    assert!(
        rendered.contains(&format!("--> {FILE}:{xs_line}:1")),
        "{rendered}"
    );

    let across =
        source("x :: Int\nx = y\n  where {\n    y = x + 1\n  }\n\npub main :: Int\nmain = x\n");
    let diags = cycle_diags(&across);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message(), "non-productive cycle: `x -> y -> x`");
    let y_line = line_of_in(&across, "y = x + 1");
    assert!(
        diags[0]
            .related()
            .iter()
            .any(|r| r.span.line == y_line && r.message == "`y` is defined here"),
        "{:?}",
        diags[0].related()
    );
}

fn line_of_in(src: &str, needle: &str) -> usize {
    src.lines()
        .position(|l| l.trim_start().starts_with(needle))
        .map(|i| i + 1)
        .expect("line")
}

#[test]
fn adr0135_a1_lsp_reports_e02126() {
    let src = source("pub main :: Int\nmain = x\n  where {\n    x = x + 1\n  }\n");
    let mut lsp = LspServer::new();
    let init = parse_json(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
    )
    .expect("init json");
    lsp.handle_message(&init);
    let open = render_json(&JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        (
            "method".into(),
            JsonValue::String("textDocument/didOpen".into()),
        ),
        (
            "params".into(),
            JsonValue::Object(vec![(
                "textDocument".into(),
                JsonValue::Object(vec![
                    (
                        "uri".into(),
                        JsonValue::String("file:///adr0135.emet".into()),
                    ),
                    ("languageId".into(), JsonValue::String("emet".into())),
                    ("version".into(), JsonValue::Number("1".into())),
                    ("text".into(), JsonValue::String(src.clone())),
                ]),
            )]),
        ),
    ]));
    let msgs = lsp.handle_message(&parse_json(&open).expect("open json"));
    let rendered: Vec<String> = msgs.iter().map(render_json).collect();
    assert!(
        rendered
            .iter()
            .any(|m| m.contains("publishDiagnostics") && m.contains("E02126")),
        "{rendered:?}"
    );
}

#[test]
fn adr0135_a3_e04102_names_binding() {
    let top =
        source("f :: Int -> Int\nf n = x + n\n\nx :: Int\nx = f 1\n\npub main :: Int\nmain = x\n");
    assert!(check_diags(&top).is_empty(), "{:?}", check_diags(&top));
    let bag = tree_eval(&top, "main").expect_err("x demands itself through f");
    let diags = bag.resolve();
    assert_eq!(diags[0].code().as_str(), "E04102");
    assert!(diags[0].message().contains("`x`"), "{}", diags[0].message());
    assert_eq!(diags[0].span().file, FILE);
    assert_eq!(diags[0].span().line, line_of_in(&top, "x = f 1"));

    let local = source("pub main :: Int\nmain = y\n  where {\n    y = g 1\n    g n = y + n\n  }\n");
    assert!(check_diags(&local).is_empty(), "{:?}", check_diags(&local));
    let bag = tree_eval(&local, "main").expect_err("y demands itself through g");
    let diags = bag.resolve();
    assert_eq!(diags[0].code().as_str(), "E04102");
    assert!(diags[0].message().contains("`y`"), "{}", diags[0].message());
    assert_eq!(diags[0].span().file, FILE);
    assert_eq!(diags[0].span().line, line_of_in(&local, "y = g 1"));
}

#[test]
fn adr0135_a4_explain_e02126() {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &["explain".to_owned(), "E02126".to_owned()],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
    let text = String::from_utf8(out).expect("utf8");
    // The fields of the ADR, in the layout of `emet explain` (Emet ADR 0005).
    let want = "\
E02126: Non-productive binding cycle

Cause: A 0-arity binding certainly demands itself, directly or through other 0-arity bindings, before producing a value

The binding can never produce a value; evaluating it always fails with E04102 or an earlier error. Delay the reference with `lazy` (for example `1 : lazy xs`) or put it inside a lambda (Emet ADR 0135).

Example:
xs = 1 : xs
";
    assert_eq!(text, want);
}

// --- I5 and A2: the cycles the static check does not prove -----------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Int(i64),
    Code(&'static str),
    Other(String),
}

/// The rows of the boundary table that end in the run-time `E04102`, in a
/// `where` block and at the top level.
fn runtime_rows() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "where_lazy_self",
            "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    xs = lazy xs\n  }\n",
        ),
        (
            "where_conditional_false",
            "pub main :: Int\nmain = x\n  where {\n    c = False\n    x = c ? 1 : x\n  }\n",
        ),
        (
            "where_through_function_body",
            "pub main :: Int\nmain = y\n  where {\n    y = g 1\n    g n = y + n\n  }\n",
        ),
        (
            "top_level_lazy_self",
            "xs :: List Int\nxs = lazy xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n",
        ),
        (
            "top_level_conditional_false",
            "c :: Bool\nc = False\n\nx :: Int\nx = c ? 1 : x\n\npub main :: Int\nmain = x\n",
        ),
        (
            "top_level_through_function_body",
            "f :: Int -> Int\nf n = x + n\n\nx :: Int\nx = f 1\n\npub main :: Int\nmain = x\n",
        ),
    ]
}

/// Builds and runs `src` on native and wasm, and returns the failures of
/// ADR 0135 A2: each run must end in `E04102` within the limit. A hang, a
/// trap, a build-time `E09008`, and any other result fail.
fn compiled_failures(name: &str, src: &str) -> Vec<String> {
    let dir = unique_dir(name);
    let native = host_target().map(|target| {
        compiled_outcome(build(&dir, src, "exe", target, "main.bin"), |exe| {
            Command::new(exe)
        })
    });
    let wasm = wasmtime().map(|bin| {
        compiled_outcome(
            build(&dir, src, "wasm", "wasm32-wasip1", "main.wasm"),
            |wasm| {
                let mut cmd = Command::new(&bin);
                cmd.arg("run").arg(wasm);
                cmd
            },
        )
    });
    let _ = std::fs::remove_dir_all(&dir);
    [("native", native), ("wasm", wasm)]
        .into_iter()
        .filter_map(|(backend, run)| {
            let (got, elapsed) = run?;
            (got != Outcome::Code("E04102") || elapsed > LIMIT)
                .then(|| format!("{name} on {backend}: {got:?} after {elapsed:?}"))
        })
        .collect()
}

fn host_target() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("aarch64-unknown-linux-gnu")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-gnu")
    } else {
        None
    }
}

fn wasmtime() -> Option<PathBuf> {
    let bin =
        std::env::var_os("EMET_WASMTIME").map_or_else(|| PathBuf::from("wasmtime"), PathBuf::from);
    let probe = Command::new(&bin).arg("--version").output().ok()?;
    probe.status.success().then_some(bin)
}

fn build(dir: &Path, src: &str, emit: &str, target: &str, out: &str) -> Result<PathBuf, String> {
    let input = dir.join("main.emet");
    std::fs::write(&input, src).expect("write source");
    let artifact = dir.join(out);
    let res = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("build")
        .arg(&input)
        .args(["--emit", emit, "--target", target, "-o"])
        .arg(&artifact)
        .output()
        .expect("run emet build");
    if res.status.success() {
        Ok(artifact)
    } else {
        Err(String::from_utf8_lossy(&res.stderr).into_owned())
    }
}

fn run_limited(cmd: &mut Command) -> (Option<std::process::Output>, Duration) {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    loop {
        if child.try_wait().expect("wait").is_some() {
            let out = child.wait_with_output().expect("collect output");
            return (Some(out), start.elapsed());
        }
        if start.elapsed() > LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return (None, start.elapsed());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn compiled_outcome(
    build_res: Result<PathBuf, String>,
    runner: impl FnOnce(&Path) -> Command,
) -> (Outcome, Duration) {
    let artifact = match build_res {
        Ok(path) => path,
        Err(stderr) => {
            return (
                Outcome::Other(format!("build failed: {stderr}")),
                Duration::ZERO,
            );
        }
    };
    let (out, elapsed) = run_limited(&mut runner(&artifact));
    let Some(out) = out else {
        return (Outcome::Other("timed out".to_owned()), elapsed);
    };
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.success() {
        return (
            stdout.parse().map_or_else(
                |_| Outcome::Other(format!("stdout: {stdout}")),
                Outcome::Int,
            ),
            elapsed,
        );
    }
    // A cycle ends the run with the `E04102` diagnostic on standard error and
    // exit code 70 (mimoid root ADR 0161, Emet ADR 0135).
    if out.status.code() == Some(70) && stderr.starts_with("error[E04102]: ") {
        return (Outcome::Code("E04102"), elapsed);
    }
    (
        Outcome::Other(format!(
            "status {:?}, stdout: {stdout}, stderr: {stderr}",
            out.status.code()
        )),
        elapsed,
    )
}

fn outcome_of(res: Result<Value, DiagnosticBag>) -> Outcome {
    match res {
        Ok(Value::Int(n)) => n
            .to_string()
            .parse()
            .map_or_else(|_| Outcome::Other(n.to_string()), Outcome::Int),
        Ok(other) => Outcome::Other(format!("{other:?}")),
        Err(bag) => match codes(&bag).first().map(String::as_str) {
            Some("E04102") => Outcome::Code("E04102"),
            _ => Outcome::Other(format!("{:?}", bag.resolve())),
        },
    }
}

#[test]
fn adr0135_i5_a2_backend_runtime_e04102() {
    let mut failures = Vec::new();
    for (name, decls) in runtime_rows() {
        let src = source(decls);
        if !check_diags(&src).is_empty() {
            failures.push(format!("{name}: check gave {:?}", check_diags(&src)));
        }
        for (backend, res) in [
            ("tree", tree_eval(&src, "main")),
            ("vm", vm_eval(&src, "main")),
        ] {
            let got = outcome_of(res);
            if got != Outcome::Code("E04102") {
                failures.push(format!("{name} on {backend}: {got:?}"));
            }
        }
        failures.extend(compiled_failures(name, &src));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A compiled run writes the tree evaluator's `E04102`, with the binding's
/// name and position, to standard error and exits with 70 (Emet ADR 0135,
/// mimoid root ADR 0161 and 0162).
#[test]
fn adr0135_i5_compiled_e04102_names_binding() {
    let rows = [
        (
            "compiled_top_level_caf",
            source(
                "f :: Int -> Int\nf n = x + n\n\nx :: Int\nx = f 1\n\npub main :: Int\nmain = x\n",
            ),
            "x",
            "x = f 1",
        ),
        (
            "compiled_where_thunk",
            source("pub main :: Int\nmain = y\n  where {\n    y = g 1\n    g n = y + n\n  }\n"),
            "y",
            "y = g 1",
        ),
    ];
    let mut failures = Vec::new();
    for (name, src, binding, line_text) in rows {
        let line = line_of_in(&src, line_text);
        let dir = unique_dir(name);
        let native = host_target()
            .map(|target| build(&dir, &src, "exe", target, "main.bin").map(Command::new));
        let wasm = wasmtime().map(|bin| {
            build(&dir, &src, "wasm", "wasm32-wasip1", "main.wasm").map(|wasm| {
                let mut cmd = Command::new(&bin);
                cmd.arg("run").arg(wasm);
                cmd
            })
        });
        for (backend, cmd) in [("native", native), ("wasm", wasm)] {
            let Some(cmd) = cmd else { continue };
            let mut cmd = match cmd {
                Ok(cmd) => cmd,
                Err(err) => {
                    failures.push(format!("{name} on {backend}: build failed: {err}"));
                    continue;
                }
            };
            let (out, elapsed) = run_limited(&mut cmd);
            let Some(out) = out else {
                failures.push(format!("{name} on {backend}: timed out after {elapsed:?}"));
                continue;
            };
            let stderr = String::from_utf8_lossy(&out.stderr);
            let want_head = format!(
                "error[E04102]: cyclic evaluation detected: `{binding}` is demanded while it is being evaluated\n"
            );
            let want_pos = format!("main.emet:{line}:");
            if out.status.code() != Some(70)
                || !stderr.starts_with(&want_head)
                || !stderr.contains(&want_pos)
            {
                failures.push(format!(
                    "{name} on {backend}: status {:?}, stderr: {stderr}",
                    out.status.code()
                ));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
