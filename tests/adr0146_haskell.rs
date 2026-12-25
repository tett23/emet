#![cfg(feature = "haskell-import")]
//! `Float` and `Double` pass between Emet and Haskell without a change (Emet ADR 0146).

mod haskell_project;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use haskell_project::{Project, assert_runs};

const NUMBERS_HS: &str = "module Numbers (one, half, isHalf, oneF, third, isThird, notANumber, isNumber, negativeZero, isNegative) where
one :: Double
one = 1
half :: Double -> Double
half x = x / 2
isHalf :: Double -> Int
isHalf x = if x == 0.5 then 1 else 0
oneF :: Float
oneF = 1
third :: Float -> Float
third x = x / 3
isThird :: Float -> Int
isThird x = if x == 1 / 3 then 1 else 0
notANumber :: Double
notANumber = 0 / 0
isNumber :: Double -> Int
isNumber x = if x == x then 1 else 0
negativeZero :: Double
negativeZero = negate 0
isNegative :: Double -> Int
isNegative x = if 1 / x < 0 then 1 else 0
";

#[test]
fn adr0146_i9_haskell_boundary_preserves_values() {
    let main = "import std::Haskell
import h::{one, half, isHalf, oneF, third, isThird, notANumber, isNumber, negativeZero, isNegative}

again :: Double -> Double
again x = Haskell.toDouble (Haskell.fromDouble x)

halved :: Double -> Double
halved x = Haskell.toDouble (half (Haskell.fromDouble x))

thirdOf :: Float -> Float
thirdOf x = Haskell.toFloat (third (Haskell.fromFloat x))

pub main :: Int
main =
  Haskell.toInt (isHalf (Haskell.fromDouble (again (halved (Haskell.toDouble one))))) * 1000
    + Haskell.toInt (isThird (Haskell.fromFloat (thirdOf (Haskell.toFloat oneF)))) * 100
    + Haskell.toInt (isNumber (Haskell.fromDouble (again (Haskell.toDouble notANumber)))) * 10
    + Haskell.toInt (isNegative (Haskell.fromDouble (again (Haskell.toDouble negativeZero))))
";
    assert_runs(
        "Float and Double",
        &[("Numbers.hs", NUMBERS_HS)],
        main,
        "1101",
    );
}

#[test]
fn adr0146_i9_mismatches_name_the_conversion() {
    for (body, message, function) in [
        (
            "f :: Double -> Int\nf x = Haskell.toInt (isHalf x)\n",
            "expected `hs::Prelude::Double`, found `Double`",
            "Haskell.fromDouble",
        ),
        (
            "f :: Double\nf = one\n",
            "expected `Double`, found `hs::Prelude::Double`",
            "Haskell.toDouble",
        ),
        (
            "f :: Float\nf = oneF\n",
            "expected `Float`, found `hs::Prelude::Float`",
            "Haskell.toFloat",
        ),
    ] {
        let main = format!(
            "import std::Haskell\nimport h::{{one, oneF, isHalf}}\n\n{body}\npub main :: Int\nmain = 1\n"
        );
        let diags = Project::new(&[("Numbers.hs", NUMBERS_HS)], &main).diagnostics();
        let expected = format!("convert with `{function}` from `std::Haskell`");
        assert!(
            diags.iter().any(|d| d.code().as_str() == "E02101"
                && d.message().contains(message)
                && d.help().is_some_and(|help| help.contains(&expected))),
            "{body}: {diags:#?}"
        );
    }
}

/// Emet has no constructors for these types, so a `case` needs a `_` or a conversion.
#[test]
fn adr0146_i9_cases_without_a_wildcard_name_the_conversion() {
    for (value, function) in [("one", "Haskell.toDouble"), ("oneF", "Haskell.toFloat")] {
        let main =
            format!("import h::{{{value}}}\n\npub main :: Int\nmain = case {value} of {{}}\n");
        let diags = Project::new(&[("Numbers.hs", NUMBERS_HS)], &main).diagnostics();
        let expected =
            format!("convert with `{function}` from `std::Haskell`, or add a `_` branch");
        assert!(
            diags
                .iter()
                .any(|d| d.help().is_some_and(|help| help.contains(&expected))),
            "{value}: {diags:#?}"
        );
    }
}
