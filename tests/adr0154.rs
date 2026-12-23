//! Emet ADR 0154, stage 1: a constrained function whose type variable takes a larger type
//! each time the function calls itself is rejected with the call that grows. The evaluator
//! runs these programs.

mod backends;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::fmt::Write as _;

use emet::compiler::BuildConfig;
use emet::compiler::mcore_ir::emit_mcore_ir_artifacts;
use emet::diagnostic::DiagnosticBag;
use emet::syntax::parse_module;

use backends::{FILE, assert_only_tree, assert_rows, results};

const CONSTANTS: &str = "\
one :: Int
one = 1

two :: Int
two = 2

int :: Bool -> Int
int b = b ? 1 : 0

";

/// `decls`, and `main` with the value of `body`.
fn program(decls: &str, body: &str) -> String {
    format!("{CONSTANTS}{decls}\n\npub main :: Int\nmain = {body}\n")
}

/// The evaluator gives `want`. The other backends report `function` and its `var`, and the
/// call `call` that makes the type `ty` out of it.
#[track_caller]
fn assert_grows(name: &str, src: &str, want: i64, (function, var): (&str, &str), call: [&str; 2]) {
    let message = format!("cannot compile `{function}`: type variable `{var}` grows without bound");
    assert_only_tree(name, src, want, &message);
    let related = format!(
        "grows without bound: this call uses `{}` at `{}`",
        call[0], call[1]
    );
    assert_only_tree(name, src, want, &related);
}

const LIST: &str = "f :: Eq a => Int -> a -> Bool\nf n x = n <= 0 ? x == x : f (n - 1) [x]";

const SWAP: &str = "f :: (Eq a, Eq b) => Int -> a -> b -> Bool
f n x y = n <= 0 ? x == x : f (n - 1) y x";

const SIZE: &str = "\
class Size a where {
  size :: Int -> a -> Int
}

instance Size Int where {
  size _ n = n
}

data Box a = Box a

";

#[test]
fn adr0154_i1_growing_calls_terminate() {
    let f = ("f", "a");
    let list = ["f", "(List a)"];
    let maybe = ["f", "(Maybe a)"];
    let bool = |n: u32| format!("int (f {n} one)");
    for n in [0, 1, 300] {
        assert_grows("list", &program(LIST, &bool(n)), 1, f, list);
    }
    // The type of the argument decides, not the branch that runs.
    let branch = "f :: Eq a => Bool -> a -> Bool\nf b x = b ? x == x : f True [x]";
    assert_grows("branch", &program(branch, "int (f True one)"), 1, f, list);
    let two = "f :: Eq a => Int -> a -> a -> Bool\nf n x y = n <= 0 ? x == y : f (n - 1) [x] [y]";
    assert_grows("two", &program(two, "int (f 3 one two)"), 0, f, list);
    let pair = "f :: Eq a => Int -> a -> Bool\nf n x = n <= 0 ? x == x : f (n - 1) (x, x)";
    assert_grows("pair", &program(pair, &bool(3)), 1, f, ["f", "(a, a)"]);
    let mutual = |arg: &str| {
        format!(
            "f :: Eq a => Int -> a -> Bool\nf n x = n <= 0 ? x == x : g (n - 1) {arg}\n\n\
             g :: Eq b => Int -> b -> Bool\ng n x = n <= 0 ? x == x : f (n - 1) (Just x)"
        )
    };
    assert_grows(
        "mutual",
        &program(&mutual("[x]"), &bool(3)),
        1,
        f,
        ["g", "(List a)"],
    );
    assert_grows(
        "half",
        &program(&mutual("x"), &bool(3)),
        1,
        f,
        ["f", "(Maybe b)"],
    );
    let value = "app :: (a -> Bool) -> a -> Bool\napp g x = g x\n\n\
                 f :: Eq a => Int -> a -> Bool\nf n x = n <= 0 ? x == x : app (f (n - 1)) [x]";
    assert_grows("value", &program(value, &bool(3)), 1, f, list);
    let lambda = value.replace("(f (n - 1))", "(\\y -> f (n - 1) y)");
    assert_grows("lambda", &program(&lambda, &bool(3)), 1, f, list);
    let local = "f :: Eq a => Int -> a -> Bool\nf n x = n <= 0 ? same [x] [x] : f (n - 1) (Just x)\n  \
                 where {\n    same a b = a == b\n  }";
    assert_grows("where", &program(local, &bool(3)), 1, f, maybe);
    let ord = "f :: Ord a => Int -> a -> Bool\nf n x = n <= 0 ? x == x && x <= x : f (n - 1) [x]";
    assert_grows("ord", &program(ord, &bool(3)), 1, f, list);
    // Only one of the type variables grows.
    let one_of_two = "f :: (Eq a, Eq b) => Int -> a -> b -> Bool\n\
                      f n x y = n <= 0 ? x == x && y == y : f (n - 1) x [y]";
    assert_grows(
        "one_of_two",
        &program(one_of_two, "int (f 3 one two)"),
        1,
        ("f", "b"),
        ["f", "(List b)"],
    );
}

#[test]
fn adr0154_i1_growing_classes_terminate() {
    let list = "instance Size a => Size (List a) where {\n  size _ [] = 0\n  \
                size n (x : xs) = size n x + size n xs\n}\n\n\
                f :: Size a => Int -> a -> Int\nf n x = n <= 0 ? size n x : f (n - 1) [x]";
    let program_of = |decls: &str, body: &str| program(&format!("{SIZE}{decls}"), body);
    assert_grows(
        "class",
        &program_of(list, "f 3 one"),
        1,
        ("f", "a"),
        ["f", "(List a)"],
    );
    let nest = "instance (Size a, Size b) => Size (a, b) where {\n  \
                size n (x, y) = size n x + size n y\n}\n\n\
                data Nest a = Nil | Cons a (Nest (a, a))\n\n\
                instance Size a => Size (Nest a) where {\n  size _ Nil = 0\n  \
                size n (Cons x r) = size n x + size n r\n}";
    assert_grows(
        "nest",
        &program_of(nest, "size 0 (Cons one (Cons (one, two) Nil))"),
        4,
        ("size", "a"),
        ["size", "(a, a)"],
    );
    let len = "data Nest a = Nil | Cons a (Nest (a, a))\n\n\
               len :: Eq a => Nest a -> Int\nlen Nil = 0\nlen (Cons _ r) = 1 + len r";
    assert_grows(
        "len",
        &program(len, "len (Cons one (Cons (one, two) Nil))"),
        2,
        ("len", "a"),
        ["len", "(a, a)"],
    );
}

/// The instance that the types select decides whether these grow, so the limit of the
/// copies stops them. The diagnostic shows the call that grows.
#[test]
fn adr0154_i1_growth_through_an_instance_reaches_the_limit() {
    // An instance needs the one of its upper class before it.
    let through = |class: &str, (before, after): (&str, &str), stop: &str| {
        let decls = format!(
            "{SIZE}{before}g :: {class} w => Int -> w -> Int\ng n y = size n y\n\n\
             instance {class} a => Size (Box a) where {{\n  \
             size n (Box x) = n <= 0 ? {stop} : g (n - 1) (Box (Box x))\n}}{after}"
        );
        program(&decls, "size 3 (Box two)")
    };
    let big = (
        "class Size a => Big a where {\n  big :: a -> Int\n}\n\n\
         instance Big Int where {\n  big n = n\n}\n\n",
        "\n\ninstance Big a => Big (Box a) where {\n  big _ = 1\n}",
    );
    let sum = "(n < 0 ? (const 5 (x + x)) : 5)";
    let konst = "const :: Int -> a -> Int\nconst n _ = n\n\n";
    for (name, src) in [
        ("instance", through("Size", ("", ""), "5")),
        ("upper_class", through("Big", big, "5")),
        ("sum", through("Size", (konst, ""), sum)),
    ] {
        assert_only_tree(name, &src, 5, "grows too deep");
        let call = "`a` may grow without bound: this call uses `g` at `(Box (Box a))`";
        assert_only_tree(name, &src, 5, call);
    }
}

/// The type doubles 60 times. The evaluator does not share the parts of a tuple, so it runs
/// the small one only.
#[test]
fn adr0154_i6_a3_doubling_type_uses_little_memory() {
    let double = "f :: Eq a => Int -> a -> Int\nf n x = n <= 0 ? 7 : f (n - 1) (x, x)";
    let call = ["f", "(a, a)"];
    assert_grows("double", &program(double, "f 3 one"), 7, ("f", "a"), call);
    let err = backends::vm_eval(&program(double, "f 60 one")).expect_err("rejected");
    assert!(err.contains("grows without bound"), "{err}");
}

/// Arithmetic on the type variable that grows, and on another one.
#[test]
fn adr0154_i5_arithmetic_is_rejected() {
    for sum in ["y + y == y + y", "x == x"] {
        let decls = format!(
            "f :: (Eq a, Eq b) => Int -> a -> b -> Bool\n\
             f n x y = n <= 0 ? {sum} : f (n - 1) [x] y"
        );
        assert_grows(
            "arithmetic",
            &program(&decls, "int (f 3 one two)"),
            1,
            ("f", "a"),
            ["f", "(List a)"],
        );
    }
}

#[test]
fn adr0154_i4_other_calls_still_compile() {
    let twice = format!(
        "{}instance Size a => Size (Box a) where {{\n  size n (Box x) = size n x + 1\n}}",
        SIZE.replace(
            "size :: Int -> a -> Int\n",
            "size :: Int -> a -> Int\n  twice :: a -> Int\n  twice x = size 0 x + size 0 x\n",
        )
    );
    assert_rows(&[
        ("unused", program(LIST, "one"), 1),
        ("swap", program(SWAP, "int (f 3 one True)"), 1),
        ("default", program(&twice, "twice (Box (Box one))"), 6),
        (
            "unconstrained",
            program(
                "data Nest a = Nil | Cons a (Nest (a, a))\n\n\
                 len :: Nest a -> Int\nlen Nil = 0\nlen (Cons _ r) = 1 + len r",
                "len (Cons one (Cons (one, two) Nil))",
            ),
            2,
        ),
        ("levels_8", levels(8), 256),
        ("levels_9", levels(9), 512),
    ]);
}

/// `count` functions, each of which calls the next with `[x]` and with `Just x`.
fn levels(count: usize) -> String {
    let mut decls = String::new();
    for i in 0..count {
        let _ = write!(
            decls,
            "f{i} :: Eq a => a -> Int\nf{i} x = f{0} [x] + f{0} (Just x)\n\n",
            i + 1
        );
    }
    let _ = write!(decls, "f{count} :: Eq a => a -> Int\nf{count} _ = 1");
    program(&decls, "f0 one")
}

#[test]
fn adr0154_i1_i3_copies_of_many_levels_stop() {
    let err = backends::vm_eval(&levels(17)).expect_err("too many copies");
    assert!(err.contains("E09008"), "{err}");
    assert!(err.contains("more than 65536 copies"), "{err}");
}

#[test]
fn adr0154_i3_copy_count() {
    let copies = |src: &str, function: &str| {
        let mut bag = DiagnosticBag::new();
        let module = parse_module(FILE, src, &mut bag).expect("parses");
        let config = BuildConfig {
            optimize: false,
            ..BuildConfig::default()
        };
        let art = emit_mcore_ir_artifacts(FILE, src, &module, &config).expect("compiles");
        let prefix = format!("{function}__ev_");
        let names = art.core.funcs.iter().map(|f| &f.name);
        names.filter(|name| name.starts_with(&prefix)).count()
    };
    let swap = program(SWAP, "int (f 3 one True)");
    assert_eq!(copies(&swap, "f"), 2);
    assert_eq!(copies(&levels(8), "f8"), 256);
    assert_eq!(copies(&levels(9), "f9"), 512);
}

/// The place of the diagnostic is the reference that needs the copy, and the place of the
/// second one is the call that grows.
#[test]
fn adr0154_i1_places_of_the_diagnostic() {
    let src = program(LIST, "int (f 3 one)");
    let place = |text: &str, part: &str| {
        let (line, column) = src
            .lines()
            .enumerate()
            .find_map(|(i, l)| Some((i + 1, l.find(text)? + l[l.find(text)?..].find(part)? + 1)))
            .expect("in the source");
        format!("{line}:{column}")
    };
    let err = backends::vm_eval(&src).expect_err("rejected");
    assert!(
        err.contains(&format!("{FILE}:{}", place("main = ", "f"))),
        "{err}"
    );
    assert!(
        err.contains(&format!("{FILE}:{}", place("f (n - 1)", "f"))),
        "{err}"
    );
    assert_eq!(err.matches("error[").count(), 1, "{err}");
    assert_eq!(results("places", &src)[0].1, Ok(1));
}
