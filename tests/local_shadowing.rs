//! A name bound by a parameter, a pattern, a lambda, a handler clause, or `where` hides a
//! function of the same name on every backend: the evaluator, the mSSA VM, native, and wasm.
//! The VM does not run handlers.

mod backends;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use backends::{assert_rows, failures, results};

/// `g` is a function that the rows below hide, and `k3` one that they do not.
const TOP: &str = "\
g :: Int -> Int -> Int
g k x = x * 100 + k

k3 :: Int -> Int -> Int
k3 k x = x * 1000 + k

data Box = Box (Int -> Int)

";

fn top(defs: &str, main: &str) -> String {
    format!("{TOP}{defs}\npub main :: Int\nmain = {main}\n")
}

fn std(imports: &str, defs: &str, main: &str) -> String {
    format!("import std::Prelude\n{imports}\n{TOP}{defs}\npub main :: Int\nmain = {main}\n")
}

#[test]
fn parameters_hide_top_level_functions() {
    assert_rows(&[
        (
            "called",
            top(
                "ap :: (Int -> Int) -> Int -> Int\nap g x = g x\n",
                "ap (k3 5) 1",
            ),
            1005,
        ),
        (
            "called with the arity of the hidden function",
            top(
                "ap :: (Int -> Int -> Int) -> Int -> Int\nap g x = g 7 x\n",
                "ap k3 1",
            ),
            1007,
        ),
        (
            "given the hidden function itself",
            top(
                "ap :: (Int -> Int) -> Int -> Int\nap g x = g x\n",
                "ap (g 5) 1",
            ),
            105,
        ),
        (
            "passed on",
            top(
                "ap :: (Int -> Int) -> Int -> Int\nap h x = h x\nvia :: (Int -> Int) -> Int -> Int\nvia g x = ap g x\n",
                "via (k3 5) 1",
            ),
            1005,
        ),
        (
            "not a function",
            top("inc :: Int -> Int\ninc g = g + 1\n", "inc 4"),
            5,
        ),
        (
            "hides a value",
            top(
                "seven :: Int\nseven = 7\ninc :: Int -> Int\ninc seven = seven + 1\n",
                "inc 1 + seven",
            ),
            9,
        ),
        (
            "recursive function that hides itself",
            top("f :: Int -> Int\nf f = f + 1\n", "f 4"),
            5,
        ),
        (
            "only in the equation that binds it",
            top(
                "two :: Int -> (Int -> Int) -> Int\ntwo 0 h = g 1 2 + h 0\ntwo n g = g n\n",
                "two 0 (k3 5) + two 3 (k3 5)",
            ),
            201 + 5 + 3005,
        ),
        (
            "polymorphic",
            top("app :: (a -> b) -> a -> b\napp g x = g x\n", "app (k3 5) 1"),
            1005,
        ),
        (
            "of a class method",
            top(
                "class Size a where {\n  size :: a -> Int\n}\ninstance Size Int where {\n  size n = n + 50\n}\nuse :: (Int -> Int) -> Int -> Int\nuse size x = size x\n",
                "use (k3 5) 1 + size (k3 5 1)",
            ),
            1005 + 1055,
        ),
        (
            "of a constrained function",
            top(
                "class Size a where {\n  size :: a -> Int\n}\ninstance Size Int where {\n  size n = n + 50\n}\nbig :: Size a => a -> Int\nbig x = size x + 1\nuse :: (Int -> Int) -> Int -> Int\nuse big x = big x\n",
                "use (k3 5) 1 + big (k3 5 1)",
            ),
            1005 + 1056,
        ),
    ]);
}

#[test]
fn patterns_hide_top_level_functions() {
    assert_rows(&[
        (
            "case constructor",
            top(
                "run :: Box -> Int\nrun b = case b of { Box g -> g 1 }\n",
                "run (Box (k3 5))",
            ),
            1005,
        ),
        (
            "constructor in an equation",
            top("run :: Box -> Int\nrun (Box g) = g 1\n", "run (Box (k3 5))"),
            1005,
        ),
        (
            "tuple and list",
            top(
                "run :: (Int -> Int, List (Int -> Int)) -> Int\nrun (g, k3 : _) = g 1 + k3 2\nrun (_, []) = 0\n",
                "run (k3 5, [g 6])",
            ),
            1005 + 206,
        ),
        (
            "only in its own arm",
            top(
                "run :: Int -> Box -> Int\nrun n b = case (n, b) of { (0, _) -> g 1 2; (_, Box g) -> g 1 }\n",
                "run 0 (Box (k3 5)) + run 1 (Box (k3 5))",
            ),
            201 + 1005,
        ),
        (
            "guards",
            top(
                "run :: (Int -> Int) -> Int -> Int\nrun g x\n  | g x > 5000 = 1\n  | otherwise = g 2\n",
                "run (k3 5) 1 + run (k3 5) 9",
            ),
            2005 + 1,
        ),
    ]);
}

#[test]
fn lambdas_and_clauses_hide_top_level_functions() {
    assert_rows(&[
        (
            "lambda parameter",
            top(
                "ap :: ((Int -> Int) -> Int) -> Int\nap h = h (k3 5)\n",
                "ap (\\g -> g 1)",
            ),
            1005,
        ),
        (
            "captured by a lambda",
            top(
                "ap :: (Int -> Int) -> Int\nap h = h 1\nmk :: (Int -> Int) -> Int -> Int\nmk g y = ap (\\x -> g x + y)\n",
                "mk (k3 5) 3",
            ),
            1008,
        ),
    ]);
}

/// The mSSA VM rejects effect handlers, which mimoid lowers (Emet ADR 0161).
#[test]
fn handler_clauses_hide_top_level_functions() {
    let name = "handler clause and return clause";
    let src = top(
        "effect Ask { ask :: Int -> Int }\nrun :: Int -> Int\nrun x = handle (perform ask x) with { return g -> g + 1; ask k3 -> resume (k3 * 2) }\n",
        "run 5",
    );
    let (vm, others): (Vec<_>, Vec<_>) = results(name, &src)
        .into_iter()
        .partition(|(backend, _)| *backend == "vm");
    let failed = failures(name, 11, others);
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    for (_, res) in vm {
        let error = res.expect_err("the VM must reject the handler");
        assert!(error.contains("E04001"), "{error}");
    }
}

#[test]
fn where_bindings_and_top_level_functions() {
    assert_rows(&[
        (
            "where value",
            top(
                "run :: Int -> Int\nrun x = g 1 + x where { g = k3 5 }\n",
                "run 2",
            ),
            1007,
        ),
        (
            "where function",
            top(
                "run :: Int -> Int\nrun x = g 1 + x where {\n  g :: Int -> Int\n  g y = y + 40\n}\n",
                "run 2",
            ),
            43,
        ),
        (
            "where does not see the parameters",
            top(
                "run :: (Int -> Int) -> Int\nrun g = y + g 1 where { y = g 1 2 }\n",
                "run (k3 5)",
            ),
            201 + 1005,
        ),
        (
            "parameter of a where function",
            top(
                "run :: Int -> Int\nrun x = go (k3 5) x where {\n  go :: (Int -> Int) -> Int -> Int\n  go g y = g y\n}\n",
                "run 2",
            ),
            2005,
        ),
        (
            "case arm hides a where function",
            top(
                "run :: Box -> Int\nrun b = h 1 + (case b of { Box h -> h 1 }) where {\n  h :: Int -> Int\n  h y = y + 40\n}\n",
                "run (Box (k3 5))",
            ),
            41 + 1005,
        ),
    ]);
}

#[test]
fn locals_hide_standard_names() {
    assert_rows(&[
        (
            "Prelude and List functions",
            std(
                "import std::List\n",
                "ap :: (Int -> Int) -> (Int -> Int) -> Int -> Int\nap map length x = map (length x)\n",
                "ap (k3 5) (\\y -> y + 1) 1 + length (map (\\y -> y) [1, 2])",
            ),
            2005 + 2,
        ),
        (
            "Text functions",
            std(
                "import std::Text\n",
                "ap :: (Int -> Int) -> Int -> Int\nap length reverse = length reverse\n",
                "ap (k3 5) 1 + Text.length (Text.reverse (Text.pack \"abc\"))",
            ),
            1005 + 3,
        ),
        (
            "class methods",
            std(
                "",
                "ap :: (Int -> Int) -> Int -> Int\nap show compare = show compare\n",
                "ap (k3 5) 1",
            ),
            1005,
        ),
        (
            "case arm",
            std(
                "",
                "run :: Box -> Int\nrun b = case b of { Box id -> id 1 }\n",
                "run (Box (k3 5))",
            ),
            1005,
        ),
    ]);
}
