//! Emet ADR 0155: the methods of the classes that a program declares are
//! selected by the types that the type checker resolved, and the evidence of an
//! instance's context reaches the body of the method on every backend.

#[cfg(feature = "haskell-import")]
mod haskell_project;

mod backends;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use emet::compiler::BuildConfig;
use emet::compiler::mcore_ir::emit_mcore_ir_artifacts;
use emet::diagnostic::DiagnosticBag;
use emet::embed::EmbedEngine;
use emet::syntax::parse_module;
use emet::testing::{TestConfig, TestOutputFormat, run_emet_tests};

use backends::{
    FILE, Workspace, assert_only_tree, assert_rows, check_error, failures, int, native, render,
    results, tree_eval, wasm,
};

/// `Size` with instances for `Int` and `Bool`, and `Int` constants: a literal
/// has the type `Nat`.
const SIZE: &str = "\
class Size a where {
  size :: a -> Int
}

instance Size Int where {
  size n = n
}

instance Size Bool where {
  size _ = 100
}

data Box a = Box a

one :: Int
one = 1

two :: Int
two = 2

";

const BOX: &str = "\
instance Size a => Size (Box a) where {
  size (Box x) = size x + 1
}

";

const LIST: &str = "\
instance Size a => Size (List a) where {
  size [] = 0
  size (x : xs) = 10 * size x + size xs
}

";

/// `SIZE`, the declarations `decls`, and `main`.
fn sized(decls: &str, main: &str) -> String {
    format!("{SIZE}{decls}\npub main :: Int\nmain = {main}\n")
}

/// A project named `p` whose entry module is `main`.
fn package_results(
    name: &str,
    main: &str,
    modules: &[(&str, &str)],
) -> Vec<(&'static str, Result<i64, String>)> {
    let ws = Workspace::new(name);
    let manifest = "[package]\nname = \"p\"\nversion = \"0.1.0\"\nentry = \"src/main.emet\"\n";
    let mut files = BTreeMap::from([
        ("emet.toml".to_owned(), manifest.to_owned()),
        ("src/main.emet".to_owned(), main.to_owned()),
    ]);
    for (path, source) in modules {
        files.insert(format!("src/{path}.emet"), (*source).to_owned());
    }
    for (path, source) in &files {
        ws.write(path, source);
    }
    let tree = EmbedEngine::new()
        .load_memory_project(&files)
        .and_then(|program| program.call_function("main", vec![]));
    [
        ("tree", Some(int(tree.map(|r| r.result.value), main))),
        ("native", native(&ws, &ws.0)),
        ("wasm", Some(wasm(&ws, &ws.0))),
    ]
    .into_iter()
    .filter_map(|(backend, res)| Some((backend, res?)))
    .collect()
}

#[test]
fn adr0155_i1_i3_a1_instance_context_agrees() {
    assert_rows(&[
        ("list", sized(LIST, "size [two, one]"), 30),
        (
            "list_empty",
            sized(LIST, "size (tail1 [one])").replace(
                "\npub main",
                "\ntail1 :: List Int -> List Int\ntail1 [] = []\ntail1 (_ : r) = r\n\npub main",
            ),
            0,
        ),
        ("box", sized(BOX, "size (Box one)"), 2),
        ("box_bool", sized(BOX, "size (Box True)"), 101),
        (
            "two_types",
            sized(BOX, "1000 * size (Box one) + size (Box True)"),
            2101,
        ),
        (
            "two_contexts",
            sized(
                "instance (Size a, Size b) => Size (a, b) where {\n  size (x, y) = 10 * size x + size y\n}\n",
                "size (two, True)",
            ),
            120,
        ),
        ("nested", sized(LIST, "size [[two, one], [one]]"), 400),
        ("box_box", sized(BOX, "size (Box (Box one))"), 3),
        (
            "mixed",
            sized(&format!("{BOX}{LIST}"), "size [Box two, Box one]"),
            50,
        ),
        (
            "tree",
            sized(
                "data Tree a = Leaf | Node (Tree a) a (Tree a)\n\n\
                 instance Size a => Size (Tree a) where {\n  size Leaf = 0\n  \
                 size (Node l x r) = size l + size x + size r\n}\n",
                "size (Node Leaf two (Node Leaf one Leaf))",
            ),
            3,
        ),
        (
            "calls_constrained",
            sized(
                "total :: Size a => a -> Int\ntotal x = size x + 1000\n\n\
                 instance Size a => Size (Box a) where {\n  size (Box x) = total x\n}\n",
                "size (Box one)",
            ),
            1001,
        ),
        (
            "from_constrained",
            sized(
                &format!("{LIST}g :: Size a => a -> Int\ng x = size x\n"),
                "g [two, one]",
            ),
            30,
        ),
        (
            "lambda",
            sized(
                "app :: (b -> Int) -> b -> Int\napp h y = h y\n\n\
                 instance Size a => Size (Box a) where {\n  \
                 size (Box x) = app (\\y -> size y + 1) x\n}\n",
                "size (Box one)",
            ),
            2,
        ),
        (
            "value",
            sized(
                "app :: (b -> Int) -> b -> Int\napp h y = h y\n\n\
                 instance Size a => Size (Box a) where {\n  size (Box x) = app size x\n}\n",
                "size (Box one)",
            ),
            1,
        ),
        (
            "superclass",
            sized(
                &format!(
                    "{BOX}class Size a => Big a where {{\n  big :: a -> Int\n}}\n\n\
                     instance Big Int where {{\n  big n = n + 10\n}}\n\n\
                     instance Big a => Big (Box a) where {{\n  big (Box x) = size x + big x\n}}\n"
                ),
                "big (Box one)",
            ),
            12,
        ),
        (
            "other_class",
            sized(
                "class Named a where {\n  name :: a -> Int\n}\n\n\
                 instance Named Int where {\n  name n = n + 5\n}\n\n\
                 instance Named a => Size (Box a) where {\n  size (Box x) = name x\n}\n",
                "size (Box one)",
            ),
            6,
        ),
        (
            "nullary",
            sized(
                "class Def a where {\n  def :: a\n}\n\n\
                 instance Def Int where {\n  def = 5\n}\n\n\
                 instance Def Bool where {\n  def = True\n}\n\n\
                 instance Def a => Def (Box a) where {\n  def = Box def\n}\n\n\
                 boxed :: Box Int\nboxed = def\n\n\
                 unbox :: Box Int -> Int\nunbox (Box x) = x\n",
                "unbox boxed",
            ),
            5,
        ),
        (
            "partial",
            sized(
                "class Scale a where {\n  scale :: Int -> a -> Int\n}\n\n\
                 instance Scale Int where {\n  scale k n = k * n\n}\n\n\
                 instance Scale a => Scale (Box a) where {\n  scale k (Box x) = scale k x + 1\n}\n\n\
                 app :: (b -> Int) -> b -> Int\napp h y = h y\n",
                "app (scale 10) (Box two)",
            ),
            21,
        ),
    ]);
}

#[test]
fn adr0155_i1_i3_default_methods_agree() {
    let twice = "\
class Size a where {
  size :: a -> Int
  twice :: a -> Int
  twice x = 2 * size x
}

instance Size Int where {
  size n = n
}

data Box a = Box a

one :: Int
one = 1

";
    let main = "\npub main :: Int\nmain = twice (Box one)\n";
    assert_rows(&[
        ("default_of_context", format!("{twice}{BOX}{main}"), 4),
        (
            "default_of_element",
            format!(
                "{twice}instance Size a => Size (Box a) where {{\n  size (Box x) = size x + 1\n  \
                 twice (Box x) = twice x + 50\n}}\n{main}"
            ),
            52,
        ),
        (
            "default_uses_superclass",
            sized(
                &format!(
                    "{BOX}class Size a => Big a where {{\n  big :: a -> Int\n  big x = size x + low x\n  \
                     low :: a -> Int\n}}\n\n\
                     instance Big Int where {{\n  low n = n + 10\n}}\n\n\
                     instance Big a => Big (Box a) where {{\n  low (Box x) = big x\n}}\n"
                ),
                "big (Box one)",
            ),
            14,
        ),
    ]);
}

#[test]
fn adr0155_i2_same_head_instances_are_distinct() {
    assert_rows(&[
        (
            "same_head",
            sized(
                "instance Size (Box Int) where {\n  size _ = 1\n}\n\n\
                 instance Size (Box Bool) where {\n  size _ = 2\n}\n",
                "10 * size (Box one) + size (Box True)",
            ),
            12,
        ),
        (
            "two_parameters",
            "class Conv a b where {\n  conv :: a -> b -> Int\n}\n\n\
             instance Conv Int Int where {\n  conv _ _ = 1\n}\n\n\
             instance Conv Int Bool where {\n  conv _ _ = 2\n}\n\n\
             one :: Int\none = 1\n\n\
             pub main :: Int\nmain = 10 * conv one one + conv one True\n"
                .to_owned(),
            12,
        ),
        (
            "class_named_like_a_standard_one",
            "class Show a where {\n  show :: a -> Int\n}\n\n\
             instance Show Int where {\n  show n = n + 2\n}\n\n\
             data Box a = Box a\n\n\
             instance Show a => Show (Box a) where {\n  show (Box x) = show x + 1\n}\n\n\
             one :: Int\none = 1\n\n\
             pub main :: Int\nmain = show (Box one)\n"
                .to_owned(),
            4,
        ),
    ]);
    let err = check_error(&sized(
        "instance Size (Box Int) where {\n  size _ = 1\n}\n",
        "size (Box True)",
    ));
    assert!(err.contains("E02114"), "{err}");
}

/// The types of Haskell are distinct from those of Emet (Emet ADR 0153).
/// The evaluator and the mSSA VM do not run the functions of `std::Haskell`.
#[test]
fn adr0155_i2_haskell_types_are_distinct() {
    let src = "import std::Haskell\n\n\
         class Size a where {\n  size :: a -> Int\n}\n\n\
         instance Size Int where {\n  size n = n\n}\n\n\
         instance Size hs::Prelude::Int where {\n  size _ = 100\n}\n\n\
         instance Size a => Size (Maybe a) where {\n  size Nothing = 0\n  \
         size (Just x) = size x + 1\n}\n\n\
         instance Size a => Size (hs::Prelude::Maybe a) where {\n  \
         size m = 10 + size (Haskell.toMaybe m)\n}\n\n\
         one :: Int\none = 1\n\n\
         pub main :: Int\nmain = size (Just one) + size (Haskell.fromMaybe (Just (Haskell.fromInt one)))\n";
    let name = "haskell_types";
    let ws = Workspace::new(name);
    let input = ws.write("main.emet", src);
    let got = [
        ("native", native(&ws, &input)),
        ("wasm", Some(wasm(&ws, &input))),
    ]
    .into_iter()
    .filter_map(|(backend, res)| Some((backend, res?)))
    .collect();
    let failed = failures(name, 113, got);
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A name of Haskell hides the method of an imported class. The method has an instance for
/// the same type, so a call that still selected an instance would give 107.
#[cfg(feature = "haskell-import")]
#[test]
fn adr0155_i2_haskell_name_hides_class_method() {
    let hs = "module Measure (size) where\nsize :: Int -> Int\nsize n = n + 40\n";
    let shapes = "pub class Size a where {
  size :: a -> Int
}

instance Size Int where {
  size n = n * 100
}

instance Size hs::Prelude::Int where {
  size _ = 7
}

pub sizeOf :: Int -> Int
sizeOf n = size n
";
    let main = "import std::Haskell
import shapes::*
import h::{size}

pub main :: Int
main = Haskell.toInt (size (Haskell.fromInt 2)) + sizeOf 1
";
    haskell_project::Project::new(&[("Measure.hs", hs)], main)
        .with_module("shapes", shapes)
        .assert_runs("Haskell name over a class method", "142");
}

#[test]
fn adr0155_i2_modules_keep_their_classes_and_types() {
    let with_type = |n: i64| {
        format!(
            "import package::sized::{{Size, size}}\n\npub data T = T\n\n\
             instance Size T where {{\n  size _ = {n}\n}}\n\n\
             pub value{n} :: Int\nvalue{n} = size T\n"
        )
    };
    let with_class = |n: i64| {
        format!(
            "class Size a where {{\n  size :: a -> Int\n}}\n\n\
             instance Size Int where {{\n  size x = x + {n}\n}}\n\n\
             zero :: Int\nzero = 0\n\n\
             pub value{n} :: Int\nvalue{n} = size zero\n"
        )
    };
    let main = "import package::a::{value1}\nimport package::b::{value2}\n\n\
                pub main :: Int\nmain = 10 * value1 + value2\n";
    let sized_mod = "pub class Size a where {\n  size :: a -> Int\n}\n";
    let mut failed = failures(
        "same_type_name",
        12,
        package_results(
            "same_type_name",
            main,
            &[
                ("sized", sized_mod),
                ("a", &with_type(1)),
                ("b", &with_type(2)),
            ],
        ),
    );
    failed.extend(failures(
        "same_class_name",
        12,
        package_results(
            "same_class_name",
            main,
            &[("a", &with_class(1)), ("b", &with_class(2))],
        ),
    ));
    failed.extend(failures(
        "imported_instance",
        3,
        package_results(
            "imported_instance",
            "import package::boxes::{Size, size, Box}\n\n\
             one :: Int\none = 1\n\n\
             pub main :: Int\nmain = size (Box (Box one))\n",
            &[(
                "boxes",
                "pub class Size a where {\n  size :: a -> Int\n}\n\n\
                 pub data Box a = Box a\n\n\
                 instance Size Int where {\n  size n = n\n}\n\n\
                 instance Size a => Size (Box a) where {\n  size (Box x) = size x + 1\n}\n",
            )],
        ),
    ));
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn adr0155_i2_doctest_ambiguous_instance() {
    let ws = Workspace::new("doctest");
    let source = format!(
        "{SIZE}instance Size (Box Int) where {{\n  size _ = 1\n}}\n\n\
         instance Size (Box Bool) where {{\n  size _ = 2\n}}\n\n\
         -- >>> size (Box True)\n-- 2\n\
         pub boxed :: Int\nboxed = size (Box one)\n"
    );
    let file = ws.write("box.emet", &source);
    let config = TestConfig {
        jobs: 1,
        no_history: true,
        format: TestOutputFormat::Json,
        ..TestConfig::default()
    };
    let outcome = run_emet_tests(&[file], &config);
    let report = outcome.report.expect("the doctest runs");
    let messages: Vec<String> = report
        .results
        .iter()
        .map(|r| {
            format!(
                "{}: {}",
                r.outcome.as_str(),
                r.message.clone().unwrap_or_default()
            )
        })
        .collect();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].contains("E02114"), "{messages:?}");
}

#[test]
fn adr0155_i4_undetermined_type() {
    assert_rows(&[
        (
            "no_context",
            sized(
                "instance Size (Box a) where {\n  size _ = 7\n}\n",
                "size (Box one)",
            ),
            7,
        ),
        (
            "no_context_open",
            sized(
                "instance Size (Box a) where {\n  size _ = 7\n}\n\n\
                 f :: a -> Int\nf x = size (Box x)\n",
                "f two + f True",
            ),
            14,
        ),
        (
            "context_solved_without_the_variable",
            sized(
                "instance Size (List a) where {\n  size _ = 3\n}\n\n\
                 instance Size a => Size (Box a) where {\n  size _ = 7\n}\n\n\
                 f :: a -> Int\nf x = size (Box [x])\n",
                "f True + f 'a'",
            ),
            14,
        ),
        (
            "element_not_fixed",
            sized(
                "instance Size (List a) where {\n  size _ = 7\n}\n",
                "size []",
            ),
            7,
        ),
    ]);
}

/// `count` functions `f0`, `f1`, … that each call the next one with `arg` and
/// a last one with the body `last`.
fn chain(count: usize, arg: &str, last: &str) -> String {
    let mut out = String::new();
    for i in 0..count {
        let _ = write!(
            out,
            "f{i} :: Size a => a -> Int\nf{i} x = f{} {arg}\n\n",
            i + 1
        );
    }
    let _ = write!(out, "f{count} :: Size a => a -> Int\nf{count} x = {last}\n");
    out
}

#[test]
fn adr0155_i5_a5_copy_limits() {
    // The stack of the main thread of `emet`.
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(check_copy_limits)
        .expect("spawn")
        .join()
        .expect("join");
}

fn check_copy_limits() {
    let deep = |last: &str| {
        sized(
            &format!("{LIST}{}", chain(128, "[[[[[[[[x]]]]]]]]", last)),
            "f0 one",
        )
    };
    // Each level multiplies by 10, so the value is compared at the leaf only.
    let deep = |last: &str| {
        deep(last).replace(
            "size (x : xs) = 10 * size x + size xs",
            "size (x : xs) = size x + size xs",
        )
    };
    assert_rows(&[
        // The version of `f0` without evidence calls `f1` at an open type.
        (
            "chain_of_lists",
            sized(&format!("{LIST}{}", chain(2, "[x]", "size x")), "f0 one"),
            100,
        ),
        ("depth_1024", deep("size x"), 1),
        (
            // No tail calls: the analysis of a long chain of them is slow in mimoid.
            "chain_1600",
            sized("", "f0 one").replace(
                "\npub main",
                &format!(
                    "{}\npub main",
                    chain(1600, "x", "size x").replace("x = f", "x = 1 + f")
                ),
            ),
            1601,
        ),
    ]);
    assert_only_tree(
        "depth_1025",
        &deep("g [x]\n\ng :: Size a => a -> Int\ng x = size x"),
        1,
        "grows too deep",
    );
    assert_only_tree(
        "nest",
        &sized(
            "instance (Size a, Size b) => Size (a, b) where {\n  size (x, y) = size x + size y\n}\n\n\
             data Nest a = Nil | Cons a (Nest (a, a))\n\n\
             instance Size a => Size (Nest a) where {\n  size Nil = 0\n  \
             size (Cons x r) = size x + size r\n}\n",
            "size (Cons one (Cons (one, two) Nil))",
        ),
        4,
        "cannot compile `size`: type variable `a` grows without bound",
    );
    assert_only_tree(
        "growing_function",
        "class Size a where {\n  size :: Int -> a -> Int\n}\n\n\
         instance Size Int where {\n  size _ n = n\n}\n\n\
         data Box a = Box a\n\n\
         g :: Size w => Int -> w -> Int\ng n y = size n y\n\n\
         instance Size a => Size (Box a) where {\n  \
         size n (Box x) = n <= 0 ? 5 : g (n - 1) (Box (Box x))\n}\n\n\
         two :: Int\ntwo = 2\n\n\
         pub main :: Int\nmain = size 3 (Box two)\n",
        5,
        "grows too deep",
    );
    // The type doubles 60 times. The values stay small, since the evaluator does not share
    // the parts of a tuple.
    assert_only_tree(
        "pairs",
        "class Width a where {\n  width :: P a -> Int\n}\n\n\
         data P a = P | Q a\n\n\
         instance Width Int where {\n  width _ = 1\n}\n\n\
         left :: P (a, b) -> P a\nleft _ = P\n\n\
         twice :: P a -> P (a, a)\ntwice _ = P\n\n\
         instance (Width a, Width b) => Width (a, b) where {\n  width p = width (left p) + 1\n}\n\n\
         grow :: Width a => Int -> P a -> Int\ngrow n p = n <= 0 ? width p : grow (n - 1) (twice p)\n\n\
         start :: P Int\nstart = P\n\n\
         sixty :: Int\nsixty = 60\n\n\
         pub main :: Int\nmain = grow sixty start\n",
        61,
        "cannot compile `grow`: type variable `a` grows without bound",
    );
}

#[test]
fn adr0155_i6_default_bodies_are_checked() {
    let program = |body: &str| {
        format!(
            "class Size a where {{\n  size :: a -> Int\n  twice :: a -> Int\n  {body}\n}}\n\n\
             instance Size Int where {{\n  size n = n\n}}\n\n\
             pub main :: Int\nmain = 1\n"
        )
    };
    let err = check_error(&program("twice x = \"bad\""));
    assert!(err.contains("E02101"), "{err}");
    assert!(err.contains(&format!("{FILE}:4:")), "{err}");
    assert_eq!(tree_eval(&program("twice x = 2 * size x")), Ok(1));
}

/// A type of the random programs.
#[derive(Clone)]
enum Ty {
    Int,
    Bool,
    Box(Box<Ty>),
    List(Box<Ty>),
    Pair(Box<Ty>, Box<Ty>),
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }

    fn ty(&mut self, depth: u32) -> Ty {
        match self.below(if depth == 0 { 2 } else { 6 }) {
            0 => Ty::Int,
            1 => Ty::Bool,
            2 | 3 => Ty::Box(Box::new(self.ty(depth - 1))),
            4 => Ty::List(Box::new(self.ty(depth - 1))),
            _ => Ty::Pair(Box::new(self.ty(depth - 1)), Box::new(self.ty(depth - 1))),
        }
    }
}

/// The constants that a random program adds in its instances.
struct Weights([i64; 6]);

/// An expression of the type `ty`, with the values of `size` and `mark` on it,
/// computed without Emet.
fn value(rng: &mut Rng, w: &Weights, ty: &Ty) -> (String, i64, i64) {
    let [int, boolean, boxed, list, pair, default] = w.0;
    let (text, size, own_mark) = match ty {
        Ty::Int => {
            let n = rng.below(3);
            (
                ["zero", "one", "two"][n as usize].to_owned(),
                n as i64 + int,
                None,
            )
        }
        Ty::Bool => {
            let b = rng.below(2) == 0;
            let text = if b { "True" } else { "False" };
            (text.to_owned(), boolean, Some(boolean + 7))
        }
        Ty::Box(a) => {
            let (e, s, m) = value(rng, w, a);
            (format!("(Box {e})"), s + boxed, Some(m + s))
        }
        Ty::List(a) => {
            let items: Vec<_> = (0..1 + rng.below(2)).map(|_| value(rng, w, a)).collect();
            let texts: Vec<&str> = items.iter().map(|(e, _, _)| e.as_str()).collect();
            let size = items.iter().map(|(_, s, _)| s + list).sum();
            (format!("[{}]", texts.join(", ")), size, None)
        }
        Ty::Pair(a, b) => {
            let (e1, s1, _) = value(rng, w, a);
            let (e2, s2, m2) = value(rng, w, b);
            (format!("({e1}, {e2})"), 2 * s1 + s2 + pair, Some(m2 + s1))
        }
    };
    (text, size, own_mark.unwrap_or(size + default))
}

/// `rows` random expressions in one program, and the sum of their values.
fn random_program(rng: &mut Rng, rows: usize) -> (String, i64) {
    let w = Weights(std::array::from_fn(|_| rng.below(9) as i64));
    let [int, boolean, boxed, list, pair, default] = w.0;
    let mut src = format!(
        "class Size a where {{\n  size :: a -> Int\n}}\n\n\
         class Size a => Mark a where {{\n  mark :: a -> Int\n  mark x = size x + {default}\n}}\n\n\
         data Box a = Box a\n\n\
         zero :: Int\nzero = 0\n\none :: Int\none = 1\n\ntwo :: Int\ntwo = 2\n\n\
         viaSize :: Size a => a -> Int\nviaSize x = size x\n\n\
         viaMark :: Mark a => a -> Int\nviaMark x = size x + mark x\n\n\
         instance Size Int where {{\n  size n = n + {int}\n}}\n\n\
         instance Size Bool where {{\n  size _ = {boolean}\n}}\n\n\
         instance Size a => Size (Box a) where {{\n  size (Box x) = viaSize x + {boxed}\n}}\n\n\
         instance Size a => Size (List a) where {{\n  size [] = 0\n  \
         size (x : xs) = size x + {list} + size xs\n}}\n\n\
         instance (Size a, Size b) => Size (a, b) where {{\n  \
         size (x, y) = 2 * size x + size y + {pair}\n}}\n\n\
         instance Mark Int where {{\n}}\n\n\
         instance Mark Bool where {{\n  mark _ = {boolean} + 7\n}}\n\n\
         instance Mark a => Mark (Box a) where {{\n  mark (Box x) = mark x + size x\n}}\n\n\
         instance Mark a => Mark (List a) where {{\n}}\n\n\
         instance (Size a, Mark a, Mark b) => Mark (a, b) where {{\n  \
         mark (x, y) = mark y + size x\n}}\n\n"
    );
    let mut sum = 0;
    let mut terms = Vec::new();
    for i in 0..rows {
        let ty = rng.ty(3);
        let (text, size, mark) = value(rng, &w, &ty);
        let (call, result) = match rng.below(3) {
            0 => ("size", size),
            1 => ("mark", mark),
            _ => ("viaMark", size + mark),
        };
        let _ = write!(src, "r{i} :: Int\nr{i} = {call} {text}\n\n");
        terms.push(format!("r{i}"));
        sum += result;
    }
    let _ = write!(src, "pub main :: Int\nmain = {}\n", terms.join(" + "));
    (src, sum)
}

#[test]
fn adr0155_a2_random_instances() {
    const WORKERS: usize = 4;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let programs: Vec<(String, i64)> = (0..200).map(|_| random_program(&mut rng, 4)).collect();
    let programs = &programs;
    let failed: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let check = move || {
                    let mut failed = Vec::new();
                    for (i, (src, want)) in programs.iter().enumerate() {
                        if i % WORKERS != worker {
                            continue;
                        }
                        let name = format!("random_{i}");
                        let got = results(&name, src);
                        for failure in failures(&name, *want, got) {
                            failed.push(format!("{failure}\n{src}"));
                        }
                    }
                    failed
                };
                std::thread::Builder::new()
                    .stack_size(8 << 20)
                    .spawn_scoped(scope, check)
                    .expect("spawn")
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("join"))
            .collect()
    });
    assert!(failed.is_empty(), "{} failed\n{}", failed.len(), failed[0]);
}

/// Programs without an instance context, a default method, two instances for one type
/// constructor, and a class with two parameters.
fn unchanged_programs() -> Vec<(&'static str, String)> {
    vec![
        (
            "constrained",
            sized(
                "total :: Size a => a -> Int\ntotal x = size x + 1000\n\n\
                 twice :: Size a => a -> Int\ntwice x = total x + size x\n",
                "twice one + total True + size two",
            ),
        ),
        (
            "context_free",
            sized(
                "instance Size (Box a) where {\n  size _ = 7\n}\n\n\
                 f :: a -> Int\nf x = size (Box x)\n",
                "f two + size (Box one)",
            ),
        ),
        (
            "superclass",
            sized(
                "class Size a => Big a where {\n  big :: a -> Int\n}\n\n\
                 instance Big Int where {\n  big n = size n + 10\n}\n\n\
                 both :: Big a => a -> Int\nboth x = big x + size x\n",
                "both two",
            ),
        ),
        (
            "values",
            sized(
                "app :: (b -> Int) -> b -> Int\napp h y = h y\n\n\
                 lift :: Size a => a -> Int\nlift x = app (\\y -> size y + n) x\n  where {\n    n = one\n  }\n",
                "app size one + lift True",
            ),
        ),
        (
            "standard",
            "import std::Show::{show}\n\n\
             twice :: Show a => a -> String\ntwice x = show x ++ show x\n\n\
             pub main :: String\nmain = twice 1 ++ twice 2\n"
                .to_owned(),
        ),
    ]
}

/// `text` without the numbers of generated names.
fn without_numbers(text: &str) -> String {
    text.split('"')
        .enumerate()
        .map(|(i, part)| {
            let generated = i % 2 == 1
                && (part.contains("__ev_") || part.starts_with('_') && !part.starts_with("_arg_"));
            if generated {
                part.trim_end_matches(|c: char| c.is_ascii_digit())
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join("\"")
}

#[test]
fn adr0155_i7_other_programs_unchanged() {
    let mut dump = String::new();
    for (name, src) in unchanged_programs() {
        let mut bag = DiagnosticBag::new();
        let module = parse_module(FILE, &src, &mut bag).expect("parse");
        let config = BuildConfig {
            optimize: false,
            ..BuildConfig::default()
        };
        let core = emit_mcore_ir_artifacts(FILE, &src, &module, &config)
            .unwrap_or_else(|bag| panic!("{name}: {}", render(&bag, &src)))
            .core;
        let mut funcs: Vec<String> = core
            .funcs
            .iter()
            .filter(|f| !f.name.contains('.'))
            .map(|f| without_numbers(&format!("{:?} {:?} = {:?}", f.name, f.params, f.body)))
            // The record has neither the kind of the operands nor `show` of an integer
            // (ADR 0144).
            .map(|f| f.replace(", repr: Exact", "").replace(", repr: Other", ""))
            .map(|f| f.replace("__typeclass_show_integer", "__typeclass_show_value"))
            .collect();
        funcs.sort();
        let _ = write!(dump, "# {name}\n{}\n", funcs.join("\n"));
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adr0155/unchanged.txt");
    // The record comes from the version before ADR 0155. Write it only from there.
    if std::env::var_os("EMET_ADR0155_RECORD").is_some() {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create fixture dir");
        std::fs::write(&path, &dump).expect("write fixture");
    }
    let recorded = std::fs::read_to_string(&path).expect("read fixture");
    for (line, (got, want)) in dump.lines().zip(recorded.lines()).enumerate() {
        assert_eq!(got, want, "line {}", line + 1);
    }
    assert_eq!(dump.lines().count(), recorded.lines().count());
}
