#![cfg(feature = "haskell-import")]
//! Top-level Haskell values are evaluated once, and their cycles name them (Emet ADR 0159).

mod haskell_project;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use haskell_project::{Project, assert_rejected, assert_runs};

const CAF_HS: &str = "module Caf (c, viaC, bump, x) where
import Data.IORef
import System.IO.Unsafe (unsafePerformIO)

r :: IORef Int
r = unsafePerformIO (newIORef 0)

c :: Int
c = unsafePerformIO (modifyIORef r (+ 1) >> readIORef r)

viaC :: Int -> Int
viaC n = c + n

bump :: Int -> Int
bump n = unsafePerformIO (modifyIORef r (+ n) >> readIORef r)

x :: Int
x = x + 1
";

const COUNTER_HS: &str = "module Counter (next) where
import Data.IORef
import System.IO.Unsafe (unsafePerformIO)

r :: IORef Int
r = unsafePerformIO (newIORef 0)
{-# NOINLINE r #-}

next :: Int -> Int
next n = unsafePerformIO (modifyIORef r (+ n) >> readIORef r)
";

const HASKELL_CYCLE: &str = "mimoid: Caf.x depends on its own value";

#[test]
fn adr0159_i1_haskell_values_are_evaluated_once() {
    assert_runs(
        "one evaluation of each value",
        &[("Caf.hs", CAF_HS)],
        "import std::Haskell
import h::{c, viaC, bump}

pub main :: Int
main =
  Haskell.toInt c * 1000000 + Haskell.toInt (viaC (Haskell.fromInt 10)) * 10000
    + Haskell.toInt (bump (Haskell.fromInt 5)) * 100 + Haskell.toInt (bump (Haskell.fromInt 5))
",
        "1110611",
    );
}

#[test]
fn adr0159_i1_modules_of_a_dependency_share_values() {
    let left = "module Left (left) where
import Counter (next)
left :: Int -> Int
left n = next n
";
    let right = left.replace("Left", "Right").replace("left", "right");
    assert_runs(
        "one IORef for two modules",
        &[
            ("Counter.hs", COUNTER_HS),
            ("Left.hs", left),
            ("Right.hs", &right),
        ],
        "import std::Haskell
import h::Left::{left}
import h::Right::{right}

pub main :: Int
main = Haskell.toInt (left (Haskell.fromInt 3)) * 10 + Haskell.toInt (right (Haskell.fromInt 4))
",
        "37",
    );
}

#[test]
fn adr0159_i1_std_modules_and_dependencies_link_together() {
    let value = |module: &str, n: u32| {
        format!("module {module} (x) where\nx :: Int\nx = length (replicate {n} 'a')\n")
    };
    Project::new(
        &[("Caf.hs", &value("Caf", 4))],
        "import std::Haskell
import h::Caf
import other::Other
import hs::Data::Map::{empty, size}
import hs::Data::Text::{pack}

none :: hs::Data::Map::Map hs::Prelude::Int hs::Prelude::Int
none = empty

pub main :: Int
main =
  Haskell.toInt Caf.x * 1000 + Haskell.toInt Other.x * 100 + Haskell.toInt (size none) * 10
    + (Haskell.toText (pack (Haskell.fromString \"a\")) == Haskell.toText (pack (Haskell.fromString \"a\")) ? 1 : 0)
",
    )
    .with_dependency("other", &[("Other.hs", &value("Other", 7))])
    .assert_runs("two dependencies and two standard modules", "4701");
}

#[test]
fn adr0159_i2_unused_values_are_not_evaluated() {
    assert_runs(
        "the counter without c",
        &[("Caf.hs", CAF_HS)],
        "import std::Haskell
import h::{c, bump}

pub main :: Int
main = Haskell.toInt (bump (Haskell.fromInt 5))
",
        "5",
    );
}

#[test]
fn adr0159_i3_haskell_cycle_names_the_haskell_binding() {
    let hs = [("Caf.hs", CAF_HS)];
    let after_values = Project::new(
        &hs,
        "import std::Haskell
import h::{x}

one :: Int
one = Haskell.toInt (Haskell.fromInt 1)

two :: Int
two = one + 1

pub main :: Int
main = one + two + Haskell.toInt x
",
    )
    .assert_fails("after Emet values", &[HASKELL_CYCLE], &["E04102"]);
    let after_module = Project::new(
        &hs,
        "import std::Haskell
import h::{c, x}
import hs::Data::Map::{empty, size}

none :: hs::Data::Map::Map hs::Prelude::Int hs::Prelude::Int
none = empty

pub main :: Int
main = Haskell.toInt c + Haskell.toInt (size none) + Haskell.toInt x
",
    )
    .assert_fails("after a standard module", &[HASKELL_CYCLE], &["E04102"]);
    for out in after_values.iter().chain(&after_module) {
        assert_eq!(out.status.code(), Some(70));
    }
}

#[test]
fn adr0159_i3_emet_cycle_keeps_e04102_with_haskell_cafs() {
    Project::new(
        &[("Caf.hs", CAF_HS)],
        "import std::Haskell
import h::{c}

b :: Bool
b = Haskell.toInt c == 0

x :: Int
x = b ? 1 : x

pub main :: Int
main = x
",
    )
    .assert_fails(
        "an Emet cycle",
        &["E04102", "`x`", "main.emet"],
        &["depends on its own value"],
    );
}

const HANDLES_HS: &str = "module Handles (tag, made, Log (..), logTag) where
import System.IO (Handle)

data Log = Log Handle Int

tag :: Handle -> Int
tag _ = 1

made :: Int -> Log
made n = made n

logTag :: Log -> Int
logTag (Log _ n) = n
";

#[test]
fn adr0159_i5_moved_handle_type_is_rejected() {
    for (label, name, reason) in [
        ("an argument", "tag", "GHC.Internal.Handle.Handle"),
        ("a field", "logTag", "Handles.Log"),
    ] {
        assert_rejected(
            label,
            &[("Handles.hs", HANDLES_HS)],
            &format!("import h::{{{name}}} -- here\n\npub main :: Int\nmain = 1\n"),
            "E03006",
            "-- here",
            reason,
            "",
        );
    }
}

#[test]
fn adr0159_i5_user_handle_type_is_accepted() {
    assert_runs(
        "a type of the user",
        &[(
            "My.hs",
            "module My (Handle (..), tag) where
data Handle = Handle Int
tag :: Handle -> Int
tag (Handle n) = n
",
        )],
        "import std::Haskell
import h::{Handle, tag}

pub main :: Int
main = Haskell.toInt (tag (Handle (Haskell.fromInt 3)))
",
        "3",
    );
}
