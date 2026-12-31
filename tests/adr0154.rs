//! Emet ADR 0154: a constrained function whose type variable takes a larger type each time the
//! function calls itself receives dictionaries. Arithmetic on such a type is rejected with the
//! call that grows.

mod backends;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::fmt::Write as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use emet::compiler::BuildConfig;
use emet::compiler::mcore::{CoreFunc, CoreProgram};
use emet::compiler::mcore_ir::emit_mcore_ir_artifacts;
use emet::diagnostic::DiagnosticBag;
use emet::syntax::parse_module;

use backends::{FILE, assert_only_tree, assert_rows};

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
    // Imports come first.
    let (imports, decls) = match decls.strip_prefix("import ") {
        Some(rest) => rest.split_once("\n\n").expect("an import and declarations"),
        None => ("", decls),
    };
    let import = if imports.is_empty() { "" } else { "import " };
    format!("{import}{imports}\n\n{CONSTANTS}{decls}\n\npub main :: Int\nmain = {body}\n")
}

/// The evaluator gives `want`. The other backends report the operator `op` on `var`, and the
/// call `call` that makes the type `ty` out of it.
#[track_caller]
fn assert_rejected(name: &str, src: &str, want: i64, (op, var): (&str, &str), call: [&str; 2]) {
    let message = format!("cannot compile {op} on type variable `{var}`");
    assert_only_tree(name, src, want, &message);
    let related = format!(
        "`{var}` grows without bound: this call uses `{}` at `{}`",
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

/// Two functions that call each other. The first gives the second `arg`.
fn mutual(arg: &str) -> String {
    format!(
        "f :: Eq a => Int -> a -> Bool\nf n x = n <= 0 ? x == x : g (n - 1) {arg}\n\n\
         g :: Eq b => Int -> b -> Bool\ng n x = n <= 0 ? x == x : f (n - 1) (Just x)"
    )
}

const VALUE: &str = "app :: (a -> Bool) -> a -> Bool\napp g x = g x\n\n\
                     f :: Eq a => Int -> a -> Bool\nf n x = n <= 0 ? x == x : app (f (n - 1)) [x]";

const TWO: &str =
    "f :: Eq a => Int -> a -> a -> Bool\nf n x y = n <= 0 ? x == y : f (n - 1) [x] [y]";

#[test]
fn adr0154_i1_i2_a1_growing_calls_match_evaluator() {
    let bool = |decls: &str, n: u32| program(decls, &format!("int (f {n} one)"));
    let local = "f :: Eq a => Int -> a -> Bool\nf n x = n <= 0 ? same [x] [x] : f (n - 1) (Just x)\n  \
                 where {\n    same a b = a == b\n  }";
    let ord = "f :: Ord a => Int -> a -> a -> Int\n\
               f n x y = n <= 0 ? int (x == y) + 2 * int (x < y) + 4 * compare y x : f (n - 1) [x] [y]";
    let methods = "f :: Ord a => Int -> a -> a -> Int\n\
                   f n x y = n <= 0 ? int (min x y == x) + 2 * int (x /= y) + 4 * int (g compare x y) \
                   : f (n - 1) [x] [y]\n\n\
                   g :: (a -> a -> Int) -> a -> a -> Bool\ng c x y = c x y < 0";
    let one_of_two = "f :: (Eq a, Eq b) => Int -> a -> b -> Int\n\
                      f n x y = n <= 0 ? (x == x && y == y ? 1 : 0) : f (n - 1) x [y]";
    let elements = "f :: Eq a => Int -> a -> a -> Int\n\
                    f n x y = n <= 0 ? List.length (List.nub [x, y, x, y]) + 10 * int (List.elem x [y, x]) \
                    : f (n - 1) [x] [y]";
    let branch = "f :: Eq a => Bool -> a -> Bool\nf b x = b ? x == x : f True [x]";
    let pair = "f :: Eq a => Int -> a -> Bool\nf n x = n <= 0 ? x == x : f (n - 1) (x, x)";
    let two = |x: &str| program(TWO, x);
    assert_rows(&[
        ("list_0", bool(LIST, 0), 1),
        ("list_1", bool(LIST, 1), 1),
        ("list_300", bool(LIST, 300), 1),
        ("branch", program(branch, "int (f True one)"), 1),
        ("two_same", two("int (f 300 one one)"), 1),
        ("two_other", two("int (f 300 one two)"), 0),
        ("pair", bool(pair, 3), 1),
        ("mutual", bool(&mutual("[x]"), 3), 1),
        ("half", bool(&mutual("x"), 3), 1),
        ("value", bool(VALUE, 3), 1),
        (
            "lambda",
            bool(&VALUE.replace("(f (n - 1))", "(\\y -> f (n - 1) y)"), 3),
            1,
        ),
        ("where", bool(local, 3), 1),
        ("ord_less", program(ord, "f 3 one two"), 6),
        ("ord_same", program(ord, "f 3 one one"), 1),
        ("methods", program(methods, "f 3 one two"), 7),
        ("one_of_two", program(one_of_two, "f 3 one two"), 1),
        (
            "elements",
            format!("import std::List\n\n{}", program(elements, "f 3 one two")),
            12,
        ),
    ]);
}

#[test]
fn adr0154_i1_i2_a1_growing_classes_match_evaluator() {
    let list = "instance Size a => Size (List a) where {\n  size _ [] = 0\n  \
                size n (x : xs) = size n x + size n xs\n}\n\n\
                f :: Size a => Int -> a -> Int\nf n x = n <= 0 ? size n x : f (n - 1) [x]";
    let sized = |decls: &str, body: &str| program(&format!("{SIZE}{decls}"), body);
    let nest = "instance (Size a, Size b) => Size (a, b) where {\n  \
                size n (x, y) = size n x + size n y\n}\n\n\
                data Nest a = Nil | Cons a (Nest (a, a))\n\n\
                instance Size a => Size (Nest a) where {\n  size _ Nil = 0\n  \
                size n (Cons x r) = size n x + size n r\n}";
    let len = "data Nest a = Nil | Cons a (Nest (a, a))\n\n\
               len :: Eq a => Nest a -> Int\nlen Nil = 0\nlen (Cons _ r) = 1 + len r";
    // An instance needs the one of its upper class before it.
    let through = |class: &str, (before, after): (&str, &str)| {
        let decls = format!(
            "{before}g :: {class} w => Int -> w -> Int\ng n y = size n y\n\n\
             instance {class} a => Size (Box a) where {{\n  \
             size n (Box x) = n <= 0 ? 5 : g (n - 1) (Box (Box x))\n}}{after}"
        );
        sized(&decls, "size 3 (Box two)")
    };
    let big = (
        "class Size a => Big a where {\n  big :: a -> Int\n}\n\n\
         instance Big Int where {\n  big n = n\n}\n\n",
        "\n\ninstance Big a => Big (Box a) where {\n  big _ = 1\n}",
    );
    let constant = "class Zero a where {\n  zero :: a\n  zeros :: Int -> List a\n  \
                    zeros n = [zero, zero]\n}\n\n\
                    instance Zero Int where {\n  zero = 0\n}\n\n\
                    instance Zero a => Zero (List a) where {\n  zero = [zero]\n}\n\n\
                    f :: (Eq a, Zero a) => Int -> a -> Int\n\
                    f n x = n <= 0 ? int (x == zero) + 2 * int (zeros 1 == [x, x]) : f (n - 1) [x]";
    let lens = "len (Cons one (Cons (one, two) Nil)) + 10 * len (Cons one Nil)";
    assert_rows(&[
        ("class", sized(list, "f 3 one"), 1),
        (
            "nest",
            sized(nest, "size 0 (Cons one (Cons (one, two) Nil))"),
            4,
        ),
        ("len", program(len, lens), 12),
        // The version without evidence of a public function is in the output (`tett23/mimoid ADR
        // 0294` checks the number of arguments of its calls).
        (
            "public",
            program(&len.replace("len :: Eq", "pub len :: Eq"), lens),
            12,
        ),
        (
            "closure",
            program(
                &len.replace(
                    "1 + len r",
                    "1 + (\\y -> List.length (List.map len [y]) - 1 + len y) r",
                ),
                lens,
            )
            .replacen("data Nest", "import std::List\n\ndata Nest", 1),
            12,
        ),
        ("instance", through("Size", ("", "")), 5),
        ("upper_class", through("Big", big), 5),
        ("constant", program(constant, "f 2 (one - one)"), 3),
        ("constant_other", program(constant, "f 2 one"), 0),
    ]);
}

/// The comparison of a type that grows inside itself.
#[test]
fn adr0154_i2_growing_data_is_compared() {
    let nest = "data Nest a = Nil | Cons a (Nest (a, a)) deriving (Eq, Ord)\n\n\
                three :: Int -> Nest Int\n\
                three n = Cons one (Cons (one, two) (Cons ((one, one), (two, n)) Nil))";
    let body = "int (three one == three one) + 10 * int (three one == three two) \
                + 100 * int (three one < three two) + 1000 * int (three two /= three one)";
    let inside = "data Nest a = Nil | Cons a (Nest (a, a)) deriving (Eq)\n\n\
                  data Pack = Pack Int (Nest Bool) deriving (Eq)";
    let packs = "int (Pack one (Cons True Nil) == Pack one (Cons True Nil)) \
                 + 10 * int ([Pack one Nil] == [Pack one (Cons True Nil)])";
    assert_rows(&[
        ("nest", program(nest, body), 1101),
        ("inside", program(inside, packs), 1),
    ]);
}

/// Arithmetic needs the type, so the limits stop the copies.
#[test]
fn adr0154_i5_arithmetic_through_an_instance_reaches_the_limit() {
    let sum = "(n < 0 ? (const 5 (x + x)) : 5)";
    let decls = format!(
        "{SIZE}const :: Int -> a -> Int\nconst n _ = n\n\n\
         g :: Size w => Int -> w -> Int\ng n y = size n y\n\n\
         instance Size a => Size (Box a) where {{\n  \
         size n (Box x) = n <= 0 ? {sum} : g (n - 1) (Box (Box x))\n}}"
    );
    let src = program(&decls, "size 3 (Box two)");
    assert_only_tree("sum", &src, 5, "grows too deep");
    let call = "`a` may grow without bound: this call uses `g` at `(Box (Box a))`";
    assert_only_tree("sum", &src, 5, call);
}

/// Runs the test `name` of this file again in a child process, with `VM_CHILD` set. Stops the
/// child after a minute or at 1 GB of memory.
fn run_vm_child(name: &str) {
    let mut child = Command::new(std::env::current_exe().expect("test binary"))
        .args([name, "--exact", "--nocapture"])
        .env(VM_CHILD, "1")
        .stdin(Stdio::null())
        .spawn()
        .expect("start the child");
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        let ps = Command::new("ps")
            .args(["-o", "rss=", "-p", &child.id().to_string()])
            .output();
        let kib = ps.map_or(0, |out| {
            let text = String::from_utf8_lossy(&out.stdout);
            text.trim().parse().unwrap_or(0_u64)
        });
        if kib > 1024 * 1024 || start.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{name}: the child used {kib} KiB in {:?}", start.elapsed());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{name}: {status}");
}

/// The exit code of `emet check` for `src`, on a stack like that of the main thread.
fn check_on_main_stack(name: &str, src: &str) -> i32 {
    let ws = backends::Workspace::new(name);
    let input = ws.write("main.emet", src);
    let args = [
        "check".to_owned(),
        input.to_str().expect("UTF-8 path").to_owned(),
    ];
    let check = move || emet::run_cli(&args, &mut std::io::sink(), &mut std::io::stderr());
    let child = std::thread::Builder::new().stack_size(8 << 20).spawn(check);
    child.expect("start the thread").join().expect("no panic")
}

const VM_CHILD: &str = "EMET_ADR0154_VM_CHILD";

/// Each of 1600 functions with a constraint calls the next one.
#[test]
fn adr0154_i1_a3_adr0176_a1_long_chain_uses_no_stack() {
    if std::env::var_os(VM_CHILD).is_some() {
        let mut decls = String::new();
        for i in 0..1600 {
            let next = i + 1;
            let _ = write!(decls, "f{i} :: Eq a => a -> Bool\nf{i} x = f{next} x\n\n");
        }
        decls.push_str("f1600 :: Eq a => a -> Bool\nf1600 x = x == x");
        let src = program(&decls, "int (f0 one)");
        assert_eq!(check_on_main_stack("chain", &src), 0);
        return;
    }
    run_vm_child("adr0154_i1_a3_adr0176_a1_long_chain_uses_no_stack");
}

/// The type doubles 60 times. The value and the dictionary hold the one before them twice, so a
/// backend that copies them needs `2^60` parts. The VM runs in a child process for that reason.
#[test]
fn adr0154_i6_a3_doubling_type_uses_little_memory() {
    let tuple = "f :: Eq a => Int -> a -> Int\nf n x = n <= 0 ? 7 : f (n - 1) (x, x)";
    let list = "f :: Eq a => Int -> a -> Int\nf n x = n <= 0 ? 7 : f (n - 1) [x, x]";
    let data = "data Two a = Two a a deriving (Eq)\n\n\
                f :: Eq a => Int -> a -> Int\nf n x = n <= 0 ? 7 : f (n - 1) (Two x x)";
    let rows = [("tuple", tuple), ("list", list), ("data", data)]
        .map(|(n, f)| (n, program(f, "f 60 one")));
    if std::env::var_os(VM_CHILD).is_some() {
        for (name, src) in &rows {
            assert_eq!(check_on_main_stack(name, src), 0, "{name}");
            assert_eq!(backends::vm_eval(src), Ok(7), "{name}");
        }
        return;
    }
    run_vm_child("adr0154_i6_a3_doubling_type_uses_little_memory");
    assert_rows(&rows.map(|(name, src)| (name, src, 7)));
    assert_rows(&[(
        "compared",
        program(&tuple.replace("? 7", "? int (x == x)"), "f 3 one"),
        1,
    )]);
}

/// Instances of `Show` that the program writes (Emet ADR 0156).
const SHOW: &str = "\
data K = K Int

data Box a = Box a

instance Show K where {
  show _ = \"k\"
}

instance Show a => Show (Box a) where {
  show (Box x) = \"b\" ++ show x
}";

/// A dictionary has the written instances of a standard class.
#[test]
fn adr0154_i2_written_standard_instance_is_in_a_dictionary() {
    let decls = format!(
        "{SHOW}\n\nf :: Show a => Int -> a -> String -> Bool\n\
         f n x s = n <= 0 ? show x == s : f (n - 1) (Box x) s"
    );
    let src = |body: &str| format!("import std::Show\n\n{}", program(&decls, body));
    assert_rows(&[
        ("written", src("int (f 3 (K 1) \"bbbk\")"), 1),
        ("builtin", src("int (f 2 one \"bb1\")"), 1),
        ("other", src("int (f 2 (K 1) \"bbbk\")"), 0),
    ]);
}

/// The bodies of the standard library and of `deriving` use the instances in a dictionary
/// (Emet ADR 0156).
#[test]
fn adr0154_i2_standard_bodies_are_in_a_dictionary() {
    let grows = |decls: &str, arg: &str, body: &str| {
        let f = "f :: Show a => Int -> a -> String -> Bool\n";
        let f = format!("{f}f n x s = n <= 0 ? show x == s : f (n - 1) ({arg}) s");
        program(&format!("import std::Show\n\n{decls}\n\n{f}"), body)
    };
    let derived = "data Box a = Box a deriving (Show)";
    assert_rows(&[
        ("list", grows(SHOW, "[x]", "int (f 2 (K 1) \"[[k]]\")"), 1),
        ("plain", grows("", "[x]", "int (f 2 one \"[[1]]\")"), 1),
        (
            "pair",
            grows(SHOW, "(x, Just x)", "int (f 1 (K 1) \"(k, Just (k))\")"),
            1,
        ),
        (
            "derived",
            grows(derived, "Box x", "int (f 2 one \"Box (Box 1)\")"),
            1,
        ),
    ]);
}

/// The method in a dictionary receives the dictionaries for its own constraints.
#[test]
fn adr0154_i2_method_constraints_in_a_dictionary() {
    let decls = |f: &str| {
        format!(
            "{SIZE}instance Size a => Size (Box a) where {{\n  size n (Box x) = 1 + size n x\n}}\n\n\
             class Pick f where {{\n  pick :: Size b => f -> b -> Int\n  \
             both :: Size b => f -> b -> Int\n  both x y = 1000 * pick x y\n}}\n\n\
             instance Pick Int where {{\n  pick x y = 100 * x + size 0 y\n}}\n\n\
             instance Pick a => Pick (Box a) where {{\n  pick (Box x) y = 10 + pick x (Box y)\n}}\n\n{f}"
        )
    };
    let class = "f :: Pick a => Int -> a -> Int\n\
                 f n x = n <= 0 ? pick x two + both x two : f (n - 1) (Box x)";
    let own = "f :: Size b => Int -> b -> Int\n\
               f n y = n <= 0 ? pick one y + both one y : f (n - 1) (Box y)";
    let all = "f :: (Pick a, Size b) => Int -> a -> b -> Int\n\
               f n x y = n <= 0 ? pick x y : f (n - 1) (Box x) (Box y)";
    assert_rows(&[
        ("class", program(&decls(class), "f 3 one"), 1001 * 135),
        ("own", program(&decls(own), "f 3 two"), 1001 * 105),
        ("all", program(&decls(all), "f 3 one two"), 138),
    ]);
}

/// Arithmetic on the type variable that grows, and on another one.
#[test]
fn adr0154_i5_arithmetic_on_growing_type_is_rejected() {
    let decls = |sum: &str| {
        format!(
            "f :: (Eq a, Eq b) => Int -> a -> b -> Bool\n\
             f n x y = n <= 0 ? {sum} : f (n - 1) [x] y"
        )
    };
    let src = |sum: &str| program(&decls(sum), "int (f 0 one two)");
    assert_rows(&[("other", src("y + y == y + y"), 1)]);
    let call = ["f", "(List a)"];
    for (sum, op) in [
        ("x == x || x + x == x", "`+`"),
        ("x == x || (-x) == x", "`-`"),
    ] {
        assert_rejected("arithmetic", &src(sum), 1, (op, "a"), call);
    }
}

/// A class whose default method calls another method.
fn default_method() -> String {
    format!(
        "{}instance Size a => Size (Box a) where {{\n  size n (Box x) = size n x + 1\n}}",
        SIZE.replace(
            "size :: Int -> a -> Int\n",
            "size :: Int -> a -> Int\n  twice :: a -> Int\n  twice x = size 0 x + size 0 x\n",
        )
    )
}

#[test]
fn adr0154_i4_other_calls_still_compile() {
    assert_rows(&[
        ("unused", program(LIST, "one"), 1),
        ("swap", program(SWAP, "int (f 3 one True)"), 1),
        (
            "default",
            program(&default_method(), "twice (Box (Box one))"),
            6,
        ),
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

/// The last function adds values of its type variable.
fn levels_with_sum(count: usize) -> String {
    let last = format!("f{count} _ = 1");
    let sum = format!("f{count} x = one == two ? drop (x + x) : 1\n\ndrop :: a -> Int\ndrop _ = 1");
    levels(count).replace(&last, &sum)
}

/// The functions of [`levels`] with the constraints `goals` and another value, which the last
/// one shows. The first value grows to `grows`.
fn levels_with_show(goals: &str, grows: &str) -> String {
    let mut decls = "import std::Show\nimport std::Map\n\n".to_owned();
    for i in 0..=9 {
        let next = i + 1;
        let body = if i < 9 {
            format!("f{next} {grows} y + f{next} (Just x) y")
        } else {
            "String.length (show y)".to_owned()
        };
        let _ = write!(
            decls,
            "f{i} :: ({goals}) => a -> b -> Int\nf{i} x y = {body}\n\n"
        );
    }
    program(&decls, "f0 one one")
}

/// A method of a standard class other than `Eq` and `Ord` does not stop the change to
/// dictionaries.
#[test]
fn adr0154_i1_i2_many_types_with_show() {
    let src = levels_with_show("Eq a, Show b", "[x]");
    assert_eq!(copies(&src, "f9"), (1, 1));
    assert_rows(&[("show", src, 512)]);
}

/// A dictionary of `Show` for a map needs a builtin that the native code lacks, so the functions
/// stay copies. The standard library has the `show` of a list, which every target runs (Emet ADR
/// 0156).
#[test]
fn adr0154_i1_i2_builtin_that_a_target_lacks_is_not_in_a_dictionary() {
    let map = levels_with_show("Show a, Show b", "(Map.singleton one x)");
    assert_eq!(copies(&map, "f9"), (512, 0));
    let list = levels_with_show("Show a, Show b", "[x]");
    assert_eq!(copies(&list, "f9"), (1, 1));
    assert_rows(&[("list", list, 512)]);
}

/// The versions of `function`, and how many of them receive a dictionary.
fn copies(src: &str, function: &str) -> (usize, usize) {
    let core = core(src);
    let prefix = format!("{function}__ev_");
    let funcs = core.funcs.iter();
    let versions: Vec<_> = funcs.filter(|f| f.name.starts_with(&prefix)).collect();
    let is_given = |f: &&&CoreFunc| f.params.first().is_some_and(|p| p.starts_with("__dict_"));
    (versions.len(), versions.iter().filter(is_given).count())
}

#[test]
fn adr0154_i1_i3_copy_count() {
    let swap = program(SWAP, "int (f 3 one True)");
    assert_eq!(copies(&swap, "f"), (2, 0));
    assert_eq!(copies(&levels(8), "f8"), (256, 0));
    assert_eq!(copies(&levels(9), "f9"), (1, 1));
    assert_eq!(copies(&levels(17), "f17"), (1, 1));
    assert_eq!(backends::vm_eval(&levels(17)), Ok(1 << 17));
    // A dictionary has no arithmetic, so these stay copies.
    let sum = levels_with_sum(9);
    assert_eq!(copies(&sum, "f9"), (512, 0));
    assert_eq!(copies(&program(LIST, "int (f 3 one)"), "f"), (1, 1));
}

/// The core program of `src`, before the optimizer.
fn core(src: &str) -> CoreProgram {
    let mut bag = DiagnosticBag::new();
    let module = parse_module(FILE, src, &mut bag).expect("parses");
    let config = BuildConfig {
        optimize: false,
        ..BuildConfig::default()
    };
    let art = emit_mcore_ir_artifacts(FILE, src, &module, &config);
    art.unwrap_or_else(|bag| panic!("{}", backends::render(&bag, src)))
        .core
}

/// The number of the copies that receive a dictionary. The unused original of a function with
/// constraints also has parameters with this prefix.
fn given_functions(core: &CoreProgram) -> usize {
    let is_dictionary = |p: &String| p.starts_with("__dict_");
    let is_given = |f: &&CoreFunc| f.name.contains("__ev_") && f.params.iter().any(is_dictionary);
    core.funcs.iter().filter(is_given).count()
}

/// The default method `twice` calls `size` at the type of its instance, which only looks like
/// a type that grows.
#[test]
fn adr0154_i4_default_method_receives_no_dictionary() {
    let src = program(&default_method(), "twice (Box (Box one))");
    assert_eq!(given_functions(&core(&src)), 0);
    let grows = program(LIST, "int (f 3 one)");
    assert_ne!(given_functions(&core(&grows)), 0);
}

/// The names in `text` without the numbers that the compiler adds.
fn without_numbers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '_' {
            while chars.next_if(char::is_ascii_digit).is_some() {}
        }
    }
    out
}

/// A line for a file: its path, the number of its functions, and the FNV-1a hash of their
/// bodies in the order of the text.
fn summary(path: &str) -> String {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(root.join(path)).expect("a file of the repository");
    let core = core(&src);
    assert_eq!(given_functions(&core), 0, "{path}: no type variable grows");
    let funcs = core.funcs.iter();
    let mut funcs: Vec<String> = funcs.map(|f| without_numbers(&format!("{f:?}"))).collect();
    funcs.sort_unstable();
    let bytes = funcs.iter().flat_map(|f| f.bytes().chain(*b"\n"));
    let hash = bytes.fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{path}\t{}\t{hash:016x}\n", funcs.len())
}

/// The programs without a type variable that grows have the functions that they had before the
/// dictionaries, except that an unused function whose callee has no code is gone (ADR 0144). A
/// change to the lowering that is meant to change these functions replaces the table with the
/// one that this test prints.
/// `copies.emet.txt` is not named `.emet`, since other tests compare all `.emet` files under
/// `tests/` with records of their own.
#[test]
fn adr0154_i4_a5_other_programs_unchanged() {
    const EXPECTED: &str = include_str!("fixtures/adr0154/functions.tsv");
    let paths = EXPECTED.lines().filter_map(|line| line.split('\t').next());
    let got: String = paths.map(summary).collect();
    assert_eq!(
        got, EXPECTED,
        "tests/fixtures/adr0154/functions.tsv:\n{got}"
    );
}

/// The diagnostic for a builtin that a target lacks shows the type with the type variable of
/// the function, not with a number of the compiler.
#[test]
fn adr0154_i5_builtin_in_a_dictionary_shows_the_type_variable() {
    let decls = "import std::Map\n\n\
                 f :: Show item => Int -> item -> String\n\
                 f n x = n <= 0 ? show x : f (n - 1) (Map.singleton one x)";
    let src = program(decls, "int (f 3 one == \"Map 1\")");
    for (backend, res) in backends::results("show", &src) {
        match (backend, res) {
            ("tree", res) => assert_eq!(res, Ok(1)),
            ("vm", Err(e)) => assert!(e.contains("E02102"), "{e}"),
            (_, Err(e)) => {
                let message = "`show` for `(Map Int) item` is not supported on this target";
                assert!(
                    e.contains("E09008") && e.contains(message),
                    "{backend}: {e}"
                );
            }
            other => panic!("{other:?}"),
        }
    }
}

/// The place of the diagnostic is the operator, and the place of the second one is the call
/// that grows.
#[test]
fn adr0154_i5_places_of_the_diagnostic() {
    let src = program(&LIST.replace("x == x", "x + x == x"), "int (f 3 one)");
    let place = |text: &str| {
        let mut lines = src.lines().enumerate();
        let at = lines.find_map(|(i, l)| Some(format!("{}:{}", i + 1, l.find(text)? + 1)));
        at.expect("in the source")
    };
    let err = backends::vm_eval(&src).expect_err("rejected");
    for text in ["x + x", "f (n - 1)"] {
        assert!(err.contains(&format!("{FILE}:{}", place(text))), "{err}");
    }
    assert!(
        err.contains("pass the operation as a function argument"),
        "{err}"
    );
    assert_eq!(err.matches("error[").count(), 1, "{err}");
}

/// Numbers from a fixed seed.
struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        usize::try_from((self.0 >> 33) % n).expect("small")
    }

    fn of<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64)]
    }
}

/// Functions `f<at>_<i>` that call each other with larger types, and their calls.
fn random_group(random: &mut Random, at: usize) -> (String, String) {
    let count = 1 + random.below(3);
    let mut decls = String::new();
    for i in 0..count {
        let wrap = |random: &mut Random, x: &str| {
            random
                .of(&[
                    "[X]", "Just X", "(X, X)", "Box X", "X", "Pair X 1", "[X, X]",
                ])
                .replace('X', x)
        };
        let shape = Random(random.0);
        let (x, y) = (
            wrap(&mut Random(shape.0), "x"),
            wrap(&mut Random(shape.0), "y"),
        );
        random.below(2);
        let next = format!("f{at}_{}", random.below(count as u64));
        let call = match random.below(3) {
            0 => format!("{next} (n - 1) ({x}) ({y})"),
            1 => format!("app ({next} (n - 1) ({x})) ({y})"),
            _ => format!("app (\\z -> {next} (n - 1) ({x}) z) ({y})"),
        };
        let test = random.of(&[
            "x == y",
            "[x] /= [y]",
            "x < y",
            "compare (x, x) (x, y) <= 0",
            "same x y",
            "Box x == Box y",
            "max x y == x",
        ]);
        let _ = write!(
            decls,
            "f{at}_{i} :: Ord a => Int -> a -> a -> Bool\n\
             f{at}_{i} n x y = n <= 0 ? {test} : {call}\n  where {{\n    same a b = a == b\n  }}\n\n"
        );
    }
    let args = random.of(&[
        "one two",
        "two two",
        "(K 1 2) (K 1 3)",
        "[one] []",
        "True False",
    ]);
    (decls, format!("int (f{at}_0 {} {args})", random.below(6)))
}

#[test]
fn adr0154_a2_random_growing_programs() {
    let types = "data Box a = Box a deriving (Eq, Ord)\n\n\
                 data Pair a = Pair a Int deriving (Eq, Ord)\n\n\
                 data K = K Int Int\n\n\
                 instance Eq K where {\n  eq (K a _) (K b _) = a == b\n}\n\n\
                 instance Ord K where {\n  compare (K a _) (K b _) = compare a b\n}\n\n\
                 app :: (a -> Bool) -> a -> Bool\napp g x = g x\n\n";
    let mut random = Random(154);
    // Each program has several groups, since a build takes much longer than a run.
    for number in 0..20 {
        let mut decls = types.to_owned();
        let mut body = "1".to_owned();
        for at in 0..10 {
            let (group, call) = random_group(&mut random, at);
            decls.push_str(&group);
            body = format!("2 * ({body}) + {call}");
        }
        let src = program(&decls, &body);
        let want = backends::tree_eval(&src).unwrap_or_else(|e| panic!("{number}: {e}\n{src}"));
        assert_rows(&[("random", src, want)]);
    }
}

const FLOATING: &str = "\
import std::Ord

data Box a = Box a deriving (Eq, Ord)

data Point a = Point Double a deriving (Eq, Ord)

newtype Back = Back Double deriving (Eq) deriving (Ord) via (Down Double)

data Tagged a = Tagged Key deriving (Eq, Ord)

data Key = Key Int Int

instance Eq Key where {
  eq (Key a _) (Key b _) = a == b
}

instance Ord Key where {
  compare (Key a _) (Key b _) = compare a b
}

data Near = Near Double Int

instance Eq Near where {
  eq (Near a _) (Near b _) = a == b
}

instance Ord Near where {
  compare (Near a _) (Near b _) = compare a b
}

nan :: Double
nan = Double.nan

zero :: Double
zero = 0

minus :: Double
minus = -0.0

small :: Double
small = 1

large :: Double
large = 2

nan32 :: Float
nan32 = Float.nan

zero32 :: Float
zero32 = 0

minus32 :: Float
minus32 = -0.0

small32 :: Float
small32 = 1

seen :: Double -> Int
seen x = Double.isNaN x ? 3 : Double.isNegativeZero x ? 2 : x == 0 ? 1 : 0

seen32 :: Float -> Int
seen32 x = Float.isNaN x ? 3 : Float.isNegativeZero x ? 2 : x == 0 ? 1 : 0

tag :: Key -> Int
tag (Key _ n) = n

taggedTag :: Tagged a -> Int
taggedTag (Tagged (Key _ n)) = n

backSeen :: Back -> Int
backSeen (Back x) = seen x

nearTag :: Near -> Int
nearTag (Near _ n) = n

app :: (a -> a -> Bool) -> a -> a -> Bool
app g x y = g x y

join :: Int -> List Int -> Int
join sum [] = sum
join sum (row : rest) = join (sum * 8192 + row) rest

wrong :: Int -> List Int -> List Int -> Int
wrong at (x : xs) (y : ys) = x == y ? wrong (at + 1) xs ys : at
wrong _ _ _ = 0

";

/// A growing function whose last call compares `x` and `y` in every way. `see` tells which one
/// of two equal values `max` and `min` return.
fn floating_growth(wrap: &str) -> String {
    let wrapped = |x: &str| wrap.replace('X', x);
    // A pair and a type with one constructor match alone, and a later branch would be
    // unreachable (ADR 0187).
    let otherwise = match wrap {
        "(X, X)" | "Box X" | "Down X" => "",
        _ => "\n      _ -> 9",
    };
    format!(
        "{FLOATING}f :: Ord a => Int -> a -> a -> (a -> Int) -> Int
f n x y see = n <= 0 ? int (x < y) + 2 * int (x <= y) + 4 * int (x > y) + 8 * int (x >= y) \
    + 16 * int (x == y) + 32 * int (x /= y) + 64 * (compare x y + 1) \
    + 256 * see (max x y) + 1024 * see (min x y) + 4096 * int (app (\\p q -> p > q) x y) \
  : f (n - 1) ({}) ({}) (\\z -> case z of {{\n      {} -> see w{otherwise}\n    }})",
        wrapped("x"),
        wrapped("y"),
        wrapped("w").replace("(w, w)", "(w, _)"),
    )
}

/// The pairs of values to compare, and the function that tells which one a value is.
const FLOATING_PAIRS: [(&str, &str, &str); 17] = [
    ("nan", "small", "seen"),
    ("small", "nan", "seen"),
    ("nan", "nan", "seen"),
    ("zero", "minus", "seen"),
    ("minus", "zero", "seen"),
    ("small", "large", "seen"),
    ("large", "small", "seen"),
    ("nan32", "small32", "seen32"),
    ("zero32", "minus32", "seen32"),
    ("minus32", "zero32", "seen32"),
    ("(Key 1 1)", "(Key 1 2)", "tag"),
    ("(Key 1 1)", "(Key 2 2)", "tag"),
    ("(Near 0 1)", "(Near (-0.0) 2)", "nearTag"),
    ("(Near nan 1)", "(Near 1 2)", "nearTag"),
    ("(Back zero)", "(Back minus)", "backSeen"),
    ("(Back nan)", "(Back small)", "backSeen"),
    ("(Back minus)", "(Back zero)", "backSeen"),
];

/// A dictionary compares floating-point numbers as the evaluator does: every operator but `/=`
/// is false for NaN, also where `compare` returns 1, and `max` of equal values is the second.
#[test]
fn adr0154_i2_dictionaries_compare_floating_point_numbers() {
    let wraps = [
        "[X]",
        "Just X",
        "(X, X)",
        "Box X",
        "Point 1 X",
        "Down X",
        "Down [X]",
        "Down (Just X)",
    ];
    let calls: Vec<String> = FLOATING_PAIRS
        .iter()
        .flat_map(|(x, y, see)| (0..3).map(move |n| format!("f {n} {x} {y} {see}")))
        .collect();
    let mut failed = Vec::new();
    for wrap in wraps {
        let decls = floating_growth(wrap);
        // Each value has 13 bits.
        let wants = calls.chunks(4).flat_map(|calls| {
            let src = program(&decls, &format!("join 0 [{}]", calls.join(", ")));
            let joined = backends::tree_eval(&src).unwrap_or_else(|e| panic!("{wrap}: {e}"));
            let digit = move |i: usize| (joined >> (13 * i) & 8191).to_string();
            (0..calls.len()).rev().map(digit)
        });
        let wants: Vec<String> = wants.collect();
        // The result is the number of the first call with another value.
        let body = format!("wrong 1 [{}] [{}]", calls.join(", "), wants.join(", "));
        let results = backends::results("floating", &program(&decls, &body));
        failed.extend(backends::failures(wrap, 0, results));
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The values themselves, so that the evaluator cannot be wrong with the others.
#[test]
fn adr0154_i2_nan_in_dictionaries() {
    let decls = floating_growth("[X]");
    let row = |body: &str| program(&decls, body);
    let rows = [
        // Only `/=`, and `compare` is 1. `max` is the first, and `min` is the second.
        ("nan", row("f 0 nan small seen"), 32 + 128 + 256 * 3),
        // The elements decide the order of lists, so `>` and `>=` hold.
        (
            "list",
            row("f 1 nan small seen"),
            4 + 8 + 32 + 128 + 768 + 4096,
        ),
        // Equal zeros: `max` is the second, and `min` the first.
        (
            "zeros",
            row("f 1 zero minus seen"),
            2 + 8 + 16 + 64 + 512 + 1024,
        ),
        // Equal values of a written instance: both are the first.
        (
            "keys",
            row("f 1 (Key 1 1) (Key 1 2) tag"),
            2 + 8 + 16 + 64 + 256 + 1024,
        ),
    ];
    assert_rows(&rows);
}

/// `max` depends on an argument of the type that no value has, as without dictionaries.
#[test]
fn adr0154_i2_argument_without_a_value_in_a_dictionary() {
    let decls = format!(
        "{FLOATING}tagged :: a -> Int -> Tagged a\ntagged _ n = Tagged (Key 1 n)\n\n\
         f :: Ord a => Int -> a -> Int\n\
         f n x = n <= 0 ? taggedTag (max (tagged x 1) (tagged x 2)) : f (n - 1) [x]"
    );
    let body = "f 0 small + 10 * f 2 small + 100 * f 0 one + 1000 * f 2 one";
    assert_rows(&[("argument", program(&decls, body), 1122)]);
}

/// The functions of [`levels`], each with a value of a class of numbers. The last one is `last`
/// for the value `y`.
fn levels_with_number(class: &str, last: &str) -> String {
    let mut decls = String::new();
    for i in 0..=9 {
        let next = i + 1;
        let body = if i < 9 {
            format!("f{next} [x] y see + f{next} (Just x) y see")
        } else {
            last.to_owned()
        };
        let _ = write!(
            decls,
            "f{i} :: (Eq a, {class} b) => a -> b -> (b -> Int) -> Int\nf{i} x y see = {body}\n\n"
        );
    }
    decls.push_str(
        "whole :: Int -> Int\nwhole x = x\n\n\
         same :: (b -> Int) -> b -> b -> Int\nsame see x y = see x + see y",
    );
    program(&decls, "f0 one two whole")
}

/// `src` with a call for a `Double` too.
fn with_double(src: &str) -> String {
    let half = "half :: Double\nhalf = 0.5\n\nbig :: Double -> Int\nbig x = x == 0.5 ? 1 : 0\n\n";
    src.replace("pub main", &format!("{half}pub main"))
        .replace("= f0 one two whole", "= f0 one two whole + f0 one half big")
}

/// A literal of the type of a type variable keeps its type when the function has too many
/// types for copies.
#[test]
fn adr0154_i5_literals_of_a_type_variable() {
    let literal = levels_with_number("Num", "same see y 1");
    let pattern = levels_with_number("Num", "case y of {\n    2 -> 5\n    _ -> see y + 1\n  }")
        .replace("Num b", "Eq b, Num b");
    let conversion = levels_with_number("Real", "near (Fractional.realToFrac y)").replace(
        "pub main",
        "near :: Double -> Int\nnear x = x == 2 ? 3 : x == 0.5 ? 2 : 1\n\npub main",
    );
    // `whole 2 + whole 1` is 3, and `big 0.5 + big 1` is 1.
    let doubles = [
        ("literal", with_double(&literal), 512 * 3 + 512),
        ("pattern", with_double(&pattern), 512 * 5 + 512 * 2),
        ("conversion", with_double(&conversion), 512 * 3 + 512 * 2),
    ];
    assert_eq!(copies(&literal, "f9"), (512, 0));
    assert_rows(&doubles);
    assert_rows(&[("literal", literal, 512 * 3), ("pattern", pattern, 512 * 5)]);
}

/// The methods of the classes of numbers in a dictionary for a type of floating-point numbers.
#[test]
fn adr0154_i2_number_methods_in_a_dictionary() {
    let decls = "newtype Wrap a = Wrap a deriving (Eq, Ord)\n\n\
                 instance Num a => Num (Wrap a) where {\n  \
                 abs (Wrap x) = Wrap (Num.abs x)\n  \
                 negate (Wrap x) = Wrap (Num.negate x)\n  \
                 signum (Wrap x) = Wrap (Num.signum x)\n}\n\n\
                 f :: Num a => Int -> a -> (a -> Int) -> Int\n\
                 f n x see = n <= 0 ? see (LAST x) \
                 : f (n - 1) (Wrap x) (\\w -> case w of {\n      Wrap v -> see v\n    })\n\n\
                 half :: Double -> Int\n\
                 half x = x == 0.5 ? 1 : x == -0.5 ? 2 : x == 1 ? 3 : x == -1 ? 4 : 5\n\n\
                 low :: Double\nlow = -0.5";
    let rows = [("negate", 1), ("abs", 1), ("signum", 4)].map(|(last, want)| {
        let decls = decls.replace("LAST", &format!("Num.{last}"));
        let src = program(&decls, "f 0 low half + 100 * f 2 low half");
        (last, src, want * 101)
    });
    assert_rows(&rows);
}
