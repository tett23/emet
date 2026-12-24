//! Emet ADR 0147: the comparison of structured values has one result in the tree evaluator,
//! the mSSA VM, the native backend, and wasm32-wasip1.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use emet::check::check_module;
use emet::compiler::{BuildConfig, compile_and_run_compiled, mcore_ir};
use emet::diagnostic::{DiagnosticBag, SourceMap, format_human};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::syntax::parse_module;

const FILE: &str = "adr0147.emet";

const PRELUDE: &str = "\
import std::Int
import std::Word
import std::Ord

data Color = Red | Green | Blue deriving (Eq, Ord)

data P = P Int Int deriving (Eq, Ord)

data T a = Leaf | Node (T a) a (T a) deriving (Eq, Ord)

bit :: Bool -> Int
bit b = b ? 1 : 0

digit :: Int -> Int
digit n = n + 1

int :: Int -> Int
int n = n

same :: a -> a -> Bool
same x y = x == y

lt :: a -> a -> Bool
lt x y = x < y

has :: Eq a => a -> List a -> Bool
has x [] = False
has x (y : ys) = x == y ? True : has x ys

";

/// `main` is a number with the digit `1` and the digit of each of `exprs`.
fn program(decls: &str, exprs: &[String]) -> String {
    let main = exprs
        .iter()
        .fold("1".to_owned(), |acc, expr| format!("next ({acc}) ({expr})"));
    format!(
        "{PRELUDE}next :: Int -> Int -> Int\nnext n d = n * 10 + d\n\n{decls}\n\npub main :: Int\nmain = {main}\n"
    )
}

fn render(bag: &DiagnosticBag, src: &str) -> String {
    format_human(&bag.resolve(), &SourceMap::new().with(FILE, src), false)
}

fn show(value: &Value) -> String {
    match value {
        Value::Nat(n) => n.to_string(),
        Value::Int(n) => n.to_string(),
        other => format!("{other:?}"),
    }
}

fn check(src: &str) {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(FILE, src, &mut bag) {
        check_module(FILE, src, &module, &mut bag);
    }
    assert!(!bag.has_errors(false), "{}\n{src}", render(&bag, src));
}

fn tree(src: &str) -> String {
    match compile_and_eval(FILE, src, "main", vec![], &EvalConfig::default()) {
        Ok(run) => show(&run.value),
        Err(bag) => render(&bag, src),
    }
}

fn vm(src: &str) -> String {
    let (config, build) = (EvalConfig::default(), BuildConfig::default());
    match compile_and_run_compiled(FILE, src, "main", vec![], &config, &build) {
        Ok(run) => show(&run.value),
        Err(bag) => render(&bag, src),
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

fn wasmtime() -> Option<PathBuf> {
    let bin =
        std::env::var_os("EMET_WASMTIME").map_or_else(|| PathBuf::from("wasmtime"), PathBuf::from);
    let probe = Command::new(&bin).arg("--version").output().ok()?;
    probe.status.success().then_some(bin)
}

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
        Ok(artifact)
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

/// The output of the native program, or of the wasm program. `None` when the host cannot run
/// it.
fn compiled(src: &str, is_wasm: bool) -> Option<String> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let (emit, target, mut command) = if is_wasm {
        let mut command = Command::new(wasmtime()?);
        command.arg("run");
        ("wasm", "wasm32-wasip1", Some(command))
    } else {
        ("exe", host_target()?, None)
    };
    let next = NEXT.fetch_add(1, AtomicOrdering::Relaxed);
    let dir = std::env::temp_dir().join(format!("emet_adr0147_{}_{next}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create a directory");
    let result = match build(&dir, src, emit, target) {
        Ok(artifact) => {
            let command = match &mut command {
                Some(command) => command.arg(artifact),
                None => &mut Command::new(artifact),
            };
            let output = command.output().expect("run the program");
            let stdout = String::from_utf8_lossy(&output.stdout);
            if output.status.success() {
                stdout.trim_end().to_owned()
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                format!("{:?}: {stdout}{stderr}", output.status)
            }
        }
        Err(message) => message,
    };
    let _ = std::fs::remove_dir_all(&dir);
    Some(result)
}

fn assert_runs(src: &str, expected: &str, exprs: &[String]) {
    check(src);
    let mut runs = vec![("evaluator", tree(src)), ("mSSA VM", vm(src))];
    runs.extend(compiled(src, false).map(|run| ("native", run)));
    runs.extend(compiled(src, true).map(|run| ("wasm", run)));
    let wrong: Vec<String> = runs
        .into_iter()
        .filter(|(_, actual)| actual != expected)
        .map(|(name, actual)| {
            let differs: Vec<&str> = if actual.len() == expected.len() {
                let digits = actual.chars().zip(expected.chars()).skip(1);
                exprs
                    .iter()
                    .zip(digits)
                    .filter(|(_, (a, b))| a != b)
                    .map(|(expr, _)| expr.as_str())
                    .collect()
            } else {
                Vec::new()
            };
            format!(
                "{name}: expected {expected}, got {actual}\n{}",
                differs.join("\n")
            )
        })
        .collect();
    assert!(wrong.is_empty(), "{}\n{src}", wrong.join("\n"));
}

/// Checks the digit of each expression in every way to run it.
fn assert_digits(decls: &str, rows: &[(&str, u8)]) {
    let exprs: Vec<String> = rows.iter().map(|(expr, _)| (*expr).to_owned()).collect();
    let digits: String = rows.iter().map(|(_, digit)| digit.to_string()).collect();
    assert_runs(&program(decls, &exprs), &format!("1{digits}"), &exprs);
}

/// Checks whether each comparison is true.
fn assert_truths(decls: &str, rows: &[(&str, bool)]) {
    let exprs: Vec<String> = rows
        .iter()
        .map(|(expr, _)| format!("bit ({expr})"))
        .collect();
    let rows: Vec<(&str, u8)> = exprs
        .iter()
        .zip(rows)
        .map(|(expr, (_, truth))| (expr.as_str(), u8::from(*truth)))
        .collect();
    assert_digits(decls, &rows);
}

#[test]
fn adr0147_i1_structural_operators_match_evaluator() {
    assert_truths(
        "leaf :: Int -> T Int\nleaf n = Node Leaf n Leaf\n\n\
         node :: T Int -> Int -> T Int -> T Int\nnode l x r = Node l x r\n\n\
         tree :: Int -> T Int\ntree n = node (leaf 1) 2 (node Leaf 3 (leaf n))\n\n\
         none :: List Int\nnone = []\n",
        &[
            ("none == []", true),
            ("none < [1]", true),
            ("[1] < [1, 0]", true),
            ("[1, 2] == [1, 2]", true),
            ("[1, 2] == [1, 3]", false),
            ("[1, 2] /= [1, 3]", true),
            ("[] == []", true),
            ("same \"ab\" \"ab\"", true),
            ("same (\"a\" ++ \"b\") (\"a\" ++ \"b\")", true),
            ("lt \"\" \"a\"", true),
            ("lt \"a\" \"ab\"", true),
            ("lt \"b\" \"a\"", false),
            ("lt \"\u{ffff}\" \"\u{10000}\"", true),
            ("(1, \"a\") < (1, \"b\")", true),
            ("(1, 2) == (1, 2)", true),
            ("(1, 2, 'c') >= (1, 2, 'd')", false),
            ("Nothing < Just [1, 2]", true),
            ("Just [1, 2] < Nothing", false),
            ("Red < Blue", true),
            ("Blue < Red", false),
            ("Red == Red", true),
            ("P 1 2 == P 1 2", true),
            ("P 1 2 >= P 1 3", false),
            ("tree 4 == tree 4", true),
            ("tree 4 == tree 5", false),
            ("tree 4 < tree 5", true),
            ("same [1] [1]", true),
            ("has [3] [[1], [3]]", true),
            ("has 3 [1, 2, 3]", true),
            ("has \"b\" [\"a\", \"b\"]", true),
            ("has (P 1 2) [P 2 1, P 1 2]", true),
            ("Down 1 < Down 2", false),
            (":abc == :abc", true),
            (":abc < :abd", true),
            (":b < :ab", false),
            ("[lazy 1] == [1]", true),
            ("(2, lazy 1) == (2, 1)", true),
            ("(1 : lazy [2]) == [1, 2]", true),
            ("[99999999999999999999] == [99999999999999999999]", true),
        ],
    );
}

#[test]
fn adr0147_i2_methods_and_user_instances() {
    assert_digits(
        "data L = Lo | Hi deriving (Eq)\n\n\
         instance Ord L where {\n  compare x y = 5\n}\n\n\
         data B = X | Y\n\n\
         instance Eq B where {\n  eq a c = True\n}\n\n\
         data Box a = Box a\n\n\
         instance Eq a => Eq (Box a) where {\n  eq (Box a) (Box b) = neq a b\n}\n\n\
         order :: Ordering -> Int\norder LT = 0\norder EQ = 1\norder GT = 2\n\n\
         apply :: (Int -> Int -> Int) -> Int\napply f = f 1 2\n\n\
         largest :: Ord a => a -> a -> a\nlargest x y = max x y\n",
        &[
            ("digit (compare 7 4)", 2),
            ("digit (compare 4 7)", 0),
            ("digit (compare 4 4)", 1),
            ("bit (compare 7 4 > 0)", 1),
            ("digit (compare \"a\" \"b\")", 0),
            ("digit (compare 'b' 'a')", 2),
            ("digit (compare [1, 2] [1])", 2),
            ("digit (compare (Down 1) (Down 2))", 2),
            ("compare Lo Hi", 5),
            ("digit (compare [Lo] [Hi])", 0),
            ("bit (Lo < Hi)", 1),
            ("bit (X == Y)", 0),
            ("bit (eq X Y)", 1),
            ("bit (eq (Box 1) (Box 2))", 1),
            ("bit (eq (Box \"a\") (Box \"a\"))", 0),
            ("bit (eq [1] [1])", 1),
            ("bit (neq [1] [1])", 0),
            ("order (ordering [1] [2])", 0),
            ("order (ordering \"a\" \"a\")", 1),
            ("order (ordering 3 2)", 2),
            ("max 3 7", 7),
            ("min 3 7", 3),
            ("bit (largest [1] [2] == [2])", 1),
            ("bit (largest \"b\" \"a\" == \"b\")", 1),
            ("digit (apply compare)", 0),
            ("apply max", 2),
            ("digit (compare (lazy 1) 1)", 1),
            ("bit (eq [lazy 1] [1])", 1),
        ],
    );
}

#[test]
fn adr0147_i3_thunks_after_difference_are_not_forced() {
    assert_truths(
        "boom :: Int -> Int\nboom n = n % 0\n\n\
         rest :: Int -> List Int\nrest n = [n % 0]\n\n\
         ones :: List Int\nones = 1 : lazy ones\n",
        &[
            ("(1, lazy (boom 1)) == (2, lazy (boom 1))", false),
            ("(1, lazy (boom 1)) < (2, 0)", true),
            ("(1 : lazy (rest 1)) == [2, 3]", false),
            ("ones == [1, 2]", false),
            ("ones < [1, 2]", true),
            ("compare ones [0] > 0", true),
        ],
    );
}

#[test]
fn adr0147_i4_incomparable_types_are_rejected() {
    let functions = "inc :: Int -> Int\ninc n = n + 1\n\n";
    let cases = [
        (functions, "inc == inc", "Int -> Int"),
        (functions, "[inc] == [inc]", "Int -> Int"),
        (
            "import std::Map\n",
            "Map.fromList [(1, 2)] == Map.fromList [(1, 2)]",
            "Map",
        ),
    ];
    for (decls, expr, part) in cases {
        let (imports, decls) = if decls.starts_with("import") {
            (decls, "")
        } else {
            ("", decls)
        };
        let src = format!("{imports}{}", program(decls, &[format!("bit ({expr})")]));
        check(&src);
        for is_wasm in [false, true] {
            if let Some(message) = compiled(&src, is_wasm) {
                assert!(message.contains("E09008"), "{message}");
                assert!(
                    message.contains("cannot compare values of type `") && message.contains(part),
                    "{message}"
                );
                assert!(message.contains("main.emet:"), "{message}");
            }
        }
    }
}

#[test]
fn adr0147_i5_long_lists_use_constant_stack() {
    let decls = "upTo :: Int -> Int -> List Int -> List Int\n\
                 upTo 0 end acc = acc\n\
                 upTo n end acc = upTo (n - 1) end ((acc == [] ? end : n) : acc)\n";
    let expr = |end: &str| format!("upTo 1000000 0 [] == upTo 1000000 {end} []");
    let exprs = [expr("0"), expr("1")].map(|expr| format!("bit ({expr})"));
    let src = program(decls, &exprs);
    check(&src);
    if let Some(run) = compiled(&src, false) {
        assert_eq!(run, "110");
    }
}

/// The functions of the comparisons of `src` in the `mcore-ir`.
fn comparison_functions(src: &str) -> usize {
    let bytes = mcore_ir::compile_source_to_mcore_ir(FILE, src, &BuildConfig::default())
        .expect("lower the program");
    let prefix = b"__compare_";
    bytes.windows(prefix.len()).filter(|w| w == prefix).count()
}

#[test]
fn adr0147_i6_scalar_comparisons_are_unchanged() {
    let scalar = program(
        "",
        &[
            "1 == 2",
            "'a' < 'b'",
            "True == False",
            "() == ()",
            "same 1 2",
            "lt 'a' 'b'",
        ]
        .map(|expr| format!("bit ({expr})")),
    );
    assert_eq!(comparison_functions(&scalar), 0);
    let structural = program("", &["bit ([1] == [1])".to_owned()]);
    assert!(comparison_functions(&structural) > 0);
}

#[test]
fn adr0147_i6_fixed_width_values_are_compared_with_literals() {
    assert_truths(
        "big :: Int -> Int64
big n = Int.toInt64 n

small :: Int -> Int8
small n = Int.toInt8 n

top :: Int -> Word64
top n = Word.toWord64 n
",
        &[
            ("big 4611686018427387904 == 4611686018427387904", true),
            ("big (-2) < 4611686018427387904", true),
            ("big (-4611686018427387905) == 0", false),
            ("4611686018427387905 > big 4611686018427387904", true),
            ("small 127 == 127", true),
            ("small (-1) < 0", true),
            ("small 64 /= 64", false),
            ("top 18446744073709551615 == 18446744073709551615", true),
            ("top 18446744073709551615 > 9223372036854775808", true),
            ("Int.maxBound8 == 127", true),
            ("127 /= Int.maxBound8", false),
            ("small 5 + 1 == 6", true),
            ("9 == 10 - small 1", true),
            ("small 5 * 2 - 1 < 9", false),
            ("-(small 5) < 0", true),
            ("compare (small 5) 6 < 0", true),
            ("max (small 5) 6 == 6", true),
            ("eq (small 5) 5", true),
            ("same (small 5) 5", true),
            ("[small 5] == [5]", true),
        ],
    );
}

#[test]
fn adr0147_i4_rational_numbers_are_compared_with_literals() {
    let src = program(
        "half :: Rat\nhalf = 1 / 2\n",
        &["half < 1", "0 < half", "half + half == 1", "2 == half * 4"]
            .map(|expr| format!("bit ({expr})")),
    );
    check(&src);
    assert_eq!((tree(&src), vm(&src)), ("11111".into(), "11111".into()));
    for is_wasm in [false, true] {
        if let Some(message) = compiled(&src, is_wasm) {
            assert!(message.contains("E09002"), "{message}");
        }
    }
}

/// Declares `deep n`, a tree with `n` levels on the left.
const DEEP: &str = "deep :: Int -> T Int -> T Int\n\
                    deep 0 t = t\n\
                    deep n t = deep (n - 1) (Node t n Leaf)\n";

#[test]
fn adr0147_i1_deep_values_are_compared() {
    assert_truths(
        DEEP,
        &[
            ("deep 2000 Leaf == deep 2000 Leaf", true),
            ("deep 2000 Leaf < deep 2000 (Node Leaf 0 Leaf)", true),
        ],
    );
}

#[test]
fn adr0147_i7_deep_values_do_not_overflow_the_evaluator() {
    let src = program(
        DEEP,
        &[
            "bit (deep 100000 Leaf == deep 100000 Leaf)".to_owned(),
            "digit (compare (deep 100000 Leaf) (deep 100000 Leaf))".to_owned(),
        ],
    );
    check(&src);
    assert_eq!(tree(&src), "111");
}

#[test]
fn adr0147_i8_constructor_order_is_per_type() {
    let dir = std::env::temp_dir().join(format!("emet_adr0147_i8_{}", std::process::id()));
    std::fs::create_dir_all(dir.join("src")).expect("create a directory");
    let write = |path: &str, text: &str| std::fs::write(dir.join(path), text).expect("write");
    write(
        "emet.toml",
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\nentry = \"src/main.emet\"\n",
    );
    let module = |ctors: &str, name: &str| {
        format!(
            "data C = {ctors} deriving (Eq, Ord)\n\n\
             pub {name} :: Int\n\
             {name} = (Red < Green ? 1 : 0) * 10 + compare Red Green + 1\n"
        )
    };
    write("src/a.emet", &module("Red | Green", "first"));
    write("src/b.emet", &module("Green | Red", "second"));
    write(
        "src/main.emet",
        "import package::a::{first}\nimport package::b::{second}\n\n\
         pub main :: Int\nmain = first * 100 + second\n\n\
         -- | The evaluator orders the constructors of each type.\n\
         -- >>> main\n-- 1002\npub result :: Int\nresult = main\n",
    );
    if let Some(target) = host_target() {
        let output = Command::new(env!("CARGO_BIN_EXE_emet"))
            .current_dir(&dir)
            .args(["build", "--emit", "exe", "--target", target, "-o", "out"])
            .output()
            .expect("run emet build");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let run = Command::new(dir.join("out")).output().expect("run");
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim_end(), "1002");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_emet"))
        .current_dir(&dir)
        .arg("test")
        .output()
        .expect("run emet test");
    let text = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A type of the generated values.
#[derive(Debug, Clone)]
enum Shape {
    Int,
    Text,
    Color,
    List(Box<Self>),
    Pair(Box<Self>, Box<Self>),
    Maybe(Box<Self>),
    Tree(Box<Self>),
}

/// A value, whose derived order is the order of the ADR.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Data {
    Int(i64),
    Text(String),
    Con(usize, Vec<Self>),
    List(Vec<Self>),
}

/// The numbers of a linear congruential generator.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }

    fn shape(&mut self, depth: usize) -> Shape {
        let kinds = if depth == 0 { 3 } else { 7 };
        let mut inner = || Box::new(self.shape(depth.saturating_sub(1)));
        let (a, b) = if depth == 0 {
            (Box::new(Shape::Int), Box::new(Shape::Int))
        } else {
            (inner(), inner())
        };
        match self.below(kinds) {
            0 => Shape::Int,
            1 => Shape::Text,
            2 => Shape::Color,
            3 => Shape::List(a),
            4 => Shape::Pair(a, b),
            5 => Shape::Maybe(a),
            _ => Shape::Tree(a),
        }
    }

    fn value(&mut self, shape: &Shape) -> Data {
        self.value_within(shape, 2)
    }

    /// A tree has at most `levels` levels. Without the limit, some trees do not fit in memory.
    fn value_within(&mut self, shape: &Shape, levels: usize) -> Data {
        match shape {
            Shape::Int => Data::Int([-1, 0, 1, 2, i64::MAX][self.below(5) as usize]),
            Shape::Text => {
                Data::Text(["", "a", "ab", "b", "\u{e9}"][self.below(5) as usize].into())
            }
            Shape::Color => Data::Con(self.below(3) as usize, Vec::new()),
            Shape::List(elem) => Data::List((0..self.below(4)).map(|_| self.value(elem)).collect()),
            Shape::Pair(a, b) => Data::Con(0, vec![self.value(a), self.value(b)]),
            Shape::Maybe(_) if self.below(3) == 0 => Data::Con(0, Vec::new()),
            Shape::Maybe(a) => Data::Con(1, vec![self.value(a)]),
            Shape::Tree(_) if levels == 0 || self.below(2) == 0 => Data::Con(0, Vec::new()),
            Shape::Tree(a) => {
                let (left, elem, right) = (
                    self.value_within(shape, levels - 1),
                    self.value(a),
                    self.value_within(shape, levels - 1),
                );
                Data::Con(1, vec![left, elem, right])
            }
        }
    }

    /// A value that differs from `value` in at most one place near the end, when it can.
    fn near(&mut self, shape: &Shape, value: &Data) -> Data {
        match (shape, value) {
            (Shape::List(elem), Data::List(items)) if !items.is_empty() => {
                let mut items = items.clone();
                let last = items.pop().expect("an item");
                if self.below(2) == 0 {
                    items.push(self.near(elem, &last));
                }
                Data::List(items)
            }
            (Shape::Pair(_, b), Data::Con(_, fields)) => {
                Data::Con(0, vec![fields[0].clone(), self.near(b, &fields[1])])
            }
            (Shape::Maybe(a), Data::Con(1, fields)) => Data::Con(1, vec![self.near(a, &fields[0])]),
            (Shape::Tree(_), Data::Con(1, fields)) => {
                let mut fields = fields.clone();
                fields[2] = self.near(shape, &fields[2]);
                Data::Con(1, fields)
            }
            _ => self.value(shape),
        }
    }
}

fn type_text(shape: &Shape) -> String {
    match shape {
        Shape::Int => "Int".to_owned(),
        Shape::Text => "String".to_owned(),
        Shape::Color => "Color".to_owned(),
        Shape::List(a) => format!("(List {})", type_text(a)),
        Shape::Pair(a, b) => format!("({}, {})", type_text(a), type_text(b)),
        Shape::Maybe(a) => format!("(Maybe {})", type_text(a)),
        Shape::Tree(a) => format!("(T {})", type_text(a)),
    }
}

fn value_text(shape: &Shape, value: &Data) -> String {
    let all = |shapes: &[&Shape], values: &[Data], between: &str| {
        let texts = shapes.iter().zip(values).map(|(s, v)| value_text(s, v));
        texts.collect::<Vec<_>>().join(between)
    };
    match (shape, value) {
        (Shape::Color, Data::Con(i, _)) => ["Red", "Green", "Blue"][*i].to_owned(),
        (Shape::List(elem), Data::List(items)) => {
            format!("[{}]", all(&vec![&**elem; items.len()], items, ", "))
        }
        (Shape::Pair(a, b), Data::Con(_, fields)) => format!("({})", all(&[a, b], fields, ", ")),
        (Shape::Maybe(_), Data::Con(0, _)) => "Nothing".to_owned(),
        (Shape::Maybe(a), Data::Con(_, fields)) => format!("(Just {})", all(&[a], fields, " ")),
        (Shape::Tree(_), Data::Con(0, _)) => "Leaf".to_owned(),
        (Shape::Tree(a), Data::Con(_, fields)) => {
            format!("(Node {})", all(&[shape, a, shape], fields, " "))
        }
        (_, Data::Int(n)) => format!("(int ({n}))"),
        (_, Data::Text(text)) => format!("{text:?}"),
        (shape, value) => unreachable!("{shape:?} {value:?}"),
    }
}

#[test]
fn adr0147_i1_generated_values_match_evaluator() {
    let mut numbers = Numbers(147);
    for program_index in 0..6 {
        let mut decls = String::new();
        let mut exprs = Vec::new();
        let mut digits = String::from("1");
        for i in 0..36 {
            let shape = numbers.shape(3);
            let left = numbers.value(&shape);
            let right = match (program_index + i) % 3 {
                0 => left.clone(),
                1 => numbers.near(&shape, &left),
                _ => numbers.value(&shape),
            };
            let (ty, a, b) = (
                type_text(&shape),
                value_text(&shape, &left),
                value_text(&shape, &right),
            );
            decls.push_str(&format!(
                "f{i} :: {ty} -> {ty} -> Int\n\
                 f{i} x y = bit (x == y) + bit (x < y) * 2 + (compare x y + 1) * 3\n\n"
            ));
            exprs.push(format!("f{i} {a} {b}"));
            let order = left.cmp(&right);
            let code = match order {
                Ordering::Less => 2,
                Ordering::Equal => 4,
                Ordering::Greater => 6,
            };
            digits.push_str(&code.to_string());
        }
        assert_runs(&program(&decls, &exprs), &digits, &exprs);
    }
}
