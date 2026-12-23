//! Emet ADR 0144: `Int` and `Nat` are exact integers, and the arithmetic of a fixed-width
//! integer stops when the result leaves the range of its type.

use emet::check::check_module;
use emet::diagnostic::{DiagnosticBag, SourceMap, format_human};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;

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

/// Runs `main = expr` with each declaration, type, and expression, and compares the results.
fn assert_rows(rows: &[(&str, &str, &str, Outcome)]) {
    let wrong: Vec<String> = rows
        .iter()
        .filter_map(|(decls, ty, expr, expected)| {
            let actual = tree(&program(decls, ty, expr));
            (actual != *expected)
                .then(|| format!("{expr} :: {ty}: expected {expected:?}, got {actual:?}\n{decls}"))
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
    assert_rows(&[(
        &open,
        "Int8",
        "f (Int.toInt8 7) (Int.toInt8 2)",
        stops("E02101"),
    )]);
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
