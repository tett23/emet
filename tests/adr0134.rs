//! Emet ADR 0134: an explicit `lazy` thunk stays where it is put, and a
//! top-level 0-arity binding is a CAF. The tree evaluator, the built-in mSSA
//! VM, the native backend, and wasm32-wasip1 agree on the boundary table.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emet::compiler::mcore::{CoreExpr, CycleMode, lower_module_to_mcore};
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::DiagnosticBag;
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;

/// Self-written `take`, `sum`, and an encoding of a list as one `Int`, so
/// that the native and wasm runs do not depend on the standard library.
const PRELUDE: &str = "\
tk :: Int -> List Int -> List Int
tk 0 _ = []
tk n [] = []
tk n (x : r) = x : tk (n - 1) r

sm :: List Int -> Int
sm [] = 0
sm (x : r) = x + sm r

enc :: List Int -> Int
enc [] = 0
enc (x : r) = (x + 1) + 37 * enc r

";

const LIMIT: Duration = Duration::from_secs(10);

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Int(i64),
    Code(&'static str),
    /// A native `brk` (SIGTRAP) or a wasm `unreachable` trap. mimoid detects
    /// a cyclic thunk at run time and stores its error code 3 before the
    /// trap, but the executable and the wasm command print no diagnostic,
    /// so `E04102` cannot be read from the run.
    Trap,
    Other(String),
}

struct Row {
    name: &'static str,
    decls: &'static str,
    expected: Outcome,
    /// The rows that A2 requires to finish within the limit.
    a2: bool,
}

fn enc(xs: &[i64]) -> i64 {
    xs.iter().rev().fold(0, |acc, x| (x + 1) + 37 * acc)
}

fn boundary_rows() -> Vec<Row> {
    vec![
        Row {
            name: "where_self_lazy_tail",
            decls: "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    xs = 1 : lazy xs\n  }\n",
            expected: Outcome::Int(enc(&[1, 1, 1])),
            a2: true,
        },
        Row {
            name: "top_level_self_lazy_tail",
            decls: "xs :: List Int\nxs = 1 : lazy xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n",
            expected: Outcome::Int(enc(&[1, 1, 1])),
            a2: true,
        },
        Row {
            name: "where_mutual_lazy_tails",
            decls: "pub main :: Int\nmain = enc (tk 4 xs)\n  where {\n    xs = 1 : lazy ys\n    ys = 2 : lazy xs\n  }\n",
            expected: Outcome::Int(enc(&[1, 2, 1, 2])),
            a2: true,
        },
        Row {
            name: "nats",
            decls: "nats :: Int -> List Int\nnats n = n : lazy (nats (n + 1))\n\npub main :: Int\nmain = enc (tk 3 (nats 0))\n",
            expected: Outcome::Int(enc(&[0, 1, 2])),
            a2: true,
        },
        Row {
            name: "fibs",
            decls: "\
add :: Int -> Int -> Int
add a b = a + b

tl :: List Int -> List Int
tl [] = []
tl (_ : r) = r

zipWithL :: (Int -> Int -> Int) -> List Int -> List Int -> List Int
zipWithL f (x : xs) (y : ys) = f x y : lazy (zipWithL f xs ys)
zipWithL _ _ _ = []

pub main :: Int
main = enc (tk 10 fibs)
  where {
    fibs = 0 : 1 : lazy (zipWithL add fibs (tl fibs))
  }
",
            expected: Outcome::Int(enc(&[0, 1, 1, 2, 3, 5, 8, 13, 21, 34])),
            a2: true,
        },
        Row {
            name: "head_of_lazy_boom",
            decls: "boom :: Int -> List Int\nboom n = boom (n + 1)\n\nhd :: List Int -> Int\nhd [] = 0\nhd (x : _) = x\n\npub main :: Int\nmain = hd (1 : lazy (boom 0))\n",
            expected: Outcome::Int(1),
            a2: true,
        },
        Row {
            name: "where_lazy_self",
            decls: "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    xs = lazy xs\n  }\n",
            expected: Outcome::Code("E04102"),
            a2: false,
        },
        Row {
            name: "where_strict_cons_self",
            // `xs = 1 : xs` is `E02126` before the run (Emet ADR 0135); the
            // reference through `mk` is left to the run.
            decls: "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    xs = 1 : mk 0\n    mk n = xs\n  }\n",
            expected: Outcome::Code("E04102"),
            a2: false,
        },
        Row {
            name: "where_lazy_binding_strict_cons_self",
            decls: "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    lazy xs = 1 : mk 0\n    mk n = xs\n  }\n",
            expected: Outcome::Code("E04102"),
            a2: false,
        },
        Row {
            name: "where_int_self",
            decls: "pub main :: Int\nmain = x\n  where {\n    x = g 1\n    g n = x + n\n  }\n",
            expected: Outcome::Code("E04102"),
            a2: false,
        },
        Row {
            name: "top_level_caf_referenced_twice",
            decls: "cnt :: Int -> Int\ncnt n = n * 2\n\nbig :: Int\nbig = cnt 21\n\npub main :: Int\nmain = big + big\n",
            expected: Outcome::Int(84),
            a2: false,
        },
        Row {
            name: "unused_lazy_argument",
            decls: "boom :: Int -> Int\nboom n = boom (n + 1)\n\nk :: Int -> Int -> Int\nk a b = a\n\npub main :: Int\nmain = k 7 (lazy (boom 0))\n",
            expected: Outcome::Int(7),
            a2: true,
        },
        Row {
            name: "lazy_tail_passed_to_function",
            decls: "boom :: Int -> List Int\nboom n = boom (n + 1)\n\nf :: List Int -> Int\nf [] = 0\nf (x : _) = x\n\npub main :: Int\nmain = f (1 : lazy (boom 0))\n",
            expected: Outcome::Int(1),
            a2: true,
        },
        Row {
            name: "no_lazy_control",
            decls: "pub main :: Int\nmain = sm (tk 3 [2, 3, 4, 5])\n",
            expected: Outcome::Int(9),
            a2: false,
        },
    ]
}

fn source(decls: &str) -> String {
    format!("{PRELUDE}{decls}")
}

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

fn ints(xs: &[i64]) -> Value {
    Value::List(xs.iter().copied().map(int).collect())
}

fn first_code(bag: &DiagnosticBag) -> String {
    bag.resolve()
        .first()
        .map(|d| d.code().to_string())
        .unwrap_or_default()
}

fn outcome_of(res: Result<Value, DiagnosticBag>, expected: &Outcome) -> Outcome {
    match res {
        Ok(Value::Int(n)) => n
            .to_string()
            .parse()
            .map_or_else(|_| Outcome::Other(n.to_string()), Outcome::Int),
        Ok(other) => Outcome::Other(format!("{other:?}")),
        Err(bag) => {
            let code = first_code(&bag);
            match expected {
                Outcome::Code(want) if code == *want => Outcome::Code(want),
                _ => Outcome::Other(format!("{code}: {:?}", bag.resolve())),
            }
        }
    }
}

fn tree_eval(src: &str, fn_name: &str) -> Result<Value, DiagnosticBag> {
    compile_and_eval("adr0134.emet", src, fn_name, vec![], &EvalConfig::default()).map(|r| r.value)
}

fn vm_eval(src: &str, fn_name: &str) -> Result<Value, DiagnosticBag> {
    compile_and_run_compiled(
        "adr0134.emet",
        src,
        fn_name,
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map(|r| r.value)
}

fn assert_tree(src: &str, fn_name: &str, expected: Value) {
    let got = tree_eval(src, fn_name)
        .unwrap_or_else(|bag| panic!("tree evaluator failed: {:?}", bag.resolve()));
    assert_eq!(got, expected, "tree evaluator, source:\n{src}");
}

fn assert_tree_code(src: &str, fn_name: &str, code: &str) {
    let bag = tree_eval(src, fn_name).expect_err("tree evaluator must fail");
    assert_eq!(first_code(&bag), code, "tree evaluator, source:\n{src}");
}

fn profile_calls(src: &str, fn_name: &str, counted: &str) -> (Value, u64) {
    let res = compile_and_eval(
        "adr0134.emet",
        src,
        fn_name,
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

#[test]
fn adr0134_i1_no_lazy_behaviour_unchanged() {
    let src = source("pub main :: Int\nmain = sm (tk 3 [2, 3, 4, 5])\n");
    assert_tree(&src, "main", int(9));
    assert_eq!(vm_eval(&src, "main").expect("vm"), int(9));

    // The direct cycles `xs = 1 : xs` and `x = x + 1` are `E02126` before the
    // run (Emet ADR 0135); these reach themselves through a function body.
    let cyclic = source(
        "pub main :: Int\nmain = enc (tk 3 xs)\n  where {\n    xs = 1 : mk 0\n    mk n = xs\n  }\n",
    );
    assert_tree_code(&cyclic, "main", "E04102");
    assert_eq!(
        first_code(&vm_eval(&cyclic, "main").expect_err("vm must fail")),
        "E04102"
    );

    let int_cycle =
        source("pub main :: Int\nmain = x\n  where {\n    x = g 1\n    g n = x + n\n  }\n");
    assert_tree_code(&int_cycle, "main", "E04102");
    assert_eq!(
        first_code(&vm_eval(&int_cycle, "main").expect_err("vm must fail")),
        "E04102"
    );

    // Forward references between `where` bindings keep working on the VM.
    let forward = source("pub main :: Int\nmain = a\n  where {\n    a = b + 1\n    b = 2\n  }\n");
    assert_tree(&forward, "main", int(3));
    assert_eq!(vm_eval(&forward, "main").expect("vm"), int(3));
}

#[test]
fn adr0134_i2_unforced_lazy_field() {
    let boom = "boom :: Int -> List Int\nboom n = boom (n + 1)\n\nbomb :: Int -> Int\nbomb n = bomb (n + 1)\n\n";
    let src = source(&format!(
        "{boom}\
hd :: List Int -> Int
hd [] = 0
hd (x : _) = x

k :: Int -> Int -> Int
k a b = a

fstOf :: (Int, Int) -> Int
fstOf (a, _) = a

isJust :: Maybe Int -> Int
isJust Nothing = 0
isJust (Just _) = 1

pub headOfLazy :: Int
headOfLazy = hd (1 : lazy (boom 0))

pub unusedArg :: Int
unusedArg = k 7 (lazy (bomb 0))

pub tupleField :: Int
tupleField = fstOf (5, lazy (bomb 0))

pub dataField :: Int
dataField = isJust (Just (lazy (bomb 0)))

pub listElement :: Int
listElement = hd [3, lazy (bomb 0)]
"
    ));
    assert_tree(&src, "headOfLazy", int(1));
    assert_tree(&src, "unusedArg", int(7));
    assert_tree(&src, "tupleField", int(5));
    assert_tree(&src, "dataField", int(1));
    assert_tree(&src, "listElement", int(3));
}

#[test]
fn adr0134_i3_lazy_thunk_memoized_once() {
    let src = source(
        "\
mark :: List Int -> List Int
mark xs = xs

pub main :: List Int
main = tk 6 ones
  where {
    ones = 1 : lazy (mark ones)
  }
",
    );
    let (value, calls) = profile_calls(&src, "main", "mark");
    assert_eq!(value, ints(&[1, 1, 1, 1, 1, 1]));
    assert_eq!(calls, 1, "the `lazy` tail of `ones` must be evaluated once");
}

#[test]
fn adr0134_i4_lazy_streams() {
    let src = source(
        "\
add :: Int -> Int -> Int
add a b = a + b

tl :: List Int -> List Int
tl [] = []
tl (_ : r) = r

nats :: Int -> List Int
nats n = n : lazy (nats (n + 1))

zipWithL :: (Int -> Int -> Int) -> List Int -> List Int -> List Int
zipWithL f (x : xs) (y : ys) = f x y : lazy (zipWithL f xs ys)
zipWithL _ _ _ = []

top :: List Int
top = 1 : lazy top

pub whereSelf :: List Int
whereSelf = tk 3 xs
  where {
    xs = 1 : lazy xs
  }

pub topSelf :: List Int
topSelf = tk 3 top

pub mutual :: List Int
mutual = tk 4 xs
  where {
    xs = 1 : lazy ys
    ys = 2 : lazy xs
  }

pub natsPrefix :: List Int
natsPrefix = tk 3 (nats 0)

pub fibsPrefix :: List Int
fibsPrefix = tk 10 fibs
  where {
    fibs = 0 : 1 : lazy (zipWithL add fibs (tl fibs))
  }

pub stdTake :: List Int
stdTake = take 3 (nats 5)
",
    );
    assert_tree(&src, "whereSelf", ints(&[1, 1, 1]));
    assert_tree(&src, "topSelf", ints(&[1, 1, 1]));
    assert_tree(&src, "mutual", ints(&[1, 2, 1, 2]));
    assert_tree(&src, "natsPrefix", ints(&[0, 1, 2]));
    assert_tree(&src, "fibsPrefix", ints(&[0, 1, 1, 2, 3, 5, 8, 13, 21, 34]));
    assert_tree(&src, "stdTake", ints(&[5, 6, 7]));
}

#[test]
fn adr0134_i4_mssa_cons_cell_holds_thunk_tail() {
    for row in boundary_rows() {
        if let Outcome::Int(_) = row.expected {
            let src = source(row.decls);
            let got = outcome_of(vm_eval(&src, "main"), &row.expected);
            assert_eq!(got, row.expected, "mSSA VM row `{}`", row.name);
        }
    }
    let src = source(
        "nats :: Int -> List Int\nnats n = n : lazy (nats (n + 1))\n\npub main :: List Int\nmain = tk 4 (nats 3)\n",
    );
    assert_eq!(vm_eval(&src, "main").expect("vm"), ints(&[3, 4, 5, 6]));
}

#[test]
fn adr0134_i2_mcore_lazy_not_forced_on_creation() {
    let src = source(
        "boom :: Int -> Int\nboom n = boom (n + 1)\n\nk :: Int -> Int -> Int\nk a b = a\n\npub main :: Int\nmain = k 7 (lazy (boom 0))\n",
    );
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0134.emet", &src, &mut bag).expect("parse");
    let core = lower_module_to_mcore(&module).expect("lower to mCore");
    let main = core
        .funcs
        .iter()
        .find(|f| f.name == "main")
        .expect("main is lowered");
    fn find_lazy(expr: &CoreExpr) -> Option<(&CycleMode, &CoreExpr)> {
        match expr {
            CoreExpr::LetThunk {
                cycle_mode, body, ..
            } => Some((cycle_mode, body.as_ref())),
            CoreExpr::App { args, .. } => args.iter().find_map(find_lazy),
            _ => None,
        }
    }
    let (mode, body) = find_lazy(&main.body).expect("`lazy` lowers to a thunk binding");
    assert_eq!(*mode, CycleMode::Blackhole);
    assert!(
        matches!(body, CoreExpr::Var(_)),
        "the thunk is the value, not forced on creation: {body:?}"
    );
    assert_eq!(vm_eval(&src, "main").expect("vm"), int(7));
}

#[test]
fn adr0134_i5_non_productive_cycles_are_e04102() {
    for row in boundary_rows() {
        if let Outcome::Code(code) = row.expected {
            let src = source(row.decls);
            assert_tree_code(&src, "main", code);
            assert_eq!(
                first_code(&vm_eval(&src, "main").expect_err("vm must fail")),
                code,
                "mSSA VM row `{}`",
                row.name
            );
        }
    }
    for top in [
        // Through a function body, which the check of Emet ADR 0135 leaves
        // to the run.
        "mk :: Int -> List Int\nmk n = xs\n\nxs :: List Int\nxs = 1 : mk 0\n\npub main :: Int\nmain = enc (tk 3 xs)\n",
        "xs :: List Int\nxs = lazy xs\n\npub main :: Int\nmain = enc (tk 3 xs)\n",
        "g :: Int -> Int\ng n = x + n\n\nx :: Int\nx = g 1\n\npub main :: Int\nmain = x\n",
    ] {
        let src = source(top);
        assert_tree_code(&src, "main", "E04102");
        assert_eq!(
            first_code(&vm_eval(&src, "main").expect_err("vm must fail")),
            "E04102",
            "mSSA VM, source:\n{src}"
        );
    }
}

#[test]
fn adr0134_i6_top_level_caf_evaluated_once() {
    let src = source(
        "cnt :: Int -> Int\ncnt n = n * 2\n\nbig :: Int\nbig = cnt 21\n\npub main :: Int\nmain = big + big\n",
    );
    let (value, calls) = profile_calls(&src, "main", "cnt");
    assert_eq!(value, int(84));
    assert_eq!(calls, 1, "a top-level 0-arity binding is evaluated once");
    assert_eq!(vm_eval(&src, "main").expect("vm"), int(84));
}

#[test]
fn adr0134_i7_lazy_tail_survives_function_call() {
    let src = source(
        "\
boom :: Int -> List Int
boom n = boom (n + 1)

f :: List Int -> Int
f [] = 0
f (x : _) = x

pass :: List Int -> List Int
pass xs = xs

second :: List Int -> List Int
second (_ : r) = r
second [] = []

pub direct :: Int
direct = f (1 : lazy (boom 0))

pub throughFunctions :: Int
throughFunctions = f (pass (second (0 : 1 : lazy (boom 0))))

pub equalLazy :: Bool
equalLazy = (1 : lazy [2, 3]) == [1, 2, 3]

pub lengthLazy :: Int
lengthLazy = length (1 : lazy [2, 3])
",
    );
    assert_tree(&src, "direct", int(1));
    assert_tree(&src, "throughFunctions", int(1));
    assert_eq!(vm_eval(&src, "direct").expect("vm"), int(1));
    assert_eq!(vm_eval(&src, "throughFunctions").expect("vm"), int(1));
    // Comparing and measuring demand the `lazy` rest.
    assert_tree(&src, "equalLazy", Value::Bool(true));
    assert_tree(&src, "lengthLazy", int(3));
    assert_eq!(vm_eval(&src, "equalLazy").expect("vm"), Value::Bool(true));
    assert_eq!(vm_eval(&src, "lengthLazy").expect("vm"), int(3));
}

fn unique_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("emet_adr0134_{label}_{}_{seq}", std::process::id()));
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

/// Runs a command with the time limit of A2.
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
    if stderr.contains("E04102") || stdout.contains("E04102") {
        return (Outcome::Code("E04102"), elapsed);
    }
    if stderr.contains("wasm trap: wasm `unreachable`") || killed_by_sigtrap(&out.status) {
        return (Outcome::Trap, elapsed);
    }
    (
        Outcome::Other(format!(
            "status {:?}, stdout: {stdout}, stderr: {stderr}",
            out.status.code()
        )),
        elapsed,
    )
}

#[cfg(unix)]
fn killed_by_sigtrap(status: &std::process::ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt;
    status.signal() == Some(5)
}

#[cfg(not(unix))]
fn killed_by_sigtrap(_status: &std::process::ExitStatus) -> bool {
    false
}

/// The outcome a compiled run must have. A cycle is detected at run time,
/// but the compiled program reports it only as a trap (see `Outcome::Trap`).
fn compiled_expectation(expected: &Outcome) -> Outcome {
    match expected {
        Outcome::Code("E04102") => Outcome::Trap,
        other => other.clone(),
    }
}

struct CompiledRuns {
    native: Option<(Outcome, Duration)>,
    wasm: Option<(Outcome, Duration)>,
}

fn compiled_runs(row: &Row) -> CompiledRuns {
    let src = source(row.decls);
    let dir = unique_dir(row.name);
    let native = host_target().map(|target| {
        compiled_outcome(build(&dir, &src, "exe", target, "main.bin"), |exe| {
            Command::new(exe)
        })
    });
    let wasm = wasmtime().map(|bin| {
        compiled_outcome(
            build(&dir, &src, "wasm", "wasm32-wasip1", "main.wasm"),
            |wasm| {
                let mut cmd = Command::new(&bin);
                cmd.arg("run").arg(wasm);
                cmd
            },
        )
    });
    let _ = std::fs::remove_dir_all(&dir);
    CompiledRuns { native, wasm }
}

#[test]
fn adr0134_a1_backend_agreement() {
    let mut mismatches = Vec::new();
    for row in boundary_rows() {
        let src = source(row.decls);
        let tree = outcome_of(tree_eval(&src, "main"), &row.expected);
        let vm = outcome_of(vm_eval(&src, "main"), &row.expected);
        let compiled = compiled_runs(&row);
        let native = compiled.native.map(|(o, _)| o);
        let wasm = compiled.wasm.map(|(o, _)| o);
        let compiled_expected = compiled_expectation(&row.expected);
        let all = [
            ("tree", Some(tree), &row.expected),
            ("vm", Some(vm), &row.expected),
            ("native", native, &compiled_expected),
            ("wasm", wasm, &compiled_expected),
        ];
        for (backend, got, expected) in all {
            if let Some(got) = got
                && got != *expected
            {
                mismatches.push(format!(
                    "{} on {backend}: {got:?}, expected {expected:?}",
                    row.name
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

#[test]
fn adr0134_a2_terminates_within_limit() {
    let mut failures = Vec::new();
    for row in boundary_rows().into_iter().filter(|r| r.a2) {
        let compiled = compiled_runs(&row);
        for (backend, run) in [("native", compiled.native), ("wasm", compiled.wasm)] {
            if let Some((got, elapsed)) = run
                && (got != row.expected || elapsed > LIMIT)
            {
                failures.push(format!(
                    "{} on {backend}: {got:?} after {elapsed:?}",
                    row.name
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "rows not finished within {LIMIT:?}:\n{}",
        failures.join("\n")
    );
}
