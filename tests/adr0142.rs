#![cfg(feature = "haskell-import")]
//! Haskell values and arguments are evaluated as Haskell evaluates them (Emet ADR 0142).

mod haskell_project;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::time::Duration;

use haskell_project::{Project, assert_fails, assert_runs};

const LAZY_HS: &str = "module M (rep, tk, sumList, konst, boom, consH, half, foldr', knot, inc, dbl, callWith, noFields, P(..)) where
rep :: Int -> [Int]
rep n = n : rep n
tk :: Int -> [Int] -> [Int]
tk 0 _ = []
tk n (x:xs) = x : tk (n - 1) xs
tk _ [] = []
sumList :: [Int] -> Int
sumList = sum
konst :: Int -> Int -> Int
konst x _ = x
boom :: Int -> Int
boom _ = error \"boom\"
consH :: Int -> [Int] -> [Int]
consH x xs = x : xs
half :: Int -> (Int, Int)
half n = (n, error \"boom\")
foldr' :: (Int -> Int -> Int) -> Int -> [Int] -> Int
foldr' = foldr
knot :: Int -> [Int]
knot n = let xs = n : xs in xs
inc :: Int -> Int
inc n = n + 1
dbl :: Int -> (Int, Int)
dbl n = (n + n, 0)
callWith :: (Int -> Int) -> Int
callWith f = f (error \"boom\")
data P = P Int Int
noFields :: P -> Int
noFields (P _ _) = 9
";

const IMPORTS: &str = "import std::Haskell
import h::{rep, tk, sumList, konst, boom, consH, half, foldr', knot, inc, dbl, callWith, noFields, P}

i :: Int -> hs::Prelude::Int
i n = Haskell.fromInt n

o :: hs::Prelude::Int -> Int
o n = Haskell.toInt n
";

/// The program whose `main` is the first `checks` that is false, or `0`.
fn checks_program(extra: &str, checks: &[&str]) -> String {
    let defs: String = checks
        .iter()
        .enumerate()
        .map(|(n, check)| format!("c{n} :: Bool\nc{n} = {check}\n\n"))
        .collect();
    let first = (0..checks.len()).rev().fold("0".to_owned(), |rest, n| {
        format!("(c{n} ? {rest} : {})", n + 1)
    });
    format!("{IMPORTS}{extra}\n{defs}pub main :: Int\nmain = {first}\n")
}

fn program(body: &str) -> String {
    format!("{IMPORTS}\n{body}\n")
}

#[test]
fn adr0142_i1_undemanded_parts_are_not_evaluated() {
    let hs = [("M.hs", LAZY_HS)];
    assert_runs(
        "number of the first failed check",
        &hs,
        &checks_program(
            "
takeSum :: Int -> hs::Prelude::List hs::Prelude::Int -> Int
takeSum n xs = n == 0 ? 0 : (case Haskell.uncons xs of {
  Nothing -> 0;
  Just p -> case p of { (h, t) -> o h + takeSum (n - 1) t }
})

lazyLoop :: Int -> hs::Prelude::Int
lazyLoop n = lazyLoop (n + 1)
",
            &[
                "o (sumList (tk (i 5) (rep (i 1)))) == 5",
                "takeSum 5 (rep (i 1)) == 5",
                "(case Haskell.toPair (half (i 3)) of { (a, _) -> o a }) == 3",
                "takeSum 3 (knot (i 1)) == 3",
                "o (noFields (P (boom (i 0)) (lazyLoop 0))) == 9",
            ],
        ),
        "0",
    );
    for (label, body) in [
        (
            "the second part is used",
            "pub main :: Int\nmain = case Haskell.toPair (half (i 1)) of { (a, b) -> o a + o b }",
        ),
        (
            "a strict function of Emet",
            "ignore :: hs::Prelude::Int -> Int
ignore _ = 1

pub main :: Int
main = case Haskell.toPair (half (i 1)) of { (_, b) -> ignore b }",
        ),
        (
            "a field of an Emet constructor",
            "data Box = Box hs::Prelude::Int

pub main :: Int
main = case Haskell.toPair (half (i 1)) of { (_, b) -> (case Box b of { Box _ -> 1 }) }",
        ),
    ] {
        assert_fails(label, &hs, &program(body), "");
    }
}

#[test]
fn adr0142_i2_naming_a_call_does_not_change_the_result() {
    assert_runs(
        "number of the first failed check",
        &[("M.hs", LAZY_HS)],
        &checks_program(
            "
named1 :: Int -> Int
named1 n = o (sumList (tk (i n) b))
  where { b = rep (i 1) }

named2 :: Int -> Int
named2 n = o (konst (i n) b)
  where { b = boom (i 0) }

named3 :: Int -> Int
named3 n = o (sumList (tk (i n) x))
  where { x = consH (i 1) x }
",
            &[
                "named1 5 == 5",
                "named2 7 == 7",
                "o (konst (i 7) (boom (i 0))) == 7",
                "named3 3 == 3",
            ],
        ),
        "0",
    );
}

#[test]
fn adr0142_i3_unused_haskell_arguments_are_not_evaluated() {
    let hs = [("M.hs", LAZY_HS)];
    assert_runs(
        "number of the first failed check",
        &hs,
        &checks_program(
            "
loop :: Int -> hs::Prelude::Int
loop n = loop (n + 1)

deferred :: Int
deferred = o (g (lazy (loop 0)))
  where { g = konst (i 7) }

partial :: Int
partial = o (g (i 1))
  where { g = konst (i 7) }
",
            &[
                "o (konst (i 7) (loop 0)) == 7",
                "deferred == 7",
                "partial == 7",
            ],
        ),
        "0",
    );
    // An argument with an effect is evaluated before the call. The handlers of the first two do
    // not resume, so their result shows that the effect happened.
    let effects = "effect Count { tick :: Int -> Int }

performed :: () -> Int
performed _ = handle (o (konst (i 7) (i (perform tick 1)))) with {
  return x -> x;
  tick n -> n
}

open :: (() -> <|e> Int) -> <|e> Int
open f = o (konst (i 7) (i (f ())))

viaRow :: () -> Int
viaRow _ = handle (open (\\_ -> perform tick 2)) with { return x -> x; tick n -> n }

handled :: () -> Int
handled _ = o (konst (i 7) (boom (i (handle (perform tick 1) with { return x -> x; tick n -> resume n }))))

pub main :: Int
main = performed () * 100 + viaRow () * 10 + handled ()
";
    assert_runs("effects", &hs, &program(effects), "127");
    // `g` is not the name of a Haskell function.
    let endless = Project::new(
        &hs,
        &program(
            "loop :: Int -> hs::Prelude::Int
loop n = loop (n + 1)

pub main :: Int
main = o (g (loop 0))
  where { g = konst (i 7) }",
        ),
    );
    endless.assert_checks("endless");
    for (target, out) in endless.run_within(Duration::from_secs(3)) {
        assert!(out.is_none(), "{target}: {out:?}");
    }
}

#[test]
fn adr0142_i4_thunks_are_evaluated_once_across_the_boundary() {
    let hs = [("M.hs", LAZY_HS)];
    // Without sharing, this evaluates 2^60 thunks.
    assert_runs(
        "sharing",
        &hs,
        &program(
            "up :: Int -> hs::Prelude::Int -> hs::Prelude::Int
up n x = n == 0 ? x : (case Haskell.toPair (dbl x) of { (y, _) -> up (n - 1) y })

pub main :: Int
main = o (up 60 (i 1))",
        ),
        "1152921504606846976",
    );
    // Passing the tree back and forth adds no layer to it. The fields are strict, because the
    // subtrees that `insert` leaves alone would otherwise be chains of calls that wait, and
    // mimoid evaluates a chain of 100,000 calls (10,000 on wasmtime) on the stack, also
    // without Emet. A tree with lazy fields leaves such chains, and mimoid alone
    // overflows the stack of wasmtime from 963 values on. The limit was 989 values before
    // mimoid ADR 0222, which made each level use 3% more of the stack.
    let tree = |fields: &str| {
        format!(
            "module M (Tree, leaf, insert, size) where
data Tree = Leaf | Node {fields}
leaf :: Tree
leaf = Leaf
insert :: Int -> Tree -> Tree
insert n Leaf = Node Leaf n Leaf
insert n (Node l x r)
  | n < x = Node (insert n l) x r
  | otherwise = Node l x (insert n r)
size :: Tree -> Int
size Leaf = 0
size (Node l _ r) = size l + 1 + size r
"
        )
    };
    for (fields, count) in [("!Tree !Int !Tree", 100_000), ("Tree Int Tree", 500)] {
        assert_runs(
            &format!("a tree with the fields {fields}"),
            &[("M.hs", &tree(fields))],
            &format!(
                "import std::Haskell
import h::{{leaf, insert, size}}

build :: Int -> Int -> h::M::Tree -> h::M::Tree
build n x t = n == 0 ? t : build (n - 1) ((x * 1103515245 + 12345) % 2147483648) (insert (Haskell.fromInt x) t)

pub main :: Int
main = Haskell.toInt (size (build {count} 42 leaf))
"
            ),
            &count.to_string(),
        );
    }
}

#[test]
fn adr0142_i5_non_productive_cycles_through_haskell_stop() {
    let hs = [("M.hs", LAZY_HS)];
    assert_fails(
        "cycle",
        &hs,
        &program("pub main :: Int\nmain = o x\n  where { x = inc x }"),
        "",
    );
    // The argument has an effect, so it is evaluated before the call.
    let main = program(
        "effect Ask { ask :: () -> Int }

f :: () -> <Ask> Int
f _ = o x
  where { x = konst (i (perform ask ())) x }

pub main :: Int
main = 1",
    );
    Project::new(&hs, &main).assert_checks("deferred argument");
}

#[test]
fn adr0142_i7_haskell_calls_emet_functions_strictly() {
    let hs = [("M.hs", LAZY_HS)];
    assert_runs(
        "foldr with an Emet lambda",
        &hs,
        &program(
            "pub main :: Int
main = o (foldr' (Haskell.fromFun2 (\\x acc -> x)) (i 0) (Haskell.fromList [i 1, i 2, i 3]))",
        ),
        "1",
    );
    assert_fails(
        "an unused parameter of an Emet lambda",
        &hs,
        &program("pub main :: Int\nmain = o (callWith (Haskell.fromFun (\\_ -> i 1)))"),
        "",
    );
    let calls = [(
        "M.hs",
        "module M (viaEmet, viaIgnore, viaLazy) where
import Main (firstTwo, ignore, ignoreLazy)
viaEmet :: Int -> Int
viaEmet n = firstTwo [n ..]
viaIgnore :: Int -> Int
viaIgnore _ = ignore (error \"boom\")
viaLazy :: Int -> Int
viaLazy _ = ignoreLazy (error \"boom\")
",
    )];
    let emet = |main: &str| {
        format!(
            "import std::Haskell
import h::{{viaEmet, viaIgnore, viaLazy}}

pub firstTwo :: hs::Prelude::List hs::Prelude::Int -> hs::Prelude::Int
firstTwo xs = case Haskell.uncons xs of {{
  Nothing -> Haskell.fromInt 0;
  Just p -> case p of {{ (a, rest) -> case Haskell.uncons rest of {{
    Nothing -> a;
    Just q -> case q of {{ (b, _) -> Haskell.fromInt (Haskell.toInt a * 10 + Haskell.toInt b) }}
  }} }}
}}

pub ignore :: hs::Prelude::Int -> hs::Prelude::Int
ignore _ = Haskell.fromInt 1

pub ignoreLazy :: lazy hs::Prelude::Int -> hs::Prelude::Int
ignoreLazy _ = Haskell.fromInt 1

pub main :: Int
main = Haskell.toInt ({main} (Haskell.fromInt 3))
"
        )
    };
    assert_runs("a lazy list", &calls, &emet("viaEmet"), "34");
    assert_runs("a lazy parameter", &calls, &emet("viaLazy"), "1");
    assert_fails("a strict parameter", &calls, &emet("viaIgnore"), "");
}

/// A program without Haskell: it has data types, recursion, `where`, `lazy`, a partial
/// application, and functions of the standard library.
const PLAIN: &str = "import std::List

data Tree a = Leaf | Node (Tree a) a (Tree a)

insert :: Int -> Tree Int -> Tree Int
insert n t = case t of {
  Leaf -> Node Leaf n Leaf;
  Node l x r -> n < x ? Node (insert n l) x r : Node l x (insert n r)
}

total :: Tree Int -> Int
total t = case t of { Leaf -> 0; Node l x r -> total l + x + total r }

pick :: lazy Int -> Int -> Int
pick _ n = n

add :: Int -> Int -> Int
add a b = a + b

pub main :: Int
main = total tree + pick (total tree) k + List.length (List.map (add 1) [1, 2, 3])
  where { tree = insert 3 (insert 1 (insert 2 Leaf)); k = 4 }
";

/// The file is the output of the version before this ADR (commit `16fbee1`). When another
/// change alters the output of every program, `EMET_ADR0142_BLESS=1` writes it again.
#[test]
fn adr0142_i6_programs_without_haskell_are_compiled_as_before() {
    let config = emet::compiler::BuildConfig::default();
    let bytes = emet::compiler::mcore_ir::compile_source_to_mcore_ir("plain.emet", PLAIN, &config)
        .expect("compile a program without Haskell");
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adr0142/plain.mcor");
    if std::env::var_os("EMET_ADR0142_BLESS").is_some() {
        std::fs::write(&path, &bytes).expect("write the output");
    }
    let before = std::fs::read(&path).expect("read the output");
    assert!(
        bytes == before,
        "the output differs from {}",
        path.display()
    );
}
