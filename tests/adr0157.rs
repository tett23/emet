//! Emet ADR 0157: the functions of the standard library give the same value on the
//! evaluator, the mSSA VM, and the native target, and a build rejects a function that the
//! target cannot run at the place that names it. `tests/adr0157_wasm.rs` runs the same rows
//! on wasm32-wasip1.

#[path = "adr0157/common.rs"]
#[allow(dead_code)]
mod common;

use std::collections::BTreeSet;

use common::{
    APPENDS, CONSTRUCTORS, LENGTHS, SAME_NAME, Target, build, build_and_run, check_callback_order,
    check_expressions, check_large_rows, check_random_programs, check_rejected_rows,
    check_value_rows, constructor_rows, evaluate, excluded, integer, native, program, rows,
    unsupported, value_rows,
};
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::DiagnosticBag;
use emet::eval::{EvalConfig, Value, compile_and_eval};

/// The functions that the mSSA VM gets in the second stage of ADR 0157, although native and
/// Wasm programs already run them.
const LATER_ON_VM: [&str; 10] = [
    "List.range",
    "String.fromInt",
    "String.fromNat",
    "Bits.bitAnd",
    "Bits.bitOr",
    "Bits.bitXor",
    "Bits.shiftL",
    "Bits.shiftR",
    "Bits.unsignedShiftR",
    "Bits.wrappingShiftL",
];

fn vm(source: &str) -> Result<i64, String> {
    compile_and_run_compiled(
        "main.emet",
        source,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map_err(|bag| format!("{:?}", bag.resolve()))
    .and_then(|r| integer(&r.value))
}

/// Runs `check` on the native target of the host. CI has one.
fn on_native(check: impl FnOnce(Target)) {
    match native() {
        Some(target) => check(target),
        None if cfg!(target_os = "linux") => panic!("CI must run the rows on a native target"),
        None => {}
    }
}

fn run_native(target: Target) -> impl Fn(&str) -> Result<i64, String> + Sync {
    move |source| build_and_run(target, source, &[])
}

#[test]
fn adr0157_i1_every_pure_export_is_listed() {
    let exports: BTreeSet<&str> = emet::stdlib::pure_exports().map(|e| e.canonical).collect();
    let known: BTreeSet<&str> = emet::stdlib::all_exported_signatures()
        .iter()
        .map(|e| e.canonical)
        .collect();
    let rows = rows();
    let excluded = excluded();
    let listed: BTreeSet<&str> = rows.iter().map(|r| r.function.as_str()).collect();
    let left_out: BTreeSet<&str> = excluded.iter().map(|e| e.0.as_str()).collect();

    let missing: Vec<_> = exports
        .iter()
        .filter(|name| !listed.contains(*name) && !left_out.contains(*name))
        .collect();
    assert!(
        missing.is_empty(),
        "write a row in tests/adr0157/cases.tsv for {missing:?}"
    );
    let unknown: Vec<_> = listed
        .union(&left_out)
        .filter(|n| !known.contains(*n))
        .collect();
    assert!(unknown.is_empty(), "no such functions: {unknown:?}");
    let both: Vec<_> = listed.intersection(&left_out).collect();
    assert!(both.is_empty(), "listed and excluded: {both:?}");
    for (name, reason, adr) in &excluded {
        assert!(!reason.is_empty(), "{name} has no reason");
        assert!(adr.starts_with("ADR "), "{name} names no ADR");
    }

    // A function without a definition could give one of these values by chance.
    const EMPTY: [&str; 6] = ["\"0\"", "\"\"", "\"''\"", "\"[]\"", "\"none\"", "\"no\""];
    let only_empty: Vec<_> = listed
        .iter()
        .filter(|name| {
            rows.iter()
                .filter(|r| r.function == **name)
                .all(|r| EMPTY.contains(&r.expected.as_str()))
        })
        .collect();
    assert!(only_empty.is_empty(), "only empty values: {only_empty:?}");
}

#[test]
fn adr0157_i2_a1_table_agrees_on_every_backend() {
    let rows = value_rows();
    check_value_rows("evaluator", &rows, evaluate);
    let (later, on_vm): (Vec<_>, Vec<_>) = rows
        .iter()
        .cloned()
        .partition(|r| LATER_ON_VM.contains(&r.function.as_str()));
    check_value_rows("VM", &on_vm, vm);
    for row in later {
        let source = program(&format!(
            "pub main :: Int\nmain = String.length ({})\n",
            row.expression
        ));
        let error = vm(&source).expect_err(&row.function);
        assert!(error.contains(&row.function), "{error}");
    }
    on_native(|target| check_value_rows("native", &rows, run_native(target)));
}

/// Native and Wasm programs have no `Rat`, so the table has no values for these functions.
#[test]
fn adr0157_i2_rational_functions_agree_on_the_vm() {
    const VALUES: &str = "\
import std::Int
import std::List
import std::Ratio
import std::String

values :: List Rat
values = [-7 / 2, -10 / 3, -1 / 2, 0, 1 / 3, 1 / 2, 5 / 2, 8 / 3, 4]

zero :: Rat
zero = 0

";
    let on_values = |function, expected| {
        let expression = format!("List.map Ratio.{function} values");
        ("List Int", expression, Ok(expected))
    };
    let row = |ty, expression: &str, expected| (ty, expression.to_owned(), expected);
    let rows = [
        on_values("floor", "[-4, -4, -1, 0, 0, 0, 2, 2, 4]"),
        on_values("ceiling", "[-3, -3, 0, 0, 1, 1, 3, 3, 4]"),
        on_values("truncate", "[-3, -3, 0, 0, 0, 0, 2, 2, 4]"),
        on_values("round", "[-4, -3, -1, 0, 0, 1, 3, 3, 4]"),
        on_values("numerator", "[-7, -10, -1, 0, 1, 1, 5, 8, 4]"),
        on_values("denominator", "[2, 3, 2, 1, 3, 2, 2, 3, 1]"),
        row(
            "(Int, Rat)",
            "Ratio.properFraction (-7 / 2)",
            Ok("(-3, -1/2)"),
        ),
        row("(Int, Rat)", "Ratio.properFraction 4", Ok("(4, 0)")),
        row("Rat", "Ratio.recip (-2 / 3)", Ok("-3/2")),
        row("Rat", "Ratio.recip zero", Err("E04103")),
        row("Maybe Rat", "Ratio.make 6 (0 - 4)", Ok("Just -3/2")),
        row("Maybe Rat", "Ratio.make 1 0", Ok("Nothing")),
        row("Rat", "Ratio.fromInt 3", Ok("3")),
        row("Rat", "Int.toRat (0 - 3)", Ok("-3")),
        row(
            "List String",
            "List.map String.fromRat [0, -3, 1 / 2, -1 / 8, 1 / 3, 200000 / 3, 1 / 300, 1.05]",
            Ok(
                "[\"0\", \"-3\", \"0.5\", \"-0.125\", \"0.33333333333333333\", \
                \"66666.666666666667\", \"0.0033333333333333333\", \"1.05\"]",
            ),
        ),
        row(
            "Int",
            "String.length (String.fromRat (1 / 2 ** 1000))",
            Ok("1002"),
        ),
        row("String", "String.fromRat (1 / 2 ** 1001)", Err("E04108")),
    ];
    let code = |bag: DiagnosticBag| bag.resolve()[0].code().to_string();
    for (ty, expression, expected) in rows {
        let source =
            |ty, body: &str| format!("{VALUES}result :: {ty}\nresult = {expression}\n{body}");
        let (config, build) = (EvalConfig::default(), BuildConfig::default());
        let plain = source(ty, "");
        let shown = source(ty, "\npub main :: String\nmain = show result\n");
        let tree = |source: &str, name| {
            compile_and_eval("main.emet", source, name, vec![], &config)
                .map(|run| run.value)
                .map_err(code)
        };
        let vm = compile_and_run_compiled("main.emet", &plain, "result", vec![], &config, &build)
            .map(|run| run.value)
            .map_err(code);
        assert_eq!(
            tree(&shown, "main"),
            expected
                .map(|text| Value::String(text.to_owned()))
                .map_err(str::to_owned),
            "{expression}"
        );
        assert_eq!(vm, tree(&plain, "result"), "{expression}");
    }
}

const FLOOR: &str = "\
import std::Prelude
import std::Ratio

down :: Rat -> Int
down r = Ratio.floor r

refer :: a -> Int
refer _ = 1

pub main :: Int
main = refer down
";

#[test]
fn adr0157_i3_i4_unsupported_is_rejected() {
    on_native(|target| {
        check_rejected_rows(target);

        let stderr = build(target, FLOOR, &[]).expect_err("must stop").stderr;
        assert_eq!(unsupported(&stderr), [("Ratio.floor".to_owned(), 5)]);
        assert!(stderr.contains("main.emet:5:10"), "{stderr}");

        // A body of the standard library uses the function: the place is the user's name.
        let through = "import std::Prelude\nimport std::List\n\n\
                       pub main :: Int\nmain = List.elem 2 [1, 2] ? 1 : 0\n";
        let stderr = build(target, through, &[]).expect_err("must stop").stderr;
        assert_eq!(unsupported(&stderr), [("eq".to_owned(), 5)]);

        // `down` is not reached.
        let unused = FLOOR.replace("main = refer down", "main = refer 5");
        assert_eq!(build_and_run(target, &unused, &[]), Ok(1));
    });
    assert_eq!(evaluate(FLOOR), Ok(1));
    for (call, name) in [
        ("Map.size (Map.singleton 1 5)", "Map.singleton"),
        ("List.length (List.sort [2, 1])", "List.sort"),
        ("fromBool (Char.isAlpha 'a')", "Char.isAlpha"),
        ("String.length (String.toUpper \"a\")", "String.toUpper"),
    ] {
        let source = program(&format!("pub main :: Int\nmain = {call}\n"));
        let error = vm(&source).expect_err(call);
        assert!(error.contains(name), "{call}: {error}");
    }
}

#[test]
fn adr0157_i5_list_and_string_append() {
    check_expressions("evaluator", APPENDS, evaluate);
    check_expressions("VM", APPENDS, vm);
    on_native(|target| check_expressions("native", APPENDS, run_native(target)));

    let signed =
        "app :: a -> a -> a\napp a b = a ++ b\n\npub main :: String\nmain = app \"a\" \"b\"\n";
    let codes: Vec<String> = {
        let mut bag = emet::diagnostic::DiagnosticBag::new();
        let module = emet::syntax::parse_module("main.emet", signed, &mut bag).expect("parse");
        emet::typesys::check_module_full("main.emet", signed, &module, &mut bag);
        bag.resolve()
            .iter()
            .map(|d| d.code().as_str().to_owned())
            .collect()
    };
    assert!(codes.iter().any(|c| c == "E02101"), "{codes:?}");
}

#[test]
fn adr0157_i6_lengths_count_characters() {
    check_expressions("evaluator", LENGTHS, evaluate);
    check_expressions("VM", LENGTHS, vm);
    on_native(|target| check_expressions("native", LENGTHS, run_native(target)));
}

#[test]
fn adr0157_i7_qualified_constructors() {
    let covered: BTreeSet<&str> = CONSTRUCTORS.iter().map(|c| c.0).collect();
    let public: BTreeSet<String> = emet::stdlib::parsed_stdlib_modules()
        .expect("the standard library")
        .values()
        .flat_map(public_constructors)
        .collect();
    let missing: Vec<_> = public
        .iter()
        .filter(|name| !covered.contains(name.as_str()))
        .collect();
    assert!(missing.is_empty(), "no row for {missing:?}");

    let rows = constructor_rows();
    check_expressions("evaluator", &rows, evaluate);
    check_expressions("VM", &rows, vm);
    assert_eq!(evaluate(SAME_NAME), Ok(1123));
    assert_eq!(vm(SAME_NAME), Ok(1123));
    on_native(|target| {
        check_expressions("native", &rows, run_native(target));
        assert_eq!(build_and_run(target, SAME_NAME, &[]), Ok(1123));
    });
}

fn public_constructors(module: &emet::syntax::Module) -> Vec<String> {
    use emet::syntax::{Decl, VisibilitySpec};
    module
        .decls
        .iter()
        .filter_map(|decl| match &decl.node {
            Decl::Data {
                vis: VisibilitySpec::Pub,
                ctors,
                ..
            } => Some(ctors),
            _ => None,
        })
        .flatten()
        .map(|ctor| ctor.node.name.clone())
        .collect()
}

#[test]
fn adr0157_i9_large_inputs() {
    check_large_rows("evaluator", evaluate);
    check_large_rows("VM", vm);
    on_native(|target| check_large_rows("native", run_native(target)));
}

/// The VM cannot lower the handler, and shares the functions with the evaluator.
#[test]
fn adr0157_i10_callback_order() {
    on_native(check_callback_order);
}

const TWO_UNSUPPORTED: &str = "\
import std::Prelude
import std::Ratio

refer :: a -> Int
refer _ = 1

up :: Rat -> Int
up r = Ratio.ceiling r

down :: Rat -> Int
down r = Ratio.floor r

pub main :: Int
main = refer down + refer up + refer down
";

#[test]
fn adr0157_i11_all_unsupported_are_reported() {
    on_native(|target| {
        let stderr = build(target, TWO_UNSUPPORTED, &[])
            .expect_err("must stop")
            .stderr;
        assert_eq!(
            unsupported(&stderr),
            [
                ("Ratio.ceiling".to_owned(), 8),
                ("Ratio.floor".to_owned(), 11)
            ]
        );
    });
}

#[test]
fn adr0157_a2_random_inputs() {
    check_random_programs(|source| {
        match vm(source) {
            Ok(0) => {}
            other => return other.map_err(|e| format!("VM: {e}")),
        }
        match native() {
            Some(target) => build_and_run(target, source, &[]),
            None => Ok(0),
        }
    });
}
