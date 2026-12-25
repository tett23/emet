//! Emet ADR 0146: `Float` and `Double` are the binary32 and binary64 numbers of IEEE 754.
//!
//! These tests run the evaluator and the mSSA VM. `tests/adr0146_targets.rs` runs native code
//! and WebAssembly.

use emet::check::check_module;
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::{DiagnosticBag, Severity, SourceMap, format_human};
use emet::eval::{DoubleBits, EvalConfig, FloatBits, Value, compile_and_eval, show_value};
use emet::numeric::{BigInt, BigNat, BigRat, Unmetered};
use emet::syntax::parse_module;

const FILE: &str = "adr0146.emet";

const IMPORTS: &str = "\
import std::Double
import std::Enum
import std::Float
import std::Fractional
import std::Integral
import std::List
import std::Num
import std::Ord
import std::Real
import std::RealFrac

";

fn render(bag: &DiagnosticBag, src: &str) -> String {
    format_human(&bag.resolve(), &SourceMap::new().with(FILE, src), false)
}

fn check(src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(FILE, src, &mut bag) {
        check_module(FILE, src, &module, &mut bag);
    }
    bag
}

fn error_codes(bag: &DiagnosticBag) -> Vec<String> {
    bag.resolve()
        .iter()
        .filter(|d| d.severity() == Severity::Error)
        .map(|d| d.code().to_string())
        .collect()
}

/// The result of `main args` in the evaluator and in the mSSA VM, which agree.
fn run(src: &str, args: &[Value]) -> Result<Value, DiagnosticBag> {
    let checked = check(src);
    assert!(
        !checked.has_errors(false),
        "`emet check` rejects a program:\n{}\n{src}",
        render(&checked, src)
    );
    let config = EvalConfig::default();
    let tree = compile_and_eval(FILE, src, "main", args.to_vec(), &config);
    let build = BuildConfig::default();
    let vm = compile_and_run_compiled(FILE, src, "main", args.to_vec(), &config, &build);
    match (tree, vm) {
        (Ok(tree), Ok(vm)) => {
            assert_eq!(tree.value, vm.value, "the VM has another result:\n{src}");
            Ok(tree.value)
        }
        (Err(tree), Err(vm)) => {
            assert_eq!(error_codes(&tree), error_codes(&vm), "{src}");
            Err(tree)
        }
        (Ok(_), Err(bag)) => panic!("the VM fails:\n{}\n{src}", render(&bag, src)),
        (Err(bag), Ok(_)) => panic!("the evaluator fails:\n{}\n{src}", render(&bag, src)),
    }
}

fn value(src: &str, args: &[Value]) -> Value {
    run(src, args).unwrap_or_else(|bag| panic!("{}\n{src}", render(&bag, src)))
}

/// The result of `main` in the evaluator.
fn evaluated(src: &str) -> Value {
    compile_and_eval(FILE, src, "main", Vec::new(), &EvalConfig::default())
        .unwrap_or_else(|bag| panic!("{}\n{src}", render(&bag, src)))
        .value
}

/// Checks the text of `show` for each expression of its type. The evaluator and the mSSA VM
/// have the same values. The VM has no `show` for lists, tuples, and `data` types.
fn shows(decls: &str, cases: &[(&str, &str, &str)]) {
    let mut src = format!("{IMPORTS}{decls}\n");
    for (i, (ty, expr, _)) in cases.iter().enumerate() {
        src.push_str(&format!("v{i} :: {ty}\nv{i} = {expr}\n\n"));
    }
    let types: Vec<&str> = cases.iter().map(|(ty, ..)| *ty).collect();
    let names: Vec<String> = (0..cases.len()).map(|i| format!("v{i}")).collect();
    let (types, values) = (types.join(", "), names.join(", "));
    value(
        &format!("{src}pub main :: ({types})\nmain = ({values})\n"),
        &[],
    );
    let texts: Vec<String> = names.iter().map(|name| format!("show {name}")).collect();
    let src = format!(
        "{src}pub main :: List String\nmain = [{}]\n",
        texts.join(", ")
    );
    for ((ty, expr, expected), text) in cases.iter().zip(items(evaluated(&src))) {
        assert_eq!(
            text,
            Value::String((*expected).to_owned()),
            "{expr} :: {ty}"
        );
    }
}

/// Checks that `v :: ty`, `v = expr` has the errors `codes`, and that their text has `part`.
fn rejects(decls: &str, ty: &str, expr: &str, codes: &[&str], part: &str) {
    let src = format!("{IMPORTS}{decls}\npub v :: {ty}\nv = {expr}\n");
    let bag = check(&src);
    let text = render(&bag, &src);
    assert_eq!(error_codes(&bag), codes, "{expr} :: {ty}\n{text}");
    assert!(text.contains(part), "no `{part}` in:\n{text}");
}

fn double(x: f64) -> Value {
    Value::Double(DoubleBits::new(x))
}

fn float(x: f32) -> Value {
    Value::Float(FloatBits::new(x))
}

/// Pseudorandom bits from a fixed seed.
struct Bits(u64);

impl Bits {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// The exact value of a finite number.
fn exact(x: f64) -> BigRat {
    let bits = x.to_bits();
    let fraction = bits & ((1 << 52) - 1);
    let (m, e) = match (bits >> 52) & 0x7ff {
        0 => (fraction, -1074),
        biased => (fraction | 1 << 52, biased as i64 - 1075),
    };
    let two = BigNat::from_u64(2);
    let power = |e: i64| {
        let exponent = BigNat::from_u64(e.max(0) as u64);
        two.checked_pow(&exponent, &mut Unmetered)
            .expect("a small power")
    };
    let m = BigNat::from_u64(m).checked_mul(&power(e), &mut Unmetered);
    let m = BigInt::from_nat(m.expect("a small number"));
    let m = if x.is_sign_negative() { m.negate() } else { m };
    BigRat::new(m, power(-e), &mut Unmetered).expect("a denominator")
}

/// Checks that `rounded` is the nearest number to `exact_value`, or the even one of two. The
/// numbers next to `rounded` are `below` and `above`.
fn assert_nearest(rounded: f64, below: f64, above: f64, exact_value: &BigRat, what: &str) {
    let half =
        BigRat::new(BigInt::one(), BigNat::from_u64(2), &mut Unmetered).expect("a denominator");
    let middle = |x: f64| {
        let sum = exact(x)
            .checked_add(&exact(rounded), &mut Unmetered)
            .expect("a sum");
        sum.checked_mul(&half, &mut Unmetered).expect("a product")
    };
    if below.is_finite() {
        assert!(
            *exact_value >= middle(below),
            "{what} is less than {rounded:e}"
        );
    }
    if above.is_finite() {
        assert!(
            *exact_value <= middle(above),
            "{what} is more than {rounded:e}"
        );
    }
}

fn assert_nearest_f64(rounded: f64, exact_value: &BigRat, what: &str) {
    assert_nearest(
        rounded,
        rounded.next_down(),
        rounded.next_up(),
        exact_value,
        what,
    );
    let is_tie = |other: f64| {
        other.is_finite()
            && exact(other)
                .checked_add(&exact(rounded), &mut Unmetered)
                .is_ok_and(|sum| Ok(sum) == exact_value.checked_add(exact_value, &mut Unmetered))
    };
    if is_tie(rounded.next_down()) || is_tie(rounded.next_up()) {
        assert_eq!(rounded.to_bits() % 2, 0, "{what} is halfway");
    }
}

fn assert_nearest_f32(rounded: f32, exact_value: &BigRat, what: &str) {
    let (below, above) = (f64::from(rounded.next_down()), f64::from(rounded.next_up()));
    let rounded_64 = f64::from(rounded);
    assert_nearest(rounded_64, below, above, exact_value, what);
    let is_tie = |other: f64| {
        other.is_finite()
            && exact(other)
                .checked_add(&exact(rounded_64), &mut Unmetered)
                .is_ok_and(|sum| Ok(sum) == exact_value.checked_add(exact_value, &mut Unmetered))
    };
    if is_tie(below) || is_tie(above) {
        assert_eq!(rounded.to_bits() % 2, 0, "{what} is halfway");
    }
}

fn boundaries_f64() -> Vec<f64> {
    vec![
        0.0,
        -0.0,
        5e-324,
        f64::MIN_POSITIVE,
        f64::MIN_POSITIVE.next_down(),
        f64::MAX,
        -f64::MAX,
        1.0,
        2.0,
        0.5,
        2f64.powi(53),
        2f64.powi(-60),
        0.1,
        1e7,
        1e7f64.next_down(),
        1e23,
        1e23f64.next_down(),
        1e23f64.next_up(),
    ]
}

fn boundaries_f32() -> Vec<f32> {
    vec![
        0.0,
        -0.0,
        1e-45,
        f32::MIN_POSITIVE,
        f32::MIN_POSITIVE.next_down(),
        f32::MAX,
        -f32::MAX,
        1.0,
        2.0,
        0.5,
        2f32.powi(24),
        2f32.powi(-60),
        0.1,
        1e7,
        1e7f32.next_down(),
        1e23,
        1e23f32.next_down(),
        1e23f32.next_up(),
    ]
}

fn list(xs: impl IntoIterator<Item = Value>) -> Value {
    Value::List(xs.into_iter().collect())
}

fn items(value: Value) -> Vec<Value> {
    match value {
        Value::List(items) | Value::Tuple(items) => items,
        other => panic!("not a list: {other:?}"),
    }
}

#[test]
fn adr0146_i1_programs_without_floats_are_unchanged() {
    shows(
        "",
        &[
            ("Rat", "1.5", "3/2"),
            ("Rat", "1 / 2", "1/2"),
            ("List Rat", "[1, 2.5]", "[1, 5/2]"),
            ("Rat", "2 ** 3 / 3", "8/3"),
            ("Rat", "Fractional.fromRational 0.5", "1/2"),
            ("Rat", "realToFrac 3", "3"),
            ("Rat", "Fractional.recip 2.5", "2/5"),
        ],
    );
    // The VM has no function for `round`.
    let src = "pub main :: Int\nmain = round 2.5\n";
    assert_eq!(evaluated(src), Value::Int(BigInt::from_i64(3)));
    // A type of the user with one of the names stays a type of the user.
    let program = |class: &str, text: &str, float: &str| {
        format!(
            "\
pub data Double = D Int | E Double

pub data Float = F Rat deriving (Eq, Show)

{class}
  {text} (D n) = \"D\" ++ show n
  {text} (E d) = \"E\" ++ {text} d
}}

twice :: {} a => a -> String
twice x = {text} x ++ {text} x

pub main :: (String, String, Bool)
main = (twice (E (D 1)), {float}, F 1 == F 1.0)
",
            if text == "show" { "Show" } else { "Named" }
        )
    };
    let expected = Value::Tuple(vec![
        Value::String("ED1ED1".to_owned()),
        Value::String("F 3/2".to_owned()),
        Value::Bool(true),
    ]);
    let src = program("instance Show Double where {", "show", "show (F 1.5)");
    assert_eq!(evaluated(&src), expected);
    // The VM has no instances of `Show` that a program writes or derives.
    let class = "class Named a where {\n  name :: a -> String\n}\n\ninstance Named Double where {";
    assert_eq!(value(&program(class, "name", "\"F 3/2\""), &[]), expected);
}

#[test]
fn adr0146_i2_literals_take_the_expected_type() {
    let decls = "\
data Point = Point { px :: Double, py :: Float } deriving (Show)

half :: Double -> Double
half x = x / 2

scale :: Double -> Double
scale x = (x + 1 / 3) * 2

mixed :: Double -> Double
mixed x = 1 - x * 0.1

pick :: Bool -> Double
pick b = b ? 1 : 2.5

name :: Int -> Float
name n = case n of {
  0 -> 0.1
  _ -> n > 1 ? -1 : 2 / 4
}

local :: Double -> Double
local x = y x
  where {
    y n = Double.sqrt n + 1
  }

twice :: Num a => a -> a
twice x = x + x

halves :: List Double
halves = [1, 2]
";
    shows(
        decls,
        &[
            ("Double", "3", "3.0"),
            ("Double", "0.1 + 0.2", "0.30000000000000004"),
            ("Float", "0.1 + 0.2", "0.3"),
            ("Double", "-(1 / 3)", "-0.3333333333333333"),
            ("Double", "scale 1", "2.6666666666666665"),
            ("Double", "mixed 1", "0.9"),
            ("Double", "pick True", "1.0"),
            (
                "(Float, Float, Float)",
                "(name 0, name 1, name 2)",
                "(0.1, 0.5, -1.0)",
            ),
            ("Maybe Double", "Just 1.5", "Just 1.5"),
            ("List Double", "[1, 2.5]", "[1.0, 2.5]"),
            ("List Double", "1 : [2] ++ [3]", "[1.0, 2.0, 3.0]"),
            ("(Double, Int, Rat)", "(1, 1, 1)", "(1.0, 1, 1)"),
            (
                "List (Maybe Float)",
                "[Just 1, Nothing]",
                "[Just 1.0, Nothing]",
            ),
            ("Point", "Point { px = 1, py = 0.1 }", "Point 1.0 0.1"),
            ("Double", "local 4", "3.0"),
            ("Double", "twice 1.5", "3.0"),
            ("Int", "twice 3", "6"),
            (
                "List Double",
                "List.map (\\x -> x / 2) halves",
                "[0.5, 1.0]",
            ),
            ("List Double", "List.map half [1, 2]", "[0.5, 1.0]"),
            ("Double", "Double.fromIntegral 3 / 2", "1.5"),
        ],
    );
    // The type of the result does not fix the type of the elements, which are no `Double`.
    rejects(
        "",
        "List Double",
        "List.map (\\x -> x / 2) [1, 2]",
        &["E02101"],
        "Double.fromIntegral",
    );
}

#[test]
fn adr0146_i2_no_implicit_conversion() {
    let decls = "\
x :: Double
x = 1

y :: Float
y = 1

n :: Int
n = 1

r :: Rat
r = 1
";
    let from_integral = "Double.fromIntegral";
    for (expr, part) in [
        ("n", from_integral),
        ("x + n", from_integral),
        ("n * x", from_integral),
        ("x + r", "Double.fromRational"),
        ("x + y", "Double.float2Double"),
        ("y", "Double.float2Double"),
        ("x % x", "%"),
        ("x ** x", "**"),
        ("x ** 2", "**"),
        ("x ** n", ""),
        ("2 ** 3", ""),
    ] {
        rejects(decls, "Double", expr, &["E02101"], part);
    }
    rejects(decls, "Float", "x", &["E02101"], "Float.double2Float");
    rejects(decls, "Rat", "x", &["E02101"], "Rat");
    // A literal has no type of the number that is found later.
    rejects(decls, "Rat", "1.5 + r + x", &["E02101"], "Double");
}

/// Parts of a value that have no common type are an error at the part, and the type of the
/// first one is not used for all of them.
#[test]
fn adr0146_i2_parts_have_one_type() {
    let decls = "\
data T = A | B

data R a where {
  IntR :: R Int
  StrR :: R String
}

t :: T
t = A

m :: Nat
m = 7

n :: Int
n = 0 - 5

x :: Double
x = 2.5

w :: Word8
w = 9

-- The pattern makes `a` and `Int` equal inside the second branch.
known :: R a -> a -> List a
known r y = (case r of { StrR -> [y]; IntR -> [y + 1] }) ++ [y]
";
    let double_nat = "`Nat` and `Double`";
    let text_nat = "`Nat` and `String`";
    for (expr, part) in [
        ("show ([m] ++ [x])", "`List Nat` and `List Double`"),
        ("show ([m] ++ [\"s\"])", "`List Nat` and `List String`"),
        ("(\\a -> a ++ m) \"s\"", "`++` requires"),
        ("show ((case t of { A -> [m]; B -> [x] }) ++ [])", "Double"),
        (
            "show y\n  where {\n    y = case t of { A -> m; B -> x }\n  }",
            double_nat,
        ),
        (
            "show (f 1)\n  where {\n    f 1 = m\n    f _ = \"s\"\n  }",
            text_nat,
        ),
        (
            "show (f t)\n  where {\n    f A = m\n    f B = x\n  }",
            double_nat,
        ),
        (
            "show (f 1)\n  where {\n    f k\n      | k > 3 = m\n      | otherwise = \"s\"\n  }",
            text_nat,
        ),
        (
            "f A m\n  where {\n    f A y = String.fromNat y\n    f B y = y ++ \"s\"\n  }",
            "expected",
        ),
        (
            "y ++ \"s\"\n  where {\n    y = f t\n    f _ = m\n  }",
            "Nat",
        ),
    ] {
        let decls = format!("import std::String\n{decls}");
        rejects(&decls, "String", expr, &["E02101"], part);
    }
    let endless = "(\\a -> show (a ++ [a])) []";
    let codes = ["E02114", "E02101"];
    rejects(decls, "String", endless, &codes, "expected `List");
    // The widest type of the equations is the type of the function.
    let equations = "f t\n  where {\n    f A = 1\n    f B = n\n  }";
    rejects(
        decls,
        "Nat",
        equations,
        &["E02101"],
        "expected `Nat`, found `Int`",
    );
    for (ty, expr, expected) in [
        ("Int", equations, "1"),
        (
            "Word8",
            "f t\n  where {\n    f A = 1\n    f B = w\n  }",
            "1",
        ),
        // The literal makes `k` a `Nat`, and the call passes an `Int`.
        (
            "Int",
            "f 9\n  where {\n    f k = k == 0 ? 0 : f (k - 1)\n  }",
            "0",
        ),
        ("List Int", "known IntR n", "[-4, -5]"),
        ("List Rat", "[m] ++ [1 / 2]", "[7, 1/2]"),
        (
            "Int",
            "y\n  where {\n    y = case t of { A -> m; B -> n }\n  }",
            "7",
        ),
    ] {
        let src = format!("{IMPORTS}{decls}\npub main :: {ty}\nmain = {expr}\n");
        let value = run(&src, &[]).unwrap_or_else(|bag| panic!("{}", render(&bag, &src)));
        assert_eq!(show_value(&value), expected, "{expr} :: {ty}");
    }
}

/// A literal in the place of a type variable has the type that a caller gives the variable.
#[test]
fn adr0146_i2_literals_of_type_variables() {
    let decls = "\
half :: Fractional a => a -> a
half x = x / 2

-- The constraint of `RealFrac` has `Fractional` and `Num` above it.
tenth :: RealFrac a => a
tenth = 0.1

next :: Num a => a -> a
next x = 1 + x * 2

-- The calls give their types to the literals of `half`.
quarter :: Fractional a => a -> a
quarter x = half (half x)

minus :: Num a => a
minus = -0

parts :: Fractional a => a -> List a
parts x = [1.5, x, -2]

box :: Num a => Bool -> Maybe a
box b = b ? Just 3 : Nothing

unbox :: Maybe Int -> Int
unbox m = case m of { Just x -> x; Nothing -> n }

pair :: (Num a, Fractional b) => (a, b)
pair = (3, 0.5)

name :: (Eq a, Num a) => a -> Int
name x = case x of {
  0 -> 1
  -1 -> 2
  _ -> 3
}

kind :: (Eq a, Fractional a) => a -> Int
kind 0.1 = 1
kind 2 = 2
kind _ = 3

isLarge :: (Ord a, Num a) => a -> Bool
isLarge x = x > 100

local :: Fractional a => a -> a
local x = go x
  where {
    go :: Fractional b => b -> b
    go y = y + 0.1
  }

r :: Rat
r = 3

n :: Int
n = 3
";
    shows(
        decls,
        &[
            ("Double", "half 3", "1.5"),
            ("Float", "half 3", "1.5"),
            ("Rat", "half r", "3/2"),
            ("Double", "quarter 3", "0.75"),
            ("Rat", "quarter r", "3/4"),
            ("Double", "tenth", "0.1"),
            ("Float", "tenth", "0.1"),
            ("Rat", "tenth", "1/10"),
            ("Int", "next n", "7"),
            ("Double", "next 0.1", "1.2"),
            ("Double", "minus", "-0.0"),
            ("Float", "Fractional.recip minus", "-Infinity"),
            ("List Double", "parts 0", "[1.5, 0.0, -2.0]"),
            ("Maybe Float", "box True", "Just 3.0"),
            ("Int", "unbox (box True)", "3"),
            ("(Int, Float)", "pair", "(3, 0.5)"),
            ("Int", "name (0 - Double.infinity)", "3"),
            ("Int", "name (Num.negate (0.0 * Double.sqrt 2))", "1"),
            ("Int", "name (Num.negate (Float.sqrt 1))", "2"),
            ("Int", "name (n - 3)", "1"),
            ("Int", "name (r - 4)", "2"),
            ("Int", "kind (0.2 / Double.sqrt 4)", "1"),
            ("Int", "kind (Float.sqrt 4)", "2"),
            ("Int", "kind (r / 30)", "1"),
            ("Int", "kind (r - 1)", "2"),
            ("Bool", "isLarge (Double.sqrt 10201)", "True"),
            ("Bool", "isLarge n", "False"),
            ("Double", "local 0.2", "0.30000000000000004"),
            ("Rat", "local r", "31/10"),
        ],
    );
    // A `Float` literal is not rounded to a `Double` first.
    shows(
        "tie :: Fractional a => a\ntie = 1.000000059604644775390625867361737988403547205962240695953369140625\n",
        &[
            ("Float", "tie", "1.0000001"),
            ("Double", "tie", "1.0000000596046448"),
        ],
    );
    rejects(
        "f :: Num a => a -> a\nf x = x + 0.5\n",
        "Int",
        "1",
        &["E02101"],
        "",
    );
    rejects("f :: a -> a\nf x = 1\n", "Int", "1", &["E02101"], "");
}

/// No literal has a type with a written instance of `Num` or a fixed-width integer type.
#[test]
fn adr0146_i2_callers_with_other_types_are_rejected() {
    let decls = "\
data V = V Int

instance Num V where {
  abs x = x
  negate x = x
  signum x = x
}

next :: Num a => a -> a
next x = x + 1

-- `twice` has the literal of a function that is defined after it.
twice :: Num b => b -> b
twice y = later (later y)

later :: Num a => a -> a
later x = next x

same :: Num a => a -> a
same x = Num.abs x

w :: Word8
w = 1
";
    let import = "import std::Word\n\n";
    let decls = format!("{import}{decls}");
    for (ty, expr) in [
        ("V", "next (V 1)"),
        ("V", "twice (V 1)"),
        ("Word8", "next w"),
        ("Word8", "twice w"),
    ] {
        rejects(&decls, ty, expr, &["E02101"], "numeric literal");
    }
    let src =
        format!("{IMPORTS}{decls}\npub v :: V\nv = same (V 1)\n\npub u :: Word8\nu = same w\n");
    let bag = check(&src);
    assert!(!bag.has_errors(false), "{}", render(&bag, &src));
}

#[test]
fn adr0146_i3_results_are_correctly_rounded() {
    let decls = "\
orZero :: Maybe Float -> Float
orZero x = case x of {
  Just x -> x
  Nothing -> 0
}

halfway :: Float
halfway = orZero (read \"1.000000059604644775390625\")

aboveHalfway :: Float
aboveHalfway = orZero (read \"1.000000059604644775390626\")

tiny :: Rat
tiny = -(1 / 10 ** 400)
";
    shows(
        decls,
        &[
            ("Double", "1e400", "Infinity"),
            ("Double", "-1e400", "-Infinity"),
            ("Double", "1e-400", "0.0"),
            ("Double", "-0.0", "-0.0"),
            ("Double", "1.7976931348623157e308", "1.7976931348623157e308"),
            ("Double", "5e-324", "5.0e-324"),
            ("Float", "16777217", "1.6777216e7"),
            ("Float", "Float.fromIntegral 9007199791611905", "9.0072e15"),
            (
                "Float",
                "Float.fromIntegral 9007199791611904",
                "9.007199e15",
            ),
            (
                "Double",
                "Double.fromIntegral 9007199254740993",
                "9.007199254740992e15",
            ),
            ("Double", "Double.fromIntegral (10 ** 5000)", "Infinity"),
            ("Float", "Float.fromIntegral (-(10 ** 5000))", "-Infinity"),
            // Rounding to binary64 first would give `1.0`.
            (
                "Float",
                "Float.fromRational (1 + 1 / 2 ** 24 + 1 / 2 ** 60)",
                "1.0000001",
            ),
            ("Float", "halfway", "1.0"),
            ("Float", "aboveHalfway", "1.0000001"),
            ("Double", "Double.fromRational (-1.5)", "-1.5"),
            ("Double", "Double.fromRational 0", "0.0"),
            ("Double", "Double.fromRational tiny", "-0.0"),
            ("Float", "Fractional.fromRational tiny", "-0.0"),
            ("Double", "Double.sqrt 2", "1.4142135623730951"),
            ("Double", "Double.sqrt (-1)", "NaN"),
            ("Double", "Double.sqrt (-0.0)", "-0.0"),
            ("Float", "Float.double2Float 0.1", "0.1"),
            ("Float", "Float.double2Float 1e300", "Infinity"),
            ("Double", "Double.float2Double 0.1", "0.10000000149011612"),
        ],
    );
    rejects(
        "",
        "Double",
        "Double.fromRational (1 / 0)",
        &["E04103"],
        "zero",
    );
    rejects(
        "",
        "Double",
        "Double.fromRational (2 ** 0.5)",
        &["E02101"],
        "exponent",
    );
}

#[test]
fn adr0146_i3_arithmetic_rounds_once() {
    let src = format!(
        "{IMPORTS}
doubles :: (Double, Double) -> List Double
doubles (x, y) = [x + y, x - y, x * y, x / y, Double.sqrt x]

floats :: (Float, Float) -> List Float
floats (x, y) = [x + y, x - y, x * y, x / y, Float.sqrt x]

pub main :: List (Double, Double) -> List (Float, Float) -> (List (List Double), List (List Float))
main xs ys = (List.map doubles xs, List.map floats ys)
"
    );
    let mut bits = Bits(88_172_645_463_325_252);
    let mut doubles = Vec::new();
    let mut floats = Vec::new();
    for i in 0..400 {
        // The exponents are near each other, so that sums round.
        let exponent = |bits: &mut Bits, bias: u64| (bias - 20 + bits.next() % 40) << 52;
        let fraction = |bits: &mut Bits| bits.next() >> 12;
        let x = f64::from_bits(exponent(&mut bits, 1023) | fraction(&mut bits));
        let y = f64::from_bits(exponent(&mut bits, 1023) | fraction(&mut bits));
        // Half of the quotients are subnormal.
        let y = if i % 2 == 0 { y } else { y * 2f64.powi(1000) };
        doubles.push((if i % 2 == 0 { x } else { x * 2f64.powi(-40) }, y));
        let exponent = |bits: &mut Bits, bias: u32| (bias - 12 + bits.next() as u32 % 24) << 23;
        let fraction = |bits: &mut Bits| bits.next() as u32 >> 9;
        let x = f32::from_bits(exponent(&mut bits, 127) | fraction(&mut bits));
        let y = f32::from_bits(exponent(&mut bits, 127) | fraction(&mut bits));
        let y = if i % 2 == 0 { y } else { y * 2f32.powi(100) };
        floats.push((if i % 2 == 0 { x } else { x * 2f32.powi(-30) }, y));
    }
    let args = [
        list(
            doubles
                .iter()
                .map(|&(x, y)| Value::Tuple(vec![double(x), double(y)])),
        ),
        list(
            floats
                .iter()
                .map(|&(x, y)| Value::Tuple(vec![float(x), float(y)])),
        ),
    ];
    let mut results = items(value(&src, &args)).into_iter().map(items);
    let exact_results = |x: f64, y: f64| {
        let (x, y) = (exact(x), exact(y));
        [
            x.checked_add(&y, &mut Unmetered),
            x.checked_sub(&y, &mut Unmetered),
            x.checked_mul(&y, &mut Unmetered),
            x.checked_div(&y, &mut Unmetered),
        ]
        .map(|result| result.expect("a small number"))
    };
    let square = |x: f64| {
        exact(x)
            .checked_mul(&exact(x), &mut Unmetered)
            .expect("a small number")
    };
    for (&(x, y), results) in doubles.iter().zip(results.next().expect("doubles")) {
        let results: Vec<f64> = items(results)
            .into_iter()
            .map(|result| match result {
                Value::Double(x) => x.get(),
                other => panic!("{other:?}"),
            })
            .collect();
        for (result, exact) in results.iter().zip(exact_results(x, y)) {
            assert_nearest_f64(*result, &exact, &format!("{x:e} and {y:e}"));
        }
        let root = results[4];
        assert!(square(root.next_down()) < exact(x) && exact(x) < square(root.next_up()));
    }
    for (&(x, y), results) in floats.iter().zip(results.next().expect("floats")) {
        let results: Vec<f32> = items(results)
            .into_iter()
            .map(|result| match result {
                Value::Float(x) => x.get(),
                other => panic!("{other:?}"),
            })
            .collect();
        for (result, exact) in results
            .iter()
            .zip(exact_results(f64::from(x), f64::from(y)))
        {
            assert_nearest_f32(*result, &exact, &format!("{x:e} and {y:e}"));
        }
        let root = results[4];
        let below = square(f64::from(root.next_down()));
        let above = square(f64::from(root.next_up()));
        assert!(below < exact(f64::from(x)) && exact(f64::from(x)) < above);
    }
}

/// What GHC 9.14.1 prints for `x` and `y` of the type `Double`: the results of `==`, `/=`, `<`,
/// `<=`, `>`, `>=`, `fromEnum (compare x y) - 1`, `max x y`, `min x y`,
/// `getDown (max (Down x) (Down y))`, `getDown (min (Down x) (Down y))`, and the order of
/// `Down x` and `Down y`. NaN is `0 / 0` there.
const GHC_COMPARE: &[(&str, &str, &str)] = &[
    (
        "n",
        "n",
        "False True False False False False 1 NaN NaN NaN NaN 1",
    ),
    (
        "n",
        "inf",
        "False True False False False False 1 NaN Infinity NaN Infinity 1",
    ),
    (
        "n",
        "negInf",
        "False True False False False False 1 NaN -Infinity NaN -Infinity 1",
    ),
    (
        "n",
        "zero",
        "False True False False False False 1 NaN 0.0 NaN 0.0 1",
    ),
    (
        "n",
        "minus",
        "False True False False False False 1 NaN -0.0 NaN -0.0 1",
    ),
    (
        "n",
        "one",
        "False True False False False False 1 NaN 1.0 NaN 1.0 1",
    ),
    (
        "n",
        "low",
        "False True False False False False 1 NaN -2.5 NaN -2.5 1",
    ),
    (
        "inf",
        "n",
        "False True False False False False 1 Infinity NaN Infinity NaN 1",
    ),
    (
        "inf",
        "inf",
        "True False False True False True 0 Infinity Infinity Infinity Infinity 0",
    ),
    (
        "inf",
        "negInf",
        "False True False False True True 1 Infinity -Infinity -Infinity Infinity -1",
    ),
    (
        "inf",
        "zero",
        "False True False False True True 1 Infinity 0.0 0.0 Infinity -1",
    ),
    (
        "inf",
        "minus",
        "False True False False True True 1 Infinity -0.0 -0.0 Infinity -1",
    ),
    (
        "inf",
        "one",
        "False True False False True True 1 Infinity 1.0 1.0 Infinity -1",
    ),
    (
        "inf",
        "low",
        "False True False False True True 1 Infinity -2.5 -2.5 Infinity -1",
    ),
    (
        "negInf",
        "n",
        "False True False False False False 1 -Infinity NaN -Infinity NaN 1",
    ),
    (
        "negInf",
        "inf",
        "False True True True False False -1 Infinity -Infinity -Infinity Infinity 1",
    ),
    (
        "negInf",
        "negInf",
        "True False False True False True 0 -Infinity -Infinity -Infinity -Infinity 0",
    ),
    (
        "negInf",
        "zero",
        "False True True True False False -1 0.0 -Infinity -Infinity 0.0 1",
    ),
    (
        "negInf",
        "minus",
        "False True True True False False -1 -0.0 -Infinity -Infinity -0.0 1",
    ),
    (
        "negInf",
        "one",
        "False True True True False False -1 1.0 -Infinity -Infinity 1.0 1",
    ),
    (
        "negInf",
        "low",
        "False True True True False False -1 -2.5 -Infinity -Infinity -2.5 1",
    ),
    (
        "zero",
        "n",
        "False True False False False False 1 0.0 NaN 0.0 NaN 1",
    ),
    (
        "zero",
        "inf",
        "False True True True False False -1 Infinity 0.0 0.0 Infinity 1",
    ),
    (
        "zero",
        "negInf",
        "False True False False True True 1 0.0 -Infinity -Infinity 0.0 -1",
    ),
    (
        "zero",
        "zero",
        "True False False True False True 0 0.0 0.0 0.0 0.0 0",
    ),
    (
        "zero",
        "minus",
        "True False False True False True 0 -0.0 0.0 -0.0 0.0 0",
    ),
    (
        "zero",
        "one",
        "False True True True False False -1 1.0 0.0 0.0 1.0 1",
    ),
    (
        "zero",
        "low",
        "False True False False True True 1 0.0 -2.5 -2.5 0.0 -1",
    ),
    (
        "minus",
        "n",
        "False True False False False False 1 -0.0 NaN -0.0 NaN 1",
    ),
    (
        "minus",
        "inf",
        "False True True True False False -1 Infinity -0.0 -0.0 Infinity 1",
    ),
    (
        "minus",
        "negInf",
        "False True False False True True 1 -0.0 -Infinity -Infinity -0.0 -1",
    ),
    (
        "minus",
        "zero",
        "True False False True False True 0 0.0 -0.0 0.0 -0.0 0",
    ),
    (
        "minus",
        "minus",
        "True False False True False True 0 -0.0 -0.0 -0.0 -0.0 0",
    ),
    (
        "minus",
        "one",
        "False True True True False False -1 1.0 -0.0 -0.0 1.0 1",
    ),
    (
        "minus",
        "low",
        "False True False False True True 1 -0.0 -2.5 -2.5 -0.0 -1",
    ),
    (
        "one",
        "n",
        "False True False False False False 1 1.0 NaN 1.0 NaN 1",
    ),
    (
        "one",
        "inf",
        "False True True True False False -1 Infinity 1.0 1.0 Infinity 1",
    ),
    (
        "one",
        "negInf",
        "False True False False True True 1 1.0 -Infinity -Infinity 1.0 -1",
    ),
    (
        "one",
        "zero",
        "False True False False True True 1 1.0 0.0 0.0 1.0 -1",
    ),
    (
        "one",
        "minus",
        "False True False False True True 1 1.0 -0.0 -0.0 1.0 -1",
    ),
    (
        "one",
        "one",
        "True False False True False True 0 1.0 1.0 1.0 1.0 0",
    ),
    (
        "one",
        "low",
        "False True False False True True 1 1.0 -2.5 -2.5 1.0 -1",
    ),
    (
        "low",
        "n",
        "False True False False False False 1 -2.5 NaN -2.5 NaN 1",
    ),
    (
        "low",
        "inf",
        "False True True True False False -1 Infinity -2.5 -2.5 Infinity 1",
    ),
    (
        "low",
        "negInf",
        "False True False False True True 1 -2.5 -Infinity -Infinity -2.5 -1",
    ),
    (
        "low",
        "zero",
        "False True True True False False -1 0.0 -2.5 -2.5 0.0 1",
    ),
    (
        "low",
        "minus",
        "False True True True False False -1 -0.0 -2.5 -2.5 -0.0 1",
    ),
    (
        "low",
        "one",
        "False True True True False False -1 1.0 -2.5 -2.5 1.0 1",
    ),
    (
        "low",
        "low",
        "True False False True False True 0 -2.5 -2.5 -2.5 -2.5 0",
    ),
];

#[test]
fn adr0146_i4_comparison_matches_ghc() {
    const KEYS: [&str; 12] = [
        "x == y",
        "x /= y",
        "x < y",
        "x <= y",
        "x > y",
        "x >= y",
        "compare x y",
        "max x y",
        "min x y",
        "Ord.getDown (max (Down x) (Down y))",
        "Ord.getDown (min (Down x) (Down y))",
        "compare (Down x) (Down y)",
    ];
    // The functions with a class constraint give the same results as the operators.
    let decls = "\
gt :: Ord a => a -> a -> Bool
gt x y = x > y

larger :: Ord a => a -> a -> a
larger x y = max x y

at :: Double -> Float
at x = Fractional.realToFrac x

n :: Double
n = Double.nan

inf :: Double
inf = Double.infinity

negInf :: Double
negInf = -Double.infinity

zero :: Double
zero = 0

minus :: Double
minus = -0.0

one :: Double
one = 1

low :: Double
low = -2.5
";
    let mut cases: Vec<(String, String, String)> = Vec::new();
    for (x, y, row) in GHC_COMPARE {
        let results: Vec<&str> = row.split(' ').collect();
        assert_eq!(results.len(), KEYS.len());
        for (key, result) in KEYS.iter().zip(&results) {
            let ty = match key.split(' ').next() {
                Some("compare") => "Int",
                Some("max" | "min" | "Ord.getDown") => "Double",
                _ => "Bool",
            };
            let named = |name| match name {
                "x" => (*x).to_owned(),
                "y" => (*y).to_owned(),
                "x)" => format!("{x})"),
                "y)" => format!("{y})"),
                "y))" => format!("{y}))"),
                name => name.to_owned(),
            };
            let expr: Vec<String> = key.split(' ').map(named).collect();
            let expr = expr.join(" ");
            cases.push((ty.to_owned(), expr, (*result).to_owned()));
        }
        cases.push((
            "Bool".to_owned(),
            format!("gt {x} {y}"),
            results[4].to_owned(),
        ));
        cases.push((
            "Double".to_owned(),
            format!("larger {x} {y}"),
            results[7].to_owned(),
        ));
        cases.push((
            "Bool".to_owned(),
            format!("at {x} <= at {y}"),
            results[3].to_owned(),
        ));
    }
    for cases in cases.chunks(60) {
        let cases: Vec<_> = cases
            .iter()
            .map(|(ty, expr, result)| (ty.as_str(), expr.as_str(), result.as_str()))
            .collect();
        shows(decls, &cases);
    }
    // A literal takes its type from the other operand and from the result.
    shows(
        decls,
        &[
            ("Double", "max n 1", "NaN"),
            ("Double", "max 1 n", "1.0"),
            ("Double", "min n 1", "1.0"),
            ("Double", "min 1 n", "NaN"),
            ("Double", "max (-0.0) 0.0", "0.0"),
            ("Double", "max 0.0 (-0.0)", "-0.0"),
            ("Bool", "one >= 1", "True"),
            ("Bool", "0 == minus", "True"),
        ],
    );
}

/// The comparisons of values with floating-point numbers in them follow `compare`.
#[test]
fn adr0146_i4_structures_follow_compare() {
    let decls = "\
data P = P Float Double deriving (Eq, Ord, Show)

data W = W Int

instance Eq W where {
  eq (W x) (W y) = x % 10 == y % 10
}

instance Ord W where {
  compare (W x) (W y) = compare (x % 10) (y % 10)
}

number :: W -> Int
number (W x) = x

n :: Double
n = Double.nan

one :: Double
one = 1

zero :: Double
zero = 0

minus :: Double
minus = -0.0

atMost :: Ord a => a -> a -> Bool
atMost x y = x <= y
";
    shows(
        decls,
        &[
            ("Bool", "[n] == [n]", "False"),
            ("Bool", "[n] /= [n]", "True"),
            ("Bool", "[n] < [one]", "False"),
            ("Bool", "[n] <= [n]", "False"),
            ("Bool", "[n] > [one]", "True"),
            ("Bool", "[one] > [n]", "True"),
            ("Int", "compare [n] [one]", "1"),
            ("Int", "compare (one, n) (2, n)", "-1"),
            ("Bool", "[zero] == [minus]", "True"),
            ("Bool", "Just n == Nothing", "False"),
            ("Bool", "P 1 n > P 1 n", "True"),
            ("Bool", "P 1 zero == P 1 minus", "True"),
            ("Int", "compare (P 0 n) (P 1 n)", "-1"),
            ("Bool", "atMost [n] [n]", "False"),
            ("Bool", "atMost n n", "False"),
            // The second value is `max` of two equal ones.
            ("P", "max (P 1 zero) (P 1 minus)", "P 1.0 -0.0"),
            ("P", "max (P 1 minus) (P 1 zero)", "P 1.0 0.0"),
            ("P", "min (P 1 zero) (P 1 minus)", "P 1.0 0.0"),
            ("P", "max (P 1 n) (P 1 one)", "P 1.0 NaN"),
            ("P", "min (P 1 n) (P 1 one)", "P 1.0 1.0"),
            // A type without floating-point numbers keeps the first one.
            ("Int", "number (max (W 1) (W 11))", "1"),
            ("Int", "number (min (W 1) (W 11))", "1"),
            (
                "Int",
                "number (Ord.getDown (max (Down (W 1)) (Down (W 11))))",
                "11",
            ),
            (
                "Int",
                "number (Ord.getDown (min (Down (W 1)) (Down (W 11))))",
                "11",
            ),
        ],
    );
    let bag = check("data P = P (Maybe Double) deriving (Eq, Ord)\n\npub v :: Int\nv = 1\n");
    assert!(!bag.has_errors(false));
}

/// The VM has no body for the functions of `List`, `Map`, and `Set` here.
#[test]
fn adr0146_i4_lists_and_maps_with_nan() {
    let src = format!(
        "{IMPORTS}{}",
        "\
import std::Map
import std::NonEmpty

n :: Double
n = Double.nan

xs :: List Double
xs = [3, n, 1, 2, n, 0]

order :: Double -> Double -> Int
order x y = compare x y

key :: Double -> Double
key x = x

nanKey :: Int -> Double
nanKey x = x == 2 ? n : Double.fromIntegral x

one :: Double
one = 1

zero :: Double
zero = 0

minus :: Double
minus = -0.0

count :: Int
count = 1

largest :: Maybe Double
largest = List.maximum [zero, minus]

empty :: Map Double Int
empty = Map.empty

zeros :: Map Double Int
zeros = Map.insert 0.0 2 (Map.insert (-0.0) 1 empty)

pub main :: List String
main =
  [ show (List.sort xs)
  , show (List.sortBy order xs)
  , show (List.sortOn key xs)
  , show (List.sortOn nanKey [3, 2, 1])
  , show (List.maximum [n, one])
  , show (List.maximum [one, n])
  , show largest
  , show (List.minimum [n, one])
  , show (List.minimum [one, n])
  , show (Map.lookup n (Map.insert n count empty))
  , show (Map.size zeros)
  , show (Map.lookup zero zeros)
  , show (Map.lookup minus zeros)
  ]
"
    );
    let bag = check(&src);
    assert!(!bag.has_errors(false), "{}", render(&bag, &src));
    let sorted = "[0.0, NaN, 1.0, 2.0, NaN, 3.0]";
    let expected = [
        sorted,
        sorted,
        sorted,
        "[1, 2, 3]",
        "Just NaN",
        "Just 1.0",
        "Just -0.0",
        "Just 1.0",
        "Just NaN",
        "Nothing",
        "1",
        "Just 2",
        "Just 2",
    ];
    let texts = items(evaluated(&src));
    assert_eq!(texts.len(), expected.len());
    for (text, expected) in texts.into_iter().zip(expected) {
        assert_eq!(text, Value::String(expected.to_owned()));
    }
}

#[test]
fn adr0146_i4_patterns_use_equality() {
    let decls = "\
f :: Double -> Int
f x = case x of {
  0.0 -> 1
  -1 -> 2
  0.1 -> 3
  16777217 -> 4
  -2.5 -> 5
  _ -> 6
}

g :: Float -> Int
g 16777217 = 1
g 0.1 = 2
g _ = 3
";
    shows(
        decls,
        &[
            ("Int", "f 0", "1"),
            ("Int", "f (-0.0)", "1"),
            ("Int", "f (-1)", "2"),
            ("Int", "f 0.1", "3"),
            ("Int", "f 16777216", "6"),
            ("Int", "f (-2.5)", "5"),
            ("Int", "f Double.nan", "6"),
            // The literal is rounded to a `Float`.
            ("Int", "g 16777216", "1"),
            ("Int", "g 0.1", "2"),
            ("Int", "g Float.nan", "3"),
        ],
    );
}

/// What GHC 9.14.1 prints for `truncate`, `round`, `ceiling`, `floor`, and `properFraction`
/// with the result type `Integer`, and for `toRational`.
const GHC_REAL_FRAC: &[(&str, &str, [&str; 6])] = &[
    ("Double", "0.5", ["0", "0", "1", "0", "(0, 0.5)", "1/2"]),
    ("Double", "1.5", ["1", "2", "2", "1", "(1, 0.5)", "3/2"]),
    ("Double", "2.5", ["2", "2", "3", "2", "(2, 0.5)", "5/2"]),
    (
        "Double",
        "(-0.5)",
        ["0", "0", "0", "-1", "(0, -0.5)", "-1/2"],
    ),
    (
        "Double",
        "(-1.5)",
        ["-1", "-2", "-1", "-2", "(-1, -0.5)", "-3/2"],
    ),
    (
        "Double",
        "(-2.5)",
        ["-2", "-2", "-2", "-3", "(-2, -0.5)", "-5/2"],
    ),
    (
        "Double",
        "2.4",
        [
            "2",
            "2",
            "3",
            "2",
            "(2, 0.3999999999999999)",
            "5404319552844595/2251799813685248",
        ],
    ),
    (
        "Double",
        "(-2.6)",
        [
            "-2",
            "-3",
            "-2",
            "-3",
            "(-2, -0.6000000000000001)",
            "-5854679515581645/2251799813685248",
        ],
    ),
    ("Double", "0.0", ["0", "0", "0", "0", "(0, 0.0)", "0"]),
    ("Double", "(-0.0)", ["0", "0", "0", "0", "(0, 0.0)", "0"]),
    (
        "Double",
        "1.0e300",
        [
            "1000000000000000052504760255204420248704468581108159154915854115511802457988908195786371375080447864043704443832883878176942523235360430575644792184786706982848387200926575803737830233794788090059368953234970799945081119038967640880074652742780142494579258788820056842838115669472196386865459400540160",
            "1000000000000000052504760255204420248704468581108159154915854115511802457988908195786371375080447864043704443832883878176942523235360430575644792184786706982848387200926575803737830233794788090059368953234970799945081119038967640880074652742780142494579258788820056842838115669472196386865459400540160",
            "1000000000000000052504760255204420248704468581108159154915854115511802457988908195786371375080447864043704443832883878176942523235360430575644792184786706982848387200926575803737830233794788090059368953234970799945081119038967640880074652742780142494579258788820056842838115669472196386865459400540160",
            "1000000000000000052504760255204420248704468581108159154915854115511802457988908195786371375080447864043704443832883878176942523235360430575644792184786706982848387200926575803737830233794788090059368953234970799945081119038967640880074652742780142494579258788820056842838115669472196386865459400540160",
            "(1000000000000000052504760255204420248704468581108159154915854115511802457988908195786371375080447864043704443832883878176942523235360430575644792184786706982848387200926575803737830233794788090059368953234970799945081119038967640880074652742780142494579258788820056842838115669472196386865459400540160, 0.0)",
            "1000000000000000052504760255204420248704468581108159154915854115511802457988908195786371375080447864043704443832883878176942523235360430575644792184786706982848387200926575803737830233794788090059368953234970799945081119038967640880074652742780142494579258788820056842838115669472196386865459400540160",
        ],
    ),
    (
        "Double",
        "4.503599627370498e15",
        [
            "4503599627370498",
            "4503599627370498",
            "4503599627370498",
            "4503599627370498",
            "(4503599627370498, 0.0)",
            "4503599627370498",
        ],
    ),
    (
        "Double",
        "5.0e-324",
        [
            "0",
            "0",
            "1",
            "0",
            "(0, 5.0e-324)",
            "1/202402253307310618352495346718917307049556649764142118356901358027430339567995346891960383701437124495187077864316811911389808737385793476867013399940738509921517424276566361364466907742093216341239767678472745068562007483424692698618103355649159556340810056512358769552333414615230502532186327508646006263307707741093494784",
        ],
    ),
    (
        "Double",
        "Double.infinity",
        [
            "179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216",
            "179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216",
            "179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216",
            "179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216",
            "(179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216, 0.0)",
            "179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216",
        ],
    ),
    (
        "Double",
        "(-Double.infinity)",
        [
            "-179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216",
            "-179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216",
            "-179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216",
            "-179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216",
            "(-179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216, 0.0)",
            "-179769313486231590772930519078902473361797697894230657273430081157732675805500963132708477322407536021120113879871393357658789768814416622492847430639474124377767893424865485276302219601246094119453082952085005768838150682342462881473913110540827237163350510684586298239947245938479716304835356329624224137216",
        ],
    ),
    ("Float", "0.5", ["0", "0", "1", "0", "(0, 0.5)", "1/2"]),
    ("Float", "2.5", ["2", "2", "3", "2", "(2, 0.5)", "5/2"]),
    (
        "Float",
        "(-2.6)",
        [
            "-2",
            "-3",
            "-2",
            "-3",
            "(-2, -0.5999999)",
            "-5452595/2097152",
        ],
    ),
    (
        "Float",
        "0.1",
        ["0", "0", "1", "0", "(0, 0.1)", "13421773/134217728"],
    ),
    (
        "Float",
        "1.0e30",
        [
            "1000000015047466219876688855040",
            "1000000015047466219876688855040",
            "1000000015047466219876688855040",
            "1000000015047466219876688855040",
            "(1000000015047466219876688855040, 0.0)",
            "1000000015047466219876688855040",
        ],
    ),
    (
        "Float",
        "1.0e-45",
        [
            "0",
            "0",
            "1",
            "0",
            "(0, 1.0e-45)",
            "1/713623846352979940529142984724747568191373312",
        ],
    ),
    (
        "Float",
        "Float.infinity",
        [
            "340282366920938463463374607431768211456",
            "340282366920938463463374607431768211456",
            "340282366920938463463374607431768211456",
            "340282366920938463463374607431768211456",
            "(340282366920938463463374607431768211456, 0.0)",
            "340282366920938463463374607431768211456",
        ],
    ),
    (
        "Float",
        "(-Float.infinity)",
        [
            "-340282366920938463463374607431768211456",
            "-340282366920938463463374607431768211456",
            "-340282366920938463463374607431768211456",
            "-340282366920938463463374607431768211456",
            "(-340282366920938463463374607431768211456, 0.0)",
            "-340282366920938463463374607431768211456",
        ],
    ),
];

/// Functions that give a literal its type.
const TYPED: &str = "asDouble :: Double -> Double
asDouble x = x

asFloat :: Float -> Float
asFloat x = x
";

#[test]
fn adr0146_i7_real_and_real_frac_match_ghc() {
    let mut cases = Vec::new();
    for (ty, x, results) in GHC_REAL_FRAC {
        let methods = [
            ("Int".to_owned(), "RealFrac.truncate"),
            ("Int".to_owned(), "RealFrac.round"),
            ("Int".to_owned(), "RealFrac.ceiling"),
            ("Int".to_owned(), "RealFrac.floor"),
            (format!("(Int, {ty})"), "RealFrac.properFraction"),
            ("Rat".to_owned(), "Real.toRational"),
        ];
        for ((result, method), expected) in methods.into_iter().zip(results) {
            cases.push((result, format!("{method} (as{ty} {x})"), *expected));
        }
    }
    // GHC gives a NaN with the other sign the negative number.
    let nan = BigInt::from_nat(BigNat::from_u64(3))
        .checked_mul(&power_of_two(1023), &mut Unmetered)
        .expect("a number")
        .to_string();
    cases.push((
        "Int".to_owned(),
        "RealFrac.floor Double.nan".to_owned(),
        &nan,
    ));
    cases.push((
        "Rat".to_owned(),
        "Real.toRational Double.nan".to_owned(),
        &nan,
    ));
    cases.push((
        "Bool".to_owned(),
        "RealFrac.floor Float.nan == 3 * 2 ** 127".to_owned(),
        "True",
    ));
    let nan_fraction = format!("({nan}, 0.0)");
    cases.push((
        "(Int, Double)".to_owned(),
        "RealFrac.properFraction Double.nan".to_owned(),
        &nan_fraction,
    ));
    let cases: Vec<_> = cases
        .iter()
        .map(|(ty, expr, result)| (ty.as_str(), expr.as_str(), *result))
        .collect();
    shows(TYPED, &cases);
    // `round` of a `Rat` does not change.
    let src = format!("{IMPORTS}r :: Rat\nr = 2.5\n\npub main :: Int\nmain = RealFrac.round r\n");
    assert_eq!(evaluated(&src), Value::Int(BigInt::from_i64(3)));
}

fn power_of_two(exponent: u64) -> BigInt {
    BigInt::from_i64(2)
        .checked_pow(&BigInt::from_i64(exponent as i64), &mut Unmetered)
        .expect("a number")
}

/// What GHC 9.14.1 prints for `[x, y .. z]` and `[x .. z]`.
const GHC_ENUM: &[(&str, &str, &str)] = &[
    (
        "List Double",
        "Enum.enumFromThenTo 0 0.1 1",
        "[0.0, 0.1, 0.2, 0.30000000000000004, 0.4, 0.5, 0.6000000000000001, 0.7000000000000001, 0.8, 0.9, 1.0]",
    ),
    (
        "List Double",
        "Enum.enumFromTo 1e16 (1e16 + 4)",
        "[1.0e16, 1.0e16, 1.0000000000000002e16, 1.0000000000000004e16, 1.0000000000000004e16, 1.0000000000000004e16]",
    ),
    (
        "List Double",
        "Enum.enumFromTo 1 3.5",
        "[1.0, 2.0, 3.0, 4.0]",
    ),
    ("List Double", "Enum.enumFromTo 1 3.4", "[1.0, 2.0, 3.0]"),
    (
        "List Double",
        "Enum.enumFromThenTo 3 2 0.5",
        "[3.0, 2.0, 1.0, 0.0]",
    ),
    ("List Double", "Enum.enumFromTo 3 1", "[]"),
    ("List Double", "Enum.enumFromThenTo 1 1 0", "[]"),
    ("List Double", "Enum.enumFromTo Double.nan 3", "[]"),
    (
        "List Float",
        "Enum.enumFromThenTo 0 0.1 1",
        "[0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.90000004, 1.0]",
    ),
];

#[test]
fn adr0146_i6_enumerations_match_ghc() {
    shows("", GHC_ENUM);
    shows(
        TYPED,
        &[
            ("Double", "Enum.succ 1.5", "2.5"),
            ("Double", "Enum.pred 1.5", "0.5"),
            ("Double", "Enum.toEnum 3", "3.0"),
            ("Int", "Enum.fromEnum (asDouble (-2.7))", "-2"),
            ("Double", "Enum.succ 1e16", "1.0e16"),
            ("Float", "Enum.pred 0.1", "-0.9"),
        ],
    );
    for (ty, expr) in [
        ("Double", "Enum.enumFromThenTo 1 1 5"),
        ("Double", "Enum.enumFromTo 1 Double.infinity"),
        ("Float", "Enum.enumFromTo 0 1.7e7"),
        ("Double", "Enum.enumFromTo 0 1e12"),
    ] {
        let src = format!("{IMPORTS}pub main :: List {ty}\nmain = {expr}\n");
        let bag = run(&src, &[]).expect_err(expr);
        assert_eq!(error_codes(&bag), ["E04100"], "{expr}");
    }
}

#[test]
fn adr0146_i6_real_to_frac_keeps_the_value() {
    let decls = "\
d :: Double
d = 0.1

f :: Float
f = 0.1

r :: Rat
r = 0.1

minus :: Double
minus = -0.0
";
    shows(
        decls,
        &[
            ("Float", "Fractional.realToFrac d", "0.1"),
            ("Double", "Fractional.realToFrac f", "0.10000000149011612"),
            ("Double", "Fractional.realToFrac d", "0.1"),
            ("Double", "Fractional.realToFrac r", "0.1"),
            ("Float", "Fractional.realToFrac Double.nan", "NaN"),
            (
                "Double",
                "Fractional.realToFrac (-Float.infinity)",
                "-Infinity",
            ),
            ("Float", "Fractional.realToFrac minus", "-0.0"),
            (
                "Rat",
                "Fractional.realToFrac d",
                "3602879701896397/36028797018963968",
            ),
        ],
    );
}

/// Outside of the conditions, NaN makes both a comparison and its opposite false.
#[test]
fn adr0146_i8_float_conditions_are_not_assumptions() {
    let program = |ty: &str| {
        format!(
            "f :: {ty} -> {{k :: Int | k < 0}}\nf x = x > 0 ? -1 : (x <= 0 ? -1 : 5)\n\n\
             pub v :: Int\nv = 1\n"
        )
    };
    let src = program("Int");
    let bag = check(&src);
    assert!(!bag.has_errors(false), "{}", render(&bag, &src));
    for ty in ["Double", "Float"] {
        let src = program(ty);
        let bag = check(&src);
        assert!(bag.has_errors(false), "{ty} is accepted");
        assert!(
            error_codes(&bag)
                .iter()
                .all(|code| code.starts_with("E021")),
            "{}",
            render(&bag, &src)
        );
    }
}

/// The text of `show` in GHC 9.14.1, from `print (x :: Double)` and `print (x :: Float)`.
const GHC_SHOW: &[(&str, &str, &str)] = &[
    ("Double", "1", "1.0"),
    ("Double", "0.1", "0.1"),
    ("Double", "0.01", "1.0e-2"),
    ("Double", "12.5", "12.5"),
    ("Double", "0.00125", "1.25e-3"),
    ("Double", "9999999", "9999999.0"),
    ("Double", "1e7", "1.0e7"),
    ("Double", "1e23", "9.999999999999999e22"),
    ("Double", "1e22", "1.0e22"),
    ("Double", "4.35", "4.35"),
    (
        "Double",
        "2.2250738585072014e-308",
        "2.2250738585072014e-308",
    ),
    ("Float", "0.1", "0.1"),
    ("Float", "1e23", "1.0e23"),
    ("Float", "16777216", "1.6777216e7"),
    ("Float", "3.4028235e38", "3.4028235e38"),
    ("Float", "1e-45", "1.0e-45"),
];

#[test]
fn adr0146_i5_show_read_roundtrip() {
    shows("", GHC_SHOW);
    let src = format!(
        "{IMPORTS}
doubles :: Double -> Maybe Double
doubles x = read (show x)

floats :: Float -> Maybe Float
floats x = read (show x)

numbers :: String -> (Maybe Double, Maybe Float)
numbers text = (read text, read text)

showDouble :: Double -> String
showDouble x = show x

showFloat :: Float -> String
showFloat x = show x

pub main :: List Double -> List Float -> List String -> (List (Maybe Double), List (Maybe Float), List (Maybe Double, Maybe Float), List String, List String)
main xs ys zs = (List.map doubles xs, List.map floats ys, List.map numbers zs, List.map showDouble xs, List.map showFloat ys)
"
    );
    let mut bits = Bits(0x9e37_79b9_7f4a_7c15);
    let mut xs = boundaries_f64();
    xs.extend([f64::INFINITY, f64::NEG_INFINITY, f64::NAN]);
    let mut ys = boundaries_f32();
    ys.extend([f32::INFINITY, f32::NEG_INFINITY, f32::NAN]);
    for _ in 0..1000 {
        xs.push(f64::from_bits(bits.next()));
        ys.push(f32::from_bits(bits.next() as u32));
    }
    let texts = [
        ("1e400", Some(f64::INFINITY)),
        ("0x10", Some(16.0)),
        ("0X1F", Some(31.0)),
        ("0o17", Some(15.0)),
        ("0b11", Some(3.0)),
        ("( - 1.5 )", Some(-1.5)),
        ("( ( 2 ) )", Some(2.0)),
        (" - Infinity ", Some(f64::NEG_INFINITY)),
        ("NaN", Some(f64::NAN)),
        ("1E3", Some(1000.0)),
        ("-0", Some(-0.0)),
        ("1.", None),
        (".5", None),
        ("+1", None),
        ("1_0", None),
        ("-(1.5)", None),
        ("0x1p3", None),
        ("nan", None),
        ("", None),
    ];
    let args = [
        list(xs.iter().map(|&x| double(x))),
        list(ys.iter().map(|&y| float(y))),
        list(
            texts
                .iter()
                .map(|(text, _)| Value::String((*text).to_owned())),
        ),
    ];
    // The evaluator uses the stack for the elements of a list.
    let results = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || value(&src, &args))
        .expect("a thread")
        .join()
        .expect("a result");
    let results: Vec<Vec<Value>> = items(results).into_iter().map(items).collect();
    let numbers = xs.iter().map(|&x| double(x)).zip(&results[0]);
    for (x, result) in numbers.chain(ys.iter().map(|&y| float(y)).zip(&results[1])) {
        assert_eq!(read_value(result), Some(&x));
    }
    for ((text, expected), result) in texts.iter().zip(&results[2]) {
        let Value::Tuple(numbers) = result else {
            panic!("{text:?} gives {result:?}");
        };
        let expected_float = expected.map(|x| float(x as f32));
        assert_eq!(read_value(&numbers[0]).cloned(), expected.map(double));
        assert_eq!(read_value(&numbers[1]).cloned(), expected_float, "{text:?}");
    }
}

/// The value in `Just`. `None` for `Nothing`.
fn read_value(result: &Value) -> Option<&Value> {
    match result {
        Value::Data {
            ctor_name, fields, ..
        } if ctor_name == "Just" => fields.first(),
        Value::Data { ctor_name, .. } if ctor_name == "Nothing" => None,
        other => panic!("not a `Maybe`: {other:?}"),
    }
}

#[test]
fn adr0146_i6_backends_agree() {
    let decls = "\
half :: Fractional a => a -> a
half x = Fractional.recip (Fractional.recip x + Fractional.recip x)

convert :: Fractional a => Rat -> a
convert r = Fractional.fromRational r

n :: Int
n = 3
";
    shows(
        decls,
        &[
            ("Double", "1 / 0", "Infinity"),
            ("Double", "0 / 0", "NaN"),
            ("Double", "-Double.infinity", "-Infinity"),
            ("Double", "Double.nan", "NaN"),
            ("Float", "Float.infinity - Float.infinity", "NaN"),
            ("Double", "Num.negate 0", "-0.0"),
            ("Double", "0 - 0", "0.0"),
            ("Double", "Num.signum (-0.0)", "-0.0"),
            ("Double", "Num.signum (-2.5)", "-1.0"),
            ("Double", "Num.signum Double.nan", "NaN"),
            ("Double", "Num.abs (-0.0)", "0.0"),
            ("Double", "Num.abs Double.nan", "NaN"),
            ("Double", "Fractional.recip (-0.0)", "-Infinity"),
            ("Double", "Num.subtract 1 3", "2.0"),
            ("Double", "half 3", "1.5"),
            ("Float", "half 3", "1.5"),
            ("Rat", "half 2.5", "5/4"),
            ("Float", "convert 0.1", "0.1"),
            ("Double", "convert 0.1", "0.1"),
            ("Rat", "convert 0.1", "1/10"),
            ("Double", "realToFrac n", "3.0"),
            (
                "(Bool, Bool, Bool)",
                "(Double.isNaN (0 / 0), Double.isInfinite (1 / 0), Double.isNegativeZero (-0.0))",
                "(True, True, True)",
            ),
            (
                "(Bool, Bool, Bool)",
                "(Float.isNaN 1, Float.isInfinite 1, Float.isNegativeZero 0)",
                "(False, False, False)",
            ),
        ],
    );
}

#[test]
fn adr0146_i8_floating_types_have_no_refinements() {
    for ty in ["Double", "Float", "Length"] {
        let src = format!(
            "type Length = Double\n\nsmall :: {{x :: {ty} | x < 10}} -> Int\nsmall x = 1\n"
        );
        let bag = check(&src);
        assert_eq!(error_codes(&bag), ["E02127"], "{}", render(&bag, &src));
    }
}
