//! Emet ADR 0156, stage 1: the instances of the standard classes that a program writes are
//! selected by their types on every backend, and a target without an implementation of a
//! standard method rejects its use.

mod backends;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::collections::BTreeSet;
use std::path::Path;

use emet::compiler::BuildConfig;
use emet::compiler::mcore_ir::emit_mcore_ir_artifacts;
use emet::diagnostic::DiagnosticBag;
use emet::syntax::parse_module;

use backends::{FILE, assert_rows, check_error, render, results, tree_eval};

/// A program that imports `imports`, separated by spaces.
fn program(imports: &str, decls: &str, main: &str) -> String {
    let imports: String = imports
        .split_whitespace()
        .map(|module| format!("import std::{module}\n"))
        .collect();
    format!("{imports}\n{decls}\npub main :: Int\nmain = {main}\n")
}

/// A type without a parameter, and `Int` constants: a literal has the type `Nat`.
const T: &str = "\
data T = T Int deriving (Eq, Ord)

un :: T -> Int
un (T x) = x

";

const NUM: &str = "\
instance Num T where {
  abs (T x) = T (x + 100)
  negate t = t
  signum t = t
}

";

const REAL: &str = "\
instance Real T where {
  toRational (T x) = x
}

";

const ENUM: &str = "\
instance Enum T where {
  toEnum n = T n
  fromEnum (T x) = x
}

";

const FRACTIONAL: &str = "\
instance Fractional T where {
  recip (T x) = T (x + 400)
  fromRational _ = T 0
}

";

const MONOID: &str = "\
instance Semigroup T where {
  append (T a) (T b) = T (10 * a + b)
}

instance Monoid T where {
  mempty = T 5
}

";

const ID: &str = "\
data Id a = Id a

unId :: Id Int -> Int
unId (Id x) = x

one :: Int
one = 1

two :: Int
two = 2

three :: Int
three = 3

inc :: Int -> Int
inc x = x + 1

instance Functor Id where {
  fmap f (Id x) = Id (f x)
}

";

const MONAD: &str = "\
instance Applicative Id where {
  pure x = Id x
  ap (Id f) (Id x) = Id (f x)
}

instance Monad Id where {
  bind (Id x) f = f x
}

";

/// Without `empty`: no value has every type.
const ALTERNATIVE: &str = "\
instance Alternative Id where {
  alt _ y = y
}

";

/// Functions as a category.
const FN: &str = "\
data Fn a b = Fn (a -> b)

run :: Fn a b -> a -> b
run (Fn f) x = f x

one :: Int
one = 1

two :: Int
two = 2

inc :: Int -> Int
inc x = x + 1

twice :: Int -> Int
twice x = 2 * x

instance Semigroupoid Fn where {
  comp (Fn g) (Fn f) = Fn (\\x -> g (f x))
}

instance Category Fn where {
  cid = Fn (\\x -> x)
}

instance Arrow Fn where {
  arr f = Fn f
  firstA (Fn f) = Fn (\\p -> onFirst f p)
  secondA (Fn f) = Fn (\\p -> onSecond f p)
}

onFirst :: (a -> b) -> (a, c) -> (b, c)
onFirst f (x, y) = (f x, y)

onSecond :: (a -> b) -> (c, a) -> (c, b)
onSecond f (x, y) = (x, f y)

";

const ARROW: &str = "Semigroupoid Category Arrow";

const FOLD: &str = "\
data Two a = Two a a

one :: Int
one = 1

two :: Int
two = 2

zero :: Int
zero = 0

instance Foldable Two where {
  foldr f z (Two x y) = f x (f y z)
}

";

#[test]
fn adr0156_i1_i2_written_instances_of_values() {
    let show = "instance Show T where {\n  show _ = \"T!\"\n}\n\n";
    let of = |parts: &[&str]| format!("{T}{}", parts.concat());
    assert_rows(&[
        (
            "show",
            program("Show", &of(&[show]), "show (T 1) == \"T!\" ? 1 : 0"),
            1,
        ),
        (
            "show_in_function",
            program(
                "Show",
                &of(&[show, "text :: Show a => a -> String\ntext x = show x\n\n"]),
                "text (T 1) == \"T!\" ? 1 : 0",
            ),
            1,
        ),
        (
            "read",
            program(
                "Read",
                &of(&[
                    "instance Read T where {\n  read _ = Just (T 7)\n}\n\n",
                    "get :: Maybe T -> Int\nget (Just t) = un t\nget Nothing = 0\n\n",
                ]),
                "get (read \"x\")",
            ),
            7,
        ),
        (
            "enum",
            program(
                "Enum",
                &of(&["instance Enum T where {\n  toEnum n = T n\n  fromEnum _ = 2\n}\n\n"]),
                "fromEnum (T 7)",
            ),
            2,
        ),
        (
            "bounded",
            program(
                "Bounded",
                &of(&["instance Bounded T where {\n  minBound = T 1\n  maxBound = T 9\n}\n\n"]),
                "un maxBound",
            ),
            9,
        ),
        ("num", program("Num", &of(&[NUM]), "un (abs (T 1))"), 101),
        (
            "real",
            program(
                "Num Real",
                &of(&[NUM, REAL, "seven :: Rat -> Int\nseven _ = 1\n\n"]),
                "seven (toRational (T 7))",
            ),
            1,
        ),
        (
            "integral",
            program(
                "Num Real Enum Integral",
                &of(&[
                    NUM,
                    REAL,
                    ENUM,
                    "instance Integral T where {\n  div (T a) (T b) = T (a + b + 40)\n}\n\n",
                ]),
                "un (div (T 1) (T 2))",
            ),
            43,
        ),
        (
            "fractional",
            program(
                "Num Fractional",
                &of(&[NUM, FRACTIONAL]),
                "un (recip (T 1))",
            ),
            401,
        ),
        (
            "real_frac",
            program(
                "Num Real Fractional RealFrac",
                &of(&[
                    NUM,
                    REAL,
                    FRACTIONAL,
                    "instance RealFrac T where {\n  round (T x) = x + 60\n}\n\n",
                ]),
                "round (T 2)",
            ),
            62,
        ),
        (
            "append",
            program(
                "Semigroup Monoid",
                &of(&[MONOID]),
                "un (append (T 1) (T 2))",
            ),
            12,
        ),
        (
            "append_in_function",
            program(
                "Semigroup Monoid",
                &of(&[
                    MONOID,
                    "both :: Semigroup a => a -> a -> a\nboth x y = append x y\n\n",
                ]),
                "un (both (T 1) (T 2))",
            ),
            12,
        ),
        (
            "mempty",
            program("Semigroup Monoid", &of(&[MONOID]), "un mempty"),
            5,
        ),
        (
            "index",
            program(
                "Ix",
                &of(&["instance Ix T where {\n  index (T a, T b) (T c) = a + b + c - 1\n}\n\n"]),
                "index (T 1, T 2) (T 3)",
            ),
            5,
        ),
    ]);
}

/// Only the evaluator compares rational numbers.
#[test]
fn adr0156_i1_real_gives_the_written_value() {
    let decls = format!("{T}{NUM}{REAL}");
    let src = program("Num Real", &decls, "toRational (T 7) == 7 ? 1 : 0");
    assert_eq!(tree_eval(&src), Ok(1));
}

#[test]
fn adr0156_i1_i2_written_instances_of_containers() {
    let monad = "Functor Applicative Monad";
    let of = |parts: &[&str]| format!("{ID}{}", parts.concat());
    assert_rows(&[
        (
            "fmap",
            program("Functor", &of(&[]), "unId (fmap inc (Id one)) + 4"),
            6,
        ),
        (
            "fmap_in_function",
            program(
                "Functor",
                &of(&["up :: Functor f => f Int -> f Int\nup x = fmap inc x\n\n"]),
                "unId (up (Id one)) + 4",
            ),
            6,
        ),
        (
            "ap",
            program(monad, &of(&[MONAD]), "unId (ap (Id inc) (Id two))"),
            3,
        ),
        (
            "pure",
            program(monad, &of(&[MONAD]), "unId (pure three)"),
            3,
        ),
        (
            "bind",
            program(
                monad,
                &of(&[MONAD]),
                "unId (bind (Id two) (\\x -> Id (x + 4)))",
            ),
            6,
        ),
        (
            "fail",
            program(
                &format!("{monad} MonadFail"),
                "data E a = Bad | Good a\n\n\
                 code :: E Int -> Int\ncode Bad = 3\ncode (Good x) = x\n\n\
                 instance Functor E where {\n  fmap _ Bad = Bad\n  fmap f (Good x) = Good (f x)\n}\n\n\
                 instance Applicative E where {\n  pure x = Good x\n}\n\n\
                 instance Monad E where {\n  bind Bad _ = Bad\n  bind (Good x) f = f x\n}\n\n\
                 instance MonadFail E where {\n  fail _ = Bad\n}\n",
                "code (fail \"no\")",
            ),
            3,
        ),
        (
            "alt",
            program(
                &format!("{monad} Alternative"),
                &of(&[MONAD, ALTERNATIVE]),
                "unId (alt (Id one) (Id three))",
            ),
            3,
        ),
        (
            "mplus",
            program(
                &format!("{monad} Alternative MonadPlus"),
                &of(&[
                    MONAD,
                    ALTERNATIVE,
                    "instance MonadPlus Id where {\n  mplus _ y = y\n}\n\n",
                ]),
                "unId (mplus (Id one) (Id three))",
            ),
            3,
        ),
        (
            // `U` does not use the function, whose result a strict language cannot tie.
            "mfix",
            program(
                &format!("{monad} MonadFix"),
                "data U a = U Int\n\n\
                 code :: U Int -> Int\ncode (U n) = n\n\n\
                 instance Functor U where {\n  fmap _ (U n) = U n\n}\n\n\
                 instance Applicative U where {\n  pure _ = U 0\n}\n\n\
                 instance Monad U where {\n  bind (U n) _ = U n\n}\n\n\
                 instance MonadFix U where {\n  mfix _ = U 3\n}\n",
                "code (mfix (\\_ -> U 9))",
            ),
            3,
        ),
        (
            "foldr",
            program(
                "Foldable",
                &format!("{ID}instance Foldable Id where {{\n  foldr f z (Id x) = f x z\n}}\n"),
                "foldr (\\x acc -> x + acc + 10) two (Id three)",
            ),
            15,
        ),
        (
            "fold_map",
            program(
                "Functor Semigroup Monoid Foldable",
                &format!(
                    "{T}{MONOID}{ID}instance Foldable Id where {{\n  foldMap g (Id x) = g x\n}}\n"
                ),
                "un (foldMap (\\x -> T (x + 4)) (Id three))",
            ),
            7,
        ),
        (
            "traverse",
            program(
                "Functor Applicative Foldable Traversable",
                &format!(
                    "{ID}instance Foldable Id where {{\n  foldr f z (Id x) = f x z\n}}\n\n\
                     instance Traversable Id where {{\n  traverse g (Id x) = fmap Id (g x)\n}}\n\n\
                     data Box a = Box a\n\n\
                     instance Functor Box where {{\n  fmap f (Box x) = Box (f x)\n}}\n\n\
                     instance Applicative Box where {{\n  pure x = Box x\n}}\n\n\
                     get :: Box (Id Int) -> Int\nget (Box (Id x)) = x\n"
                ),
                "get (traverse (\\x -> Box (x + 4)) (Id two))",
            ),
            6,
        ),
        (
            "bimap",
            program(
                "Bifunctor",
                "data P a b = P a b\n\n\
                 instance Bifunctor P where {\n  bimap f g (P x y) = P (f x) (g y)\n}\n\n\
                 one :: Int\none = 1\n\nthree :: Int\nthree = 3\n\n\
                 code :: P Int Int -> Int\ncode (P x y) = 10 * x + y\n",
                "code (bimap (\\x -> x + 1) (\\y -> y + 1) (P one three))",
            ),
            24,
        ),
        (
            "contramap",
            program(
                "Contravariant",
                "data Test a = Test (a -> Int)\n\n\
                 two :: Int\ntwo = 2\n\n\
                 inc :: Int -> Int\ninc x = x + 1\n\n\
                 use :: Test a -> a -> Int\nuse (Test f) x = f x\n\n\
                 instance Contravariant Test where {\n  contramap f (Test g) = Test (\\x -> g (f x))\n}\n",
                "use (contramap inc (Test (\\n -> n))) two",
            ),
            3,
        ),
        (
            "extract",
            program(
                "Functor Comonad",
                &format!(
                    "{ID}data W a = W Int a\n\n\
                     instance Functor W where {{\n  fmap f (W n x) = W n (f x)\n}}\n\n\
                     instance Comonad W where {{\n  extract (W _ x) = x\n}}\n"
                ),
                "extract (W 1 three) + 2",
            ),
            5,
        ),
    ]);
}

#[test]
fn adr0156_i1_i2_written_instances_of_arrows() {
    let of = |instance: &str| format!("{FN}{instance}\n");
    let zero = "instance ArrowZero Fn where {\n  zeroArrow = Fn (\\x -> loop x)\n}\n\n\
                loop :: a -> b\nloop x = loop x\n\n";
    assert_rows(&[
        (
            "dimap",
            program(
                "Profunctor",
                "data Fn a b = Fn (a -> b)\n\n\
                 three :: Int\nthree = 3\n\n\
                 inc :: Int -> Int\ninc x = x + 1\n\n\
                 twice :: Int -> Int\ntwice x = 2 * x\n\n\
                 run :: Fn a b -> a -> b\nrun (Fn f) x = f x\n\n\
                 instance Profunctor Fn where {\n  dimap f g (Fn h) = Fn (\\x -> g (h (f x)))\n}\n",
                "run (dimap inc twice (Fn (\\z -> z))) three",
            ),
            8,
        ),
        (
            "comp",
            program(ARROW, &of(""), "run (comp (Fn twice) (Fn inc)) one"),
            4,
        ),
        ("cid", program(ARROW, &of(""), "run cid one"), 1),
        ("arr", program(ARROW, &of(""), "run (arr inc) one"), 2),
        (
            "zero_and_plus",
            program(
                ARROW,
                &of(&format!(
                    "{zero}instance ArrowPlus Fn where {{\n  plusArrow _ g = g\n}}\n"
                )),
                "run (plusArrow zeroArrow (Fn inc)) two",
            ),
            3,
        ),
        (
            "choice",
            program(
                ARROW,
                &of(
                    "instance ArrowChoice Fn where {\n  fanin (Fn f) (Fn g) = Fn (\\e -> choose f g e)\n}\n\n\
                     choose :: (a -> c) -> (b -> c) -> Either a b -> c\n\
                     choose f _ (Left x) = f x\nchoose _ g (Right y) = g y\n\n\
                     right :: Either Int Int\nright = Right two\n",
                ),
                "run (fanin (Fn inc) (Fn twice)) right",
            ),
            4,
        ),
        (
            "apply",
            program(
                ARROW,
                &of(
                    "instance ArrowApply Fn where {\n  appA = Fn (\\p -> applyPair p)\n}\n\n\
                     applyPair :: (Fn a b, a) -> b\napplyPair (f, x) = run f x\n",
                ),
                "run appA (Fn inc, two)",
            ),
            3,
        ),
        (
            "loop",
            program(
                ARROW,
                "data Tag a b = Tag Int\n\n\
                 code :: Tag Int Int -> Int\ncode (Tag n) = n\n\n\
                 step :: Tag (Int, Int) (Int, Int)\nstep = Tag 2\n\n\
                 instance Semigroupoid Tag where {\n  comp (Tag m) (Tag n) = Tag (m + n)\n}\n\n\
                 instance Category Tag where {\n  cid = Tag 0\n}\n\n\
                 instance Arrow Tag where {\n  arr _ = Tag 0\n}\n\n\
                 instance ArrowLoop Tag where {\n  loopA (Tag n) = Tag (n + 1)\n}\n",
                "code (loopA step)",
            ),
            3,
        ),
    ]);
}

#[test]
fn adr0156_i2_defaults_and_library_functions() {
    let monoid = "Semigroup Monoid";
    assert_rows(&[
        (
            "mconcat",
            program(monoid, &format!("{T}{MONOID}"), "un (mconcat [T 1, T 2])"),
            35,
        ),
        (
            "map_const",
            program("Functor", ID, "unId (mapConst three (Id one))"),
            3,
        ),
        (
            "succ",
            program("Enum", &format!("{T}{ENUM}"), "un (succ (T 4))"),
            5,
        ),
        (
            "pred",
            program("Enum", &format!("{T}{ENUM}"), "un (pred (T 4))"),
            3,
        ),
        (
            "replace",
            program("Functor", ID, "unId (replace three (Id one))"),
            3,
        ),
        (
            "fold_left",
            program(
                "Foldable",
                FOLD,
                "foldl' (\\acc x -> 10 * acc + x) zero (Two one two)",
            ),
            12,
        ),
        (
            "fold_map",
            program(
                "Semigroup Monoid Foldable",
                &format!("{T}{MONOID}{FOLD}"),
                "un (foldMap T (Two one two))",
            ),
            35,
        ),
    ]);
}

/// The instances of the program for the elements and the results of the builtin types.
#[test]
fn adr0156_i2_elements() {
    let monoid = "Semigroup Monoid";
    let get = "get :: Maybe T -> Int\nget (Just t) = un t\nget Nothing = 0\n\n";
    let both = "both :: (T, T) -> Int\nboth (a, b) = 100 * un a + un b\n\n";
    assert_rows(&[
        (
            "maybe",
            program(
                monoid,
                &format!("{T}{MONOID}{get}"),
                "get (append (Just (T 1)) (Just (T 2)))",
            ),
            12,
        ),
        (
            "pair",
            program(
                monoid,
                &format!("{T}{MONOID}{both}"),
                "both (append (T 1, T 2) (T 3, T 4))",
            ),
            1324,
        ),
        (
            "pair_mempty",
            program(monoid, &format!("{T}{MONOID}{both}"), "both mempty"),
            505,
        ),
        (
            "pair_bound",
            program(
                "Bounded",
                &format!(
                    "{T}{both}instance Bounded T where {{\n  minBound = T 1\n  maxBound = T 9\n}}\n"
                ),
                "both maxBound",
            ),
            909,
        ),
        (
            "list_fold_map",
            program(
                "Semigroup Monoid Foldable",
                &format!("{T}{MONOID}ints :: List Int\nints = [1, 2]\n"),
                "un (foldMap T ints)",
            ),
            35,
        ),
        (
            "list_traverse",
            program(
                "Functor Applicative Monad Foldable Traversable",
                &format!(
                    "{ID}{MONAD}ints :: List Int\nints = [1, 2, 3]\n\n\
                     total :: Id (List Int) -> Int\ntotal (Id xs) = List.foldl' plus 0 xs\n\n\
                     plus :: Int -> Int -> Int\nplus x y = x + y\n"
                ),
                "total (traverse (\\x -> Id (x + 1)) ints)",
            ),
            9,
        ),
    ]);
}

/// The functions of the standard library with a body that uses the methods of a class.
#[test]
fn adr0156_i2_functions_with_written_instances() {
    let monad = "Functor Applicative Monad Foldable Traversable";
    let decls = format!(
        "{ID}{MONAD}ints :: List Int\nints = [1, 2, 3]\n\n\
         big :: Int -> Id Bool\nbig x = Id (x > 1)\n\n\
         up :: Int -> Id Int\nup x = Id (x + 1)\n\n\
         add :: Int -> Int -> Id Int\nadd x y = Id (10 * x + y)\n\n\
         digits :: Id (List Int) -> Int\ndigits (Id xs) = List.foldl' next 0 xs\n\n\
         next :: Int -> Int -> Int\nnext a x = 10 * a + x\n\n\
         unit :: Id Unit -> Int\nunit (Id ()) = 7\n"
    );
    let row = |name, main, want| (name, program(monad, &decls, main), want);
    assert_rows(&[
        row("when", "unit (when True (Id ()))", 7),
        row("unless", "unit (unless True (Id ()))", 7),
        row("join", "unId (join (Id (Id three)))", 3),
        row("bind_flip", "unId (bindFlip up (Id two))", 3),
        row("kleisli", "unId (kleisli up up one)", 3),
        row("filter_m", "digits (filterM big ints)", 23),
        row("fold_m", "unId (foldM add 0 ints)", 123),
        row("replicate_m", "digits (replicateM two (Id one))", 11),
        row("for_m", "digits (forM ints up)", 234),
        row("map_m", "digits (mapM up ints)", 234),
        row("for", "digits (Traversable.for ints up)", 234),
        row("sequence", "digits (sequence [Id one, Id two])", 12),
        row("map_m_", "unit (mapM_ up ints)", 7),
        row("sequence_", "unit (sequence_ [Id one, Id two])", 7),
        row("traverse_", "unit (traverse_ up ints)", 7),
        row("for_", "unit (for_ ints up)", 7),
        row("sequence_a_", "unit (sequenceA_ [Id one, Id two])", 7),
        (
            "map_m_order",
            program(
                "Functor Applicative Monad Foldable",
                "data Log a = Log Int a\n\n\
                 code :: Log Unit -> Int\ncode (Log n _) = n\n\n\
                 note :: Int -> Log Unit\nnote n = Log n ()\n\n\
                 ints :: List Int\nints = [1, 2, 3]\n\n\
                 instance Functor Log where {\n  fmap f (Log n x) = Log n (f x)\n}\n\n\
                 instance Applicative Log where {\n  pure x = Log 0 x\n}\n\n\
                 instance Monad Log where {\n  bind (Log n x) f = more n (f x)\n}\n\n\
                 more :: Int -> Log a -> Log a\nmore n (Log m x) = Log (m == 0 ? n : 10 * n + m) x\n",
                "code (mapM_ note ints)",
            ),
            33,
        ),
        (
            "enum_from_to",
            program(
                "Enum",
                &format!(
                    "{T}{ENUM}digits :: List T -> Int\ndigits ts = List.foldl' next 0 ts\n\n\
                     next :: Int -> T -> Int\nnext a t = 10 * a + un t\n"
                ),
                "10000 * digits (enumFromTo (T 1) (T 3)) + digits (enumFromThenTo (T 7) (T 5) (T 1))",
            ),
            1_237_531,
        ),
        (
            "integral",
            program(
                "Num Real Enum Integral",
                &format!(
                    "{T}{NUM}{REAL}{ENUM}instance Integral T where {{\n  \
                     quot (T a) (T b) = T (a + b)\n  rem (T a) (T b) = T (b - 1)\n  \
                     div (T a) (T b) = T (a + b + 1)\n  mod _ (T b) = T b\n  \
                     toInteger (T a) = a\n}}\n\n\
                     both :: (T, T) -> Int\nboth (a, b) = 100 * un a + un b\n"
                ),
                "1000 * un (gcd (T 5) (T 2)) + both (quotRem (T 3) (T 4)) + both (divMod (T 1) (T 2))",
            ),
            102_105,
        ),
        (
            "real_to_frac",
            program(
                "Num Real Fractional",
                &format!("{T}{NUM}{REAL}{FRACTIONAL}"),
                "un (realToFrac (T 3)) + 6",
            ),
            6,
        ),
    ]);
}

/// The functions that had a body before, with written instances.
#[test]
fn adr0156_i2_other_library_functions() {
    let decls = format!(
        "{T}\
data O a = None | Some a

data C a = C Int

val :: O Int -> Int
val None = 0
val (Some x) = x

kind :: O a -> Int
kind None = 1
kind (Some _) = 2

inner :: O (Maybe Int) -> Int
inner (Some (Just x)) = 10 + x
inner (Some Nothing) = 1
inner None = 0

count :: C Int -> Int
count (C n) = n

none :: O Void
none = None

number :: Int -> C Int
number n = C n

five :: Int
five = 5

yes :: O Unit
yes = guard True

no :: O Unit
no = guard False

instance Functor O where {{
  fmap _ None = None
  fmap f (Some x) = Some (f x)
}}

instance Applicative O where {{
  pure x = Some x
  ap (Some f) (Some x) = Some (f x)
  ap _ _ = None
}}

instance Monad O where {{
  bind None _ = None
  bind (Some x) f = f x
}}

instance Alternative O where {{
  empty = None
  alt None y = y
  alt x _ = x
}}

instance MonadPlus O where {{
  mzero = None
  mplus x y = alt x y
}}

instance Functor C where {{
  fmap _ (C n) = C (n + 1)
}}

instance Contravariant C where {{
  contramap _ (C n) = C (10 * n)
}}

instance Read T where {{
  read _ = Just (T 7)
}}
"
    );
    let imports =
        "Functor Applicative Monad Alternative MonadPlus Foldable Contravariant Void Read";
    let row = |name, main, want| (name, program(imports, &decls, main), want);
    assert_rows(&[
        row("guard", "10 * kind yes + kind no", 21),
        row(
            "optional",
            "10 * inner (optional (Some five)) + inner (optional None)",
            151,
        ),
        row("asum", "val (asum [None, Some five, Some 1])", 5),
        row("msum", "val (msum [None, Some five, Some 1])", 5),
        row("void", "kind (void (Some five))", 2),
        row("vacuous", "kind (vacuous none)", 1),
        row("phantom", "count (phantom (number five))", 60),
        row("read_maybe", "Maybe.maybe five un (readMaybe \"x\")", 7),
    ]);
}

/// Each function of the standard library with a constraint of these classes and a body has a
/// test in this file.
#[test]
fn adr0156_i2_every_library_function_is_tested() {
    let tests = include_str!("adr0156.rs");
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '\'';
    let words: BTreeSet<&str> = tests.split(|c| !is_name(c)).collect();
    let mut functions = 0;
    let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("stdlib");
    for entry in std::fs::read_dir(library).expect("the standard library") {
        let path = entry.expect("an entry").path();
        // The comparisons of `Test` follow ADR 0152 and have no body.
        if path.extension().is_none_or(|ext| ext != "emet") || path.ends_with("Test.emet") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("a module");
        for line in source.lines() {
            let Some((name, ty)) = line.strip_prefix("pub ").and_then(|l| l.split_once(" :: "))
            else {
                continue;
            };
            let Some((context, _)) = ty.split_once("=>") else {
                continue;
            };
            let mut classes = context.split(['(', ')', ',', ' ']).filter(|word| {
                word.starts_with(char::is_uppercase) && !matches!(*word, "Eq" | "Ord")
            });
            if classes.next().is_none() {
                continue;
            }
            functions += 1;
            assert!(
                words.contains(name),
                "no test uses `{name}` of {}",
                path.display()
            );
            let body = if name == "for" { "forBody" } else { name };
            assert!(
                source.lines().any(|line| {
                    line.strip_prefix(body)
                        .is_some_and(|rest| rest.starts_with(' ') && !rest.starts_with(" ::"))
                }),
                "`{name}` of {} has no body",
                path.display()
            );
        }
    }
    assert!(functions > 45, "{functions} functions");
}

/// The functions of arrays use the methods of `Ix` that the program writes. Its order is the
/// reverse of the usual one. Only the evaluator has arrays.
#[test]
fn adr0156_i2_arrays_with_a_written_index() {
    let decls = "\
data I = I Int deriving (Eq, Ord)

instance Ix I where {
  range (I a, I b) = List.map (\\n -> I (b - n)) (Enum.enumFromTo (b - b) (b - a))
  index (_, I b) (I i) = b - i
  inRange (I a, I b) (I i) = i >= a && i <= b
}

one :: Int
one = 1

un :: I -> Int
un (I n) = n

bounds :: (I, I)
bounds = (I 1, I 3)

digits :: List Int -> Int
digits xs = List.foldl' (\\acc x -> 10 * acc + x) (int 0) xs

int :: Int -> Int
int n = n

elems :: Maybe (Array I Int) -> Int
elems a = Maybe.maybe (int 0 - one) (\\a -> digits (Array.elems a)) a

abc :: Maybe (Array I Int)
abc = Array.listArray bounds [int 7, int 8, int 9]

at :: Int -> Int
at n = Maybe.maybe (int 0 - one) (\\a -> Maybe.maybe (int 0 - one) int (Array.at a (I n))) abc

mut :: Unit -> <Mut> Int
mut _ = case Mut.newMutArray bounds (int 5) of {
  a -> case (Mut.writeMutArray a (I 3) (int 6), Mut.writeMutArray a (I 4) (int 7)) of {
    (yes, no) -> case (Mut.readMutArray a (I 3), Mut.readMutArray a (I 4)) of {
      (x, y) -> 1000 * (yes && not no ? one : 0) + 100 * Maybe.maybe (int 0) int x + Maybe.maybe one int y
    }
  }
}

st :: forall s. Unit -> <ST s> Int
st _ = case ST.newSTArray bounds (int 5) of {
  a -> case (ST.writeSTArray a (I 1) (int 6), ST.readSTArray a (I 1)) of {
    (_, x) -> 10 * Maybe.maybe (int 0) int x + digits (Array.elems (ST.freeze a))
  }
}
";
    for (name, main, want) in [
        ("list_array", "elems abc", 789),
        (
            "list_array_short",
            "elems (Array.listArray bounds [int 7, int 8])",
            -1,
        ),
        (
            "array",
            "elems (Array.array bounds [(I 1, int 7), (I 2, int 8), (I 3, int 9)])",
            987,
        ),
        (
            "array_outside",
            "elems (Array.array bounds [(I 1, int 7), (I 2, int 8), (I 4, int 9)])",
            -1,
        ),
        ("at", "100 * at 1 + 10 * at 3 + at 4", 969),
        (
            "indices",
            "Maybe.maybe (int 0) (\\a -> digits (List.map un (Array.indices a))) abc",
            321,
        ),
        (
            "assocs",
            "Maybe.maybe (int 0) (\\a -> digits (List.map (\\(i, e) -> un i * e) (Array.assocs a))) abc",
            2269,
        ),
        (
            "accum",
            "elems (Array.accumArray (\\e a -> e + a) one bounds [(I 1, int 2), (I 1, int 3), (I 3, int 4)])",
            516,
        ),
        (
            "ixmap",
            "Maybe.maybe (int 0) (\\a -> Maybe.maybe (int 0) (\\b -> digits (Array.elems b)) (Array.ixmap (int 0, int 1) (\\n -> I (n + 1)) a)) abc",
            98,
        ),
        ("mut", "Mut.runMut mut", 1601),
        ("st", "ST.runST st", 616),
    ] {
        let src = program("Enum Ix Array Mut ST", decls, main);
        assert_rejected(name, &src, want, Err("E02102"), "");
    }
}

/// `runWriter` and the like join the values with the methods of the program. Only the
/// evaluator has them.
#[test]
fn adr0156_i2_writer_with_a_written_monoid() {
    let decls = format!(
        "{T}{MONOID}\
steps :: Unit -> <Writer T> Int
steps _ = case (perform tell (T 1), perform tell (T 2), perform tell (T 3)) of {{
  _ -> 7
}}

silent :: Unit -> <Writer T> Int
silent _ = 7

inner :: Unit -> <Writer T> (Int, T)
inner _ = case (perform tell (T 4), Effect.listen steps) of {{
  (_, found) -> found
}}

pair :: (Int, T) -> Int
pair (x, t) = 1000 * x + un t

nested :: ((Int, T), T) -> Int
nested (found, t) = 10000 * pair found + un t
"
    );
    for (name, main, want) in [
        ("run", "pair (Effect.runWriter steps)", 7123),
        ("run_silent", "pair (Effect.runWriter silent)", 7005),
        ("exec", "un (Effect.execWriter steps)", 123),
        ("exec_silent", "un (Effect.execWriter silent)", 5),
        ("listen", "nested (Effect.runWriter inner)", 71_234_123),
    ] {
        let src = program("Semigroup Monoid Effect", &decls, main);
        assert_eq!(tree_eval(&src), Ok(want), "{name}");
    }
}

/// The elements of the containers of the standard library go through a written `Monoid` and a
/// written `Applicative`. Only the evaluator has these containers.
#[test]
fn adr0156_i2_containers() {
    let decls = format!(
        "{T}{MONOID}{ID}{MONAD}\
three_pairs :: List (Int, Int)
three_pairs = [(three, one), (one, two), (two, three)]

map :: Map Int Int
map = Map.fromList three_pairs

ints :: IntMap Int
ints = IntMap.fromList three_pairs

digits :: List Int -> Int
digits xs = List.foldl' (\\acc x -> 10 * acc + x) (one - one) xs

up :: Int -> Id Int
up x = Id (x + 1)

got :: Id a -> a
got (Id x) = x
"
    );
    for (name, main, want) in [
        // The elements in the order of the keys are 2, 3, 1, and `mempty` is 5.
        ("map_fold", "un (foldMap (\\x -> T x) map)", 65),
        (
            "map_traverse",
            "digits (Map.elems (got (traverse up map))) * 1000 + digits (Map.keys (got (traverse up map)))",
            342_123,
        ),
        (
            "map_sequence",
            "digits (Map.elems (got (sequenceA (Map.map up map))))",
            342,
        ),
        (
            "set_fold",
            "un (foldMap (\\x -> T x) (Set.fromList [three, one]))",
            45,
        ),
        ("int_map_fold", "un (foldMap (\\x -> T x) ints)", 65),
        (
            "int_map_traverse",
            "digits (List.map (\\(i, x) -> 10 * i + x) (IntMap.toList (got (traverse up ints))))",
            1572,
        ),
        (
            "seq_fold",
            "un (foldMap (\\x -> T x) (Sequence.fromList [two, one]))",
            35,
        ),
        (
            "seq_traverse",
            "digits (Sequence.toList (got (traverse up (Sequence.fromList [two, one]))))",
            32,
        ),
        (
            "dense_traverse",
            "digits (Array.denseToList (got (traverse up (Array.denseFromList [two, one]))))",
            32,
        ),
        (
            "array_traverse",
            "Maybe.maybe one (\\a -> digits (Array.elems (got (traverse up a)))) (Array.listArray (one, two) [two, one])",
            32,
        ),
        (
            "array_fold",
            "Maybe.maybe one (\\a -> un (foldMap (\\x -> T x) a)) (Array.listArray (one, two) [two, one])",
            35,
        ),
    ] {
        let imports = "Semigroup Monoid Functor Applicative Monad Foldable Traversable Array Map \
                       Set IntMap Sequence";
        let src = program(imports, &decls, main);
        assert_eq!(tree_eval(&src), Ok(want), "{name}");
    }
}

/// The arrows of a written monad call its `bind` and `pure`.
#[test]
fn adr0156_i2_arrows_of_a_written_monad() {
    let decls = format!(
        "{ID}\
instance Applicative Id where {{
  pure x = Id x
  ap (Id f) (Id x) = Id (f x)
}}

instance Monad Id where {{
  bind (Id x) f = f x
}}

up :: Kleisli Id Int Int
up = Kleisli (\\x -> Id (x + one))

twice :: Kleisli Id Int Int
twice = Kleisli (\\x -> Id (two * x))

run :: Kleisli Id Int Int -> Int -> Int
run (Kleisli f) x = unId (f x)

pair :: Kleisli Id a (Int, Int) -> a -> Int
pair (Kleisli f) x = case f x of {{ Id (a, b) -> 10 * a + b }}

side :: Kleisli Id a (Either Int Int) -> a -> Int
side (Kleisli f) x = case f x of {{
  Id (Left a) -> 10 + a
  Id (Right b) -> 20 + b
}}

use :: Kleisli Id (Kleisli Id Int Int, Int) Int
use = appA

left :: Int -> Either Int Int
left x = Left x

right :: Int -> Either Int Int
right x = Right x
"
    );
    for (name, main, want) in [
        ("comp", "run (comp twice up) three", 8),
        ("cid", "run (comp cid up) three", 4),
        ("arr", "run (comp (arr inc) twice) three", 7),
        ("first", "pair (firstA up) (one, one)", 21),
        ("second", "pair (secondA up) (one, one)", 12),
        ("split", "pair (splitA up twice) (one, one)", 22),
        ("fanout", "pair (fanout up twice) three", 46),
        ("left", "side (leftA up) (left one)", 12),
        ("left_other", "side (leftA up) (right one)", 21),
        ("right", "side (rightA up) (right one)", 22),
        ("choice", "side (splitChoice up twice) (right three)", 26),
        (
            "fanin",
            "case fanin up twice of { Kleisli f -> unId (f (right three)) }",
            6,
        ),
        (
            "apply",
            "case use of { Kleisli f -> unId (f (up, three)) }",
            4,
        ),
    ] {
        let src = program(
            "Functor Applicative Monad Semigroupoid Category Arrow",
            &decls,
            main,
        );
        assert_rows(&[(name, src, want)]);
    }
}

/// `subtract` and `lcm` calculate with the operators, which are not methods.
#[test]
fn adr0156_i4_operators_of_written_numbers_are_rejected() {
    let decls = "\
one :: Int
one = 1

four :: Int
four = 4

six :: Int
six = 6

both :: Num a => a -> a -> a
both x y = Num.subtract x (Num.subtract x y)
";
    assert_rows(&[
        (
            "subtract",
            program("Num", decls, "Num.subtract one four"),
            3,
        ),
        (
            "in_function",
            program("Num", decls, "both four six + 10"),
            8,
        ),
    ]);
    let src = program(
        "Integral",
        decls,
        "100 * lcm four six + 10 * lcm four (one - one) + lcm (one - six) four",
    );
    assert_rejected("lcm", &src, 1220, Err("E02102"), "");
    let src = program(
        "Num",
        &format!("{T}{NUM}less :: Num a => a -> a -> a\nless x y = Num.subtract x y\n"),
        "un (less (T 1) (T 3))",
    );
    for (backend, res) in results("subtract_written", &src) {
        let message = res.expect_err(backend);
        assert!(message.contains("E02114"), "{backend}: {message}");
        assert!(
            message.contains("`subtract` uses the operator `-`, which does not work on `T`"),
            "{backend}: {message}"
        );
    }
}

/// `deriving (Functor, Foldable, Traversable)` follows the types of the fields.
#[test]
fn adr0156_i5_deriving() {
    let all = "Functor Applicative Monad Foldable Traversable";
    let decls = "\
data W a = W a a deriving (Functor, Foldable, Traversable)

data P a = P a Int deriving (Functor, Foldable, Traversable)

data L a = N | C a (L a) deriving (Functor, Foldable, Traversable)

data R a = R (List a) deriving (Functor, Foldable, Traversable)

data Q f a = Q (f a) deriving (Functor)

data U a = U (a, Maybe a) Bool deriving (Functor, Foldable, Traversable)

data Z a = Z { size :: Int, value :: a } deriving (Functor, Foldable)

one :: Int
one = 1

two :: Int
two = 2

inc :: Int -> Int
inc x = x + 1

plus :: Int -> Int -> Int
plus x y = x + y

digit :: Int -> Int -> Int
digit x y = x + 10 * y

up :: Int -> Maybe Int
up x = Just (x + 1)

small :: Int -> Maybe Int
small x = x < 2 ? Just x : Nothing

w :: W Int -> Int
w (W x y) = 10 * x + y

p :: P Int -> Int
p (P x y) = 10 * x + y

l :: L Int -> Int
l N = 0
l (C x rest) = x + l rest

r :: R Int -> Int
r (R xs) = List.foldl' plus 0 xs

q :: Q Maybe Int -> Int
q (Q (Just x)) = x
q (Q Nothing) = 0

z :: Z Int -> Int
z (Z n x) = 10 * n + x

get :: (a -> Int) -> Maybe a -> Int
get f (Just x) = f x
get _ Nothing = 0

ints :: List Int
ints = [1, 2]
";
    let row = |name, main, want| (name, program(all, decls, main), want);
    assert_rows(&[
        row("fmap_two", "w (fmap inc (W one two))", 23),
        row("fmap_int", "p (fmap inc (P one one))", 21),
        row("fmap_recursive", "l (fmap inc (C one (C two N)))", 5),
        row("fmap_list", "r (fmap inc (R ints))", 5),
        row("fmap_param", "q (fmap inc (Q (Just two)))", 3),
        row("fmap_record", "z (fmap inc (Z one two))", 13),
        row("map_const", "w (mapConst two (W one one))", 22),
        row("replace", "w (replace two (W one one))", 22),
        row("foldr_two", "foldr digit 0 (W one two)", 21),
        row("foldr_int", "foldr plus 0 (P one two)", 1),
        row("foldr_recursive", "foldr plus 0 (C one (C two N))", 3),
        row("foldr_tuple", "foldr digit 0 (U (one, Just two) True)", 21),
        row("fold_left", "foldl' digit 0 (W one two)", 30),
        row("traverse_two", "get w (traverse up (W one two))", 23),
        row("traverse_int", "get p (traverse up (P one one))", 21),
        row(
            "traverse_recursive",
            "get l (traverse up (C one (C two N)))",
            5,
        ),
        row(
            "traverse_fails",
            "get w (traverse small (W one two)) + 4",
            4,
        ),
        row(
            "sequence_a",
            "get w (sequenceA (W (Just one) (Just two)))",
            12,
        ),
    ]);
}

#[test]
fn adr0156_i5_types_without_a_body_are_rejected() {
    for (decl, message) in [
        (
            "data P a = P (a -> Int) deriving (Functor)",
            "cannot derive `Functor` for `P`: `a` appears to the left of `->` in field 1",
        ),
        (
            "data P a = P Int (Int -> a) deriving (Foldable)",
            "cannot derive `Foldable` for `P`: `a` is in the result of a function in field 2",
        ),
        (
            "data P a = P (Either a Int) deriving (Functor)",
            "cannot derive `Functor` for `P`: ",
        ),
    ] {
        let message_of = check_error(&format!("{decl}\n\npub main :: Int\nmain = 1\n"));
        assert!(message_of.contains("E02115"), "{message_of}");
        assert!(message_of.contains(message), "{message_of}");
    }
}

/// The methods of builtin types run on every backend.
#[test]
fn adr0156_i1_builtin_types() {
    let all = "Semigroup Monoid Functor Applicative Monad Foldable Traversable";
    let decls = "\
get :: Maybe Int -> Int
get (Just n) = n
get Nothing = 0

total :: List Int -> Int
total xs = List.foldl' plus 0 xs

plus :: Int -> Int -> Int
plus a x = a + x

ints :: List Int
ints = [1, 2]

inc :: Int -> Int
inc x = x + 1

two :: Int
two = 2

all :: Maybe (List Int) -> Int
all (Just xs) = total xs
all Nothing = 0

five :: Int
five = 5
";
    let row = |name, main, want| (name, program(all, decls, main), want);
    assert_rows(&[
        row("append_string", "append \"a\" \"b\" == \"ab\" ? 1 : 0", 1),
        row("append_list", "total (append ints ints)", 6),
        row(
            "mconcat_string",
            "mconcat [\"a\", \"b\", \"c\"] == \"abc\" ? 1 : 0",
            1,
        ),
        row("fmap_list", "total (fmap inc ints)", 5),
        row("fmap_maybe", "get (fmap inc (Just five))", 6),
        row("ap_maybe", "get (ap (Just inc) (Just five))", 6),
        row(
            "bind_maybe",
            "get (bind (Just five) (\\x -> Just (x + 1)))",
            6,
        ),
        row("foldr_list", "foldr plus 0 ints", 3),
        row(
            "traverse_list",
            "all (traverse (\\x -> Just (x + 1)) ints)",
            5,
        ),
        row("join_maybe", "get (join (Just (Just two)))", 2),
        row("map_m_maybe", "all (mapM (\\x -> Just (x + 1)) ints)", 5),
    ]);
}

#[test]
fn adr0156_i1_method_constraints_reach_the_body() {
    let src = "\
class Size a where {
  size :: a -> Int
}

class Pick f where {
  pick :: Size b => f -> b -> Int
}

instance Size Bool where {
  size _ = 100
}

instance Size Int where {
  size n = n
}

data P = P Int

instance Pick P where {
  pick (P x) y = x + size y
}

two :: Int
two = 2

pub main :: Int
main = 1000 * pick (P 1) True + pick (P 1) two
";
    assert_rows(&[("pick", src.to_owned(), 101_003)]);
}

/// A written `Ord` changes how a builtin joins maps, but not which `append` is called.
#[test]
fn adr0156_i3_written_order_keeps_the_semigroup() {
    let order = "\
newtype K = K Int

instance Eq K where {
  eq (K a) (K b) = a == b
}

instance Ord K where {
  compare (K a) (K b) = compare b a
}

both :: Semigroup a => a -> a -> a
both x y = append x y

";
    assert_rows(&[(
        "append_in_function",
        program(
            "Semigroup Monoid",
            &format!("{T}{MONOID}{order}"),
            "un (both (T 1) (T 2)) == un (append (T 1) (T 2)) ? 1 : 0",
        ),
        1,
    )]);
}

#[test]
fn adr0156_i3_selected_by_type() {
    let boxes = "\
data B a = B a

instance Show (B Int) where {
  show _ = \"int\"
}

instance Show (B Bool) where {
  show _ = \"bool\"
}

one :: Int
one = 1

";
    assert_rows(&[
        (
            "two_heads",
            program(
                "Show",
                boxes,
                "(show (B one) == \"int\" ? 10 : 0) + (show (B True) == \"bool\" ? 1 : 0)",
            ),
            11,
        ),
        (
            "mempty_in_function",
            program(
                "Semigroup Monoid",
                &format!("{T}{MONOID}like :: Monoid a => a -> a\nlike _ = mempty\n"),
                "un (like (T 1))",
            ),
            5,
        ),
        (
            "pure_in_function",
            program(
                "Functor Applicative Monad",
                &format!(
                    "{ID}{MONAD}put :: Applicative f => f Int -> Int -> f Int\nput _ x = pure x\n"
                ),
                "unId (put (Id one) three)",
            ),
            3,
        ),
    ]);
}

/// The evaluator gives `want` and the VM `vm`; the native and wasm builds reject `src` with
/// `E09008` for `method`.
#[track_caller]
fn assert_rejected(name: &str, src: &str, want: i64, vm: Result<i64, &str>, method: &str) {
    for (backend, res) in results(name, src) {
        match (backend, res) {
            ("tree", res) => assert_eq!(res, Ok(want), "{name} on tree"),
            ("vm", Err(e)) => {
                let code = vm.expect_err("the VM must run the program");
                assert!(e.contains(code), "{name} on the VM: {e}");
            }
            ("vm", Ok(got)) => assert_eq!(Ok(got), vm, "{name} on the VM"),
            (_, Err(e)) => {
                assert!(e.contains("E09008"), "{name} on {backend}: {e}");
                assert!(
                    method.is_empty() || e.contains(&format!("`{method}` for `")),
                    "{name} on {backend}: {e}"
                );
                assert!(e.contains("main.emet:"), "{name} on {backend}: {e}");
            }
            (_, Ok(got)) => panic!("{name} on {backend}: {got}"),
        }
    }
}

const SHOW_T: &str = "\
data T = T Int

instance Show T where {
  show _ = \"T!\"
}

";

#[test]
fn adr0156_i4_unsupported_is_rejected() {
    let succ = program("Enum", "five :: Int\nfive = 5\n", "succ five");
    assert_rejected("succ", &succ, 6, Err("E02102"), "succ");
    let index = "one :: Int\none = 1\n\nthree :: Int\nthree = 3\n\nfive :: Int\nfive = 5\n";
    let index = program("Ix", index, "index (one, five) three");
    assert_rejected("index", &index, 2, Err("E02102"), "index");
}

/// `show` of the builtin types and of a derived type uses the instances of the elements.
#[test]
fn adr0156_i4_show_uses_the_instances_inside() {
    let decls = "\
data T = T Int

instance Show T where {
  show _ = \"T!\"
}

data K = K Int

instance Show K where {
  show (K _) = \"k\"
}

data E = E

instance Show E where {
  show E = \"e\"
}

data W = W T deriving (Show)

data B a = B { size :: Int, value :: a } | N deriving (Show)

data L a = End | More a (L a) deriving (Show)

one :: Int
one = 1

two :: Int
two = 2

int :: Int
int = -3

none :: Maybe Int
none = Nothing

left :: Either Int String
left = Left int

right :: Either Int String
right = Right \"a\\\"b\"

b :: B (Maybe T)
b = B one (Just (T one))

n :: B Int
n = N

l :: L Int
l = More one (More two End)
";
    let rows: Vec<(&str, String, i64)> = [
        ("list", "show [T one, T two]", "[T!, T!]"),
        ("maybe", "show (Just (T one))", "Just (T!)"),
        ("maybe_enclosed", "show (Just (K one))", "Just (k)"),
        ("maybe_plain", "show (Just E)", "Just e"),
        ("derived", "show (W (T one))", "W (T!)"),
        ("derived_param", "show b", "B 1 (Just (T!))"),
        ("derived_nullary", "show n", "N"),
        ("derived_recursive", "show l", "More 1 (More 2 End)"),
        ("tuple", "show (T one, int, True)", "(T!, -3, True)"),
        ("nested", "show (Just int, none, ())", "(Just -3, Nothing, ())"),
        ("either_left", "show left", "Left -3"),
        ("either_right", "show right", r#"Right \"a\\\"b\""#),
        ("ordering", "show [LT, EQ, GT]", "[LT, EQ, GT]"),
        (
            "chars",
            r#"show ['a', '\'', '"', '\n', '\\']"#,
            r#"['a', '\\'', '\"', '\\n', '\\\\']"#,
        ),
        (
            "string",
            r#"show "a'\t\\日é" ++ show (String.fromChars (List.concatMap chr [0, 127, 768, 160, 917760]))"#,
            r#"\"a'\\t\\\\日é\"\"\\0\\u{7f}\\u{300}\\u{a0}\\u{e0100}\""#,
        ),
    ]
    .into_iter()
    .map(|(name, main, want)| {
        let decls = format!(
            "{decls}\nchr :: Int -> List Char\nchr i = Maybe.maybe [] (\\c -> [c]) (Char.chr i)\n"
        );
        (name, program("Show", &decls, &format!("{main} == \"{want}\" ? 1 : 0")), 1)
    })
    .collect();
    assert_rows(&rows);
}

/// `Array` shows its bounds, and only the evaluator has it.
#[test]
fn adr0156_i4_show_uses_the_instance_of_an_index() {
    let decls = format!("{SHOW_T}one :: Int\none = 1\n\ntwo :: Int\ntwo = 2\n");
    let main =
        "show (Array.listArray (one, two) [T one, T two]) == \"Just Array (1, 2) 2\" ? 1 : 0";
    let src = program("Show Array", &decls, main);
    assert_rejected("show_array", &src, 1, Err("E02102"), "show");
}

/// A type whose elements a target cannot show is still rejected with its position.
#[test]
fn adr0156_i4_show_without_an_implementation_is_rejected() {
    let decls =
        format!("{SHOW_T}m :: Map Int T\nm = Map.fromList [(one, T one)]\n\none :: Int\none = 1\n");
    let src = program("Show Map", &decls, "show m == \"Map 1\" ? 1 : 0");
    assert_rejected("show_map", &src, 1, Err("E02102"), "show");
}

/// `deriving ... via` puts the constructors on and takes them off along the types of the
/// methods.
#[test]
fn adr0156_i5_deriving_via() {
    let decls = format!(
        "{T}{MONOID}\
newtype A = A Int deriving (Semigroup, Monoid) via (Sum Int)

newtype P = P Int deriving (Semigroup, Monoid) via (Product Int)

newtype N = N Int

newtype Ns = Ns (List N) deriving (Semigroup, Monoid) via (List Int)

newtype M = M (Maybe (List N)) deriving (Semigroup, Monoid) via (Maybe (List Int))

newtype O = O Ordering deriving (Semigroup, Monoid) via Ordering

newtype S = S A deriving (Show) via Int

newtype B = B Bool deriving (Bounded) via Bool

data G a = G T a deriving (Generic) deriving (Semigroup, Monoid) via (Generically (G a))

a :: A -> Int
a (A x) = x

p :: P -> Int
p (P x) = x

ns :: List N -> Int
ns xs = List.foldl' next 0 xs

next :: Int -> N -> Int
next n (N x) = 100 * n + x

list :: Ns -> Int
list (Ns xs) = ns xs

m :: M -> Int
m (M (Just xs)) = ns xs
m (M Nothing) = 0

o :: O -> Int
o (O LT) = 1
o (O EQ) = 2
o (O GT) = 3

b :: B -> Int
b (B x) = x ? 1 : 2

g :: G T -> Int
g (G x y) = 100 * un x + un y

one :: Int
one = 1

two :: Int
two = 2

four :: Int
four = 4
"
    );
    let rows: Vec<_> = [
        ("sum", "a (append (A one) (A two))", 3),
        ("sum_mempty", "a (append mempty (A two))", 2),
        ("sum_mconcat", "a (mconcat [A one, A two, A four])", 7),
        ("product", "p (append (P two) (P four)) + p mempty", 9),
        (
            "list",
            "list (append (Ns [N one]) (Ns [N two, N four]))",
            10204,
        ),
        ("list_mempty", "list mempty", 0),
        (
            "list_mconcat",
            "list (mconcat [Ns [N one], Ns [], Ns [N two]])",
            102,
        ),
        (
            "maybe",
            "m (append (M (Just [N one])) (M (Just [N two])))",
            102,
        ),
        ("maybe_mempty", "m mempty", 0),
        ("ordering", "10 * o (append (O EQ) (O GT)) + o mempty", 32),
        ("show", "show (S (A one)) == \"1\" ? 1 : 0", 1),
        (
            "generically",
            "g (append (G (T one) (T two)) (G (T two) (T four)))",
            1224,
        ),
        ("generically_mempty", "g mempty", 505),
    ]
    .into_iter()
    .map(|(name, main, want)| {
        (
            name,
            program("Semigroup Monoid Show Bounded", &decls, main),
            want,
        )
    })
    .collect();
    assert_rows(&rows);
    // The targets lack `Bounded Bool`, and say so where the program uses the instance.
    let src = program(
        "Semigroup Monoid Show Bounded",
        &decls,
        "10 * b maxBound + b minBound",
    );
    assert_rejected("bounded", &src, 12, Err("E02102"), "maxBound");
}

#[test]
fn adr0156_i5_deriving_via_without_a_body_is_rejected() {
    let decl = "data G = G Int | N deriving (Generic) deriving (Semigroup) via (Generically G)";
    let message = check_error(&format!("{decl}\n\npub main :: Int\nmain = 1\n"));
    assert!(message.contains("E02115"), "{message}");
    assert!(
        message.contains("`G` does not have one constructor"),
        "{message}"
    );
    let decl = "data G = G Bool deriving (Generic) deriving (Semigroup) via (Generically G)";
    let message = check_error(&format!("{decl}\n\npub main :: Int\nmain = 1\n"));
    assert!(message.contains("E02114"), "{message}");
}

/// The functions that the bodies share are not for programs.
#[test]
fn adr0156_i4_hidden_functions_are_rejected() {
    let import = "import std::builtin\n\npub main :: Int\nmain = 1\n";
    assert!(check_error(import).contains("E03006"));
    let value = "pub main :: String\nmain = builtin.quoteString \"x\"\n";
    assert!(check_error(value).contains("E02102"));
}

#[test]
fn adr0156_i5_show_needs_an_instance_for_each_field() {
    let message =
        check_error("data W = W (Int -> Int) deriving (Show)\n\npub main :: Int\nmain = 1\n");
    assert!(message.contains("E02114"), "{message}");
    assert!(
        message.contains("cannot derive `Show` for `W`: no instance for `Show (Int -> Int)`"),
        "{message}"
    );
}

#[test]
fn adr0156_i4_unreachable_use_is_accepted() {
    let unused = format!("{SHOW_T}unused :: Int -> String\nunused n = show [T n]\n");
    assert_rows(&[("unreachable", program("Show", &unused, "7"), 7)]);
}

const NO_FOLDR: &str = "\
data Id a = Id a

one :: Int
one = 1

instance Foldable Id where {
  foldMap g (Id x) = g x
}

";

const LACKING: &str = "instance `Foldable Id` does not define `foldr`, which has no default";

#[test]
fn adr0156_i2_missing_method_is_rejected() {
    let direct = program(
        "Foldable",
        NO_FOLDR,
        "foldr (\\x acc -> x + acc) one (Id one)",
    );
    let message = check_error(&direct);
    assert!(message.contains("E02114"), "{message}");
    assert!(message.contains(LACKING), "{message}");

    let through = format!(
        "{NO_FOLDR}total :: Foldable t => t Int -> Int\n\
         total xs = foldr (\\x acc -> x + acc) one xs\n"
    );
    let through = program("Foldable", &through, "total (Id one)");
    let mut bag = DiagnosticBag::new();
    let module = parse_module(FILE, &through, &mut bag).expect("parse");
    emet::typesys::check_module_full(FILE, &through, &module, &mut bag);
    assert!(!bag.has_errors(false), "{}", render(&bag, &through));
    for (backend, res) in results("missing_through", &through) {
        let message = res.expect_err(backend);
        assert!(message.contains("E02114"), "{backend}: {message}");
        assert!(message.contains(LACKING), "{backend}: {message}");
        assert!(
            message.contains("required by this call, where `t` is `Id`"),
            "{backend}: {message}"
        );
    }
}

/// The texts of `show` that the version before this ADR gives, for builtin and derived types.
#[test]
fn adr0156_i6_show_text_unchanged() {
    let decls = r#"data E = E deriving (Show)

data K a = K a (Maybe a) deriving (Show)

data F = F { left :: Int, right :: Maybe Int } deriving (Show)

data T a = Leaf | Fork (T a) a (T a) deriving (Show)

newtype N = N Rat deriving (Show)

one :: Int
one = 1

neg :: Int
neg = 0 - 2

nat :: Nat
nat = 3

half :: Rat
half = 1.5

byte :: Word8
byte = 255

pairs :: List (Int, String)
pairs = [(1, "a"), (neg, "b")]

empty :: List Int
empty = []

nothing :: Maybe Int
nothing = Nothing

bad :: Either Int Bool
bad = Left neg

good :: Either Int (List Bool)
good = Right [True]
"#;
    // The value, the literal of its text, and whether every backend can show it.
    let texts = [
        (r#"one"#, r#""1""#, true),
        (r#"neg"#, r#""-2""#, true),
        (r#"nat"#, r#""3""#, true),
        (r#"half"#, r#""3/2""#, false),
        (r#"byte"#, r#""255""#, false),
        (r#"True"#, r#""True""#, true),
        (r#"()"#, r#""()""#, true),
        (r#"'x'"#, r#""'x'""#, true),
        (r#"'\''"#, r#""'\\''""#, true),
        (r#"'\n'"#, r#""'\\n'""#, true),
        (r#""a\"b\\c\n\t""#, r#""\"a\\\"b\\\\c\\n\\t\"""#, true),
        (r#""あé""#, r#""\"あé\"""#, true),
        (r#"LT"#, r#""LT""#, true),
        (r#"[one, neg]"#, r#""[1, -2]""#, true),
        (r#"empty"#, r#""[]""#, true),
        (r#"Just neg"#, r#""Just -2""#, true),
        (r#"nothing"#, r#""Nothing""#, true),
        (r#"Just (Just one)"#, r#""Just (Just 1)""#, true),
        (r#"bad"#, r#""Left -2""#, true),
        (r#"good"#, r#""Right [True]""#, true),
        (r#"(one, True)"#, r#""(1, True)""#, true),
        (r#"(one, 'c', "s")"#, r#""(1, 'c', \"s\")""#, true),
        (
            r#"(one, neg, Just one, ())"#,
            r#""(1, -2, Just 1, ())""#,
            true,
        ),
        (r#"[Just (one, neg)]"#, r#""[Just (1, -2)]""#, true),
        (r#"E"#, r#""E""#, true),
        (r#"K neg (Just neg)"#, r#""K -2 (Just -2)""#, true),
        (r#"K E Nothing"#, r#""K E Nothing""#, true),
        (r#"K (Just 'a') Nothing"#, r#""K (Just 'a') Nothing""#, true),
        (r#"F one (Just neg)"#, r#""F 1 (Just -2)""#, true),
        (
            r#"Fork Leaf one (Fork Leaf neg Leaf)"#,
            r#""Fork Leaf 1 (Fork Leaf -2 Leaf)""#,
            true,
        ),
        (r#"N half"#, r#""N 3/2""#, false),
        (r#"Just (N half)"#, r#""Just (N 3/2)""#, false),
        (r#"[K E (Just E)]"#, r#""[K E (Just E)]""#, true),
        (r#"Map.fromList pairs"#, r#""Map 2""#, false),
        (r#"Set.fromList [one, neg]"#, r#""Set 2""#, false),
        (r#"IntMap.fromList pairs"#, r#""IntMap 2""#, false),
        (r#"Sequence.fromList [one]"#, r#""Seq 1""#, false),
        (
            r#"Array.listArray (one, 2) [True, False]"#,
            r#""Just Array (1, 2) 2""#,
            false,
        ),
        (r#"Array.denseFromList [one]"#, r#""DenseArray 1""#, false),
        (r#"NonEmpty one [neg]"#, r#""NonEmpty 1 [-2]""#, true),
        (r#"Identity neg"#, r#""Identity -2""#, true),
        (r#"Down neg"#, r#""Down -2""#, true),
        (r#"Sum neg"#, r#""Sum -2""#, true),
        (r#"Product one"#, r#""Product 1""#, true),
        (r#"Just (Sum neg)"#, r#""Just (Sum -2)""#, true),
        (r#"[Identity (Just one)]"#, r#""[Identity (Just 1)]""#, true),
    ];
    let imports = "Map Set IntMap Sequence Array Tree NonEmpty Identity Ord";
    for (value, text, _) in texts {
        let src = program(imports, decls, &format!("show ({value}) == {text} ? 1 : 0"));
        assert_eq!(tree_eval(&src), Ok(1), "{value} is not {text}");
    }
    // The compiled code has no fractions as literals and cannot show `Word8`.
    let decls = decls.replace("half :: Rat\nhalf = 1.5\n\n", "");
    let rows: Vec<_> = texts
        .iter()
        .filter(|(_, _, everywhere)| *everywhere)
        .map(|(value, text, _)| {
            let main = format!("show ({value}) == {text} ? 1 : 0");
            (*value, program(imports, &decls, &main), 1)
        })
        .collect();
    assert_rows(&rows);
}

/// A type of the random programs.
#[derive(Clone)]
enum Ty {
    Int,
    Written,
    Derived(Box<Ty>),
    Maybe(Box<Ty>),
    List(Box<Ty>),
    Pair(Box<Ty>, Box<Ty>),
}

/// A value of a random program, on which the test calculates the expected results.
#[derive(Clone)]
enum Val {
    Int(i64),
    Written(i64),
    Derived(Box<Val>),
    Nothing,
    Just(Box<Val>),
    List(Vec<Val>),
    Pair(Box<Val>, Box<Val>),
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }

    /// A type. One that `append` joins has `Int` only inside a list.
    fn ty(&mut self, depth: u32, is_joined: bool) -> Ty {
        if depth == 0 {
            return if is_joined || self.below(2) == 0 {
                Ty::Written
            } else {
                Ty::Int
            };
        }
        let inner = |rng: &mut Self| Box::new(rng.ty(depth - 1, is_joined));
        match self.below(5) {
            0 => Ty::Written,
            1 => Ty::Derived(inner(self)),
            2 => Ty::Maybe(inner(self)),
            3 => Ty::List(Box::new(self.ty(depth - 1, false))),
            _ => Ty::Pair(inner(self), inner(self)),
        }
    }

    fn value(&mut self, ty: &Ty) -> Val {
        match ty {
            Ty::Int => Val::Int(self.below(10) as i64),
            Ty::Written => Val::Written(self.below(10) as i64),
            Ty::Derived(a) => Val::Derived(Box::new(self.value(a))),
            Ty::Maybe(_) if self.below(4) == 0 => Val::Nothing,
            Ty::Maybe(a) => Val::Just(Box::new(self.value(a))),
            Ty::List(a) => Val::List((0..self.below(4)).map(|_| self.value(a)).collect()),
            Ty::Pair(a, b) => Val::Pair(Box::new(self.value(a)), Box::new(self.value(b))),
        }
    }
}

impl Ty {
    fn text(&self) -> String {
        match self {
            Self::Int => "Int".to_owned(),
            Self::Written => "T".to_owned(),
            Self::Derived(a) => format!("(D {})", a.text()),
            Self::Maybe(a) => format!("(Maybe {})", a.text()),
            Self::List(a) => format!("(List {})", a.text()),
            Self::Pair(a, b) => format!("({}, {})", a.text(), b.text()),
        }
    }
}

impl Val {
    fn expr(&self) -> String {
        match self {
            Self::Int(n) => format!("(int {n})"),
            Self::Written(n) => format!("(T {n})"),
            Self::Derived(a) => format!("(D {})", a.expr()),
            Self::Nothing => "Nothing".to_owned(),
            Self::Just(a) => format!("(Just {})", a.expr()),
            Self::List(xs) => {
                let xs: Vec<String> = xs.iter().map(Self::expr).collect();
                format!("[{}]", xs.join(", "))
            }
            Self::Pair(a, b) => format!("({}, {})", a.expr(), b.expr()),
        }
    }

    fn show(&self) -> String {
        let field = |a: &Self| match a {
            Self::Written(_) | Self::Derived(_) | Self::Just(_) => format!("({})", a.show()),
            _ => a.show(),
        };
        match self {
            Self::Int(n) => n.to_string(),
            Self::Written(n) => format!("<{n}>"),
            Self::Derived(a) => format!("D {}", field(a)),
            Self::Nothing => "Nothing".to_owned(),
            Self::Just(a) => format!("Just {}", field(a)),
            Self::List(xs) => {
                let xs: Vec<String> = xs.iter().map(Self::show).collect();
                format!("[{}]", xs.join(", "))
            }
            Self::Pair(a, b) => format!("({}, {})", a.show(), b.show()),
        }
    }

    fn append(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Written(a), Self::Written(b)) => Self::Written(2 * a + b),
            (Self::Derived(a), Self::Derived(b)) => Self::Derived(Box::new(b.append(a))),
            (Self::Nothing, b) => b.clone(),
            (a, Self::Nothing) => a.clone(),
            (Self::Just(a), Self::Just(b)) => Self::Just(Box::new(a.append(b))),
            (Self::List(a), Self::List(b)) => Self::List([a.clone(), b.clone()].concat()),
            (Self::Pair(a, b), Self::Pair(c, d)) => {
                Self::Pair(Box::new(a.append(c)), Box::new(b.append(d)))
            }
            _ => unreachable!("values of one type"),
        }
    }
}

/// A random program with `rows` checks, each of which adds one to the result.
fn random_program(rng: &mut Rng, rows: usize) -> String {
    let mut decls = "\
data T = T Int

instance Show T where {
  show (T n) = \"<\" ++ show n ++ \">\"
}

instance Semigroup T where {
  append (T a) (T b) = T (2 * a + b)
}

data D a = D a deriving (Show)

instance Semigroup a => Semigroup (D a) where {
  append (D x) (D y) = D (append y x)
}

data R a = R (List a) (Maybe a) a deriving (Functor, Foldable)

int :: Int -> Int
int n = n

text :: Show a => a -> String
text x = show x

join :: Semigroup a => a -> a -> a
join x y = append x y

total :: Foldable t => t Int -> Int
total xs = foldr (\\x acc -> x + 3 * acc) (int 1) xs

"
    .to_owned();
    let mut terms = Vec::new();
    for i in 0..rows {
        let term = if rng.below(4) == 0 {
            let xs: Vec<i64> = (0..rng.below(4)).map(|_| rng.below(10) as i64).collect();
            let (y, z) = (rng.below(10) as i64, rng.below(10) as i64);
            let list = Val::List(xs.iter().map(|&x| Val::Int(x)).collect()).expr();
            decls += &format!("x{i} :: R Int\nx{i} = R {list} (Just (int {y})) (int {z})\n\n");
            let elements = xs.into_iter().chain([y, z]);
            let want = elements.rev().fold(1, |acc, x| (2 * x + 1) + 3 * acc);
            format!("(total (fmap (\\x -> 2 * x + int 1) x{i}) == {want} ? 1 : 0)")
        } else {
            let ty = rng.ty(3, true);
            let (a, b) = (rng.value(&ty), rng.value(&ty));
            let name = ty.text();
            decls += &format!("x{i} :: {name}\nx{i} = {}\n\n", a.expr());
            decls += &format!("y{i} :: {name}\ny{i} = {}\n\n", b.expr());
            let (show, append) = if rng.below(2) == 0 {
                ("show", "append")
            } else {
                ("text", "join")
            };
            let want = a.append(&b).show();
            format!("({show} ({append} x{i} y{i}) == {want:?} ? 1 : 0)")
        };
        terms.push(term);
    }
    program(
        "Show Semigroup Functor Foldable",
        &decls,
        &terms.join(" + "),
    )
}

/// Written, derived, and builtin instances inside each other.
#[test]
fn adr0156_a2_random_programs() {
    const WORKERS: usize = 4;
    const ROWS: usize = 4;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let programs: Vec<String> = (0..200).map(|_| random_program(&mut rng, ROWS)).collect();
    let programs = &programs;
    let failed: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let check = move || {
                    let mut failed = Vec::new();
                    for (i, src) in programs.iter().enumerate().skip(worker).step_by(WORKERS) {
                        for (backend, got) in results(&format!("random_{i}"), src) {
                            if got != Ok(ROWS as i64) {
                                failed.push(format!("random_{i} on {backend}: {got:?}\n{src}"));
                            }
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

/// The body of `main` in mCore.
fn main_body(src: &str) -> String {
    let mut bag = DiagnosticBag::new();
    let module = parse_module(FILE, src, &mut bag).expect("parse");
    let config = BuildConfig {
        optimize: false,
        ..BuildConfig::default()
    };
    let core = emit_mcore_ir_artifacts(FILE, src, &module, &config)
        .unwrap_or_else(|bag| panic!("{}", render(&bag, src)))
        .core;
    let main = core.funcs.iter().find(|f| f.name == "main").expect("main");
    let body = format!("{:?}", main.body);
    NUMBERED
        .iter()
        .fold(body, |body, prefix| renumber(&body, prefix))
}

/// What a number of the lowering follows. A written instance takes some of the numbers, so the
/// same type, lambda, or copy can have another one.
const NUMBERED: [&str; 3] = ["TypeId(", "__lambda_main_", "__ev_"];

/// `body` with the numbers after `prefix` replaced by the order of their first use.
fn renumber(body: &str, prefix: &str) -> String {
    let mut seen = Vec::new();
    let mut parts = body.split(prefix);
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let end = part.find(|c: char| !c.is_ascii_digit());
        let (id, rest) = part.split_at(end.unwrap_or(part.len()));
        let number = seen.iter().position(|other| *other == id);
        let number = number.unwrap_or_else(|| {
            seen.push(id);
            seen.len() - 1
        });
        out.push_str(&format!("{prefix}{number}{rest}"));
    }
    out
}

/// An instance that the types do not reach changes no reference to a builtin.
#[test]
fn adr0156_i7_builtin_path_unchanged() {
    let written = "\
instance Functor T1 where {
  fmap f (T1 x) = T1 (f x)
}

instance Show (T1 a) where {
  show _ = \"T1\"
}
";
    let types = "data T1 a = T1 a\n\none :: Int\none = 1\n\n\
                 get :: Maybe Int -> Int\nget (Just n) = n\nget Nothing = 0\n\n";
    for (main, want) in [
        ("show [one, one] == \"[1, 1]\" ? 1 : 0", 1),
        ("show (Just True) == \"Just True\" ? 1 : 0", 1),
        ("get (fmap (\\x -> x + 1) (Just one))", 2),
        ("get (mapConst one (Just True))", 1),
        ("get (replace one (Just True))", 1),
    ] {
        let without = program("Show Functor", types, main);
        let with = program("Show Functor", &format!("{types}{written}"), main);
        assert_eq!(tree_eval(&without), Ok(want), "{main}");
        assert_eq!(tree_eval(&with), Ok(want), "{main}");
        assert_eq!(main_body(&without), main_body(&with), "{main}");
    }
}
