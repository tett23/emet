#![cfg(feature = "haskell-import")]
//! Haskell types are distinct from Emet types, and `std::Haskell` converts between them
//! (Emet ADR 0153).

mod haskell_project;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use haskell_project::{Project, assert_fails, assert_rejected, assert_runs};

const AREA_HS: &str = "module Area (area) where
area :: Int -> Int -> Int
area w h = w * h
";

const RECT_AREA: &str = "import std::Haskell
import h::{area}

pub rectArea :: Int -> Int -> Int
rectArea w h = Haskell.toInt (area (Haskell.fromInt w) (Haskell.fromInt h))
";

const SHOUT_HS: &str = "module Shout (shout) where
import Data.Char (toUpper)
shout :: String -> String
shout s = map toUpper s ++ \"!\"
";

const SORT_HS: &str = "module SortInts (sortInts) where
import Data.List (sort)
sortInts :: [Int] -> [Int]
sortInts = sort
";

const SORTED: &str = "import std::Haskell
import std::List
import h::{sortInts}

pub sorted :: List Int -> List Int
sorted xs =
  List.map Haskell.toInt (Haskell.toList (sortInts (Haskell.fromList (List.map Haskell.fromInt xs))))
";

/// Reads a list of digits as a number.
const DIGITS: &str = "
digits :: Int -> List Int -> Int
digits acc xs = case xs of { [] -> acc; h : t -> digits (acc * 10 + h) t }
";

const MAIN_1: &str = "\npub main :: Int\nmain = 1\n";

#[test]
fn adr0153_i1_emet_values_do_not_reach_haskell_unconverted() {
    let area = [("Area.hs", AREA_HS)];
    let sort = [("SortInts.hs", SORT_HS)];
    assert_runs(
        "wrapper",
        &area,
        &format!("{RECT_AREA}\npub main :: Int\nmain = rectArea 6 7\n"),
        "42",
    );
    assert_runs(
        "List.map over a list of Haskell values",
        &sort,
        &format!(
            "{SORTED}{DIGITS}
twice :: hs::Prelude::Int -> hs::Prelude::Int
twice n = Haskell.fromInt (Haskell.toInt n * 2)

hsInts :: List hs::Prelude::Int
hsInts = List.map twice [Haskell.fromInt 1, Haskell.fromInt 2]

pub main :: Int
main = digits 0 (List.map Haskell.toInt hsInts) * 1000 + digits 0 (sorted [3, 1, 2])
"
        ),
        "24123",
    );
    for (label, files, main, at, message) in [
        (
            "literals",
            &area,
            "import h::{area}\n\npub main :: Int\nmain = case area 6 7 of { _ -> 1 }\n",
            "main = case",
            "expected `hs::Prelude::Int`, found `Nat`",
        ),
        (
            "result",
            &area,
            "import std::Haskell\nimport h::{area}\n\npub main :: Int\nmain = area (Haskell.fromInt 6) (Haskell.fromInt 7)\n",
            "main = area",
            "expected `Int`, found `hs::Prelude::Int`",
        ),
        (
            "list",
            &sort,
            "import h::{sortInts}\n\npub main :: Int\nmain = case sortInts [2, 1] of { _ -> 1 }\n",
            "main = case",
            "expected `(hs::Prelude::List hs::Prelude::Int)`, found `List Nat`",
        ),
    ] {
        let diags = Project::new(files, main).diagnostics();
        let line = main.lines().position(|l| l.contains(at)).expect("line") + 1;
        assert!(
            diags.iter().any(|d| d.code().as_str() == "E02101"
                && d.span().line == line
                && d.message().contains(message)),
            "{label}: {diags:#?}"
        );
        assert!(
            diags.iter().all(|d| d.code().as_str() == "E02101"),
            "{label}: {diags:#?}"
        );
    }
    assert_rejected(
        "class constraint",
        &[(
            "M.hs",
            "module M (same) where\nsame :: Eq a => a -> a -> Bool\nsame x y = x == y\n",
        )],
        &format!("import h::{{same}}\n{MAIN_1}"),
        "E03006",
        "import",
        "class constraint Eq a is not supported at the Emet boundary",
        "export a wrapper with a concrete type from the Haskell module",
    );
    // The other functions of the module can be used.
    for import in ["import h::{inc}", "import h::*"] {
        assert_runs(
            import,
            &[(
                "M.hs",
                "module M (same, inc) where\nsame :: Eq a => a -> a -> Bool\nsame x y = x == y\ninc :: Int -> Int\ninc n = n + 1\n",
            )],
            &format!(
                "import std::Haskell\n{import}\n\npub main :: Int\nmain = Haskell.toInt (inc (Haskell.fromInt 41))\n"
            ),
            "42",
        );
    }
}

#[test]
fn adr0153_i1_haskell_number_types_are_distinct() {
    let types = [
        ("Prelude", "Integer"),
        ("Prelude", "Word"),
        ("Prelude", "Float"),
        ("Prelude", "Double"),
        ("Data::Int", "Int8"),
        ("Data::Int", "Int16"),
        ("Data::Int", "Int32"),
        ("Data::Int", "Int64"),
        ("Data::Word", "Word8"),
        ("Data::Word", "Word16"),
        ("Data::Word", "Word32"),
        ("Data::Word", "Word64"),
        ("Numeric::Natural", "Natural"),
    ];
    let source = |name: &str| {
        format!(
            "module M (next, small) where
import Data.Int
import Data.Word
import Numeric.Natural
next :: {name} -> {name}
next n = n + 1
small :: Int -> {name}
small = fromIntegral
"
        )
    };
    for (module, name) in types {
        let hs = source(name);
        assert_runs(
            name,
            &[("M.hs", &hs)],
            &format!(
                "import std::Haskell
import h::{{next, small}}

two :: hs::{module}::{name}
two = next (small (Haskell.fromInt 1))

pub main :: Int
main = case two of {{ _ -> 1 }}
"
            ),
            "1",
        );
        let help = if name == "Integer" {
            "Haskell.fromInteger"
        } else {
            ""
        };
        for (argument, help) in [("(Haskell.fromInt 1)", ""), ("1", help)] {
            assert_rejected(
                &format!("{name} from {argument}"),
                &[("M.hs", &hs)],
                &format!(
                    "import std::Haskell
import h::{{next}}

pub main :: Int
main = case next {argument} of {{ _ -> 1 }} -- here
"
                ),
                "E02101",
                "-- here",
                name,
                help,
            );
        }
    }
}

const QUANTIFIED_HS: &str = "{-# LANGUAGE RankNTypes #-}
module Q (applyId, Box (..), unbox, plain) where

applyId :: (forall a. a -> a) -> Int
applyId f = f 1

data Box = Box (forall a. a -> a)

unbox :: Box -> Int
unbox (Box f) = f 2

plain :: Int -> Int
plain n = applyId id + unbox (Box id) + n
";

#[test]
fn adr0153_i1_quantified_types_are_rejected() {
    for (name, reason) in [
        ("applyId", "`forall`"),
        ("unbox", "Q.Box"),
        ("Box", "`forall`"),
    ] {
        assert_rejected(
            name,
            &[("Q.hs", QUANTIFIED_HS)],
            &format!("import h::{{{name}}} -- here\n\npub main :: Int\nmain = 1\n"),
            "E03006",
            "-- here",
            reason,
            "",
        );
    }
    assert_runs(
        "a function that uses them inside",
        &[("Q.hs", QUANTIFIED_HS)],
        "import std::Haskell
import h::{plain}

pub main :: Int
main = Haskell.toInt (plain (Haskell.fromInt 3))
",
        "6",
    );
}

#[test]
fn adr0153_i2_conversions_round_trip() {
    let hs = [(
        "M.hs",
        "module M (same, square, pack', unpack') where
import qualified Data.Text as T
same :: a -> a
same x = x
square :: Integer -> Integer
square n = n * n
pack' :: String -> T.Text
pack' = T.pack
unpack' :: T.Text -> String
unpack' = T.unpack
",
    )];
    // Each line is one check, so that a failure names itself in the output.
    let checks = [
        "Haskell.toInt (same (Haskell.fromInt 0)) == 0",
        "Haskell.toInt (same (Haskell.fromInt (0 - 1))) == 0 - 1",
        "Haskell.toInt (same (Haskell.fromInt 9223372036854775807)) == 9223372036854775807",
        "Haskell.toInt (same (Haskell.fromInt (0 - 9223372036854775807 - 1))) == 0 - 9223372036854775807 - 1",
        "Haskell.toInteger (same (Haskell.fromInteger 0)) == 0",
        "Haskell.toInteger (same (Haskell.fromInteger (0 - 9223372036854775807 - 1))) == 0 - 9223372036854775807 - 1",
        "Haskell.toInteger (same (Haskell.fromInteger (2 ** 200))) == 2 ** 200",
        "Haskell.toInteger (same (Haskell.fromInteger (0 - 2 ** 200))) == 0 - 2 ** 200",
        "Haskell.toInteger (square (Haskell.fromInteger (2 ** 100 + 1))) == 2 ** 200 + 2 ** 101 + 1",
        "Haskell.toBool (same (Haskell.fromBool True))",
        "not (Haskell.toBool (same (Haskell.fromBool False)))",
        "Haskell.toUnit (same (Haskell.fromUnit ())) == ()",
        "Haskell.toChar (same (Haskell.fromChar 'a')) == 'a'",
        "Haskell.toChar (same (Haskell.fromChar '\u{10FFFF}')) == '\u{10FFFF}'",
        "Haskell.toString (same (Haskell.fromString \"\")) == \"\"",
        "Haskell.toString (same (Haskell.fromString \"a\")) == \"a\"",
        "Haskell.toString (same (Haskell.fromString \"a日\u{10FFFF}\")) == \"a日\u{10FFFF}\"",
        "Haskell.toOrdering (same (Haskell.fromOrdering (0 - 5))) == 0 - 1",
        "Haskell.toOrdering (same (Haskell.fromOrdering 0)) == 0",
        "Haskell.toOrdering (same (Haskell.fromOrdering 5)) == 1",
        "Haskell.toText (same (Haskell.fromText (Text.pack \"\"))) == Text.pack \"\"",
        "Haskell.toText (same (Haskell.fromText (Text.pack \"日本語\"))) == Text.pack \"日本語\"",
        "Haskell.toText (pack' (Haskell.fromString \"a日\u{10FFFF}\")) == Text.pack \"a日\u{10FFFF}\"",
        "Haskell.toText (pack' (Haskell.fromString \"\")) == Text.pack \"\"",
        "ByteString.length (Haskell.toByteString (same (Haskell.fromByteString (ByteString.pack [])))) == 0",
        "sameBytes [0, 127, 255]",
        "ints (Haskell.toList (same (Haskell.fromList []))) == 0",
        "ints (Haskell.toList (same (Haskell.fromList [Haskell.fromInt 7]))) == 8",
        "orZero (Haskell.toMaybe (same (Haskell.fromMaybe Nothing))) == 0",
        "orZero (Haskell.toMaybe (same (Haskell.fromMaybe (Just (Haskell.fromInt 0))))) == 1",
        "side (Haskell.toEither (same (Haskell.fromEither (Left (Haskell.fromInt 1))))) == 1",
        "side (Haskell.toEither (same (Haskell.fromEither (Right (Haskell.fromInt 2))))) == 20",
        "pair (Haskell.toPair (same (Haskell.fromPair (Haskell.fromInt 3, Haskell.fromInt 4)))) == 34",
        "triple (Haskell.toTriple (same (Haskell.fromTriple (Haskell.fromInt 3, Haskell.fromInt 4, Haskell.fromInt 5)))) == 345",
        "Haskell.toInt (Haskell.toFun (same (Haskell.fromFun inc)) (Haskell.fromInt 3)) == 4",
        "Haskell.toInt (Haskell.toFun2 (same (Haskell.fromFun2 sub)) (Haskell.fromInt 3) (Haskell.fromInt 1)) == 2",
    ];
    let failures: String = checks
        .iter()
        .enumerate()
        .map(|(i, check)| format!("c{i} :: Int\nc{i} = {check} ? 0 : {}\n\n", i + 1))
        .collect();
    let first = (0..checks.len()).rev().fold("0".to_owned(), |rest, i| {
        format!("(c{i} == 0 ? {rest} : c{i})")
    });
    let main = format!(
        "import std::Haskell
import std::Text
import std::ByteString
import h::{{same, square, pack'}}

ints :: List hs::Prelude::Int -> Int
ints xs = case xs of {{ [] -> 0; h : t -> Haskell.toInt h + 1 + ints t }}

orZero :: Maybe hs::Prelude::Int -> Int
orZero m = case m of {{ Nothing -> 0; Just n -> Haskell.toInt n + 1 }}

side :: Either hs::Prelude::Int hs::Prelude::Int -> Int
side e = case e of {{ Left n -> Haskell.toInt n; Right n -> Haskell.toInt n * 10 }}

pair :: (hs::Prelude::Int, hs::Prelude::Int) -> Int
pair p = case p of {{ (a, b) -> Haskell.toInt a * 10 + Haskell.toInt b }}

triple :: (hs::Prelude::Int, hs::Prelude::Int, hs::Prelude::Int) -> Int
triple p = case p of {{ (a, b, c) -> Haskell.toInt a * 100 + Haskell.toInt b * 10 + Haskell.toInt c }}

sameBytes :: List Nat -> Bool
sameBytes bytes = Haskell.toByteString (same (Haskell.fromByteString (ByteString.pack bytes))) == Haskell.toByteString (Haskell.fromByteString (ByteString.pack bytes))

inc :: hs::Prelude::Int -> hs::Prelude::Int
inc n = Haskell.fromInt (Haskell.toInt n + 1)

sub :: hs::Prelude::Int -> hs::Prelude::Int -> hs::Prelude::Int
sub a b = Haskell.fromInt (Haskell.toInt a - Haskell.toInt b)

{failures}pub main :: Int
main = {first}
"
    );
    assert_runs("number of the first failed check", &hs, &main, "0");

    assert_runs(
        "a million elements",
        &[("SortInts.hs", SORT_HS)],
        "import std::Haskell

build :: Int -> List hs::Prelude::Int -> List hs::Prelude::Int
build n acc = n == 0 ? acc : build (n - 1) (Haskell.fromInt n : acc)

total :: Int -> List hs::Prelude::Int -> Int
total acc xs = case xs of { [] -> acc; h : t -> total (acc + Haskell.toInt h) t }

pub main :: Int
main = total 0 (Haskell.toList (Haskell.fromList (build 1000000 [])))
",
        "500000500000",
    );
}

const TREE_HS: &str = "module M (Point(..), flipP, Tree(..), build, total, skewR, St(..), sumSt, countDown, Nest(..), nest, Rec(..), norm, T(..), applied) where
data Point = Point Int Int
flipP :: Point -> Point
flipP (Point x y) = Point y x
data Tree = Leaf | Node Tree Int Tree
build :: Int -> Tree
build 0 = Leaf
build n = Node (build (n - 1)) n Leaf
total :: Tree -> Int
total Leaf = 0
total (Node l x r) = total l + x + total r
skewR :: Int -> Tree
skewR n = if n == 0 then Leaf else Node Leaf 1 (skewR (n - 1))
data St = End | St !Int !St
sumSt :: St -> Int
sumSt End = 0
sumSt (St a s) = a + sumSt s
countDown :: Int -> St
countDown 0 = End
countDown n = St n (countDown (n - 1))
data Nest a = E | N a (Nest [a])
nest :: Int -> Nest Int
nest n = N n (N [n, n] E)
data Rec = Rec { px :: Int, py :: Int }
norm :: Rec -> Int
norm r = px r * 10 + py r
data T f = T (f Int)
applied :: Int -> T []
applied n = T [n, n]
";

#[test]
fn adr0153_i3_shared_data_types_match_on_both_sides() {
    let main = "import std::Haskell
import h::*

firstOfFlipped :: Int -> Int -> Int
firstOfFlipped x y = case flipP (Point (Haskell.fromInt x) (Haskell.fromInt y)) of {
  Point a b -> Haskell.toInt a * 10 + Haskell.toInt b
}

size :: Int -> h::M::Tree -> Int
size acc t = case t of { Leaf -> acc; Node l _ r -> size (acc + 1) r }

sumTree :: h::M::Tree -> Int
sumTree t = case t of { Leaf -> 0; Node l x r -> sumTree l + Haskell.toInt x + sumTree r }

sumStrict :: h::M::St -> Int
sumStrict s = case s of { End -> 0; St n t -> Haskell.toInt n + sumStrict t }

nested :: h::M::Nest hs::Prelude::Int -> Int
nested n = case n of {
  E -> 0;
  N a rest -> case rest of {
    E -> 0;
    N xs _ -> case Haskell.toList xs of { [] -> 0; x : _ -> Haskell.toInt a * 10 + Haskell.toInt x }
  }
}

listed :: h::M::T hs::Prelude::List -> Int
listed t = case t of { T xs -> case Haskell.toList xs of { [] -> 0; x : _ -> Haskell.toInt x } }

i :: Int -> hs::Prelude::Int
i n = Haskell.fromInt n

c1 :: Bool
c1 = firstOfFlipped 3 4 == 43

c2 :: Bool
c2 = sumTree (build (i 4)) == 10

c3 :: Bool
c3 = Haskell.toInt (total (Node (Node Leaf (i 1) Leaf) (i 2) Leaf)) == 3

c4 :: Bool
c4 = size 0 (skewR (i 100000)) == 100000

c5 :: Bool
c5 = Haskell.toInt (sumSt (St (i 5) (St (i 6) End))) == 11 && sumStrict (countDown (i 4)) == 10

c6 :: Bool
c6 = nested (nest (i 7)) == 77

c7 :: Bool
c7 = Haskell.toInt (norm (Rec { px = i 1, py = i 2 })) == 12

c8 :: Bool
c8 = listed (applied (i 6)) == 6

pub main :: Int
main = c1 ? (c2 ? (c3 ? (c4 ? (c5 ? (c6 ? (c7 ? (c8 ? 0 : 8) : 7) : 6) : 5) : 4) : 3) : 2) : 1
";
    assert_runs(
        "number of the first failed check",
        &[("M.hs", TREE_HS)],
        main,
        "0",
    );

    // The constructor of each module is the one that the pattern names.
    assert_runs(
        "same type name in two modules",
        &[
            (
                "A.hs",
                "module A (Shape(..), circle) where\ndata Shape = Circle Int | Dot\ncircle :: Int -> Shape\ncircle n = Circle n\n",
            ),
            (
                "B.hs",
                "module B (Shape(..), square) where\ndata Shape = Point | Square Int (Maybe Int)\nsquare :: Int -> Shape\nsquare n = Square n (Just 1)\n",
            ),
        ],
        "import std::Haskell
import h::A::{Circle, Dot, circle}
import h::B::{Square, Point, square}

a :: h::A::Shape -> Int
a s = case s of { Circle n -> Haskell.toInt n; Dot -> 0 }

b :: h::B::Shape -> Int
b s = case s of {
  Point -> 0;
  Square n m -> case Haskell.toMaybe m of { Nothing -> 0; Just k -> Haskell.toInt n + Haskell.toInt k }
}

pub main :: Int
main = a (circle (Haskell.fromInt 4)) * 100 + b (square (Haskell.fromInt 9))
",
        "410",
    );
}

#[test]
fn adr0153_i4_haskell_type_names_are_one_type() {
    let hs = [(
        "M.hs",
        "module M (sumMap, size) where
import qualified Data.Map as M
import qualified Data.Text as T
sumMap :: M.Map Int Int -> Int
sumMap m = sum (M.elems m)
size :: T.Text -> Int
size t = T.length t
",
    )];
    assert_runs(
        "standard library and dependency",
        &hs,
        "import std::Haskell
import h::{sumMap, size}
import hs::Data::Map::{singleton}
import hs::Data::Text::{pack}

type HsInt = hs::Prelude::Int

one :: HsInt -> hs::Data::Map::Map HsInt hs::Prelude::Int
one n = singleton n n

pub main :: Int
main = Haskell.toInt (sumMap (one (Haskell.fromInt 4))) * 10 + Haskell.toInt (size (pack (Haskell.fromString \"abc\")))
",
        "43",
    );
    for import in ["", "import hs::Prelude\n", "import h::{size}\n"] {
        Project::new(
            &hs,
            &format!(
                "import std::Haskell\n{import}
f :: hs::Prelude::Int -> Int
f n = Haskell.toInt n

g :: hs::Data::Text::Text -> Text
g t = Haskell.toText t
{MAIN_1}"
            ),
        )
        .assert_checks(import);
    }
}

#[test]
fn adr0153_i5_unknown_haskell_type_is_rejected() {
    for name in [
        "hs::Prelude::Bogus",
        "hs::Data::Map::Bogus",
        "h::Area::Bogus",
    ] {
        assert_rejected(
            name,
            &[("Area.hs", AREA_HS)],
            &format!("import h::{{area}}\n\nf :: {name} -> Int\nf _ = 1\n{MAIN_1}"),
            "E02102",
            "f ::",
            &format!("unbound type constructor `{name}`"),
            "",
        );
    }
}

#[test]
fn adr0153_i6_type_mismatch_names_the_conversion() {
    let hs = [(
        "M.hs",
        "module M (P(..), area, sortInts, text, yes, m, konst) where
import qualified Data.Text as T
data P = P Int
area :: Int -> Int -> Int
area w h = w * h
sortInts :: [Int] -> [Int]
sortInts xs = xs
text :: T.Text -> Int
text = T.length
yes :: Bool
yes = True
m :: Maybe Int
m = Nothing
konst :: P -> Int
konst (P n) = n
",
    )];
    const WITH: &str = "Haskell types are distinct from Emet types; convert with";
    for (body, message, help) in [
        (
            "f = konst 1",
            "expected `h::M::P`, found `Nat`",
            "write a wrapper in the Haskell module".to_owned(),
        ),
        (
            "f = text \"a\"",
            "expected `hs::Data::Text::Text`, found `String`",
            "write a wrapper in the Haskell module".to_owned(),
        ),
        (
            "f = area 6",
            "expected `hs::Prelude::Int`, found `Nat`",
            format!("{WITH} `Haskell.fromInt` from `std::Haskell`"),
        ),
        (
            "f = yes ? 1 : 2",
            "expected `Bool`, found `hs::Prelude::Bool`",
            format!("{WITH} `Haskell.toBool` from `std::Haskell`"),
        ),
        (
            "f = sortInts [2, 1]",
            "expected `(hs::Prelude::List hs::Prelude::Int)`, found `List Nat`",
            "convert the elements with `List.map` and the list with `Haskell.fromList`".to_owned(),
        ),
        (
            "f = area (Haskell.fromInt 1) (Haskell.fromInt 1) + area (Haskell.fromInt 1) (Haskell.fromInt 1)",
            "arithmetic `+` requires numeric operands",
            format!("{WITH} `Haskell.toInt` from `std::Haskell`"),
        ),
    ] {
        assert_rejected(
            body,
            &hs,
            &format!(
                "import std::Haskell\nimport h::{{P, area, sortInts, text, yes, m, konst}}\n\n{body}\n{MAIN_1}"
            ),
            "E02101",
            "f =",
            message,
            &help,
        );
    }
    // A pattern of an Emet type never matches a value of Haskell.
    assert_rejected(
        "pattern",
        &hs,
        &format!(
            "import std::Haskell\nimport h::{m}\n\nf :: Int\nf = case m of {{ Just n -> 1; _ -> 2 }}\n{MAIN_1}",
            m = "{m}"
        ),
        "E07100",
        "f =",
        "unreachable for type `(hs::Prelude::Maybe hs::Prelude::Int)`",
        &format!("{WITH} `Haskell.toMaybe` from `std::Haskell`"),
    );
}

#[test]
fn adr0153_hover_shows_the_names_of_haskell_types() {
    let project = Project::new(
        &[(
            "M.hs",
            "module M (P, make) where\ndata P = P Int\nmake :: Int -> [P]\nmake n = [P n]\n",
        )],
        "import std::Haskell\nimport std::List\nimport h::{P, make}\n\ncount :: Int -> Int\ncount n = case make (Haskell.fromInt n) of {\n  two -> List.length (Haskell.toList two)\n}\n\nmain :: Int\nmain = count 1\n",
    );
    project.assert_checks("hover");
    let shown = project.hover(6, 2);
    assert!(
        shown.contains("two :: (hs::Prelude::List h::M::P)")
            || shown.contains("two :: hs::Prelude::List h::M::P"),
        "{shown}"
    );
}

const VARS_HS: &str = "module M (len, idH, nums, single, Box(..)) where
len :: [a] -> Int
len xs = length xs
idH :: a -> a
idH x = x
nums :: Int -> [Int]
nums n = [n, n + 1]
single :: a -> [a]
single x = [x]
data Box a = Box a
";

#[test]
fn adr0153_i7_haskell_type_variables_take_haskell_types() {
    let hs = [("M.hs", VARS_HS)];
    const IMPORTS: &str =
        "import std::Haskell\nimport std::List\nimport h::{len, idH, nums, single, Box}\n";
    assert_runs(
        "polymorphic wrappers",
        &hs,
        &format!(
            "{IMPORTS}{DIGITS}
mapHs :: (a -> b) -> hs::Prelude::List a -> List b
mapHs f xs = List.map f (Haskell.toList xs)

count :: hs::Prelude::List a -> hs::Prelude::Int
count xs = len xs

data W a = W (hs::Prelude::List a)

inside :: W a -> Int
inside w = case w of {{ W xs -> Haskell.toInt (len xs) }}

local :: Int -> Int
local n = go (nums (Haskell.fromInt n))
  where {{ go xs = Haskell.toInt (len xs) }}

pub main :: Int
main = digits 0 (mapHs Haskell.toInt (nums (Haskell.fromInt 1))) * 1000
  + Haskell.toInt (count (nums (Haskell.fromInt 1))) * 100
  + inside (W (nums (Haskell.fromInt 1))) * 10
  + local 5
"
        ),
        "12222",
    );
    for (label, body, message, help) in [
        (
            "Emet type",
            "f = Haskell.fromList [1, 2]",
            "which is not a Haskell type",
            "`Haskell.fromInt`",
        ),
        (
            "Haskell function",
            "f :: Int -> Int\nf n = case idH n of { _ -> n }",
            "type variable `a` of `h::idH` is `Int`, which is not a Haskell type",
            "`Haskell.fromInt`",
        ),
        (
            "constructor",
            "f :: Int -> Int\nf n = case Box n of { _ -> n }",
            "type variable `a` of `Box` is `Int`, which is not a Haskell type",
            "`Haskell.fromInt`",
        ),
        (
            "list of Emet values",
            "f :: List Int -> Int\nf n = case single n of { _ -> 1 }",
            "of `h::single` is `List Int`, which is not a Haskell type",
            "`Haskell.fromList`",
        ),
        (
            "type variable that may be an Emet type",
            "f :: b -> b\nf x = idH x",
            "type variable `a` of `h::idH` is the type variable `b`, which may be an Emet type",
            "use a concrete Haskell type",
        ),
        (
            "elements of an Emet list",
            "f :: List a -> Int\nf xs = case Haskell.fromList xs of { _ -> 1 }",
            "which may be an Emet type",
            "use a concrete Haskell type",
        ),
        (
            "function without a signature",
            "f x = idH x",
            "which may be an Emet type",
            "use a concrete Haskell type",
        ),
        (
            "caller of a wrapper",
            "count :: List a -> hs::Prelude::List a -> Int\ncount _ xs = Haskell.toInt (len xs)\n\nf :: hs::Prelude::Int -> Int\nf n = count [1] (single n) == 0 ? 1 : 2",
            "",
            "",
        ),
    ] {
        let main = format!("{IMPORTS}\n{body}\n{MAIN_1}");
        if label == "caller of a wrapper" {
            // The two arguments disagree on `a`, so only the mismatch is reported.
            let diags = Project::new(&hs, &main).diagnostics();
            assert!(!diags.is_empty(), "{label}");
            assert!(
                diags.iter().all(|d| d.code().as_str() == "E02101"),
                "{label}: {diags:#?}"
            );
            continue;
        }
        let at = body.lines().last().expect("a line");
        assert_rejected(label, &hs, &main, "E03006", at, message, help);
    }
    for (label, body, message) in [
        (
            "argument of a Haskell type",
            "f :: hs::Prelude::List Int -> Int\nf _ = 1",
            "argument `Int` of `hs::Prelude::List` is not a Haskell type",
        ),
        (
            "argument of an Emet data type",
            "data W a = W (hs::Prelude::List a)\n\nf :: W Int -> Int\nf _ = 1",
            "argument `Int` of `W` is not a Haskell type",
        ),
    ] {
        assert_rejected(
            label,
            &hs,
            &format!("{IMPORTS}\n{body}\n{MAIN_1}"),
            "E03006",
            "f ::",
            message,
            "`hs::Prelude::Int`",
        );
    }
}

/// `error` in Haskell stops the program with the code of a run-time error
/// (`tett23/mimoid ADR 0167`, A3).
#[test]
fn adr0153_i4_haskell_error_exits_with_70() {
    let outputs = Project::new(
        &[(
            "M.hs",
            "module M (stop) where
stop :: Int -> Int
stop n = if n == 0 then error \"stopped at zero\" else n
",
        )],
        "import std::Haskell
import h::{stop}

pub main :: Int
main = Haskell.toInt (stop (Haskell.fromInt 0))
",
    )
    .assert_fails(
        "error",
        &["mimoid: runtime error 9: uncaught exception"],
        &[],
    );
    assert!(!outputs.is_empty());
    for out in outputs {
        assert_eq!(out.status.code(), Some(70), "{out:?}");
    }
}

/// `Rational` is an exact fraction since `tett23/mimoid ADR 0188`.
#[test]
fn adr0153_i4_rational_is_a_ratio_of_integers() {
    assert_runs(
        "Rational",
        &[(
            "M.hs",
            "module M (half, third) where
import Data.Ratio (denominator)
half :: Int -> Rational
half n = fromIntegral n / 2
third :: Rational -> Int
third r = fromInteger (denominator (r / 3))
",
        )],
        "import std::Haskell
import h::{half, third}

one :: hs::Prelude::Rational
one = half (Haskell.fromInt 1)

same :: hs::Prelude::Ratio hs::Prelude::Integer
same = one

pub main :: Int
main = Haskell.toInt (third same)
",
        "6",
    );
}

#[test]
fn adr0153_i8_exported_emet_functions_use_haskell_types() {
    const CALLS: &str = "module M (quadruple) where
import Main (double)
quadruple :: Int -> Int
quadruple n = double (double n)
";
    assert_runs(
        "Haskell calls an Emet function",
        &[("M.hs", CALLS)],
        "import std::Haskell
import h::{quadruple}

pub double :: hs::Prelude::Int -> hs::Prelude::Int
double n = Haskell.fromInt (Haskell.toInt n * 2)

pub main :: Int
main = Haskell.toInt (quadruple (Haskell.fromInt 3))
",
        "12",
    );

    let emet_types = "import h::{quadruple}

pub double :: Int -> Int
double n = n * 2

pub main :: Int
main = 1
";
    let diags = Project::new(&[("M.hs", CALLS)], emet_types).diagnostics();
    let [diag] = diags.as_slice() else {
        panic!("{diags:#?}");
    };
    assert_eq!(diag.code().as_str(), "E03006", "{diag:#?}");
    assert!(
        diag.message()
            .contains("Emet function `Main.double` uses the Emet type `Int`"),
        "{diag:#?}"
    );
    assert_eq!(
        diag.help(),
        Some("write its type with hs::Prelude::Int and convert inside with std::Haskell")
    );
    assert_eq!(diag.span().line, 2, "{diag:#?}");

    Project::new(
        &[(
            "M.hs",
            "module M (quadruple) where\nquadruple :: Int -> Int\nquadruple n = n * 4\n",
        )],
        emet_types,
    )
    .assert_checks("not imported");
}

#[test]
fn adr0153_i9_conversions_evaluate_only_what_they_need() {
    let hs = [(
        "M.hs",
        "module M (from, half, holes, P(..), konst, boom, sumP) where
from :: Int -> [Int]
from n = n : from (n + 1)
half :: Int -> (Int, Int)
half n = (n, error \"boom\")
holes :: Int -> [Int]
holes n = [error \"boom\", n]
data P = P Int Int
sumP :: P -> Int
sumP (P a _) = a
konst :: Int -> Int -> Int
konst x _ = x
boom :: Int -> Int
boom _ = error \"boom\"
",
    )];
    assert_runs(
        "number of the first failed check",
        &hs,
        "import std::Haskell
import std::List
import h::{from, half, holes, P, konst, boom, sumP}

i :: Int -> hs::Prelude::Int
i n = Haskell.fromInt n

takeSum :: Int -> hs::Prelude::List hs::Prelude::Int -> Int
takeSum n xs = n == 0 ? 0 : (case Haskell.uncons xs of {
  Nothing -> 0;
  Just p -> case p of { (h, t) -> Haskell.toInt h + takeSum (n - 1) t }
})

c1 :: Bool
c1 = takeSum 3 (from (i 1)) == 6

c2 :: Bool
c2 = (case Haskell.toPair (half (i 1)) of { (a, _) -> Haskell.toInt a }) == 1

c3 :: Bool
c3 = List.length (Haskell.toList (holes (i 1))) == 2

c4 :: Bool
c4 = (case P (i 1) (boom (i 0)) of { P a _ -> Haskell.toInt a }) == 1

c5 :: Bool
c5 = Haskell.toInt (sumP (P (i 3) (boom (i 0)))) == 3

c6 :: Bool
c6 = Haskell.toInt (konst (i 7) (Haskell.fromInt (Haskell.toInt (boom (i 0))))) == 7

pub main :: Int
main = c1 ? (c2 ? (c3 ? (c4 ? (c5 ? (c6 ? 0 : 6) : 5) : 4) : 3) : 2) : 1
",
        "0",
    );
}

#[test]
fn adr0153_a4_documented_wrappers_run() {
    assert_runs(
        "integers",
        &[("Area.hs", AREA_HS)],
        &format!("{RECT_AREA}\npub main :: Int\nmain = rectArea 6 7\n"),
        "42",
    );
    assert_runs(
        "lists",
        &[("SortInts.hs", SORT_HS)],
        &format!("{SORTED}{DIGITS}\npub main :: Int\nmain = digits 0 (sorted [3, 1, 2])\n"),
        "123",
    );
    assert_runs(
        "strings",
        &[("Shout.hs", SHOUT_HS)],
        "import std::Haskell
import h::{shout}

pub shoutText :: String -> String
shoutText s = Haskell.toString (shout (Haskell.fromString s))

pub main :: String
main = shoutText \"abc\"
",
        "ABC!",
    );
}

/// `Char` of Emet is a Unicode scalar value, so the conversions stop on any other number.
#[test]
fn adr0153_i9_invalid_characters_stop_the_conversion() {
    let hs = [(
        "M.hs",
        "module M (at, str, konst, code, text) where
import Data.Char (chr, ord)
import qualified Data.Text as T
at :: Int -> Char
at n = case n of
  0 -> '\\0'
  1 -> '\\xD7FF'
  2 -> '\\xE000'
  3 -> '\\x10FFFF'
  4 -> chr 0xD800
  5 -> chr 0xDFFF
  6 -> chr (-1)
  _ -> chr 0x110000
str :: Int -> String
str n = case n of
  0 -> ['a', chr 0xD800, 'b']
  1 -> ['a', chr (-1)]
  2 -> ['a', chr 0x110000]
  _ -> \"a\\xD7FF\\xE000\\x10FFFF\"
text :: Int -> T.Text
text n = T.pack (str n)
konst :: Int -> Char -> Int
konst n _ = n
code :: Char -> Int
code = ord
",
    )];
    const IMPORTS: &str = "import std::Haskell\nimport h::{at, str, konst, code, text}\n";
    const MESSAGE: &str = "character is not a Unicode scalar value";
    assert_runs(
        "scalar values",
        &hs,
        &format!(
            "{IMPORTS}
nth :: Int -> Int
nth n = Haskell.toInt (code (Haskell.fromChar (Haskell.toChar (at (Haskell.fromInt n)))))

unused :: Int
unused = Haskell.toInt (konst (Haskell.fromInt 7) (Haskell.fromChar (Haskell.toChar (at (Haskell.fromInt 4)))))

pub main :: Int
main = (nth 0 == 0 && nth 1 == 55295 && nth 2 == 57344 && nth 3 == 1114111) ? unused : 0
"
        ),
        "7",
    );
    assert_runs(
        "string",
        &hs,
        &format!(
            "{IMPORTS}\npub main :: String\nmain = Haskell.toString (str (Haskell.fromInt 3))\n"
        ),
        "a\u{D7FF}\u{E000}\u{10FFFF}",
    );
    // `Text` of Haskell replaces a surrogate when it is made.
    assert_runs(
        "text",
        &hs,
        &format!(
            "{IMPORTS}import std::Text\n\npub main :: String\nmain = Text.unpack (Haskell.toText (text (Haskell.fromInt 0)))\n"
        ),
        "a\u{FFFD}b",
    );
    // `chr` stops on a number outside of the range before the conversion sees it.
    const RANGE: &str = "uncaught exception";
    for (n, message) in [(4, MESSAGE), (5, MESSAGE), (6, RANGE), (7, RANGE)] {
        assert_fails(
            &format!("toChar (at {n})"),
            &hs,
            &format!(
                "{IMPORTS}\npub main :: Int\nmain = Haskell.toInt (code (Haskell.fromChar (Haskell.toChar (at (Haskell.fromInt {n})))))\n"
            ),
            message,
        );
    }
    for (n, message) in [(0, MESSAGE), (1, RANGE), (2, RANGE)] {
        assert_fails(
            &format!("toString (str {n})"),
            &hs,
            &format!(
                "{IMPORTS}\npub main :: String\nmain = Haskell.toString (str (Haskell.fromInt {n}))\n"
            ),
            message,
        );
    }
}
