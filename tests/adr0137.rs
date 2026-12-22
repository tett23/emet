//! Emet ADR 0137: an argument that the callee declares `lazy`, by a pattern
//! or by the type of a top-level signature, is a thunk made at the call in
//! `mCore`, as if the caller had written `lazy e`. The static cycle check of
//! Emet ADR 0135 makes no edge from exactly those arguments. The tree
//! evaluator, the built-in mSSA VM, the native backend, and wasm32-wasip1
//! agree on the boundary table.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emet::check::check_module;
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::{Diagnostic, DiagnosticBag};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;

const FILE: &str = "adr0137.emet";

const LIMIT: Duration = Duration::from_secs(10);

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

const BOOM: &str = "boom :: Int -> Int\nboom n = boom (n + 1)\n\n";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Int(i64),
    Code(&'static str),
    Other(String),
}

struct Row {
    name: &'static str,
    src: String,
    expected: Outcome,
}

/// The boundary table of ADR 0137, with the type signatures written out.
fn boundary_rows() -> Vec<Row> {
    let row = |name, src: &str, expected| Row {
        name,
        src: src.to_owned(),
        expected,
    };
    vec![
        row(
            "pattern_lazy_self",
            "k :: Int -> Int -> Int\nk a (lazy b) = a\n\ny :: Int\ny = k 5 y\n\npub main :: Int\nmain = y\n",
            Outcome::Int(5),
        ),
        row(
            "signature_lazy_self",
            "k :: Int -> lazy Int -> Int\nk a b = a\n\ny :: Int\ny = k 5 y\n\npub main :: Int\nmain = y\n",
            Outcome::Int(5),
        ),
        row(
            "pattern_lazy_boom",
            &format!(
                "{BOOM}k :: Int -> Int -> Int\nk a (lazy b) = a\n\npub main :: Int\nmain = k 7 (boom 0)\n"
            ),
            Outcome::Int(7),
        ),
        row(
            "pattern_lazy_divide_by_zero",
            "k :: Int -> Int -> Int\nk a (lazy b) = a\n\npub main :: Int\nmain = k 7 (1 % 0)\n",
            Outcome::Int(7),
        ),
        row(
            "pattern_lazy_used",
            "k :: Int -> Int -> Int\nk a (lazy b) = a + b\n\npub main :: Int\nmain = k 1 2\n",
            Outcome::Int(3),
        ),
        row(
            "pattern_lazy_used_twice",
            "k :: Int -> Int -> Int\nk a (lazy b) = b + b\n\nmark :: Int -> Int\nmark n = n\n\npub main :: Int\nmain = k 1 (mark 21)\n",
            Outcome::Int(42),
        ),
        row(
            "partial_application",
            &format!(
                "{BOOM}k2 :: Int -> Int -> Int\nk2 (lazy b) a = a\n\ng :: Int -> Int\ng = k2 (boom 0)\n\npub main :: Int\nmain = g 5\n"
            ),
            Outcome::Int(5),
        ),
        row(
            "where_pattern_lazy",
            &format!(
                "{BOOM}pub main :: Int\nmain = h 5 (boom 0)\n  where {{\n    h a (lazy b) = a\n  }}\n"
            ),
            Outcome::Int(5),
        ),
        row(
            "strict_control",
            "k :: Int -> Int -> Int\nk a b = a\n\npub main :: Int\nmain = k 5 6\n",
            Outcome::Int(5),
        ),
        row(
            "where_signature_lazy_self",
            "pub main :: Int\nmain = y\n  where {\n    h :: Int -> lazy Int -> Int\n    h a b = a\n    y = h 5 y\n  }\n",
            Outcome::Code("E02126"),
        ),
    ]
}

fn row(name: &str) -> Row {
    boundary_rows()
        .into_iter()
        .find(|r| r.name == name)
        .expect("row of the boundary table")
}

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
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

fn tree_eval(src: &str) -> Result<Value, DiagnosticBag> {
    compile_and_eval(FILE, src, "main", vec![], &EvalConfig::default()).map(|r| r.value)
}

fn vm_eval(src: &str) -> Result<Value, DiagnosticBag> {
    compile_and_run_compiled(
        FILE,
        src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map(|r| r.value)
}

fn outcome_of(res: Result<Value, DiagnosticBag>, expected: &Outcome) -> Outcome {
    match res {
        Ok(Value::Int(n)) => n
            .to_string()
            .parse()
            .map_or_else(|_| Outcome::Other(n.to_string()), Outcome::Int),
        Ok(other) => Outcome::Other(format!("{other:?}")),
        Err(bag) => {
            let diags = bag.resolve();
            match expected {
                Outcome::Code(want) if diags.iter().any(|d| d.code().as_str() == *want) => {
                    Outcome::Code(want)
                }
                _ => Outcome::Other(format!("{diags:?}")),
            }
        }
    }
}

fn profile_calls(src: &str, counted: &str) -> (Value, u64) {
    let res = compile_and_eval(
        FILE,
        src,
        "main",
        vec![],
        &EvalConfig {
            enable_profiling: true,
            ..EvalConfig::default()
        },
    )
    .unwrap_or_else(|bag| panic!("tree evaluator failed: {:?}", bag.resolve()));
    let profile = res.stats.profile.expect("profile is recorded");
    let calls = profile
        .functions
        .iter()
        .filter(|(name, _)| name.as_str() == counted || name.ends_with(&format!(".{counted}")))
        .map(|(_, p)| p.calls)
        .sum();
    (res.value, calls)
}

fn unique_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("emet_adr0137_{label}_{}_{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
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

/// Builds `src` with the `emet` CLI; returns the artifact or the build
/// diagnostics.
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

/// Runs a command with the time limit of A1.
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

/// The outcome of a compiled run. A build refused with `E02126` is that
/// code; any other build failure, a hang, or a trap is `Other`.
fn compiled_outcome(
    build_res: Result<PathBuf, String>,
    runner: impl FnOnce(&Path) -> Command,
) -> (Outcome, Duration) {
    let artifact = match build_res {
        Ok(path) => path,
        Err(stderr) if stderr.contains("E02126") => {
            return (Outcome::Code("E02126"), Duration::ZERO);
        }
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
    if out.status.success() {
        return (
            stdout.parse().map_or_else(
                |_| Outcome::Other(format!("stdout: {stdout}")),
                Outcome::Int,
            ),
            elapsed,
        );
    }
    (
        Outcome::Other(format!(
            "status {:?}, stdout: {stdout}, stderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        )),
        elapsed,
    )
}

/// Builds and runs `src` on native and wasm; `None` when the host has no
/// native target or no `wasmtime`.
fn compiled_runs(name: &str, src: &str) -> [(&'static str, Option<(Outcome, Duration)>); 2] {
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
}

/// The tree evaluator and the mSSA VM give `expected` for every row in
/// `names`; returns the failures.
fn interpreted_failures(names: &[&str]) -> Vec<String> {
    names
        .iter()
        .map(|name| row(name))
        .flat_map(|r| {
            [("tree", tree_eval(&r.src)), ("vm", vm_eval(&r.src))]
                .into_iter()
                .filter_map(|(backend, res)| {
                    let got = outcome_of(res, &r.expected);
                    (got != r.expected)
                        .then(|| format!("{} on {backend}: {got:?}, want {:?}", r.name, r.expected))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn adr0137_i1_lazy_parameter_not_evaluated_at_call() {
    let failures = interpreted_failures(&[
        "pattern_lazy_self",
        "signature_lazy_self",
        "pattern_lazy_boom",
        "pattern_lazy_divide_by_zero",
        "partial_application",
        "where_pattern_lazy",
    ]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn adr0137_i2_declared_lazy_matches_call_site_lazy() {
    // `f e` with a declared `lazy` parameter gives what `f (lazy e)` gives.
    let pairs = [
        (
            "k :: Int -> Int -> Int\nk a (lazy b) = a + b\n\npub main :: Int\nmain = k 1 2\n",
            "k :: Int -> Int -> Int\nk a (lazy b) = a + b\n\npub main :: Int\nmain = k 1 (lazy 2)\n",
        ),
        (
            "k :: Int -> Int -> Int\nk a (lazy b) = a\n\ny :: Int\ny = k 5 y\n\npub main :: Int\nmain = y\n",
            "k :: Int -> Int -> Int\nk a b = a\n\ny :: Int\ny = k 5 (lazy y)\n\npub main :: Int\nmain = y\n",
        ),
        (
            "k :: Int -> lazy Int -> Int\nk a b = a\n\ny :: Int\ny = k 5 y\n\npub main :: Int\nmain = y\n",
            "k :: Int -> Int -> Int\nk a b = a\n\ny :: Int\ny = k 5 (lazy y)\n\npub main :: Int\nmain = y\n",
        ),
    ];
    let mut failures = Vec::new();
    for (declared, call_site) in pairs {
        for (backend, run) in [
            (
                "tree",
                tree_eval as fn(&str) -> Result<Value, DiagnosticBag>,
            ),
            ("vm", vm_eval),
        ] {
            let want = outcome_of(run(call_site), &Outcome::Other(String::new()));
            let got = outcome_of(run(declared), &Outcome::Other(String::new()));
            if got != want {
                failures.push(format!(
                    "{backend}: {got:?}, want {want:?}, source:\n{declared}"
                ));
            }
        }
    }
    failures.extend(interpreted_failures(&[
        "pattern_lazy_used",
        "pattern_lazy_self",
        "signature_lazy_self",
    ]));
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn adr0137_i3_lazy_parameter_evaluated_once() {
    let r = row("pattern_lazy_used_twice");
    let (value, calls) = profile_calls(&r.src, "mark");
    assert_eq!(value, int(42));
    assert_eq!(calls, 1, "the `lazy` argument must be evaluated once");
    // The mSSA VM records no profile (`src/compiler/mssa.rs`), so only the
    // value is compared there.
    assert_eq!(vm_eval(&r.src).expect("vm"), int(42));
}

/// `emet build --no-opt --dump-mcore` of `strict_control`, recorded before
/// the change of ADR 0137.
const STRICT_CONTROL_MCORE: &str = "\
; mCore IR
fn k(_arg_0, _arg_1) [purity=TotalPure, pub=false] =
  Let { name: \"a\", value: Var(\"_arg_0\"), body: Let { name: \"b\", value: Var(\"_arg_1\"), body: Var(\"a\"), purity: TotalPure }, purity: TotalPure }
fn main() [purity=PartialPure, pub=true] =
  App { func: \"k\", args: [IntLit(5), IntLit(6)], is_tail: true }
";

#[test]
fn adr0137_i4_strict_calls_unchanged() {
    let r = row("strict_control");
    let dir = unique_dir("i4");
    let input = dir.join("main.emet");
    std::fs::write(&input, &r.src).expect("write source");
    let res = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("build")
        .arg(&input)
        .args(["--no-opt", "--dump-mcore", "-o"])
        .arg(dir.join("main.out"))
        .output()
        .expect("run emet build");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(res.status.success(), "{res:?}");
    assert_eq!(String::from_utf8_lossy(&res.stderr), STRICT_CONTROL_MCORE);
    assert!(interpreted_failures(&["strict_control"]).is_empty());
}

#[test]
fn adr0137_i5_cycle_check_matches_lazy_parameters() {
    // A `lazy T` in the signature of a `where` function does not defer the
    // argument at run time, so the check makes an edge from it.
    let flagged = row("where_signature_lazy_self");
    let diags = cycle_diags(&flagged.src);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].message(), "non-productive cycle: `y -> y`");
    // A parameter declared `lazy` by a pattern or a top-level signature
    // makes no edge.
    for name in ["pattern_lazy_self", "signature_lazy_self"] {
        let src = row(name).src;
        assert!(
            check_diags(&src).is_empty(),
            "{name}: {:?}",
            check_diags(&src)
        );
    }
    let where_pattern =
        "pub main :: Int\nmain = y\n  where {\n    h a (lazy b) = a\n    y = h 5 y\n  }\n";
    assert!(
        check_diags(where_pattern).is_empty(),
        "{:?}",
        check_diags(where_pattern)
    );
    assert_eq!(tree_eval(where_pattern).expect("tree"), int(5));
    assert_eq!(vm_eval(where_pattern).expect("vm"), int(5));
}

#[test]
fn adr0137_a1_backend_agreement() {
    let mut mismatches = Vec::new();
    for r in boundary_rows() {
        let interpreted = [
            (
                "tree",
                Some((outcome_of(tree_eval(&r.src), &r.expected), Duration::ZERO)),
            ),
            (
                "vm",
                Some((outcome_of(vm_eval(&r.src), &r.expected), Duration::ZERO)),
            ),
        ];
        for (backend, run) in interpreted.into_iter().chain(compiled_runs(r.name, &r.src)) {
            if let Some((got, elapsed)) = run
                && (got != r.expected || elapsed > LIMIT)
            {
                mismatches.push(format!(
                    "{} on {backend}: {got:?} after {elapsed:?}, expected {:?}",
                    r.name, r.expected
                ));
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "backends disagree:\n{}",
        mismatches.join("\n")
    );
}
