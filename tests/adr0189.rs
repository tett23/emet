//! Emet ADR 0189: compiled code evaluates a 0-arity `where` binding when it is requested, at
//! most once, and not at all when it is not requested.

#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::path::PathBuf;
use std::process::Command;

use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::DiagnosticBag;
use emet::eval::{EvalConfig, Value, compile_and_eval};
use wasmtime::wasmtime;

const FILE: &str = "adr0189.emet";

const PRELUDE: &str = "\
data Box = Box Int Int

k :: Int -> Int -> Int
k a b = a

hd :: List Int -> Int
hd [] = 0
hd (x : r) = x

tup :: (Int, Int) -> Int
tup (a, _) = a

bx :: Box -> Int
bx (Box a _) = a

mb :: Maybe Int -> Int
mb Nothing = 0
mb (Just _) = 7

ap :: (Int -> Int) -> Int
ap h = h 1

";

/// The functions of `x` that do not request the failing binding `n` when `x` is 1, with their
/// values. `m` mentions `n`.
const UNREQUESTED: [(&str, i64); 13] = [
    ("x + 6", 7),
    ("x > 0 ? 7 : n", 7),
    ("x > 5 ? n : (x > 0 ? 7 : n * 2)", 7),
    ("x > 5 ? m : (x > 0 ? 7 : n * m)", 7),
    ("(x > 0 || n > 0) ? 7 : 8", 7),
    ("1 + (x > 0 ? 7 : n) + (x > 0 ? 0 : n)", 8),
    ("case x of { 5 -> n; 6 -> n + 1; _ -> 7 }", 7),
    ("k 7 (lazy n)", 7),
    ("hd [7, lazy n]", 7),
    ("mb (Just (lazy n))", 7),
    ("later 7", 7),
    ("ap (\\y -> y > 0 ? 7 : n)", 7),
    // A binding too large to be in two branches.
    ("x > 5 ? big : (x > 0 ? 7 : big * 2)", 7),
];

/// A program whose `main` is the sum of all `UNREQUESTED`, where `fail` is an `Int` that fails.
/// The binding `c` requests itself, so that the group has a cycle.
fn unrequested(fail: &str, extra: &str) -> String {
    let guards = format!(
        "g :: Int -> Int
g x
  | x > 5 = n
  | x > 0 = 7
  | otherwise = n * n
  where {{ n = {fail} }}

cyclic :: Int -> Int
cyclic x = x > 5 ? c + n : (x > 0 ? 7 : n * 2)
  where {{
    c = cyclic 0 > 3 ? c : 2
    n = {fail}
  }}

marked :: Int -> Int
marked x = x > 0 ? 7 : n * (n + 1)
  where {{ lazy n = {fail} }}

"
    );
    let big = vec!["n"; 30].join(" + ");
    let others = |body: &str| -> String {
        [
            ("m", "    m = n + 1\n".to_string()),
            ("big", format!("    big = {big}\n")),
            (
                "later",
                "    later :: Int -> Int\n    later y = y > 0 ? y : n\n".to_string(),
            ),
        ]
        .into_iter()
        .filter(|(name, _)| {
            body.split(|c: char| !c.is_alphanumeric())
                .any(|w| w == *name)
        })
        .map(|(_, binding)| binding)
        .collect()
    };
    let fns: String = (0..)
        .zip(UNREQUESTED)
        .map(|(i, (body, _))| {
            format!(
                "f{i} :: Int -> Int\nf{i} x = {body}\n  where {{\n    n = {fail}\n{}  }}\n\n",
                others(body)
            )
        })
        .collect();
    let calls: Vec<String> = (0..UNREQUESTED.len()).map(|i| format!("f{i} 1")).collect();
    format!(
        "{PRELUDE}{extra}{guards}{fns}pub main :: Int\nmain = g 1 + cyclic 1 + marked 1 + {}\n",
        calls.join(" + ")
    )
}

fn unrequested_sum() -> i64 {
    21 + UNREQUESTED.iter().map(|(_, value)| value).sum::<i64>()
}

const RAT: &str = "rat :: Rat -> Int\nrat x = x > 0 ? 1 : 0\n\n";

/// A program that requests the failing binding `n` in `expr`.
fn requested(expr: &str) -> String {
    format!("{PRELUDE}pub main :: Int\nmain = {expr}\n  where {{ n = div 1 0 }}\n")
}

const SRC: &str = "\
effect Src {
  get :: Int -> Int
}

";

/// `1` and the value of `f 1`, where the handler gives 3 and does not resume.
fn without_resume(body: &str) -> String {
    format!(
        "{SRC}f :: Int -> <Src> Int
f x = {body}
  where {{ n = perform Src.get 1 }}

pub main :: Int
main = handle f 1 with {{
  Src.get a -> 3
}}
"
    )
}

/// The sum of the values of `bodies`, in which each request of `n` is counted as 100.
fn counted(bodies: &[&str]) -> String {
    let fns: String = (0..)
        .zip(bodies)
        .map(|(i, body)| {
            format!(
                "f{i} :: Int -> <Src> Int
f{i} x = {body}
  where {{ n = perform Src.get 1 }}

run{i} :: Int -> Int
run{i} x = handle f{i} x with {{
  Src.get a -> 100 + resume 5
}}

"
            )
        })
        .collect();
    let calls: Vec<String> = (0..bodies.len()).map(|i| format!("run{i} 1")).collect();
    format!("{SRC}{fns}pub main :: Int\nmain = {}\n", calls.join(" + "))
}

fn code(bag: &DiagnosticBag) -> String {
    bag.resolve()
        .first()
        .map_or_else(String::new, |d| d.code().to_string())
}

fn shown(result: Result<Value, DiagnosticBag>) -> String {
    match result {
        Ok(Value::Int(n)) => n.to_string(),
        Ok(other) => format!("{other:?}"),
        Err(bag) => code(&bag),
    }
}

fn tree(src: &str) -> String {
    shown(compile_and_eval(FILE, src, "main", vec![], &EvalConfig::default()).map(|r| r.value))
}

fn vm(src: &str) -> String {
    shown(
        compile_and_run_compiled(
            FILE,
            src,
            "main",
            vec![],
            &EvalConfig::default(),
            &BuildConfig::default(),
        )
        .map(|r| r.value),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Build {
    Native,
    NativeNoOpt,
    Wasm,
}

const BUILDS: [Build; 3] = [Build::Native, Build::NativeNoOpt, Build::Wasm];

/// The output of the compiled program, or the words of its failure, or `None` on a host that
/// has no native target.
fn compiled(label: &str, src: &str, build: Build) -> Option<String> {
    let host = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        _ => None,
    };
    let (emit, target) = match build {
        Build::Wasm => ("wasm", "wasm32-wasip1"),
        Build::Native | Build::NativeNoOpt => ("exe", host?),
    };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("adr0189-{label}-{build:?}"));
    std::fs::create_dir_all(&dir).expect("create the directory");
    let input = dir.join("main.emet");
    std::fs::write(&input, src).expect("write the source");
    let artifact = dir.join(format!("main.{emit}"));
    let mut emet = Command::new(env!("CARGO_BIN_EXE_emet"));
    emet.arg("build")
        .arg(&input)
        .args(["--emit", emit, "--target", target, "-o"])
        .arg(&artifact);
    if build == Build::NativeNoOpt {
        emet.arg("--no-opt");
    }
    let built = emet.output().expect("run emet build");
    assert!(
        built.status.success(),
        "{build:?}: {}\n{src}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut run = if build == Build::Wasm {
        let mut run = Command::new(wasmtime());
        run.arg(&artifact);
        run
    } else {
        Command::new(&artifact)
    };
    let out = run.output().expect("run the program");
    let err = String::from_utf8_lossy(&out.stderr);
    Some(if out.status.success() {
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    } else if err.contains("division by zero") {
        "E04103".to_string()
    } else if err.contains("E04102") {
        "E04102".to_string()
    } else {
        err.into_owned()
    })
}

fn assert_all(label: &str, src: &str, expected: &str) {
    assert_builds(label, src, expected, &BUILDS);
}

fn assert_builds(label: &str, src: &str, expected: &str, builds: &[Build]) {
    assert_eq!(tree(src), expected, "tree: {src}");
    for &build in builds {
        if let Some(got) = compiled(label, src, build) {
            assert_eq!(got, expected, "{build:?}: {src}");
        }
    }
}

#[test]
fn adr0189_i1_i5_unused_binding_is_not_evaluated() {
    let expected = unrequested_sum().to_string();
    assert_all("unused", &unrequested("div 1 0", ""), &expected);
    assert_eq!(vm(&unrequested("rat (1 / 0)", RAT)), expected, "VM");
}

#[test]
fn adr0189_i2_binding_is_evaluated_once() {
    // 110 + 110 + 125.
    let src = counted(&[
        "n + n",
        "(x > 0 ? n : 1) + (x > 0 ? n : 2)",
        "x > 5 ? n : (x > 0 ? n * n : 2)",
    ]);
    assert_all("once", &src, "345");
}

#[test]
fn adr0189_i3_failure_comes_at_the_first_use() {
    let cyclic_argument = "\
f :: Int -> Int
f x = x + n
  where { n = div 1 0 }

pub main :: Int
main = f (lazy c)
  where { c = pos 1 ? c : 2 }

pos :: Int -> Bool
pos k = k > 0
";
    assert_eq!(tree(cyclic_argument), "E04102");
    for build in [Build::Native, Build::NativeNoOpt] {
        if let Some(got) = compiled("first", cyclic_argument, build) {
            assert_eq!(got, "E04102", "{build:?}");
        }
    }
}

#[test]
fn adr0189_i5_binding_in_a_field_or_an_argument_is_requested() {
    for (i, expr) in [
        "k 7 n",
        "hd [7, n]",
        "hd (7 : n : [])",
        "tup (7, n)",
        "bx (Box 7 n)",
        "mb (Just n)",
    ]
    .into_iter()
    .enumerate()
    {
        // wasm32 has the same mCore, so one row is enough there.
        let builds = if i == 0 { &BUILDS[..] } else { &BUILDS[..2] };
        assert_builds(&format!("field{i}"), &requested(expr), "E04103", builds);
    }
}

#[test]
fn adr0189_i4_effectful_binding_in_an_untaken_branch_is_not_performed() {
    assert_all(
        "branch",
        &without_resume("x > 5 ? n : (x > 0 ? 7 : n * 2)"),
        "7",
    );
}

/// The rows of ADR 0189 that the changes of mimoid named there make right.
#[test]
#[ignore = "waits for the changes of mimoid that ADR 0189 names"]
fn adr0189_i4_effectful_binding_is_performed_at_the_first_use() {
    assert_all(
        "twice",
        &without_resume("1 + (x > 0 ? 7 : n) + (x > 0 ? 0 : n)"),
        "8",
    );
    let inner_handler = format!(
        "{SRC}h :: Int -> <Src> Int
h x = handle (n + 1) with {{ Src.get a -> resume 50 }}
  where {{ n = perform Src.get 1 }}

f :: Int -> Int
f x = handle (1 + h x) with {{ Src.get a -> resume 5 }}

pub main :: Int
main = f 1
"
    );
    assert_all("inner", &inner_handler, "52");
    assert_all("choice", &requested("k 7 (1 > 0 ? n : 0)"), "E04103");
}
