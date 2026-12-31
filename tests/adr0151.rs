#![cfg(feature = "haskell-import")]
//! The exhaustiveness check counts every constructor that a Haskell module exports, and the
//! values whose constructors no module exports (Emet ADR 0151).

mod haskell_project;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use haskell_project::{Project, assert_rejected, assert_runs};

/// The module `M` of the ADR with the export `t` of the type `T`.
fn module_m(t: &str) -> String {
    format!(
        "module M ({t}, mk, code, isBig) where
data T = Z Int | A Int | B Int
mk :: Int -> T
mk n = if n > 0 then A n else B n
code :: T -> Int
code (Z n) = 100 + n
code (A n) = 200 + n
code (B n) = 300 + n
isBig :: T -> Bool
isBig t = code t > 250
"
    )
}

const PARTIAL_HELP: &str =
    "Haskell type `h::M::T` has constructors that Emet cannot match; add a `_` branch";
const OPAQUE_HELP: &str =
    "Haskell type `h::M::T` has no constructors that Emet can match; add a `_` branch";

/// A program with the import list `import` and the body `main`.
fn program(import: &str, main: &str) -> String {
    format!("import std::Haskell\nimport h::{{{import}}}\n\npub main :: Int\nmain = {main}\n")
}

/// Checks that `main` has one `E02103` with `missing`, and the whole help `help`.
fn assert_missing(label: &str, hs: &[(&str, &str)], main: &str, missing: &str, help: Option<&str>) {
    let diags = Project::new(hs, main).diagnostics();
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| !d.code().as_str().starts_with("E07"))
        .collect();
    let [error] = errors.as_slice() else {
        panic!("{label}: {diags:#?}");
    };
    assert_eq!(error.code().as_str(), "E02103", "{label}: {diags:#?}");
    assert!(
        error.message().ends_with(&format!("`{missing}`")),
        "{label}: {diags:#?}"
    );
    assert_eq!(error.help(), help, "{label}: {diags:#?}");
}

/// Checks that the program runs, and whether some branch is unreachable.
fn assert_exhaustive(label: &str, hs: &[(&str, &str)], main: &str, expected: &str) {
    let project = Project::new(hs, main);
    let diags = project.diagnostics();
    assert!(
        diags.iter().all(|d| d.code().as_str() != "E07100"),
        "{label}: {diags:#?}"
    );
    project.assert_runs(label, expected);
}

#[test]
fn adr0151_i1_missing_wildcard_is_rejected() {
    let m = module_m("T(A)");
    let hs = [("M.hs", m.as_str())];
    assert_missing(
        "case",
        &hs,
        &program("T, A, mk", "case mk (Haskell.fromInt 0) of { A n -> 7 }"),
        "_",
        Some(PARTIAL_HELP),
    );
    assert_missing(
        "equation",
        &hs,
        "import h::{T, A}\n\nf :: h::M::T -> Int\nf (A n) = 7\n\npub main :: Int\nmain = 1\n",
        "_",
        Some(PARTIAL_HELP),
    );
    assert_missing(
        "lambda",
        &hs,
        &program("T, A, mk", "(\\(A n) -> 7) (mk (Haskell.fromInt 0))"),
        "_",
        Some(PARTIAL_HELP),
    );
    assert_missing(
        "inside a constructor of Emet",
        &hs,
        &program(
            "T, A, mk",
            "case Just (mk (Haskell.fromInt 0)) of { Just (A n) -> 7; Nothing -> 8 }",
        ),
        "Just _",
        Some(PARTIAL_HELP),
    );
    assert_rejected(
        "hidden constructor in a pattern",
        &hs,
        "import h::{T, A, B, mk}
import std::Haskell

pub main :: Int
main = case mk (Haskell.fromInt 0) of { B n -> 7; _ -> 8 }
",
        "E02102",
        "main = case",
        "B",
        "",
    );
}

#[test]
fn adr0151_i1_types_without_usable_constructors_need_a_wildcard() {
    let m = module_m("T");
    let hs = [("M.hs", m.as_str())];
    let missing = |label, main: &str, help| assert_missing(label, &hs, main, "_", Some(help));
    missing(
        "no exported constructor",
        &program("T, mk", "case mk (Haskell.fromInt 0) of {}"),
        OPAQUE_HELP,
    );
    missing(
        "Bool",
        &program("mk, isBig", "case isBig (mk (Haskell.fromInt 0)) of {}"),
        "Haskell type `hs::Prelude::Bool` has no constructors that Emet can match; convert with `Haskell.toBool` from `std::Haskell`, or add a `_` branch",
    );
    missing(
        "Int",
        &program("mk, code", "case code (mk (Haskell.fromInt 0)) of {}"),
        "Haskell type `hs::Prelude::Int` has no constructors that Emet can match; convert with `Haskell.toInt` from `std::Haskell`, or add a `_` branch",
    );

    let two_columns = "import h::{T, mk}
import std::Haskell

f :: h::M::T -> Bool -> Int
f t True = 1
";
    let main = "\npub main :: Int\nmain = f (mk (Haskell.fromInt 0)) False * 10 + f (mk (Haskell.fromInt 0)) True\n";
    assert_missing(
        "another column",
        &hs,
        &format!("{two_columns}{main}"),
        "_ False",
        None,
    );
    assert_exhaustive(
        "both columns",
        &hs,
        &format!("{two_columns}f t False = 2\n{main}"),
        "21",
    );

    assert_missing(
        "type without values",
        &[(
            "V.hs",
            "module V (V, v) where\ndata V\nv :: Int -> V\nv n = v n\n",
        )],
        "import h::{V, v}

f :: h::V::V -> Int
f v = case v of {}

pub main :: Int
main = 1
",
        "_",
        Some("Haskell type `h::V::V` has no constructors that Emet can match; add a `_` branch"),
    );
}

#[test]
fn adr0151_i2_exhaustiveness_ignores_import_lists() {
    let m = module_m("T(..)");
    let hs = [("M.hs", m.as_str())];
    for import in ["A, mk", "T, mk"] {
        assert_missing(
            import,
            &hs,
            &program(import, "case mk (Haskell.fromInt 0) of { A n -> 7 }"),
            "Z _",
            None,
        );
    }

    let split = [
        (
            "Def.hs",
            "module Def (T(..), mk) where
data T = P Int | Q Int
mk :: Int -> T
mk n = if n > 0 then P n else Q n
",
        ),
        ("Left.hs", "module Left (T(P)) where\nimport Def\n"),
        (
            "Right.hs",
            "module Right (T(Q), make) where
import Def
make :: Int -> T
make = mk
",
        ),
    ];
    for (label, body, missing) in [
        ("only P", "P n -> 7", Some("Q _")),
        ("only Q", "Q n -> 7", Some("P _")),
        ("both", "P n -> 7; Q n -> 8", None),
    ] {
        let main = format!(
            "import std::Haskell
import h::Left::{{P}}
import h::Right::{{Q, make}}

pub main :: Int
main = case make (Haskell.fromInt 0) of {{ {body} }}
"
        );
        match missing {
            Some(missing) => assert_missing(label, &split, &main, missing, None),
            None => assert_exhaustive(label, &split, &main, "8"),
        }
    }
}

#[test]
fn adr0151_i2_unimported_constructors_do_not_shadow_emet_constructors() {
    let m = module_m("T(..)");
    let main = "import std::Haskell
import package::shapes::{E, B, C}
import h::{A, mk}

pick :: Maybe E -> Int
pick e = case e of { Just (B n) -> n; Just C -> 20; Nothing -> 30 }

pub main :: Int
main = pick (Just (B 7)) + pick (Just C) + pick Nothing + (case mk (Haskell.fromInt 1) of { A n -> 100; _ -> 200 })
";
    let project = Project::new(&[("M.hs", m.as_str())], main)
        .with_module("shapes", "pub data E = B Int | C\n");
    project.assert_runs("Emet constructors", "157");
}

#[test]
fn adr0151_i3_fully_exported_types_are_unchanged() {
    let m = module_m("T(..)");
    let hs = [("M.hs", m.as_str())];
    let branches = "case mk (Haskell.fromInt 0) of { Z n -> 1; A n -> 2; B n -> 3";
    assert_exhaustive(
        "all constructors",
        &hs,
        &program("T, mk", &format!("{branches} }}")),
        "3",
    );
    let project = Project::new(&hs, &program("T, mk", &format!("{branches}; _ -> 4 }}")));
    let diags = project.diagnostics();
    // The `_` is never chosen, which is an error (Emet ADR 0187).
    let unreachable: Vec<_> = diags
        .iter()
        .filter(|d| d.code().as_str() == "E07100")
        .map(|d| d.severity())
        .collect();
    assert_eq!(
        unreachable,
        [emet::diagnostic::Severity::Error],
        "{diags:#?}"
    );
}

#[test]
fn adr0151_i4_hidden_constructor_values_pass_through() {
    let m = module_m("T(A)");
    let hs = [("M.hs", m.as_str())];
    for (label, body, expected) in [
        (
            "wildcard",
            "case mk (Haskell.fromInt 0) of { A n -> 7; _ -> 9 }",
            "9",
        ),
        (
            "exported constructor",
            "case mk (Haskell.fromInt 5) of { A n -> Haskell.toInt n; _ -> 9 }",
            "5",
        ),
        (
            "variable",
            "case mk (Haskell.fromInt 0) of { t -> Haskell.toInt (code t) }",
            "300",
        ),
        (
            "made by Emet",
            "Haskell.toInt (code (A (Haskell.fromInt 5)))",
            "205",
        ),
    ] {
        assert_exhaustive(label, &hs, &program("T, A, mk, code", body), expected);
    }
}

#[test]
fn adr0151_i4_types_without_constructors_and_without_names() {
    let through = "import h::{mk, code}
import std::Haskell

through :: h::M::T -> hs::Prelude::Int
through t = code t

pub main :: Int
main = Haskell.toInt (through (mk (Haskell.fromInt 0)))
";
    let opaque = module_m("T");
    assert_runs("opaque type", &[("M.hs", &opaque)], through, "300");

    let unnamed = module_m("T").replace("(T, ", "(");
    let hs = [("M.hs", unnamed.as_str())];
    assert_rejected(
        "type without a name",
        &hs,
        through,
        "E02102",
        "through ::",
        "T",
        "",
    );
    assert_runs(
        "value of a type without a name",
        &hs,
        &program("mk, code", "Haskell.toInt (code (mk (Haskell.fromInt 0)))"),
        "300",
    );
}

/// A pattern of another type has one `E07100`, and the check for a missing `_` stays.
#[test]
fn adr0151_i1_pattern_of_another_type_is_reported_once() {
    let hs = [("M.hs", "module M (m) where\nm :: Maybe Int\nm = Nothing\n")];
    for (label, rest, warnings, missing) in [
        ("with `_`", "_ -> 2", 1, 0),
        ("without `_`", "Nothing -> 2", 2, 1),
    ] {
        let main = program("m", &format!("case m of {{ Just n -> 1; {rest} }}"));
        let diags = Project::new(&hs, &main).diagnostics();
        let count = |code: &str| diags.iter().filter(|d| d.code().as_str() == code).count();
        assert_eq!(count("E07100"), warnings, "{label}: {diags:#?}");
        assert_eq!(count("E02103"), missing, "{label}: {diags:#?}");
    }
}
