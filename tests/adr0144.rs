//! Emet ADR 0144: `Int` and `Nat` are exact integers, and the arithmetic of a fixed-width
//! integer stops when the result leaves the range of its type.

#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::check::check_module;
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::{DiagnosticBag, SourceMap, format_human};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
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
    let config = EvalConfig::default();
    let build = BuildConfig::default();
    match compile_and_run_compiled(FILE, src, "main", vec![], &config, &build) {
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

/// Builds `src` in `dir` for `target`. The codes of the errors when the build fails.
fn build(dir: &Path, src: &str, emit: &str, target: &str) -> Result<PathBuf, String> {
    let input = dir.join("main.emet");
    std::fs::write(&input, src).expect("write source");
    let artifact = dir.join("main.out");
    let output = Command::new(env!("CARGO_BIN_EXE_emet"))
        .arg("build")
        .arg(&input)
        .args(["--emit", emit, "--target", target, "-o"])
        .arg(&artifact)
        .output()
        .expect("run emet build");
    if output.status.success() {
        return Ok(artifact);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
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

/// What an executable does. The runtime errors have the codes of the evaluator.
fn run(mut command: Command) -> Outcome {
    let output = command.output().expect("run the program");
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
        (Some(error), Some(70)) if stdout.is_empty() => stops(match error {
            "6" => "E04104",
            "10" => "E04103",
            "12" => "E04109",
            other => return Outcome::Stops(format!("runtime error {other}")),
        }),
        (_, code) => Outcome::Stops(format!("exit {code:?}, stdout {stdout:?}, stderr {stderr}")),
    }
}

/// The native program, or the wasm program. `None` when the host has no native target.
fn compiled(src: &str, is_wasm: bool) -> Option<Outcome> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let wasmtime = if is_wasm { Some(wasmtime()) } else { None };
    let (emit, target) = if is_wasm {
        ("wasm", "wasm32-wasip1")
    } else {
        ("exe", host_target()?)
    };
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("emet_adr0144_{}_{next}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create a directory");
    let outcome = match build(&dir, src, emit, target) {
        Ok(artifact) => run(match wasmtime {
            Some(wasmtime) => {
                let mut command = Command::new(wasmtime);
                command.arg("run").arg(artifact);
                command
            }
            None => Command::new(artifact),
        }),
        Err(codes) => Outcome::Stops(codes),
    };
    let _ = std::fs::remove_dir_all(&dir);
    Some(outcome)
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

/// The integers next to the ends of the immediates and of the machine integers.
fn boundaries() -> Vec<BigInt> {
    let one = BigInt::from_i64(1);
    let mut out = Vec::new();
    for exponent in [31, 62, 63, 64] {
        let power = (0..exponent).fold(one.clone(), |n, _| n.add(&n));
        for n in [
            power.add(&BigInt::from_i64(-1)),
            power.clone(),
            power.add(&one),
        ] {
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
    let same = "same :: a -> a -> Bool\nsame x y = x == y\n";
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
    let max = "((2 ** 4095 - 1) + 2 ** 4095)";
    assert_rows(&[
        (&pow, "Int", "f 2 4096", stops("E04104")),
        (&pow, "Int", "f 2 (-1)", stops("E02101")),
        ("", "Int", &format!("{max} + 1"), stops("E04104")),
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

same :: a -> a -> Bool
same x y = x == y
";
    rejected(forall, "Bool", "use same", "E09008");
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
