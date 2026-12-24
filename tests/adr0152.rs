//! Emet ADR 0152: the comparison operators and the functions of the standard library use the
//! instances of `Eq` and `Ord`.

use std::cmp::Ordering;
use std::path::PathBuf;
use std::process::Command;

use emet::check::check_module;
use emet::compiler::BuildConfig;
use emet::compiler::mcore_ir::{FrontendCoreModule, compile_source_to_mcore_ir};
use emet::diagnostic::DiagnosticBag;
use emet::syntax::parse_module;

use runs::{assert_runs, check, compiled, host_target, render, tree, vm};

#[path = "support/runs.rs"]
#[allow(dead_code)]
mod runs;

const FILE: &str = "main.emet";

/// The `Eq` of `K` ignores the second field, and its `Ord` reverses the order of the first.
const PRELUDE: &str = "\
data K = K Int Int

instance Eq K where {
  eq (K a _) (K b _) = a == b
}

instance Ord K where {
  compare (K a _) (K b _) = compare b a
}

data D = D K deriving (Eq, Ord)

data L = Lo | Hi deriving (Eq)

instance Ord L where {
  compare x y = 5
}

data T a = Leaf | Node (T a) a (T a) deriving (Eq, Ord)

bit :: Bool -> Int
bit b = b ? 1 : 0

digit :: Int -> Int
digit n = n + 1

first :: K -> Int
first (K a _) = a

order :: Ordering -> Int
order LT = 0
order EQ = 1
order GT = 2

next :: Int -> Int -> Int
next n d = n * 10 + d

";

const IMPORTS: &str = "import std::List\nimport std::Map\nimport std::Ord\nimport std::Set\n";

fn program(imports: &str, decls: &str, exprs: &[String]) -> String {
    let main = exprs
        .iter()
        .fold("1".to_owned(), |acc, expr| format!("next ({acc}) ({expr})"));
    format!("{IMPORTS}{imports}\n{PRELUDE}{decls}\n\npub main :: Int\nmain = {main}\n")
}

/// Checks the digit of each expression in every way to run it.
fn assert_digits(imports: &str, decls: &str, rows: &[(&str, u8)]) {
    let exprs: Vec<String> = rows.iter().map(|(expr, _)| (*expr).to_owned()).collect();
    let digits: String = rows.iter().map(|(_, digit)| digit.to_string()).collect();
    let src = program(imports, decls, &exprs);
    assert_runs(&src, &format!("1{digits}"), &exprs);
}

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
    assert_digits("", decls, &rows);
}

/// Checks the digits in the evaluator, and that the VM stops with the code of each row. One
/// check rejects the programs for every target, so only the first is built for Wasm.
fn assert_evaluator_only(imports: &str, decls: &str, rows: &[(&str, u8, &str)]) {
    let exprs: Vec<String> = rows.iter().map(|row| row.0.to_owned()).collect();
    let digits: String = rows.iter().map(|row| row.1.to_string()).collect();
    let src = program(imports, decls, &exprs);
    check(&src);
    assert_eq!(tree(&src), format!("1{digits}"), "{exprs:?}");
    for (index, (expr, &(_, _, vm_code))) in exprs.iter().zip(rows).enumerate() {
        let src = program(imports, decls, std::slice::from_ref(expr));
        let run = vm(&src);
        assert!(run.contains(vm_code), "{expr}: {run}");
        let targets: &[bool] = if index == 0 { &[false, true] } else { &[false] };
        for &is_wasm in targets {
            if let Some(run) = compiled(&src, is_wasm) {
                assert!(run.contains("E09008"), "{expr}: {run}");
            }
        }
    }
}

/// The diagnostics of the type checker.
fn diagnostics(src: &str) -> String {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(FILE, src, &mut bag) {
        check_module(FILE, src, &module, &mut bag);
    }
    if bag.has_errors(false) {
        render(&bag, src)
    } else {
        String::new()
    }
}

#[test]
fn adr0152_i1_i6_operators_follow_instances() {
    assert_truths(
        "data M = M Int\n\ninstance Eq M where {\n  eq x y = True\n  neq x y = True\n}\n",
        &[
            ("M 1 /= M 1", true),
            ("[M 1] /= [M 1]", false),
            ("K 1 2 == K 1 3", true),
            ("K 1 2 /= K 1 3", false),
            ("K 1 2 == K 2 2", false),
            ("K 1 0 < K 2 0", false),
            ("K 2 0 < K 1 0", true),
            ("K 1 0 <= K 1 9", true),
            ("K 1 0 > K 2 0", true),
            ("K 1 0 >= K 1 9", true),
            ("eq (K 1 2) (K 1 3)", true),
            ("neq (K 1 2) (K 1 3)", false),
            ("Lo < Hi", false),
            ("Lo > Hi", true),
        ],
    );
    assert_digits(
        "",
        "",
        &[
            ("digit (compare (K 1 0) (K 2 0))", 2),
            ("first (max (K 1 0) (K 2 0))", 1),
            ("first (min (K 1 0) (K 2 0))", 2),
        ],
    );
}

#[test]
fn adr0152_i2_i6_elements_follow_instances() {
    assert_truths(
        "newtype Age = Age Int deriving (Eq) deriving (Ord) via (Down Int)\n\n\
         tree :: Int -> T K\ntree n = Node (Node Leaf (K 1 n) Leaf) (K 2 n) Leaf\n\n\
         same :: Eq a => a -> a -> Bool\nsame x y = x == y\n\n\
         lt :: Ord a => a -> a -> Bool\nlt x y = x < y\n",
        &[
            ("[] == []", true),
            ("[] == [K 1 2]", false),
            ("[K 1 2] == [K 1 3]", true),
            ("(K 1 2, 0) == (K 1 3, 0)", true),
            ("Just (K 1 2) == Just (K 1 3)", true),
            ("[K 1 2] < [K 1 3, K 0 0]", true),
            ("[K 1 0] < [K 2 0]", false),
            ("D (K 1 2) == D (K 1 3)", true),
            ("D (K 1 0) < D (K 2 0)", false),
            ("tree 1 == tree 2", true),
            ("tree 1 == Leaf", false),
            ("tree 1 <= tree 2", true),
            ("compare (Down (K 1 0)) (Down (K 2 0)) == 0 - 1", true),
            ("compare Lo Hi == 5", true),
            ("compare [Lo] [Hi] == 1", true),
            ("Age 1 < Age 2", false),
            ("Age 1 == Age 1", true),
            ("[Age 1] < [Age 2]", false),
            ("same [K 1 2] [K 1 3]", true),
            ("lt (Just (K 1 0)) (Just (K 2 0))", false),
            ("lt (Just (K 2 0)) Nothing", false),
            ("same 1 2", false),
        ],
    );
    let nest = "data Nest a = Nil | Cons a (Nest (a, a)) deriving (Eq)\n";
    assert_evaluator_only(
        "",
        nest,
        &[("bit (Cons (K 1 2) Nil == Cons (K 1 3) Nil)", 1, "E09008")],
    );
    let grows = "f :: Eq a => Int -> a -> Bool\nf n x = n <= 0 ? x == x : f (n - 1) [x]\n";
    assert_evaluator_only(
        "",
        grows,
        &[
            ("bit (f 0 (K 1 2))", 1, "E09008"),
            ("bit (f 300 (K 1 2))", 1, "E09008"),
        ],
    );
}

#[test]
fn adr0152_i3_library_functions_follow_instances() {
    assert_digits(
        "",
        "",
        &[
            ("bit (List.elem (K 1 2) [K 1 3])", 1),
            ("bit (List.elem (K 1 2) [K 2 2])", 0),
            ("bit (List.elem [K 1 2] [[K 1 3]])", 1),
            ("List.length (List.nub [K 1 2, K 1 3])", 1),
            ("List.length (List.nub [K 1 2, K 2 2, K 1 3])", 2),
        ],
    );
}

#[test]
fn adr0152_i3_ordered_containers_follow_instances() {
    assert_evaluator_only(
        "",
        "head :: List K -> Int\nhead (K a _ : _) = a\nhead [] = 0\n\n\
         one :: Int -> Map K Int\none n = Map.fromList [(K 1 n, 0)]\n\n\
         data E = E Int Int deriving (Ord)\n\n\
         instance Eq E where {\n  eq x y = True\n}\n",
        &[
            ("head (List.sort [K 1 0, K 2 0])", 2, "E02102"),
            (
                "Map.size (Map.fromList [(K 1 2, 0), (K 1 3, 0)])",
                1,
                "E02102",
            ),
            (
                "bit (Map.keys (Map.fromList [(K 1 0, 0), (K 2 0, 0)]) == [K 2 0, K 1 0])",
                1,
                "E02102",
            ),
            ("Map.size (append (one 2) (one 3))", 1, "E02102"),
            ("Map.size (mconcat [one 2, one 3])", 1, "E02102"),
            (
                "Set.size (append (Set.fromList [K 1 2]) (Set.fromList [K 1 3]))",
                1,
                "E02102",
            ),
            ("Set.size (Set.fromList [K 1 2, K 1 3])", 1, "E02102"),
            (
                "Map.size (Map.fromList [(E 1 2, 0), (E 1 3, 0)])",
                2,
                "E02102",
            ),
        ],
    );
}

#[test]
fn adr0152_i3_should_be_follows_instances() {
    // The VM has no handlers.
    assert_evaluator_only(
        "import std::Test\n",
        "data J = J Int Int deriving (Show)\n\n\
         instance Eq J where {\n  eq (J a _) (J b _) = a == b\n}\n\n\
         passes :: J -> J -> Int\n\
         passes x y = handle (case shouldBe x y of { () -> 1 }) with {\n  fail _ -> 0\n}\n",
        &[
            ("passes (J 1 2) (J 1 3)", 1, "E04001"),
            ("passes (J 1 2) (J 2 2)", 0, "E04001"),
        ],
    );
}

/// The functions of a type whose values reach no written instance are those of Emet ADR 0147.
#[test]
fn adr0152_i4_structural_comparisons_are_unchanged() {
    let src = "\
data Color = Red | Green | Blue deriving (Eq, Ord)

data T a = Leaf | Node (T a) a (T a) deriving (Eq, Ord)

bit :: Bool -> Int
bit b = b ? 1 : 0

same :: Eq a => a -> a -> Bool
same x y = x == y

pub main :: Int
main = bit ([1, 2] == [1, 2]) + bit (Red < Blue) + bit (compare (1, \"a\") (2, \"b\") < 0)
  + bit (Node Leaf 1 Leaf == Leaf) + bit (same (Just 1) Nothing)
";
    let written = "\
data K = K Int

instance Eq K where {
  eq x y = True
}

";
    let ir = |src: &str| {
        let bytes = compile_source_to_mcore_ir(FILE, src, &BuildConfig::default())
            .unwrap_or_else(|bag| panic!("{}", render(&bag, src)));
        let module = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode mcore-ir");
        format!("{module:#?}\n")
    };
    let actual = ir(src);
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/adr0152/structural.mcore-ir.txt"
    );
    let expected = std::fs::read_to_string(path)
        .expect("read the saved mcore-ir")
        .replace("\r\n", "\n");
    assert!(actual == expected, "mcore-ir changed:\n{actual}");
    // An instance that the comparisons do not reach adds no function that compares.
    let with_instance = ir(&src.replace("data T a", &format!("{written}data T a")));
    let count = |ir: &str| ir.matches("__compare_").count();
    assert_eq!(count(&with_instance), count(&actual));
}

#[test]
fn adr0152_i5_missing_instances_are_rejected() {
    let cases = [
        ("data N = N Int", "N 1 == N 1", "no instance for `Eq N`"),
        (
            "data N = N Int",
            "[N 1] == [N 1]",
            "no instance for `Eq (List N)`: `N` has no `Eq` instance",
        ),
        (
            "data N = N Int",
            "(N 1, 0) == (N 1, 0)",
            "`N` has no `Eq` instance",
        ),
        (
            "data N = N Int",
            "Just [N 1] == Nothing",
            "`N` has no `Eq` instance",
        ),
        (
            "inc :: Int -> Int\ninc n = n + 1",
            "inc == inc",
            "no instance for `Eq (Int -> Int)`: functions cannot be compared",
        ),
        (
            "inc :: Int -> Int\ninc n = n + 1",
            "[inc] == [inc]",
            "`Int -> Int` has no `Eq` instance",
        ),
        (
            "data F = F (Int -> Int) deriving (Eq)",
            "True",
            "cannot derive `Eq` for `F`: a field of `F` has type `Int -> Int`, which has no `Eq` instance",
        ),
        (
            "same :: a -> a -> Bool\nsame x y = x == y",
            "same 1 1",
            "no instance for `Eq a`: add `Eq a =>` to the signature of `same`",
        ),
        (
            "same :: a -> a -> Bool\nsame x y = x < y",
            "same 1 1",
            "no instance for `Ord a`: add `Ord a =>` to the signature of `same`",
        ),
        (
            "data N = N Int\n\nlocal :: Int -> Bool\nlocal n = same (N n) (N n) where {\n  same x y = x == y\n}",
            "local 1",
            "no instance for `Eq N`",
        ),
        (
            "use :: (forall a. a -> a -> Bool) -> Int\nuse f = 0",
            "use (\\x y -> x == y) == 0",
            "no instance for `Eq a`",
        ),
        (
            "data Box a = Box Int\n\ninstance Eq (Box Int) where {\n  eq x y = True\n}\n\ninstance Eq (Box Bool) where {\n  eq x y = False\n}",
            "Box 1 == Box 2",
            "ambiguous `Eq` instance for `Box ",
        ),
    ];
    for (decls, expr, message) in cases {
        let src = program("", decls, &[format!("bit ({expr})")]);
        let actual = diagnostics(&src);
        assert!(actual.contains("E02114"), "{expr}: {actual}\n{src}");
        assert!(actual.contains(message), "{expr}: {actual}\n{src}");
    }
    let place = program(
        "",
        "data N = N Int\n\nf :: Int -> Bool\nf n = [N n] == []",
        &[],
    );
    let line = place
        .lines()
        .position(|line| line.starts_with("f n = "))
        .expect("the comparison")
        + 1;
    let actual = diagnostics(&place);
    assert!(actual.contains(&format!("{FILE}:{line}:7")), "{actual}");
    assert_truths(
        "same :: Eq a => a -> a -> Bool\nsame x y = x == y\n\n\
         equal :: Ord a => a -> a -> Bool\nequal x y = x == y\n\n\
         local :: Int -> Bool\nlocal n = same n n && same \"a\" \"a\" where {\n  same x y = x == y\n}\n",
        &[
            ("same 1 1", true),
            ("equal 'a' 'b'", false),
            ("local 1", true),
            ("(1, 2, 3, 4) == (1, 2, 3, 4)", true),
            ("(1, 2, 3, 4, 5) == (1, 2, 3, 4, 5)", true),
            ("(1, 2, 3, 4, 5, 6, 7, 8) == (1, 2, 3, 4, 5, 6, 7, 8)", true),
        ],
    );
    assert_digits(
        "import std::Fin\n",
        "none :: Fin 1 -> Bool\nnone x = Just x == Nothing\n",
        &[("bit (none Fin.FZ)", 0)],
    );
}

/// Runs `emet` with `args` in a new directory with `files`.
fn in_project(name: &str, files: &[(&str, &str)], args: &[&str]) -> (PathBuf, bool, String) {
    let dir = std::env::temp_dir().join(format!("emet_adr0152_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).expect("create a directory");
    for (path, text) in files {
        std::fs::write(dir.join(path), text).expect("write a file");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_emet"))
        .current_dir(&dir)
        .args(args)
        .output()
        .expect("run emet");
    let is_success = output.status.success();
    let text = [output.stdout, output.stderr].concat();
    (dir, is_success, String::from_utf8_lossy(&text).into_owned())
}

#[test]
fn adr0152_i7_instances_are_selected_by_type() {
    let decls = "\
data Box a = Box Int

instance Eq (Box Int) where {
  eq x y = True
}

instance Eq (Box Bool) where {
  eq x y = False
}

ints :: Int -> Box Int
ints n = Box n

bools :: Int -> Box Bool
bools n = Box n
";
    assert_truths(
        decls,
        &[
            ("ints 1 == ints 2", true),
            ("bools 1 == bools 1", false),
            ("[ints 1] == [ints 2]", true),
            ("[bools 1] == [bools 1]", false),
            ("ints 1 == Box 2", true),
        ],
    );
    let doc = program("", decls, &["0".to_owned()]).replace(
        "bit :: Bool -> Int\n",
        "-- | Compares.\n--\n-- >>> Box 1 == Box 2\n-- True\nbit :: Bool -> Int\n",
    );
    let (dir, _, run) = in_project("doc", &[("src/doc.emet", &doc)], &["test", "src/doc.emet"]);
    assert!(run.contains("E02114"), "{run}");
    let _ = std::fs::remove_dir_all(dir);

    let module = |name: &str, result: &str| {
        format!(
            "data T = T Int\n\ninstance Eq T where {{\n  eq x y = {result}\n}}\n\n\
             pub {name} :: Int\n{name} = T 1 == T 1 ? 1 : 0\n\n\
             pub {name}s :: Int\n{name}s = [T 1] == [T 1] ? 1 : 0\n"
        )
    };
    let files = [
        (
            "emet.toml",
            "[package]\nname = \"named\"\nversion = \"0.1.0\"\nentry = \"src/main.emet\"\n",
        ),
        ("src/a.emet", &module("one", "True")),
        ("src/b.emet", &module("two", "False")),
        (
            "src/main.emet",
            "import package::a::{one, ones}\nimport package::b::{two, twos}\n\n\
             pub main :: Int\nmain = 10000 + one * 1000 + ones * 100 + two * 10 + twos\n\n\
             -- | Each type has its own instance.\n\
             -- >>> main\n-- 11100\npub result :: Int\nresult = main\n",
        ),
    ];
    let (dir, is_success, run) = in_project("test", &files, &["test"]);
    assert!(is_success, "{run}");
    let _ = std::fs::remove_dir_all(dir);
    if let Some(target) = host_target() {
        let args = ["build", "--emit", "exe", "--target", target, "-o", "out"];
        let (dir, _, build) = in_project("build", &files, &args);
        let run = Command::new(dir.join("out"))
            .output()
            .unwrap_or_else(|e| panic!("{e}: {build}"));
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim_end(), "11100");
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn adr0152_i8_local_classes_do_not_change_operators() {
    let own = "\
class Eq a where {
  equal :: a -> a -> Bool
}

data N = N Int

instance Eq N where {
  equal x y = True
}

";
    let src = format!("{own}pub main :: Int\nmain = 1 == 1 ? 1 : 0\n");
    assert_runs(&src, "1", &[]);
    let src = format!("{own}pub main :: Int\nmain = N 1 == N 1 ? 1 : 0\n");
    let actual = diagnostics(&src);
    assert!(actual.contains("E02114"), "{actual}");
}

#[test]
fn adr0152_i9_user_equality_is_opaque_to_refinements() {
    let decls = |ty: &str| {
        format!(
            "needs :: (k :: {ty}) -> {{x :: {ty} | k == x}} -> Int\nneeds k x = 1\n\n\
             f :: {ty} -> {ty} -> Int\nf x y = x == y ? needs x y : 0\n"
        )
    };
    let src = program("", &decls("K"), &["f (K 1 2) (K 1 3)".to_owned()]);
    let actual = diagnostics(&src);
    assert!(actual.contains("E02111"), "{actual}\n{src}");
    assert_digits("", &decls("Int"), &[("f 3 3", 1), ("f 3 4", 0)]);
}

#[test]
fn adr0152_i10_omitted_methods_use_class_defaults() {
    assert_digits(
        "",
        "data C = A | B deriving (Eq)\n\n\
         instance Ord C where {\n  compare A B = 1\n  compare B A = 0 - 1\n  compare x y = 0\n}\n\n\
         code :: C -> Int\ncode A = 1\ncode B = 2\n",
        &[
            ("order (ordering A B)", 2),
            ("code (max A B)", 1),
            ("code (min A B)", 2),
            ("order (ordering [A] [B])", 2),
            ("bit (neq (K 1 2) (K 1 3))", 0),
        ],
    );
}

#[test]
fn adr0152_i11_patterns_do_not_call_methods() {
    assert_digits(
        "",
        "data Z = Y | W Int\n\n\
         instance Eq Z where {\n  eq x y = eq x y\n}\n\n\
         code :: Z -> Int\ncode Y = 1\ncode (W 3) = 2\ncode (W n) = n\n",
        &[("code Y", 1), ("code (W 3)", 2), ("code (W 5)", 5)],
    );
}

#[test]
fn adr0152_i12_unlawful_order_terminates() {
    let decls = "\
data U = U Int deriving (Eq)

instance Ord U where {
  compare x y = 1
}

units :: Int -> List U
units n = n <= 0 ? [] : U n : units (n - 1)
";
    let rows = [
        ("List.length (List.sort (units 0))", "0"),
        ("List.length (List.sort (units 1))", "1"),
        ("List.length (List.sort (units 1000))", "1000"),
        (
            "Map.size (Map.fromList (List.map (\\u -> (u, 0)) (units 100))) > 0 ? 1 : 0",
            "1",
        ),
    ];
    for (expr, expected) in rows {
        let src = format!("{IMPORTS}\n{decls}\npub main :: Int\nmain = {expr}\n");
        check(&src);
        assert_eq!(tree(&src), expected, "{expr}");
        // The recursion of `units 1000` needs more than the stack of a test thread there.
        if expected != "1000" {
            assert!(vm(&src).contains("E02102"), "{expr}");
        }
    }
}

/// A type of the generated values.
#[derive(Debug, Clone)]
enum Shape {
    Int,
    /// Compared by its written instances.
    K,
    List(Box<Self>),
    Pair(Box<Self>, Box<Self>),
    Maybe(Box<Self>),
    Down(Box<Self>),
}

#[derive(Debug, Clone)]
enum Data {
    Int(i64),
    K(i64, i64),
    List(Vec<Self>),
    Pair(Box<(Self, Self)>),
    Maybe(Option<Box<Self>>),
    Down(Box<Self>),
}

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
        if depth == 0 {
            return if self.below(3) == 0 {
                Shape::Int
            } else {
                Shape::K
            };
        }
        let mut inner = || Box::new(self.shape(depth - 1));
        let (a, b) = (inner(), inner());
        match self.below(4) {
            0 => Shape::List(a),
            1 => Shape::Pair(a, b),
            2 => Shape::Maybe(a),
            _ => Shape::Down(a),
        }
    }

    fn value(&mut self, shape: &Shape) -> Data {
        let mut small = || i64::try_from(self.below(3)).expect("a small number");
        match shape {
            Shape::Int => Data::Int(small()),
            Shape::K => Data::K(small(), small()),
            Shape::List(elem) => Data::List((0..self.below(4)).map(|_| self.value(elem)).collect()),
            Shape::Pair(a, b) => Data::Pair(Box::new((self.value(a), self.value(b)))),
            Shape::Maybe(_) if self.below(4) == 0 => Data::Maybe(None),
            Shape::Maybe(a) => Data::Maybe(Some(Box::new(self.value(a)))),
            Shape::Down(a) => Data::Down(Box::new(self.value(a))),
        }
    }

    /// `value` with other numbers where the instance of `K` does not look.
    fn blurred(&mut self, value: &Data) -> Data {
        match value {
            Data::Int(n) => Data::Int(*n),
            Data::K(a, _) => Data::K(*a, 9),
            Data::List(items) => Data::List(items.iter().map(|item| self.blurred(item)).collect()),
            Data::Pair(both) => {
                Data::Pair(Box::new((self.blurred(&both.0), self.blurred(&both.1))))
            }
            Data::Maybe(inner) => Data::Maybe(inner.as_ref().map(|v| Box::new(self.blurred(v)))),
            Data::Down(inner) => Data::Down(Box::new(self.blurred(inner))),
        }
    }
}

/// The order that the instances define.
fn reference(x: &Data, y: &Data) -> Ordering {
    match (x, y) {
        (Data::Int(x), Data::Int(y)) => x.cmp(y),
        (Data::K(x, _), Data::K(y, _)) => y.cmp(x),
        (Data::List(xs), Data::List(ys)) => xs
            .iter()
            .zip(ys)
            .map(|(x, y)| reference(x, y))
            .find(|order| order.is_ne())
            .unwrap_or_else(|| xs.len().cmp(&ys.len())),
        (Data::Pair(x), Data::Pair(y)) => reference(&x.0, &y.0).then_with(|| reference(&x.1, &y.1)),
        (Data::Maybe(Some(x)), Data::Maybe(Some(y))) => reference(x, y),
        (Data::Maybe(x), Data::Maybe(y)) => x.is_some().cmp(&y.is_some()),
        (Data::Down(x), Data::Down(y)) => reference(y, x),
        (x, y) => unreachable!("{x:?} {y:?}"),
    }
}

fn type_text(shape: &Shape) -> String {
    match shape {
        Shape::Int => "Int".to_owned(),
        Shape::K => "K".to_owned(),
        Shape::List(a) => format!("(List {})", type_text(a)),
        Shape::Pair(a, b) => format!("({}, {})", type_text(a), type_text(b)),
        Shape::Maybe(a) => format!("(Maybe {})", type_text(a)),
        Shape::Down(a) => format!("(Down {})", type_text(a)),
    }
}

fn value_text(value: &Data) -> String {
    match value {
        Data::Int(n) => n.to_string(),
        Data::K(a, b) => format!("(K {a} {b})"),
        Data::List(items) => {
            let items: Vec<String> = items.iter().map(value_text).collect();
            format!("[{}]", items.join(", "))
        }
        Data::Pair(both) => format!("({}, {})", value_text(&both.0), value_text(&both.1)),
        Data::Maybe(None) => "Nothing".to_owned(),
        Data::Maybe(Some(inner)) => format!("(Just {})", value_text(inner)),
        Data::Down(inner) => format!("(Down {})", value_text(inner)),
    }
}

#[test]
fn adr0152_i2_i6_generated_values_match_evaluator() {
    let mut numbers = Numbers(152);
    for _ in 0..6 {
        let mut decls = String::new();
        let mut exprs = Vec::new();
        let mut digits = String::from("1");
        for i in 0..36 {
            let depth = numbers.below(4) as usize;
            let shape = numbers.shape(depth);
            let left = numbers.value(&shape);
            let right = if i % 3 == 0 {
                numbers.blurred(&left)
            } else {
                numbers.value(&shape)
            };
            let ty = type_text(&shape);
            decls.push_str(&format!(
                "f{i} :: {ty} -> {ty} -> Int\n\
                 f{i} x y = bit (x == y) + bit (x < y) * 2 + (compare x y + 1) * 3\n\n"
            ));
            exprs.push(format!("f{i} {} {}", value_text(&left), value_text(&right)));
            digits.push(match reference(&left, &right) {
                Ordering::Less => '2',
                Ordering::Equal => '4',
                Ordering::Greater => '6',
            });
        }
        assert_runs(&program("", &decls, &exprs), &digits, &exprs);
    }
}
