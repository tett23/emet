//! Emet ADR 0144: `Int` and `Nat` are exact integers, and the arithmetic of a fixed-width
//! integer stops when the result leaves the range of its type.

#[cfg(feature = "haskell-import")]
mod haskell_project;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use emet::check::check_module;
use emet::compiler::{BuildConfig, TargetTriple, compile_and_run_compiled, run_build_cli};
use emet::diagnostic::{DiagnosticBag, SourceMap, format_human};
use emet::embed::{
    EmbedCompileOptions, EmbedEmitKind, EmbedEngine, HostDispatchMode, HostEffectOpSpec,
    HostEffectSpec, HostModuleSpec, LoadedProgram, MeteringMode, ResourceLimits, TrapMode,
};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::{BigInt, Unmetered};
use emet::syntax::parse_module;
use wasmtime::wasmtime;

const FILE: &str = "adr0144.emet";

const IMPORTS: &str = "\
import std::Int
import std::Word
import std::Bits
import std::List

";

/// What a program does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// `main` has this value, as `show` writes it.
    Value(String),
    /// The program stops with this diagnostic.
    Stops(String),
}

fn value(text: &str) -> Outcome {
    Outcome::Value(text.to_owned())
}

fn stops(code: &str) -> Outcome {
    Outcome::Stops(code.to_owned())
}

fn overflow() -> Outcome {
    stops("E04109")
}

/// A program with the declarations `decls` and `main :: ty`, `main = expr`.
fn program(decls: &str, ty: &str, expr: &str) -> String {
    format!("{IMPORTS}{decls}\npub main :: {ty}\nmain = {expr}\n")
}

fn render(bag: &DiagnosticBag, src: &str) -> String {
    format_human(&bag.resolve(), &SourceMap::new().with(FILE, src), false)
}

fn check_source(file: &str, src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(file, src, &mut bag) {
        check_module(file, src, &module, &mut bag);
    }
    bag
}

fn show(value: &Value) -> String {
    match value {
        Value::Nat(n) => n.to_string(),
        Value::Int(n) => n.to_string(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
        Value::List(xs) => {
            let xs: Vec<_> = xs.iter().map(show).collect();
            format!("[{}]", xs.join(", "))
        }
        Value::Tuple(xs) => {
            let xs: Vec<_> = xs.iter().map(show).collect();
            format!("({})", xs.join(", "))
        }
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

/// The codes of the errors of `bag`.
fn error_codes(bag: &DiagnosticBag) -> Vec<String> {
    bag.resolve()
        .iter()
        .filter(|d| d.severity() == emet::diagnostic::Severity::Error)
        .map(|d| d.code().to_string())
        .collect()
}

fn tree(src: &str) -> Outcome {
    let checked = check_source(FILE, src);
    assert!(
        !checked.has_errors(false),
        "`emet check` rejects a program:\n{}\n{src}",
        render(&checked, src)
    );
    match compile_and_eval(FILE, src, "main", vec![], &EvalConfig::default()) {
        Ok(run) => Outcome::Value(show(&run.value)),
        Err(bag) => Outcome::Stops(error_codes(&bag).join(" ")),
    }
}

/// The mSSA VM.
fn vm(src: &str) -> Outcome {
    vm_call(src, "main", vec![])
}

fn vm_call(src: &str, function: &str, args: Vec<Value>) -> Outcome {
    let config = EvalConfig::default();
    let build = BuildConfig::default();
    match compile_and_run_compiled(FILE, src, function, args, &config, &build) {
        Ok(run) => Outcome::Value(show(&run.value)),
        Err(bag) => Outcome::Stops(error_codes(&bag).join(" ")),
    }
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

/// Builds `src` in `dir` for `target`, as `emet build` does. The codes of the errors when the
/// build fails. It runs in this process, because each new process takes seconds to check the
/// standard library.
fn build(dir: &Path, src: &str, emit: &str, target: &str) -> Result<PathBuf, String> {
    let input = dir.join("main.emet");
    std::fs::write(&input, src).expect("write source");
    let artifact = dir.join("main.out");
    let path = |path: &Path| path.to_str().expect("a UTF-8 path").to_owned();
    let args = [
        path(&input),
        "--emit".to_owned(),
        emit.to_owned(),
        "--target".to_owned(),
        target.to_owned(),
        "-o".to_owned(),
        path(&artifact),
    ];
    let mut stderr = Vec::new();
    if run_build_cli(&args, &mut Vec::new(), &mut stderr) == 0 {
        return Ok(artifact);
    }
    let stderr = String::from_utf8_lossy(&stderr);
    let codes: Vec<&str> = stderr
        .split("error[")
        .skip(1)
        .filter_map(|rest| rest.split(']').next())
        .collect();
    Err(if codes.is_empty() {
        stderr.into_owned()
    } else {
        codes.join(" ")
    })
}

/// Runs `command`. On Linux a program that this process has just written is busy while a child
/// that another test forked still has the file open.
fn output(command: &mut Command) -> Output {
    for _ in 0..500 {
        match command.output() {
            Err(e) if e.kind() == ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(10));
            }
            output => return output.expect("run the program"),
        }
    }
    panic!("the program stays busy: {command:?}");
}

/// The runtime error `code` of a compiled program, as the code of the evaluator.
fn runtime_error(code: &str) -> Outcome {
    stops(match code {
        "6" => "E04104",
        "10" => "E04103",
        "12" => "E04109",
        other => return Outcome::Stops(format!("runtime error {other}")),
    })
}

/// What an executable does.
fn run(command: &mut Command) -> Outcome {
    let output = output(command);
    let stdout = String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned();
    if output.status.success() {
        return Outcome::Value(stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let error = stderr
        .split("mimoid: runtime error ")
        .nth(1)
        .and_then(|rest| rest.split(':').next());
    match (error, output.status.code()) {
        (Some(error), Some(70)) if stdout.is_empty() => runtime_error(error),
        (_, code) => Outcome::Stops(format!("exit {code:?}, stdout {stdout:?}, stderr {stderr}")),
    }
}

/// Calls `action` with a new directory, and removes the directory.
fn in_directory<T>(action: impl FnOnce(&Path) -> T) -> T {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("emet_adr0144_{}_{next}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create a directory");
    let result = action(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// The native program, or the wasm program. `None` when the host has no native target.
fn compiled(src: &str, is_wasm: bool) -> Option<Outcome> {
    let (emit, target) = if is_wasm {
        ("wasm", "wasm32-wasip1")
    } else {
        ("exe", host_target()?)
    };
    Some(in_directory(|dir| match build(dir, src, emit, target) {
        Ok(artifact) if is_wasm => run(Command::new(wasmtime()).arg("run").arg(artifact)),
        Ok(artifact) => run(&mut Command::new(artifact)),
        Err(codes) => Outcome::Stops(codes),
    }))
}

/// The functions that only the evaluator calculates.
const ONLY_EVALUATOR: [&str; 14] = [
    "gcd", "lcm", "quotRem", "divMod", "succ", "pred", "toEnum", "enumFrom", "abs", "negate",
    "subtract", "setBit", "clearBit", "testBit",
];

/// The functions that the mSSA VM does not calculate.
const NOT_IN_VM: [&str; 5] = ["Bits.", "div ", "mod ", "quot ", "rem "];

/// Runs `main = expr` with each declaration, type, and expression, and compares the results
/// of all ways to run it.
fn assert_rows(rows: &[(&str, &str, &str, Outcome)]) {
    let wrong: Vec<String> = rows
        .iter()
        .flat_map(|(decls, ty, expr, expected)| {
            let src = program(decls, ty, expr);
            let has = |names: &[&str]| {
                names
                    .iter()
                    .any(|name| expr.contains(name) || decls.contains(name))
            };
            let mut runs = vec![("evaluator", tree(&src), expected.clone())];
            // A native program does not show the values in a list or in a tuple.
            let is_shown = !ty.starts_with(['(', 'L']);
            if is_shown && !has(&ONLY_EVALUATOR) && !has(&["minBound", "maxBound"]) {
                if !has(&NOT_IN_VM) {
                    runs.push(("mSSA VM", vm(&src), expected.clone()));
                }
                // A negative exponent has the runtime error of a value that is too large.
                let expected = match expected {
                    Outcome::Stops(code) if code == "E02101" => stops("E04104"),
                    Outcome::Value(value) if value == "True" => self::value("1"),
                    Outcome::Value(value) if value == "False" => self::value("0"),
                    expected => expected.clone(),
                };
                for (name, is_wasm) in [("native", false), ("wasm", true)] {
                    if let Some(actual) = compiled(&src, is_wasm) {
                        runs.push((name, actual, expected.clone()));
                    }
                }
            }
            runs.into_iter()
                .filter(|(_, actual, expected)| actual != expected)
                .map(|(name, actual, expected)| {
                    format!(
                        "{name}: {expr} :: {ty}: expected {expected:?}, got {actual:?}\n{decls}"
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A function `f` with the signature and the equation given.
fn function(signature: &str, equation: &str) -> String {
    format!("f :: {signature}\nf {equation}\n")
}

fn assert_check(decls: &str, ty: &str, expr: &str, expected: &[&str]) {
    let src = program(decls, ty, expr);
    let bag = check_source(FILE, &src);
    assert_eq!(error_codes(&bag), expected, "{}\n{src}", render(&bag, &src));
}

#[test]
fn adr0144_i8_rat_and_unresolved_operands_are_rejected() {
    let int64 = function("Int64 -> Int64 -> Int64", "x y = x / y");
    assert_check(&int64, "Int64", "f 7 2", &["E02101"]);
    let mixed = function("Int8 -> Int8", "x = x / 2");
    assert_check(&mixed, "Int8", "f 7", &["E02101"]);
    let open = function("a -> a -> a", "x y = x / y");
    let src = program(&open, "Int8", "f (Int.toInt8 7) (Int.toInt8 2)");
    assert_eq!(tree(&src), stops("E02101"));
    assert_eq!(vm(&src), stops("E02101"));
}

#[test]
fn adr0144_i9_fixed_width_values_stay_in_range() {
    let nat = function("Nat -> Int8", "n = n");
    let inc = function("Int64 -> Int64", "x = x + 1");
    let guarded = function("Nat -> Word8", "n\n  | n > 5 = n\n  | otherwise = 0");
    let case = function("Nat -> Word8", "n = case n of { 0 -> 1; m -> m }");
    let pair = function("Nat -> (Int8, Bool)", "n = (n, True)");
    let maybe = function("Nat -> Maybe Int8", "n = Just n");
    let cons = function("Nat -> List Int8 -> List Int8", "n xs = n : xs");
    let concat = function("Nat -> List Int8 -> List Int8", "n xs = xs ++ [n]");
    let lambda = function("Nat -> Int -> Int8", "n = \\_ -> n");
    let data = format!(
        "data Box a = Box a\nopen :: Box a -> a\nopen (Box a) = a\n{}",
        function("Nat -> Box Int8", "n = Box n")
    );
    assert_rows(&[
        (&nat, "Int8", "f 127", value("127")),
        (&nat, "Int8", "f 300", overflow()),
        (&inc, "Int64", "f 41", value("42")),
        (&inc, "Int64", "f 9223372036854775807", overflow()),
        (&guarded, "Word8", "f 6", value("6")),
        (&guarded, "Word8", "f 256", overflow()),
        (&case, "Word8", "f 256", overflow()),
        (&pair, "(Int8, Bool)", "f 127", value("(127, True)")),
        (&pair, "(Int8, Bool)", "f 128", overflow()),
        (&maybe, "Bool", "f 128 == Nothing", overflow()),
        (&cons, "List Int8", "f 1 [2]", value("[1, 2]")),
        (&cons, "List Int8", "f 128 [2]", overflow()),
        (&concat, "List Int8", "f 1 [2]", value("[2, 1]")),
        (&concat, "List Int8", "f 128 [2]", overflow()),
        (&lambda, "Int8", "f 7 0", value("7")),
        (&lambda, "Int8", "f 128 0", overflow()),
        (&data, "Int8", "open (f 128)", overflow()),
        (
            "",
            "List Int8",
            "List.replicate 3 (Int.toInt8 1)",
            value("[1, 1, 1]"),
        ),
    ]);
    // The host passes the arguments.
    let src = program(
        &function("Int8 -> List Word8 -> Int8", "x _ = x"),
        "Int8",
        "0",
    );
    let nat = |n: i64| Value::Int(BigInt::from_i64(n));
    for (x, word, expected) in [
        (127, 255, value("127")),
        (128, 0, overflow()),
        (0, 256, overflow()),
    ] {
        let args = vec![nat(x), Value::List(vec![nat(word)])];
        let run = compile_and_eval(FILE, &src, "f", args, &EvalConfig::default());
        let actual = match run {
            Ok(run) => Outcome::Value(show(&run.value)),
            Err(bag) => Outcome::Stops(error_codes(&bag).join(" ")),
        };
        assert_eq!(actual, expected, "f {x} [{word}]");
    }
    let list = function("List Nat -> List Int8", "xs = xs");
    assert_check(&list, "List Int8", "f [1]", &["E02101"]);
    assert_check("", "List Int8", "List.replicate 3 1", &["E02101"]);
}

#[test]
fn adr0144_i10_evaluator_division() {
    let big = "2 ** 4095";
    let max = "(2 ** 4095 - 1) + 2 ** 4095";
    let pair = |f: &str| format!("Integral.{f}");
    let two = "f :: Int -> Int -> (Int, Int)\n";
    let quot_rem = format!("{two}f a b = {} a b\n", pair("quotRem"));
    let div_mod = format!("{two}f a b = {} a b\n", pair("divMod"));
    assert_rows(&[
        ("", "Int", "div (2 ** 64) 3", value("6148914691236517205")),
        ("", "Int", "mod (0 - 2 ** 64) 3", value("2")),
        (
            "",
            "Int",
            "gcd (2 ** 100) (2 ** 70)",
            value("1180591620717411303424"),
        ),
        (
            "",
            "Bool",
            "lcm (2 ** 100) (2 ** 70) == 2 ** 100",
            value("True"),
        ),
        ("", "Int", "lcm 0 5", value("0")),
        (
            "",
            "Bool",
            &format!("div ({big}) 1 == {big}"),
            value("True"),
        ),
        (
            "",
            "Bool",
            &format!("div ({max}) 7 * 7 + mod ({max}) 7 == {max}"),
            value("True"),
        ),
        (&quot_rem, "(Int, Int)", "f (0 - 7) 3", value("(-2, -1)")),
        (&div_mod, "(Int, Int)", "f (0 - 7) 3", value("(-3, 2)")),
        (&div_mod, "(Int, Int)", "f (0 - 7) (0 - 3)", value("(3, 2)")),
        (&div_mod, "(Int, Int)", "f 7 (0 - 3)", value("(-2, 1)")),
        (&div_mod, "(Int, Int)", "f 7 0", stops("E04103")),
        (
            "",
            "Int",
            "div (0 - 9223372036854775808) (0 - 1)",
            value("9223372036854775808"),
        ),
    ]);
}

#[test]
fn adr0144_i11_fixed_width_overflow_stops() {
    let binary =
        |ty: &str, op: &str| function(&format!("{ty} -> {ty} -> {ty}"), &format!("x y = {op}"));
    let unary = |ty: &str, op: &str| function(&format!("{ty} -> {ty}"), &format!("x = {op}"));
    let row = |decls: String, ty: &str, expr: &str, expected: Outcome| {
        (decls, ty.to_owned(), expr.to_owned(), expected)
    };
    let add = "x + y";
    let sub = "x - y";
    let mul = "x * y";
    let rows = [
        row(binary("Int8", add), "Int8", "f 126 1", value("127")),
        row(binary("Int8", add), "Int8", "f 127 1", overflow()),
        row(binary("Word8", sub), "Word8", "f 1 1", value("0")),
        row(binary("Word8", sub), "Word8", "f 0 1", overflow()),
        row(
            binary("Word64", add),
            "Word64",
            "f 18446744073709551614 1",
            value("18446744073709551615"),
        ),
        row(
            binary("Word64", add),
            "Word64",
            "f 18446744073709551615 1",
            overflow(),
        ),
        row(
            binary("Word", add),
            "Word",
            "f 18446744073709551615 1",
            overflow(),
        ),
        row(
            binary("Word32", mul),
            "Word32",
            "f 4294967295 4294967295",
            overflow(),
        ),
        row(
            binary("Word64", mul),
            "Word64",
            "f 4294967296 4294967296",
            overflow(),
        ),
        row(
            binary("Int64", mul),
            "Int64",
            "f 3037000499 3037000499",
            value("9223372030926249001"),
        ),
        row(
            binary("Int64", mul),
            "Int64",
            "f 3037000500 3037000500",
            overflow(),
        ),
        row(
            unary("Int64", "x - 1"),
            "Int64",
            "f (-9223372036854775808)",
            overflow(),
        ),
        row(unary("Int8", "-x"), "Int8", "f (-127)", value("127")),
        row(unary("Int8", "-x"), "Int8", "f (-128)", overflow()),
        row(unary("Int8", "abs x"), "Int8", "f (-127)", value("127")),
        row(unary("Int8", "abs x"), "Int8", "f (-128)", overflow()),
        row(
            unary("Int8", "Num.negate x"),
            "Int8",
            "f (-128)",
            overflow(),
        ),
        row(unary("Word8", "negate x"), "Word8", "f 0", value("0")),
        row(unary("Word8", "negate x"), "Word8", "f 1", overflow()),
        row(
            binary("Word8", "subtract x y"),
            "Word8",
            "f 1 0",
            overflow(),
        ),
        row(
            binary("Int8", "quot x y"),
            "Int8",
            "f (-128) (-1)",
            overflow(),
        ),
        row(
            binary("Int8", "div x y"),
            "Int8",
            "f (-128) (-1)",
            overflow(),
        ),
        row(binary("Int8", "div x y"), "Int8", "f 1 0", stops("E04103")),
        row(binary("Int8", "x % y"), "Int8", "f (-128) (-1)", value("0")),
        row(
            binary("Int8", "rem x y"),
            "Int8",
            "f (-128) (-1)",
            value("0"),
        ),
        row(
            binary("Int8", "mod x y"),
            "Int8",
            "f (-128) (-1)",
            value("0"),
        ),
        row(
            binary("Int8", "gcd x y"),
            "Int8",
            "f (-128) (-128)",
            overflow(),
        ),
        row(binary("Int64", "x % y"), "Int64", "f (-7) 3", value("-1")),
        row(unary("Int8", "x ** 6"), "Int8", "f 2", value("64")),
        row(unary("Int8", "x ** 7"), "Int8", "f 2", overflow()),
        row(unary("Int8", "x ** 7"), "Int8", "f (-2)", value("-128")),
        row(unary("Int8", "x ** 1000"), "Int8", "f (-1)", value("1")),
        row(unary("Int8", "x ** 1000"), "Int8", "f 2", overflow()),
        row(
            unary("Int8", "x ** 1000000000000"),
            "Int8",
            "f 2",
            overflow(),
        ),
        row(unary("Int8", "succ x"), "Int8", "f 127", overflow()),
        row(unary("Word8", "pred x"), "Word8", "f 0", overflow()),
        row(
            function("Int -> Word8", "n = toEnum n"),
            "Word8",
            "f 300",
            overflow(),
        ),
        row(
            function("Int -> Word8", "n = toEnum n"),
            "Word8",
            "f 255",
            value("255"),
        ),
        row(
            function("Int8 -> Int8 -> List Int8", "x y = enumFromTo x y"),
            "List Int8",
            "f 126 127",
            value("[126, 127]"),
        ),
        row(
            function(
                "Int8 -> Int8 -> Int8 -> List Int8",
                "x y z = enumFromThenTo x y z",
            ),
            "List Int8",
            "f 120 125 127",
            value("[120, 125]"),
        ),
        row(
            function("Word8 -> Word8 -> Word8 -> Word8", "x y z = x - y + z"),
            "Word8",
            "f 5 10 10",
            overflow(),
        ),
        row(
            function("Num a => a -> a -> a", "x y = x + y"),
            "Int8",
            "f (Int.toInt8 100) (Int.toInt8 100)",
            overflow(),
        ),
        row(
            function("Num a => a -> a", "x = negate x"),
            "Int8",
            "f (Int.toInt8 (-128))",
            overflow(),
        ),
        row(
            function("a -> a -> a", "x y = x + y"),
            "Int8",
            "f (Int.toInt8 100) (Int.toInt8 20)",
            value("120"),
        ),
        row(
            function("a -> a -> a", "x y = x + y"),
            "Int8",
            "f (Int.toInt8 100) (Int.toInt8 100)",
            overflow(),
        ),
        row(
            function("a -> a -> a", "x y = x + y"),
            "Int",
            "f 100 100",
            value("200"),
        ),
        row(
            format!(
                "g :: a -> a -> a\ng x y = x + y\n{}",
                function("a -> a -> a", "x y = g x y")
            ),
            "Int8",
            "f (Int.toInt8 100) (Int.toInt8 100)",
            overflow(),
        ),
        row(
            function("Int8 -> Nat -> Int8", "x n = x + n"),
            "Int8",
            "f (-100) 200",
            value("100"),
        ),
        row(
            function("Int8 -> Nat -> Int8", "x n = x + n"),
            "Int8",
            "f (-100) 228",
            overflow(),
        ),
        row(
            function("Int8 -> Bool", "x = x < 300"),
            "Bool",
            "f 127",
            value("True"),
        ),
        row(
            function(
                "List Int8 -> Int8",
                "xs = foldr (\\x y -> x + y) (Int.toInt8 0) xs",
            ),
            "Int8",
            "f [127, 127]",
            overflow(),
        ),
        row(
            function("Int -> Int8", "n = Int.toInt8 n"),
            "Int8",
            "f 127",
            value("127"),
        ),
        row(
            function("Int -> Int8", "n = Int.toInt8 n"),
            "Int8",
            "f 128",
            overflow(),
        ),
        row(
            function("Int -> Int8", "n = Int.toInt8 n"),
            "Int8",
            "f (-128)",
            value("-128"),
        ),
        row(
            function("Int -> Int8", "n = Int.toInt8 n"),
            "Int8",
            "f (-129)",
            overflow(),
        ),
        row(
            function("Int -> Int64", "n = Int.toInt64 n"),
            "Int64",
            "f (-9223372036854775808)",
            value("-9223372036854775808"),
        ),
        row(
            function("Int -> Int64", "n = Int.toInt64 n"),
            "Int64",
            "f 9223372036854775808",
            overflow(),
        ),
        row(
            function("Int -> Nat", "n = Word.toWord8 n"),
            "Nat",
            "f (-1)",
            overflow(),
        ),
        row(
            function("Nat -> Nat -> Nat", "a b = Word.add8 a b"),
            "Nat",
            "f 300 1",
            overflow(),
        ),
        row(
            function("Word64 -> Bool", "x = x > 1"),
            "Bool",
            "f 18446744073709551615",
            value("True"),
        ),
        row(
            function("Bool -> Int8", "_ = maxBound"),
            "Int8",
            "f True",
            value("127"),
        ),
        // Methods of instances with a context, and of instances for all types.
        row(
            "data Box a = Box a\n\nclass Twice b where {\n  twice :: b -> b\n}\n\ninstance Num a => Twice (Box a) where {\n  twice (Box x) = Box (x + x)\n}\n\nf :: Int8 -> Int8\nf x = case twice (Box x) of {\n  Box y -> y\n}\n".to_owned(),
            "Int8",
            "f 100",
            overflow(),
        ),
        row(
            "data Box a = Box a\n\nclass Twice b where {\n  twice :: b -> b\n}\n\ninstance Twice (Box a) where {\n  twice (Box x) = Box (x + x)\n}\n\nf :: Int8 -> Int8\nf x = case twice (Box x) of {\n  Box y -> y\n}\n".to_owned(),
            "Int8",
            "f 100",
            overflow(),
        ),
        // Local functions with type variables.
        row(
            function(
                "Int8 -> Int8",
                "x = add x x\n  where {\n    add a b = a + b\n  }",
            ),
            "Int8",
            "f 100",
            overflow(),
        ),
        row(
            function(
                "b -> b",
                "x = add x x\n  where {\n    add :: a -> a -> a\n    add a b = a + b\n  }",
            ),
            "Int8",
            "f (Int.toInt8 100)",
            overflow(),
        ),
    ];
    let rows: Vec<_> = rows
        .iter()
        .map(|(d, t, e, o)| (d.as_str(), t.as_str(), e.as_str(), o.clone()))
        .collect();
    assert_rows(&rows);
}

/// `append` on `Sum` and `Product` calculates like the operators. Only the evaluator has it.
#[test]
fn adr0144_i11_totals_stop_on_overflow() {
    let decls = "\
import std::Effect
newtype Via = Via Word8 deriving (Semigroup) via (Sum Word8)
data Both = Both (Sum Word8) (Sum Int) deriving (Generic) deriving (Semigroup) via (Generically Both)
total :: Sum Word8 -> Nat
total (Sum n) = Word.fromWord8 n
two :: Semigroup a => a -> a -> a
two x y = append x y
joined :: Semigroup a => a -> a -> Maybe a
joined x y = append (Just x) (two (Just x) (Just y))
big :: Word8
big = 200
small :: Word8
small = 20
told :: Word8 -> Unit -> <Writer (Sum Word8)> Int
told n _ = case (perform tell (Sum n), perform tell (Sum n)) of { _ -> 1 }
";
    let bytes = |n: i64| value(&n.to_string());
    for (expr, expected) in [
        ("total (append (Sum small) (Sum small))", bytes(40)),
        ("total (append (Sum big) (Sum big))", overflow()),
        ("total (two (Sum small) (Sum small))", bytes(40)),
        ("total (two (Sum big) (Sum big))", overflow()),
        ("total (mconcat [Sum big, Sum small, Sum big])", overflow()),
        (
            "total (foldMap (\\n -> Sum n) [big, small, big])",
            overflow(),
        ),
        (
            "case append (Product big) (Product small) of { Product n -> Word.fromWord8 n }",
            overflow(),
        ),
        (
            "case joined (Sum big) (Sum small) of { Just s -> total s; Nothing -> 0 }",
            overflow(),
        ),
        (
            "case append (Sum small, Sum big) (Sum small, Sum big) of { (s, _) -> total s }",
            overflow(),
        ),
        (
            "case append (Via big) (Via big) of { Via n -> Word.fromWord8 n }",
            overflow(),
        ),
        (
            "case append (Both (Sum big) (Sum 1)) (Both (Sum big) (Sum 1)) of \
             { Both s _ -> total s }",
            overflow(),
        ),
        ("total (Effect.execWriter (told small))", bytes(40)),
        ("total (Effect.execWriter (told big))", overflow()),
        (
            "case append (Sum 200) (Sum 200) of { Sum n -> n }",
            bytes(400),
        ),
    ] {
        assert_eq!(tree(&program(decls, "Nat", expr)), expected, "{expr}");
    }
}

#[test]
fn adr0144_i11_bits_do_not_lose_digits() {
    let min = "-9223372036854775808";
    assert_rows(&[
        ("", "Int", "Bits.shiftL 1 62", value("4611686018427387904")),
        ("", "Int", "Bits.shiftL 1 63", overflow()),
        ("", "Int", "Bits.shiftL (-1) 63", value(min)),
        ("", "Int", "Bits.shiftL 0 64", value("0")),
        ("", "Int", "Bits.shiftL 1 64", overflow()),
        ("", "Int", "Bits.shiftL 1 (-1)", overflow()),
        ("", "Int", "Bits.shiftR 8 64", value("0")),
        ("", "Int", "Bits.shiftR (-8) 64", value("-1")),
        ("", "Int", "Bits.shiftR 8 (-1)", overflow()),
        ("", "Int", "Bits.bitXor 9223372036854775808 1", overflow()),
        ("", "Int", "Bits.setBit 0 63", value(min)),
        (
            "",
            "Int",
            "Bits.clearBit (-1) 63",
            value("9223372036854775807"),
        ),
        ("", "Int", "Bits.unsignedShiftR (-1) 60", value("15")),
        ("", "Int", "Bits.unsignedShiftR (-1) 0", value("-1")),
        ("", "Int", "Bits.unsignedShiftR (-1) 64", value("0")),
        ("", "Int", "Bits.unsignedShiftR 1 (-1)", overflow()),
        ("", "Int", "Bits.wrappingShiftL 1 63", value(min)),
        ("", "Int", "Bits.wrappingShiftL 1 64", value("0")),
        ("", "Int", "Bits.wrappingShiftL 1 (-1)", overflow()),
        ("", "Bool", "Bits.testBit (-1) 64", value("False")),
    ]);
}

#[test]
fn adr0144_i11_unused_overflow_does_not_stop() {
    let unused = function(
        "Int8 -> Int8",
        "x = x > 0 ? 7 : y\n  where {\n    y = top + 1\n  }\n\ntop :: Int8\ntop = 127",
    );
    assert_rows(&[(&unused, "Int8", "f 127", value("7"))]);
}

#[test]
fn adr0144_i12_wrapping_functions_wrap() {
    let step = "\
step :: Int64 -> Int -> Int64
step h b = Int.wrappingMul64 (Int.toInt64 (Bits.bitXor (Int.fromInt64 h) b)) 1099511628211

start :: Int64
start = Int.wrapToInt64 14695981039346656037

unsigned :: Int64 -> Word64
unsigned h = Word.wrapToWord64 (Int.fromInt64 h)
";
    let mix = "\
mix1 :: Int64 -> Int64
mix1 z = mix (Int.fromInt64 z)
  where {
    mix n = Int.wrappingMul64 (Int.toInt64 (Bits.bitXor n (Bits.unsignedShiftR n 30))) (Int.wrapToInt64 13787848793156543929)
  }
";
    let nat = function("Nat -> Word8", "n = Word.wrappingAdd8 n 1");
    assert_rows(&[
        ("", "Int8", "Int.wrappingAdd8 127 1", value("-128")),
        (
            "",
            "Int8",
            "Int.wrappingAdd8 Int.maxBound8 1",
            value("-128"),
        ),
        ("", "Word8", "Word.wrappingSub8 0 1", value("255")),
        (
            "",
            "Word64",
            "Word.wrappingAdd64 18446744073709551615 1",
            value("0"),
        ),
        ("", "Int8", "Int.wrappingSub8 0 (-128)", value("-128")),
        (
            "",
            "Int64",
            "Int.wrappingMul64 9223372036854775807 2",
            value("-2"),
        ),
        (
            "",
            "Int64",
            "Int.wrapToInt64 9223372036854775808",
            value("-9223372036854775808"),
        ),
        (
            "",
            "Int8",
            "Int.wrapToInt8 18446744073709551617",
            value("1"),
        ),
        ("", "Word8", "Word.wrapToWord8 (-1)", value("255")),
        (
            step,
            "Word64",
            "unsigned start",
            value("14695981039346656037"),
        ),
        (
            step,
            "Word64",
            "unsigned (step start 97)",
            value("12638187200555641996"),
        ),
        (mix, "Int64", "mix1 (-1)", value("-8328166041934888960")),
        (mix, "Int64", "mix1 1", value("-4658895280553007687")),
        (&nat, "Word8", "f 255", value("0")),
        (&nat, "Word8", "f 300", overflow()),
    ]);
}

#[test]
fn adr0144_i13_constant_overflow_is_reported() {
    let id = function("Int8 -> Int8", "x = x");
    let overflow = ["E02128"];
    assert_check(&id, "Int8", "f 127", &[]);
    assert_check(&id, "Int8", "f 128", &overflow);
    assert_check(&id, "Int8", "f (-128)", &[]);
    assert_check(&id, "Int8", "f (-129)", &overflow);
    assert_check(&id, "Int8", "f (100 + 27)", &[]);
    assert_check(&id, "Int8", "f (100 + 28)", &overflow);
    assert_check("", "Int8", "Int.maxBound8 + 1", &overflow);
    assert_check("", "Int8", "maxBound", &[]);
    assert_check("", "Int8", "Int.toInt8 (100 + 100)", &overflow);
    assert_check("", "Nat", "Word.toWord8 (0 - 1)", &overflow);
    assert_check("", "List Int8", "[1, 2, 300]", &overflow);
    assert_check("", "Int8", "Int.wrappingAdd8 Int.maxBound8 1", &[]);
    assert_check("", "Int8", "Int.wrappingAdd8 300 1", &overflow);
    let pattern = "f :: Int8 -> Int\nf 300 = 1\nf (-128) = 2\nf _ = 3\n";
    assert_check(pattern, "Int", "f 1", &overflow);
    let branch = function("Bool -> Int8", "b = b ? 1 : Int.maxBound8 + 1");
    assert_check(&branch, "Int8", "f True", &overflow);
    // The comparison is on exact numbers, and the value of a binding is not followed.
    let compare = function("Int8 -> Bool", "x = x < 300");
    assert_check(&compare, "Bool", "f 1", &[]);
    let binding = function(
        "Bool -> Int8",
        "_ = x + 1\n  where {\n    x = Int.maxBound8\n  }",
    );
    assert_check(&binding, "Int8", "f True", &[]);
    assert_rows(&[(&binding, "Int8", "f True", self::overflow())]);
    // A constant that has no value is not reported here.
    assert_check(&id, "Int8", "f (1 % 0)", &[]);
}

/// The integers next to the ends of the immediates and of the machine integers, and larger ones.
fn boundaries() -> Vec<BigInt> {
    let mut out = Vec::new();
    // Beyond 4096 bits: Emet ADR 0158, A3.
    for exponent in [31, 62, 63, 64, 2047, 4095, 4096, 4097, 19_200] {
        let power = BigInt::from_i64(2)
            .checked_pow(&BigInt::from_i64(exponent), &mut Unmetered)
            .expect("a power");
        for offset in [-1, 0, 1] {
            let n = power
                .checked_add(&BigInt::from_i64(offset), &mut Unmetered)
                .expect("a number");
            out.push(n.negate());
            out.push(n);
        }
    }
    out
}

/// `n` as an expression of the type `Int`.
fn literal(n: &BigInt) -> String {
    if n.is_neg() {
        format!("({n})")
    } else {
        n.to_string()
    }
}

#[test]
fn adr0144_i1_exact_results_match_evaluator() {
    let one = |ty: &str, body: &str| function(&format!("{ty} -> {ty}"), body);
    let two = |body: &str| function("Int -> Int -> Int", body);
    let inc = one("Int", "x = x + 1");
    let sq = one("Int", "x = x * x");
    let pred = one("Int", "x = x - 1");
    let mul = two("x y = x * y");
    let sub = two("x y = x - y");
    let pow = two("x y = x ** y");
    let rem = two("x y = x % y");
    let nat = function("Nat -> Nat -> Int", "x y = x - y");
    let go = "go :: Int -> Int -> Int\ngo 0 acc = acc\ngo n acc = go (n - 1) (acc + n)\n";
    let show = function("Int -> String", "x = show x");
    let big = "big :: Int\nbig = 2 ** 100\n";
    let same = "same :: Eq a => a -> a -> Bool\nsame x y = x == y\n";
    let num = "f :: Num a => a -> a -> a\nf x y = x + y\n";
    let pattern = "f :: Int -> Int\nf 9223372036854775808 = 1\nf (-3) = 3\nf _ = 2\n";
    let boxed = "\
data Box a = Box a

open :: Box a -> a
open (Box x) = x

through :: Int -> Int
through n = case ([n], (n, Box n)) of {
  ([a], (b, c)) -> (\\k -> k + a - b) (open c)
  _ -> 0
}
";
    let lazy = "\
large :: Int
large = 2 ** 4095

f :: Bool -> Int
f c = c ? y : 0
  where {
    y = large + large
  }
";
    assert_rows(&[
        (
            &inc,
            "Int",
            "f 4611686018427387903",
            value("4611686018427387904"),
        ),
        (
            &inc,
            "Int",
            "f 9223372036854775807",
            value("9223372036854775808"),
        ),
        (
            &pred,
            "Int",
            "f (-4611686018427387904)",
            value("-4611686018427387905"),
        ),
        (
            &mul,
            "Int",
            "f (-2147483648) (-2147483648)",
            value("4611686018427387904"),
        ),
        (
            &mul,
            "Int",
            "f (-2147483648) 2147483648",
            value("-4611686018427387904"),
        ),
        (&sq, "Bool", "f 4294967296 == 0", value("False")),
        (&nat, "Int", "f 3 5", value("-2")),
        (
            &sub,
            "Int",
            "f 0 (f 0 9223372036854775808)",
            value("9223372036854775808"),
        ),
        (go, "Int", "go 10 0", value("55")),
        (go, "Int", "go 100000 0", value("5000050000")),
        (
            big,
            "Int",
            "big + 3",
            value("1267650600228229401496703205379"),
        ),
        (big, "Int", "(big + 1) - big", value("1")),
        (
            &show,
            "String",
            "f (2 ** 100)",
            value("1267650600228229401496703205376"),
        ),
        (
            &show,
            "String",
            "f (-(2 ** 100))",
            value("-1267650600228229401496703205376"),
        ),
        (
            &show,
            "String",
            "f (10 ** 36)",
            value("1000000000000000000000000000000000000"),
        ),
        (&show, "String", "f 0", value("0")),
        (same, "Bool", "same (div 7 2) 3", value("True")),
        (
            &format!("{same}{big}"),
            "Bool",
            "same big (big + 0)",
            value("True"),
        ),
        (same, "Bool", "same 'a' 'b'", value("False")),
        (
            num,
            "Int",
            "f (div 9223372036854775807 1) 1",
            value("9223372036854775808"),
        ),
        (pattern, "Int", "f (9223372036854775807 + 1)", value("1")),
        (pattern, "Int", "f (-3)", value("3")),
        (pattern, "Int", "f 5", value("2")),
        (
            &format!("{boxed}{big}"),
            "Int",
            "through big",
            value("1267650600228229401496703205376"),
        ),
        (&rem, "Int", "f (-7) 3", value("-1")),
        (&rem, "Int", "f 7 (-3)", value("1")),
        ("", "Int", "mod (-7) 3", value("2")),
        ("", "Int", "div (-7) 3", value("-3")),
        ("", "Int", "div (-7) (-3)", value("3")),
        ("", "Int", "div (10 - 3) (-3)", value("-2")),
        ("", "Int", "quot (-7) 3", value("-2")),
        ("", "Int", "rem (-7) 3", value("-1")),
        (
            big,
            "Int",
            "div big 3",
            value("422550200076076467165567735125"),
        ),
        (big, "Int", "mod (0 - big) 3", value("2")),
        ("", "Bool", "div (2 ** 4095) 1 == 2 ** 4095", value("True")),
        (&pow, "Int", "f (-1) 18446744073709551616", value("1")),
        (&pow, "Int", "f 0 0", value("1")),
        (lazy, "Int", "f False", value("0")),
    ]);
    // Ten thousands of digits.
    let max = "(2 ** 4095 - 1) + 2 ** 4095";
    let digits = |n: &str| {
        let src = program("", "String", &format!("show ({n})"));
        [
            Some(tree(&src)),
            compiled(&src, false),
            compiled(&src, true),
        ]
    };
    for n in [max.to_owned(), format!("0 - ({max})")] {
        let [expected, native, wasm] = digits(&n);
        for actual in [native, wasm].into_iter().flatten() {
            assert_eq!(Some(actual), expected, "show ({n})");
        }
    }
}

#[test]
fn adr0144_i2_overflow_and_division_by_zero_stop() {
    let pow = function("Int -> Int -> Int", "x y = x ** y");
    assert_rows(&[
        (&pow, "Int", "f 2 (2 ** 40)", stops("E04104")),
        (&pow, "Int", "f 2 (-1)", stops("E02101")),
        ("", "Int", "div 1 0", stops("E04103")),
        ("", "Int", "1 % 0", stops("E04103")),
        ("", "Int", "mod (2 ** 100) 0", stops("E04103")),
    ]);
}

#[test]
fn adr0144_i8_operands_that_native_code_rejects() {
    let rejected = |decls: &str, ty: &str, expr: &str, code: &str| {
        let src = program(decls, ty, expr);
        for is_wasm in [false, true] {
            if let Some(actual) = compiled(&src, is_wasm) {
                let Outcome::Stops(codes) = &actual else {
                    panic!("{actual:?}\n{src}");
                };
                assert!(codes.starts_with(code), "{codes}\n{src}");
            }
        }
    };
    let rat = "f :: Rat -> Rat -> Rat\nf x y = x / y\n";
    rejected(rat, "Bool", "f 1 2 == 0", "E09002");
    let open = function("a -> a -> a", "x y = x / y");
    rejected(&open, "Int8", "f (Int.toInt8 7) (Int.toInt8 2)", "E09002");
    let forall = "\
use :: (forall a. a -> a -> Bool) -> Bool
use g = g 1 2

same :: Eq a => a -> a -> Bool
same x y = x == y
";
    rejected(forall, "Bool", "use same", "E02114");
}

#[test]
fn adr0144_a2_generated_expressions_agree() {
    let numbers = boundaries();
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut pick = |bound: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        usize::try_from(seed >> 33).expect("31 bits") % bound
    };
    // Each function takes its numbers from the arguments, so nothing is a constant.
    let mut decls = String::new();
    let mut calls = Vec::new();
    for i in 0..40 {
        let mut expr = "a".to_owned();
        for operand in ["b", "c", "d"] {
            let op = ["+", "-", "*", "-", "+", "%"][pick(6)];
            let divisor = op == "%";
            let right = if divisor {
                format!("({operand} * {operand} + 1)")
            } else {
                operand.to_owned()
            };
            expr = format!("({expr} {op} {right})");
        }
        let compared = ["<", "<=", "==", "/=", ">", ">="][pick(6)];
        decls.push_str(&format!(
            "f{i} :: Int -> Int -> Int -> Int -> String\nf{i} a b c d = ({expr} {compared} (a * d)) ? show {expr} : show (0 - {expr})\n"
        ));
        let args: Vec<String> = (0..4)
            .map(|_| literal(&numbers[pick(numbers.len())]))
            .collect();
        calls.push(format!("f{i} {}", args.join(" ")));
    }
    let src = program(&decls, "String", &calls.join(" ++ \" \" ++ "));
    let Outcome::Value(expected) = tree(&src) else {
        panic!("the evaluator stops: {:?}\n{src}", tree(&src));
    };
    assert_eq!(vm(&src), value(&expected), "mSSA VM\n{src}");
    for is_wasm in [false, true] {
        if let Some(actual) = compiled(&src, is_wasm) {
            assert_eq!(actual, value(&expected), "wasm: {is_wasm}\n{src}");
        }
    }
}

#[test]
fn adr0144_i3_counts_and_indices_saturate() {
    // 2 ** 100, and a number whose low 64 bits are 1.
    let big = "\
big :: Int
big = 1267650600228229401496703205376

near :: Int
near = 18446744073709551617

xs :: List Int
xs = [1, 2]

bytes :: ByteString
bytes = ByteString.pack [7, 8, 9]

byte :: Maybe Nat -> Int
byte (Just n) = n
byte Nothing = 0 - 1

code :: Maybe Char -> Int
code (Just c) = Char.ord c
code Nothing = 0 - 1
";
    let decls = format!("import std::ByteString\nimport std::Char\nimport std::Text\n\n{big}");
    let row = |expr: &'static str, expected: Outcome| (decls.as_str(), "Int", expr, expected);
    assert_rows(&[
        row("List.length (List.take big xs)", value("2")),
        row("List.length (List.take near xs)", value("2")),
        row("List.length (List.take (0 - near) xs)", value("0")),
        row("List.length (List.drop big xs)", value("0")),
        row("List.length (List.drop (0 - big) xs)", value("2")),
        row("ByteString.length (ByteString.take near bytes)", value("3")),
        row("ByteString.length (ByteString.drop near bytes)", value("0")),
        row("byte (ByteString.index bytes 1)", value("8")),
        row("byte (ByteString.index bytes 3)", value("-1")),
        row("byte (ByteString.index bytes big)", value("-1")),
        row("byte (ByteString.index bytes near)", value("-1")),
        row("byte (ByteString.index bytes (0 - big))", value("-1")),
        row("code (Char.chr 97)", value("97")),
        row("code (Char.chr big)", value("-1")),
        row("code (Char.chr (near + 96))", value("-1")),
        row("code (Char.chr (0 - near))", value("-1")),
    ]);
    // The evaluator has no own code for a width that is too large.
    let width = "Text.length (Text.justifyLeft big 'x' (Text.pack \"ab\"))";
    let src = program(&decls, "Int", width);
    for actual in [tree(&src), vm(&src)] {
        assert_eq!(actual, stops("E02101"));
    }
    for is_wasm in [false, true] {
        if let Some(actual) = compiled(&src, is_wasm) {
            assert_eq!(actual, stops("runtime error 11"), "wasm: {is_wasm}");
        }
    }
    // Lists that would have too many elements.
    for expr in [
        "List.length (List.replicate big 1)",
        "List.length (List.replicate near 1)",
    ] {
        assert_eq!(
            tree(&program(&decls, "Int", expr)),
            stops("E04104"),
            "{expr}"
        );
    }
    let min = "0 - 9223372036854775808";
    for (expr, expected) in [
        ("List.length (List.take near (List.replicate 3 1))", "3"),
        ("String.length (String.take near \"abc\")", "3"),
        ("String.length (String.drop near \"abc\")", "0"),
        (&format!("String.length (String.drop ({min}) \"abc\")"), "3"),
    ] {
        let decls = format!("import std::String\n{decls}");
        assert_eq!(
            tree(&program(&decls, "Int", expr)),
            value(expected),
            "{expr}"
        );
    }
}

#[test]
fn adr0144_i7_small_programs_are_unchanged() {
    // The output of a number ends with a newline.
    for (ty, expr) in [("Int", "42"), ("Int8", "Int.toInt8 42")] {
        let src = program("", ty, expr);
        in_directory(|dir| {
            let wasm = build(dir, &src, "wasm", "wasm32-wasip1").expect("wasm");
            let out = output(Command::new(wasmtime()).arg("run").arg(wasm));
            assert_eq!(out.stdout, b"42\n", "wasm, {ty}");
            if let Some(target) = host_target() {
                let program = build(dir, &src, "exe", target).expect("a program");
                let out = output(&mut Command::new(program));
                assert_eq!(out.stdout, b"42\n", "native, {ty}");
            }
        });
    }
    let inc = function("Int -> Int", "n = n + 1");
    let go = "go :: Int -> Int -> Int\ngo n acc = n == 0 ? acc : go (n - 1) (acc + n)\n";
    let same = "same :: Eq a => a -> a -> Bool\nsame x y = x == y\n";
    let fib = "fib :: Int -> Int\nfib 0 = 0\nfib 1 = 1\nfib n = fib (n - 1) + fib (n - 2)\n";
    let folded = "\
step :: Int -> Int -> Int
step x acc = x * 2 - acc

f :: List Int -> Int
f xs = List.foldr step 0 xs
";
    let list = "sum :: List Int -> Int\nsum [] = 0\nsum (x : xs) = x + sum xs\n";
    let data = "\
data Shape = Rect Int Int | Square Int

area :: Shape -> Int
area (Rect w h) = w * h
area (Square n) = n * n
";
    let closure = "add :: Int -> Int -> Int\nadd k = \\x -> x + k\n";
    assert_rows(&[
        (
            &inc,
            "Int",
            "f 4611686018427387903",
            value("4611686018427387904"),
        ),
        (&inc, "Int", "f (-1)", value("0")),
        (go, "Int", "go 10 0", value("55")),
        (same, "Bool", "same 3 3", value("True")),
        (same, "Bool", "same 'a' 'b'", value("False")),
        (fib, "Int", "fib 15", value("610")),
        (folded, "Int", "f [5, 7, 9]", value("14")),
        (list, "Int", "sum [1, 2, 3, 4]", value("10")),
        (
            data,
            "Int",
            "area (Rect 6 7) - area (Square 3)",
            value("33"),
        ),
        (closure, "Int", "add 40 2", value("42")),
        ("", "Int", "List.length [1, 2, 3]", value("3")),
        ("", "Int", "quot (-17) 5 * 10 + rem (-17) 5", value("-32")),
    ]);
}

#[cfg(feature = "haskell-import")]
mod haskell {
    use super::haskell_project::{Project, assert_runs};
    use std::process::Output;
    use std::time::Duration;

    const HS: &str = "\
module M (minInt, maxInt, inc, konst, single, total, fnv) where

import Data.Bits (xor)
import qualified Data.Map as Map
import Data.Word (Word64)

minInt :: Int
minInt = minBound

maxInt :: Int
maxInt = maxBound

inc :: Int -> Int
inc n = n + 1

konst :: Int -> Int -> Int
konst a _ = a

single :: Int -> Int -> Map.Map Int Int
single k v = Map.singleton k v

total :: Map.Map Int Int -> Int
total m = sum (Map.elems m)

fnv :: Int -> Int
fnv n = fromIntegral (step (fromIntegral offset) (fromIntegral n))

-- The bits of 14695981039346656037, which does not fit in an `Int`.
offset :: Int
offset = -3750763034362895579

step :: Word64 -> Word64 -> Word64
step h b = xor h b * 1099511628211
";

    /// A program that uses the functions of `M`.
    fn program(ty: &str, expr: &str) -> String {
        format!(
            "import std::Haskell\nimport std::Int\nimport h::{{minInt, maxInt, inc, konst, single, total, fnv}}\n
incs :: Int -> Int\nincs n = Haskell.toInt (inc (Haskell.fromInt n))\n
text :: Int -> String\ntext n = show n\n
pub main :: {ty}\nmain = {expr}\n"
        )
    }

    /// Prints the integers `exprs`, and compares them with `expected`.
    fn assert_ints(label: &str, rows: &[(&str, &str)]) {
        let exprs: Vec<_> = rows.iter().map(|(e, _)| format!("text ({e})")).collect();
        let expected: Vec<_> = rows.iter().map(|(_, expected)| *expected).collect();
        assert_runs(
            label,
            &[("M.hs", HS)],
            &program("String", &exprs.join(" ++ \" \" ++ ")),
            &expected.join(" "),
        );
    }

    #[test]
    fn adr0144_i4_haskell_int_results_are_exact() {
        // The package has no number in its Emet code.
        let main = "import std::Haskell\nimport h::{maxInt}\n\npub main :: Int\nmain = Haskell.toInt maxInt\n";
        assert_runs("main", &[("M.hs", HS)], main, "9223372036854775807");
        assert_ints(
            "results",
            &[
                ("Haskell.toInt minInt", "-9223372036854775808"),
                ("Haskell.toInt maxInt", "9223372036854775807"),
                ("Haskell.toInt maxInt + 1", "9223372036854775808"),
                ("incs 9223372036854775807", "-9223372036854775808"),
                ("incs (-9223372036854775808)", "-9223372036854775807"),
                ("incs 4611686018427387903", "4611686018427387904"),
                ("incs (-4611686018427387906)", "-4611686018427387905"),
            ],
        );
    }

    #[test]
    fn adr0144_i5_out_of_range_values_do_not_reach_haskell() {
        assert_ints(
            "an argument that Haskell does not use",
            &[(
                "Haskell.toInt (konst (Haskell.fromInt 7) (Haskell.fromInt (2 ** 100)))",
                "7",
            )],
        );
        for n in [
            "9223372036854775808",
            "(-9223372036854775809)",
            "18446744073709551616",
            "18446744073709551617",
        ] {
            let project = Project::new(&[("M.hs", HS)], &program("Int", &format!("incs {n}")));
            for (target, output) in project.run_within(Duration::from_secs(120)) {
                let Output {
                    status,
                    stdout,
                    stderr,
                } = output.expect("the program ends");
                let stderr = String::from_utf8_lossy(&stderr);
                assert_eq!(status.code(), Some(70), "{n} ({target}): {stderr}");
                assert!(stdout.is_empty(), "{n} ({target}): {stdout:?}");
                assert!(
                    stderr.contains("mimoid: runtime error 11:"),
                    "{n} ({target}): {stderr}"
                );
            }
        }
    }

    #[test]
    fn adr0144_i6_integers_inside_haskell_data_keep_their_value() {
        let single = |n: &str| {
            format!("Haskell.toInt (total (single (Haskell.fromInt 1) (Haskell.fromInt ({n}))))")
        };
        let [max, min] = ["9223372036854775807", "-9223372036854775808"];
        assert_ints(
            "a map",
            &[
                (&single(max), max),
                (&single(min), min),
                (&single("3"), "3"),
            ],
        );
    }

    #[test]
    fn adr0144_i14_haskell_arithmetic_is_unchanged() {
        assert_ints(
            "arithmetic",
            &[
                (
                    "Int.fromInt64 (Int.toInt64 (incs 9223372036854775807))",
                    "-9223372036854775808",
                ),
                // The FNV-1a hash of the byte `a`, 12638187200555641996, as an `Int`.
                (
                    "Haskell.toInt (fnv (Haskell.fromInt 97))",
                    "-5808556873153909620",
                ),
            ],
        );
    }
}

/// A native library made from `src`, whose host effect `Echo` is in the program.
fn library(src: &str, target: TargetTriple) -> Vec<u8> {
    embed(
        src,
        EmbedCompileOptions {
            target,
            emit: EmbedEmitKind::StaticLib,
            limits: ResourceLimits {
                metering: MeteringMode::Aggregated,
                default_step_limit: 1_000_000,
                default_depth_limit: 1_000,
                heap_limit_bytes: None,
                trap_mode: TrapMode::StructuredError,
            },
            host_dispatch: HostDispatchMode::DirectExtern,
            ..EmbedCompileOptions::default()
        },
    )
}

/// The artifact of a project whose main module is `src`.
fn embed(src: &str, options: EmbedCompileOptions) -> Vec<u8> {
    embed_engine()
        .compile_memory_project(&project(src), &options)
        .unwrap_or_else(|bag| panic!("{}\n{src}", render(&bag, src)))
        .artifact
}

/// The files of a project whose main module is `src`.
fn project(src: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        ("src/main.emet".to_owned(), src.to_owned()),
    ])
}

/// The engine with the host effect `Echo`, which returns its argument.
fn embed_engine() -> EmbedEngine {
    let echo = HostModuleSpec {
        module_name: "Echo".to_owned(),
        opaque_types: Vec::new(),
        functions: Vec::new(),
        effects: vec![HostEffectSpec {
            name: "Echo".to_owned(),
            ops: ["int", "nat"]
                .into_iter()
                .zip(["Int", "Nat"])
                .map(|(op, ty)| HostEffectOpSpec {
                    op: op.to_owned(),
                    args: vec![ty.to_owned()],
                    ret: ty.to_owned(),
                })
                .collect(),
        }],
    };
    EmbedEngine::new().with_host_module(echo)
}

/// Links `library` with the C program `main`, and returns what it writes.
#[cfg(all(unix, not(target_env = "musl")))]
fn run_library(library: &[u8], main: &str) -> String {
    in_directory(|dir| {
        let [archive, source, program] = ["lib.a", "main.c", "main"].map(|name| dir.join(name));
        std::fs::write(&archive, library).expect("write the library");
        std::fs::write(&source, main).expect("write the C program");
        let status = Command::new("cc")
            .args([&source, &archive])
            .arg("-o")
            .arg(&program)
            .status()
            .expect("run cc");
        assert!(status.success(), "cc fails");
        let output = output(&mut Command::new(program));
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).expect("UTF-8")
    })
}

/// Integers that do not fit in 64 bits, and the smallest and the largest that do.
const OUTSIDE: [&str; 4] = [
    "9223372036854775808",
    "0 - 9223372036854775809",
    "18446744073709551616",
    "18446744073709551617",
];
const ENDS: [&str; 2] = ["-9223372036854775808", "9223372036854775807"];

#[cfg(all(unix, not(target_env = "musl")))]
#[test]
fn adr0144_i5_out_of_range_values_do_not_reach_native_host() {
    let Some(target) = host_target().and_then(|target| TargetTriple::parse(target).ok()) else {
        return;
    };
    let mut src = "import Echo\n\n".to_owned();
    let mut calls = String::new();
    let mut externs = String::new();
    for (i, n) in OUTSIDE.iter().chain(&ENDS).enumerate() {
        src.push_str(&format!(
            "pub int{i} :: Unit -> <Echo> Int\nint{i} () = perform Echo.int ({n})\n\n"
        ));
        externs.push_str(&format!("extern int64_t int{i}(int64_t);\n"));
        calls.push_str(&format!("  show(int{i});\n"));
    }
    let main = format!(
        r#"#include <stdint.h>
#include <stdio.h>
{externs}extern void __mimoid_set_limits(int64_t, int64_t, int64_t);
extern int64_t __mimoid_last_error(void);
static int calls;
int64_t __mimoid_host_int(int64_t n) {{ calls++; return n; }}
int64_t __mimoid_host_nat(int64_t n) {{ calls++; return n; }}
static void show(int64_t (*f)(int64_t)) {{
  __mimoid_set_limits(1000000, 1000, 0);
  calls = 0;
  int64_t n = f(0);
  long long error = __mimoid_last_error();
  if (error) printf("error %lld, %d calls\n", error, calls);
  else printf("%lld, %d calls\n", (long long)n, calls);
}}
int main(void) {{
{calls}  return 0;
}}
"#
    );
    let out = run_library(&library(&src, target), &main);
    let expected: Vec<String> = OUTSIDE
        .iter()
        .map(|_| "error 11, 0 calls".to_owned())
        .chain(ENDS.iter().map(|n| format!("{n}, 1 calls")))
        .collect();
    assert_eq!(out.lines().collect::<Vec<_>>(), expected);
}

#[test]
fn adr0144_i5_out_of_range_values_do_not_reach_wasm_host() {
    let mut src = "import Echo\n\n".to_owned();
    for (i, n) in OUTSIDE.iter().chain(&ENDS).enumerate() {
        src.push_str(&format!(
            "pub int{i} :: Unit -> <Echo> Int\nint{i} () = perform Echo.int ({n})\n\n"
        ));
    }
    let wasm = embed(
        &src,
        EmbedCompileOptions {
            target: TargetTriple::Wasm32WasiP1,
            ..EmbedCompileOptions::default()
        },
    );
    in_directory(|dir| {
        let [module, quiet, echo] = ["main.wasm", "quiet.wat", "echo.wat"].map(|n| dir.join(n));
        std::fs::write(&module, &wasm).expect("write wasm");
        // The first host stops with a trap when the program calls it.
        for (path, body) in [(&quiet, "unreachable"), (&echo, "local.get 0")] {
            let host = ["int", "nat"].map(|op| {
                format!("(func (export \"Echo_Echo_{op}\") (param i64) (result i64) {body})")
            });
            std::fs::write(path, format!("(module {})", host.join(" "))).expect("write host");
        }
        for (i, n) in OUTSIDE.iter().chain(&ENDS).enumerate() {
            let is_end = i >= OUTSIDE.len();
            let host = if is_end { &echo } else { &quiet };
            let output = output(
                Command::new(wasmtime())
                    .arg("run")
                    .arg(format!("--preload=golem_host={}", host.display()))
                    .args(["--invoke", &format!("int{i}")])
                    .arg(&module)
                    .arg("0"),
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            if is_end {
                assert_eq!(stdout.trim(), *n, "{stderr}");
            } else {
                assert_eq!(output.status.code(), Some(70), "{n}: {stdout} {stderr}");
                assert!(stderr.contains("runtime error 11:"), "{n}: {stderr}");
            }
        }
    });
}

/// A fixed-width type, with its smallest and its largest value.
#[derive(Clone, Copy)]
struct Fixed {
    name: &'static str,
    min: i128,
    max: i128,
}

const fn fixed(name: &'static str, min: i128, max: i128) -> Fixed {
    Fixed { name, min, max }
}

const FIXED: [Fixed; 9] = [
    fixed("Int8", i8::MIN as i128, i8::MAX as i128),
    fixed("Int16", i16::MIN as i128, i16::MAX as i128),
    fixed("Int32", i32::MIN as i128, i32::MAX as i128),
    fixed("Int64", i64::MIN as i128, i64::MAX as i128),
    fixed("Word", 0, u64::MAX as i128),
    fixed("Word8", 0, u8::MAX as i128),
    fixed("Word16", 0, u16::MAX as i128),
    fixed("Word32", 0, u32::MAX as i128),
    fixed("Word64", 0, u64::MAX as i128),
];

const OPERATORS: [&str; 6] = ["+", "-", "*", "%", "div", "quot"];

impl Fixed {
    /// The mathematical result of `x op y`, when it is a value of the type.
    fn result(self, op: &str, x: i128, y: i128) -> Outcome {
        if y == 0 && matches!(op, "%" | "div" | "quot") {
            return stops("E04103");
        }
        self.outcome(match op {
            "+" => x + y,
            "-" => x - y,
            "*" => match x.checked_mul(y) {
                Some(n) => n,
                None => return overflow(),
            },
            "%" => x % y,
            "div" => x.div_euclid(y),
            "quot" => x / y,
            _ => unreachable!("{op}"),
        })
    }

    fn outcome(self, n: i128) -> Outcome {
        if (self.min..=self.max).contains(&n) {
            value(&n.to_string())
        } else {
            overflow()
        }
    }

    /// The functions that the cases call. `convert` takes any integer.
    fn declarations(self) -> String {
        let ty = self.name;
        let mut decls = String::new();
        for (i, op) in OPERATORS.iter().enumerate() {
            let expr = if op.len() == 1 {
                format!("x {op} y")
            } else {
                format!("{op} x y")
            };
            decls.push_str(&format!(
                "pub op{i} :: {ty} -> {ty} -> {ty}\nop{i} x y = {expr}\n\n"
            ));
        }
        // `Word.toWord8` has the type `Int -> Nat`, and `Word` has no such function.
        // A type without a sign has no unary `-`.
        let neg = if self.min == 0 { "0 - x" } else { "-x" };
        let convert = match ty {
            "Word" => "Word.toWord64 n".to_owned(),
            _ if self.min == 0 => format!("Word.to{ty} n"),
            _ => format!("Int.to{ty} n"),
        };
        decls
            + &format!(
                "pub neg :: {ty} -> {ty}\nneg x = {neg}\n\npub convert :: Int -> {ty}\nconvert n = {convert}\n\n"
            )
    }

    /// The calls with the ends of the range, the numbers next to them, and -1 to 1.
    fn cases(self) -> Vec<Case> {
        let Self { min, max, .. } = self;
        let numbers = BTreeSet::from([min - 1, min, min + 1, -1, 0, 1, max - 1, max, max + 1]);
        let case = |function: &str, args: &[i128], expected| Case {
            function: function.to_owned(),
            args: args.to_vec(),
            expected,
        };
        let mut cases: Vec<_> = numbers
            .iter()
            .map(|n| case("convert", &[*n], self.outcome(*n)))
            .collect();
        let inside = || numbers.iter().filter(|n| (min..=max).contains(n));
        for x in inside() {
            cases.push(case("neg", &[*x], self.outcome(-x)));
            for y in inside() {
                for (i, op) in OPERATORS.iter().enumerate() {
                    cases.push(case(&format!("op{i}"), &[*x, *y], self.result(op, *x, *y)));
                }
            }
        }
        cases
    }
}

/// A call of a function of `Fixed::declarations`.
struct Case {
    function: String,
    args: Vec<i128>,
    expected: Outcome,
}

impl std::fmt::Display for Case {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.function)?;
        self.args.iter().try_for_each(|n| write!(f, " ({n})"))
    }
}

/// `n` as a value that the host passes.
fn host_integer(n: i128) -> Value {
    Value::Int(BigInt::from_decimal(&n.to_string(), &mut Unmetered).expect("an integer"))
}

/// `actual` for each case that differs from what is expected.
fn assert_cases(label: &str, cases: &[Case], mut run: impl FnMut(usize, &Case) -> Outcome) {
    let wrong: Vec<_> = cases
        .iter()
        .enumerate()
        .map(|(i, case)| (case, run(i, case)))
        .filter(|(case, actual)| case.expected != *actual)
        .map(|(case, actual)| format!("{case}: expected {:?}, got {actual:?}", case.expected))
        .collect();
    assert!(wrong.is_empty(), "{label}:\n{}", wrong.join("\n"));
}

/// A module that the evaluator runs again and again.
fn load(src: &str) -> LoadedProgram {
    embed_engine()
        .load_memory_project(&project(src))
        .unwrap_or_else(|bag| panic!("{}\n{src}", render(&bag, src)))
}

fn call(program: &LoadedProgram, function: &str, args: Vec<Value>) -> Outcome {
    match program.call_function(function, args) {
        Ok(outcome) => Outcome::Value(show(&outcome.result.value)),
        Err(bag) => Outcome::Stops(error_codes(&bag).join(" ")),
    }
}

#[test]
fn adr0144_a6_fixed_width_boundaries_agree_in_evaluator_and_vm() {
    for ty in FIXED {
        let src = format!("{IMPORTS}{}", ty.declarations());
        let mut cases = ty.cases();
        let args = |case: &Case| {
            case.args
                .iter()
                .map(|n| host_integer(*n))
                .collect::<Vec<_>>()
        };
        let program = load(&src);
        assert_cases(&format!("evaluator, {}", ty.name), &cases, |_, case| {
            call(&program, &case.function, args(case))
        });
        // The mSSA VM does not calculate `div` and `quot`.
        cases.retain(|case| !matches!(case.function.as_str(), "op4" | "op5"));
        assert_cases(&format!("mSSA VM, {}", ty.name), &cases, |_, case| {
            vm_call(&src, &case.function, args(case))
        });
    }
}

/// A library with the function `row<i>` for each case.
fn case_functions(ty: Fixed, cases: &[Case]) -> String {
    let mut src = format!("{IMPORTS}{}", ty.declarations());
    for (i, call) in cases.iter().enumerate() {
        src.push_str(&format!(
            "pub row{i} :: Unit -> {}\nrow{i} () = {call}\n\n",
            ty.name
        ));
    }
    src
}

#[cfg(all(unix, not(target_env = "musl")))]
#[test]
fn adr0144_a6_fixed_width_boundaries_agree_in_native_code() {
    let Some(target) = host_target().and_then(|target| TargetTriple::parse(target).ok()) else {
        return;
    };
    for ty in FIXED {
        let cases = ty.cases();
        let rows = |row: fn(usize) -> String| (0..cases.len()).map(row).collect::<String>();
        let main = format!(
            r#"#include <stdint.h>
#include <stdio.h>
{}extern void __mimoid_set_limits(int64_t, int64_t, int64_t);
extern int64_t __mimoid_last_error(void);
static int64_t (*rows[])(int64_t) = {{ {} }};
int main(void) {{
  for (unsigned i = 0; i < sizeof rows / sizeof *rows; i++) {{
    __mimoid_set_limits(1000000, 1000, 0);
    int64_t n = rows[i](0);
    long long error = __mimoid_last_error();
    if (error) printf("error %lld\n", error);
    else printf("{}\n", ({})n);
  }}
  return 0;
}}
"#,
            rows(|i| format!("extern int64_t row{i}(int64_t);\n")),
            rows(|i| format!("row{i}, ")),
            if ty.min == 0 { "%llu" } else { "%lld" },
            if ty.min == 0 {
                "unsigned long long"
            } else {
                "long long"
            },
        );
        let out = run_library(&library(&case_functions(ty, &cases), target), &main);
        let actual: Vec<_> = out
            .lines()
            .map(|line| match line.strip_prefix("error ") {
                Some(error) => runtime_error(error),
                None => value(line),
            })
            .collect();
        assert_eq!(actual.len(), cases.len(), "{}", ty.name);
        assert_cases(&format!("native code, {}", ty.name), &cases, |i, _| {
            actual[i].clone()
        });
    }
}

#[test]
fn adr0144_a6_fixed_width_boundaries_agree_in_wasm() {
    for ty in FIXED {
        // No function makes a `Nat` from a `Word`, so `wasmtime` shows its values.
        let is_word = ty.name == "Word";
        let (values, stopped): (Vec<_>, Vec<_>) = ty
            .cases()
            .into_iter()
            .partition(|case| !is_word && matches!(case.expected, Outcome::Value(_)));
        let from = match ty.name {
            "Word" => "0",
            _ if ty.min == 0 => &format!("Word.from{} x", ty.name),
            _ => &format!("Int.from{} x", ty.name),
        };
        let number = if ty.min == 0 { "Nat" } else { "Int" };
        // The parser limits the depth of an expression.
        let mut texts = String::new();
        let parts: Vec<_> = values
            .chunks(20)
            .enumerate()
            .map(|(i, part)| {
                let calls: Vec<_> = part.iter().map(|call| format!("text ({call})")).collect();
                texts.push_str(&format!(
                    "part{i} :: String\npart{i} = {}\n\n",
                    calls.join(" ++ \" \" ++ ")
                ));
                format!("part{i}")
            })
            .collect();
        let src = format!(
            "{}text :: {} -> String\ntext x = shown ({from})\n\nshown :: {number} -> String\nshown n = show n\n\n{texts}pub main :: String\nmain = {}\n",
            case_functions(ty, &stopped),
            ty.name,
            if is_word {
                "\"\"".to_owned()
            } else {
                parts.join(" ++ \" \" ++ ")
            }
        );
        in_directory(|dir| {
            let wasm = build(dir, &src, "wasm", "wasm32-wasip1")
                .unwrap_or_else(|codes| panic!("{}: {codes}", ty.name));
            let label = format!("wasm, {}", ty.name);
            let Outcome::Value(text) = run(Command::new(wasmtime()).arg("run").arg(&wasm)) else {
                panic!("{label}: the values stop");
            };
            let actual: Vec<_> = text.split_terminator(' ').map(value).collect();
            assert_eq!(actual.len(), values.len(), "{label}");
            assert_cases(&label, &values, |i, _| actual[i].clone());
            assert_cases(&label, &stopped, |i, _| {
                let row = format!("row{i}");
                let mut command = Command::new(wasmtime());
                command.args(["run", "--invoke", &row]).arg(&wasm).arg("0");
                match run(&mut command) {
                    Outcome::Value(bits) => {
                        let bits: i64 = bits.parse().expect("64 bits");
                        value(&bits.cast_unsigned().to_string())
                    }
                    stopped => stopped,
                }
            });
        });
    }
}

#[test]
fn adr0144_a6_evaluator_checks_all_pairs_of_8_bits() {
    // Without an import, a call needs little work before the evaluator starts.
    fn check(ty: Fixed, op: &str) {
        let expr = if op.len() == 1 {
            format!("x {op} y")
        } else {
            format!("{op} x y")
        };
        let ty_name = ty.name;
        let program = load(&format!(
            "\
pub one :: {ty_name} -> {ty_name} -> {ty_name}
one x y = {expr}

pub row :: {ty_name} -> List {ty_name} -> List {ty_name}
row _ [] = []
row x (y : ys) = one x y : row x ys
"
        ));
        for x in ty.min..=ty.max {
            let mut values = Vec::new();
            let mut results = Vec::new();
            for y in ty.min..=ty.max {
                match ty.result(op, x, y) {
                    Outcome::Value(n) => {
                        values.push(host_integer(y));
                        results.push(n);
                    }
                    expected => {
                        let actual = call(&program, "one", vec![host_integer(x), host_integer(y)]);
                        assert_eq!(actual, expected, "{ty_name}: {x} {op} {y}");
                    }
                }
            }
            let expected = value(&format!("[{}]", results.join(", ")));
            let actual = call(&program, "row", vec![host_integer(x), Value::List(values)]);
            assert_eq!(actual, expected, "{ty_name}: {x} {op}");
        }
    }
    std::thread::scope(|scope| {
        for ty in FIXED.into_iter().filter(|ty| ty.name.ends_with('8')) {
            scope.spawn(move || {
                for op in OPERATORS {
                    check(ty, op);
                }
            });
        }
    });
}
