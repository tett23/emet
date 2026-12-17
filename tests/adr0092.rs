//! Emet ADR 0092: Higher-order QTT function multiplicities (`%1 ->`) and `std::Function.withLinear` / `withLinearEither`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use emet::diagnostic::{DiagnosticBag, Severity};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::numeric::BigInt;
use emet::stdlib::{lookup_qualified, parsed_stdlib_module};
use emet::syntax::{Multiplicity, parse_module};
use emet::typesys::{
    EffRow, RowTail, Ty, check_module_with_artifacts, format_scheme_for_hover, format_ty_for_hover,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn codes(bag: &DiagnosticBag) -> Vec<String> {
    bag.resolve()
        .iter()
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

fn check(src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module("adr0092.emet", src, &mut bag) {
        let _ = check_module_with_artifacts("adr0092.emet", src, &module, &mut bag);
    }
    bag
}

fn errors(src: &str) -> Vec<String> {
    check(src)
        .resolve()
        .iter()
        .filter(|d| d.severity() == Severity::Error)
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

fn top_level_types_of(src: &str) -> BTreeMap<String, String> {
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0092.emet", src, &mut bag).expect("parses");
    let artifacts = check_module_with_artifacts("adr0092.emet", src, &module, &mut bag);
    assert!(
        !bag.has_errors(false),
        "{src}\n{:?}",
        bag.resolve()
            .iter()
            .map(|d| format!("{}: {}", d.code().as_str(), d.message()))
            .collect::<Vec<_>>()
    );
    artifacts
        .top_level_schemes
        .iter()
        .map(|(n, s)| (n.clone(), format_scheme_for_hover(s)))
        .collect()
}

#[track_caller]
fn assert_passes(src: &str) {
    let got = check(src);
    assert!(
        !got.has_errors(false),
        "{src}\n{:?}",
        got.resolve()
            .iter()
            .map(|d| format!("{}: {}", d.code().as_str(), d.message()))
            .collect::<Vec<_>>()
    );
}

#[track_caller]
fn assert_rejects(src: &str, code: &str) {
    let got = errors(src);
    assert!(
        got.iter().any(|c| c == code),
        "{src}\nwant {code}, got {got:?}"
    );
}

fn eval(src: &str, entry: &str) -> Result<Value, Vec<String>> {
    compile_and_eval("adr0092.emet", src, entry, vec![], &EvalConfig::default())
        .map(|r| r.value)
        .map_err(|bag| codes(&bag))
}

#[test]
fn adr0092_i1_ty_fun_preserves_and_checks_multiplicity() {
    // 1. `lower_ty` and `format_ty_for_hover` preserve `%1 ->` and `%0 ->`.
    let sig_src = "\
linArg :: (Int %1 -> Int) -> Int
linArg f = f 10

erasedArg :: ({0 n :: Nat} -> Int) -> Int
erasedArg f = f 0
";
    let tys = top_level_types_of(sig_src);
    assert_eq!(
        tys.get("linArg").map(String::as_str),
        Some("(Int %1 -> Int) -> Int")
    );
    assert_eq!(
        tys.get("erasedArg").map(String::as_str),
        Some("({0 n :: Nat} -> Int) -> Int")
    );

    // 1b. Verify all 6 rows of `Display for Ty` and `format_ty_for_hover` (pure and impure).
    let eff_e = EffRow {
        effects: Vec::new(),
        tail: RowTail::Var("e".to_owned()),
    };
    let cases = [
        (
            None,
            Multiplicity::Zero,
            "(Int %0 -> Bool)",
            "Int %0 -> Bool",
            "(Int %0 -> <|e> Bool)",
            "Int %0 -> <|e> Bool",
        ),
        (
            None,
            Multiplicity::One,
            "(Int %1 -> Bool)",
            "Int %1 -> Bool",
            "(Int %1 -> <|e> Bool)",
            "Int %1 -> <|e> Bool",
        ),
        (
            None,
            Multiplicity::Many,
            "(Int -> Bool)",
            "Int -> Bool",
            "(Int -> <|e> Bool)",
            "Int -> <|e> Bool",
        ),
        (
            Some("x"),
            Multiplicity::Zero,
            "({0 x :: Int} -> Bool)",
            "{0 x :: Int} -> Bool",
            "({0 x :: Int} -> <|e> Bool)",
            "{0 x :: Int} -> <|e> Bool",
        ),
        (
            Some("x"),
            Multiplicity::One,
            "({1 x :: Int} -> Bool)",
            "{1 x :: Int} -> Bool",
            "({1 x :: Int} -> <|e> Bool)",
            "{1 x :: Int} -> <|e> Bool",
        ),
        (
            Some("x"),
            Multiplicity::Many,
            "((x :: Int) -> Bool)",
            "(x :: Int) -> Bool",
            "((x :: Int) -> <|e> Bool)",
            "(x :: Int) -> <|e> Bool",
        ),
    ];
    for (pname, mult, disp_pure, hover_pure, disp_imp, hover_imp) in cases {
        let pure_ty = Ty::Fun {
            multiplicity: mult,
            param_name: pname.map(str::to_owned),
            param: Box::new(Ty::Int),
            effect: EffRow::pure(),
            ret: Box::new(Ty::Bool),
        };
        assert_eq!(pure_ty.to_string(), disp_pure);
        assert_eq!(format_ty_for_hover(&pure_ty), hover_pure);

        let imp_ty = Ty::Fun {
            multiplicity: mult,
            param_name: pname.map(str::to_owned),
            param: Box::new(Ty::Int),
            effect: eff_e.clone(),
            ret: Box::new(Ty::Bool),
        };
        assert_eq!(imp_ty.to_string(), disp_imp);
        assert_eq!(format_ty_for_hover(&imp_ty), hover_imp);
    }

    // 2. Passing `(Int -> Int)` where `(Int %1 -> Int)` is expected must be rejected (`E02101`).
    let mismatch_many_to_one = "\
useLin :: (Int %1 -> Int) -> Int
useLin f = f 1

nonLin :: Int -> Int
nonLin x = x + x

bad :: Int
bad = useLin nonLin
";
    assert_rejects(mismatch_many_to_one, "E02101");

    // 3. Passing `(Int %1 -> Int)` where `(Int -> Int)` is expected must be rejected (`E02101`).
    let mismatch_one_to_many = "\
useNonLin :: (Int -> Int) -> Int
useNonLin f = f 1

linFn :: Int %1 -> Int
linFn x = x + 1

bad :: Int
bad = useNonLin linFn
";
    assert_rejects(mismatch_one_to_many, "E02101");

    // 4. Passing `(Int %1 -> Int)` where `(Int %1 -> Int)` is expected succeeds.
    let match_one = "\
useLin :: (Int %1 -> Int) -> Int
useLin f = f 1

linFn :: Int %1 -> Int
linFn x = x + 1

ok :: Int
ok = useLin linFn
";
    assert_passes(match_one);
    assert_eq!(eval(match_one, "ok"), Ok(Value::Int(BigInt::from_i64(2))));
}

#[test]
fn adr0092_i2_higher_order_linear_lambda_usage_checked() {
    // 1. Twice-used linear parameter in higher-order `%1 ->` lambda -> E02124.
    let dup_use = "\
import std::Function

acq :: Unit -> Int
acq _ = 10

rel :: Int %1 -> Unit
rel r = case r of { _ -> () }

badDup :: Int
badDup = Function.withLinear acq rel (\\r -> (r, r))
";
    assert_rejects(dup_use, "E02124");

    // 2. Unused linear parameter (`\\_ -> ()`) in higher-order `%1 ->` lambda -> E02124.
    let unused_rel = "\
import std::Function

acq :: Unit -> Int
acq _ = 10

badRel :: Int
badRel = Function.withLinear acq (\\_ -> ()) (\\r -> (r, 1))
";
    assert_rejects(unused_rel, "E02124");

    // 3. Unused linear parameter in `use` callback -> E02124.
    let unused_use = "\
import std::Function

acq :: Unit -> Int
acq _ = 10

rel :: Int %1 -> Unit
rel r = case r of { _ -> () }

badUse :: Int
badUse = Function.withLinear acq rel (\\r -> (1, 2))
";
    assert_rejects(unused_use, "E02124");

    // 4. Branch-inconsistent linear parameter usage in higher-order `%1 ->` lambda -> E02124.
    let branch_inconsistent = "\
useLin :: (Int %1 -> Int) -> Int
useLin f = f 3

badBranch :: Bool -> Int
badBranch b = useLin (\\r -> case b of {
  True -> r + 1
  False -> 0
})
";
    assert_rejects(branch_inconsistent, "E02124");

    // 5. Annotated `where` helper with `%1 ->` must also be QTT-checked.
    let bad_where = "\
badWhere :: Int -> Int
badWhere x = helper x
  where {
    helper :: Int %1 -> Int
    helper y = y + y
  }
";
    assert_rejects(bad_where, "E02124");

    // 6. Valid higher-order `%1 ->` lambda across all branches passes.
    let ok_branch = "\
useLin :: (Int %1 -> Int) -> Int
useLin f = f 3

okBranch :: Bool -> Int
okBranch b = useLin (\\r -> case b of {
  True -> r + 1
  False -> r + 2
})
";
    assert_passes(ok_branch);
}

#[test]
fn adr0092_i3_linear_closure_capture_and_with_linear_either() {
    // 1. Capturing a `1`-multiplicity variable in a non-linear closure argument -> E02125.
    let capture_in_nonlin_arg = "\
useNonLinear :: (Unit -> Int) -> Int
useNonLinear f = f ()

badCapture :: Int %1 -> Int
badCapture r = useNonLinear (\\_ -> r)
";
    assert_rejects(capture_in_nonlin_arg, "E02125");

    // 2. Capturing a `1`-multiplicity variable in a closure stored in a data structure -> E02125.
    let capture_in_tuple = "\
badEscape :: Int %1 -> (Unit -> Int, Int)
badEscape r = ((\\_ -> r), 1)
";
    assert_rejects(capture_in_tuple, "E02125");

    // 3. Capturing a `1`-multiplicity variable in a returned closure or multi-call `where` helper -> E02125.
    let capture_in_return = "\
badReturn :: Int %1 -> (Unit -> Int)
badReturn r = \\_ -> r
";
    assert_rejects(capture_in_return, "E02125");

    let capture_in_multi_call_where = "\
badWhereCap :: Int %1 -> Int
badWhereCap r = callTwice (\\_ -> r)
  where {
    callTwice :: (Unit -> Int) -> Int
    callTwice f = f () + f ()
  }
";
    assert_rejects(capture_in_multi_call_where, "E02125");

    // 3b. Capturing a `1`-multiplicity variable in an immediately-applied lambda or `%1 ->` closure parameter passes.
    let ok_capture_linear_or_immediate = "\
applyOnce :: (Unit -> Int) %1 -> Int
applyOnce f = f ()

okLinArg :: Int %1 -> Int
okLinArg r = applyOnce (\\_ -> r)

okImmediate :: Int %1 -> Int
okImmediate r = (\\x -> r + x) 5

main :: Int
main = okLinArg 10 + okImmediate 20
";
    assert_passes(ok_capture_linear_or_immediate);
    assert_eq!(
        eval(ok_capture_linear_or_immediate, "main"),
        Ok(Value::Int(BigInt::from_i64(35)))
    );

    // 4. `withLinear` and `withLinearEither` (both `Left` and `Right`) evaluate `release` once and return expected values.
    let runtime_src = "\
import std::Function
import std::Effect
import std::Either

logEvent :: String -> <State (List String)> Unit
logEvent msg = Effect.modify (\\xs -> xs ++ [msg])

consumeInt :: Int %1 -> <State (List String)> Unit
consumeInt r = logEvent (\"rel:\" ++ show r)

testLinear :: (Int, List String)
testLinear = Effect.runState [] (\\_ ->
  Function.withLinear
    (\\_ -> case logEvent \"acq\" of { () -> 42 })
    consumeInt
    (\\r -> case logEvent \"use\" of { () -> (r, 99) })
)

testLeft :: (Either String Int, List String)
testLeft = Effect.runState [] (\\_ ->
  Function.withLinearEither
    (\\_ -> case logEvent \"acq\" of { () -> 10 })
    consumeInt
    (\\r -> case logEvent \"use-left\" of { () -> Either.Left (r, \"err\") })
)

testRight :: (Either String Int, List String)
testRight = Effect.runState [] (\\_ ->
  Function.withLinearEither
    (\\_ -> case logEvent \"acq\" of { () -> 20 })
    consumeInt
    (\\r -> case logEvent \"use-right\" of { () -> Either.Right (r, 77) })
)

main :: Bool
main = testLinear == (99, [\"acq\", \"use\", \"rel:42\"])
  && testLeft == (Either.Left \"err\", [\"acq\", \"use-left\", \"rel:10\"])
  && testRight == (Either.Right 77, [\"acq\", \"use-right\", \"rel:20\"])
";
    assert_passes(runtime_src);
    assert_eq!(eval(runtime_src, "main"), Ok(Value::Bool(true)));
}

#[test]
fn adr0092_a1_a2_stdlib_function_and_regression() {
    // 1. `std::Function` exports `withLinear` and `withLinearEither` with `%1 ->`.
    let wl = lookup_qualified("Function", "withLinear").expect("Function.withLinear registered");
    assert_eq!(wl.arity, 3);
    assert!(
        wl.signature.contains("%1 ->"),
        "withLinear sig must contain `%1 ->`: {}",
        wl.signature
    );
    let wle = lookup_qualified("Function", "withLinearEither")
        .expect("Function.withLinearEither registered");
    assert_eq!(wle.arity, 3);
    assert!(
        wle.signature.contains("%1 ->"),
        "withLinearEither sig must contain `%1 ->`: {}",
        wle.signature
    );

    let func_mod = parsed_stdlib_module("Function").expect("parse stdlib/Function.emet");
    let func_src = fs::read_to_string(repo_root().join("stdlib/Function.emet"))
        .expect("read stdlib/Function.emet");
    let mut bag = DiagnosticBag::new();
    let _ = check_module_with_artifacts("stdlib/Function.emet", &func_src, func_mod, &mut bag);
    assert!(
        !bag.has_errors(false),
        "stdlib/Function.emet type check errors: {:?}",
        bag.resolve()
            .iter()
            .map(|d| format!("{}: {}", d.code().as_str(), d.message()))
            .collect::<Vec<_>>()
    );

    // 2. `E02124` and `E02125` are registered in `DiagnosticRegistry::builtin()`.
    let registry = DiagnosticRegistry::builtin();
    let detail = run_explain(registry, &["E02124".into(), "E02125".into()]);
    assert_eq!(detail.exit_code, 0, "explain stderr: {}", detail.stderr);
    assert!(detail.stdout.contains("E02124:"));
    assert!(detail.stdout.contains("E02125:"));

    // 3. Docs check: ADR 0092 accepted & specs linked.
    let root = repo_root();
    let adr =
        fs::read_to_string(root.join("docs/adr/0092-higher-order-qtt-function-multiplicities.md"))
            .expect("read ADR 0092");
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    assert!(
        adr.lines().any(|line| line == "Status: accepted"),
        "ADR 0092 Status must be updated to accepted"
    );
    assert!(
        specs.contains("adr/0092-higher-order-qtt-function-multiplicities.md"),
        "docs/specifications.md must link to ADR 0092"
    );
}
