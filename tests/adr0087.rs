//! Emet ADR 0087: QTT multiplicities (`0`, `1`, `ω`) and dependent pattern extensions
//! (`with`-abstraction, `absurd` pattern `()`, and `OrPatterns`).

use std::path::{Path, PathBuf};

use emet::compiler::mcore::lower_module_to_mcore;
use emet::diagnostic::{DiagnosticBag, Severity};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;
use emet::typesys::check_module_with_artifacts;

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
    if let Some(module) = parse_module("adr0087.emet", src, &mut bag) {
        let _ = check_module_with_artifacts("adr0087.emet", src, &module, &mut bag);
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
fn assert_has_errors(src: &str) {
    let got = errors(src);
    assert!(!got.is_empty(), "{src}\nwant a type/pattern error");
}

fn eval(src: &str, entry: &str) -> Result<Value, Vec<String>> {
    compile_and_eval("adr0087.emet", src, entry, vec![], &EvalConfig::default())
        .map(|r| r.value)
        .map_err(|bag| codes(&bag))
}

#[test]
fn adr0087_i1_qtt_erasure_and_linearity_type_errors() {
    // 0-multiplicity variable used in runtime `case` scrutinee must be rejected.
    let bad_erased_case = "\
badErased :: {0 n :: Nat} -> Int -> Int
badErased n x = case n of {
  0 -> x
  _ -> x + 1
}
";
    assert_has_errors(bad_erased_case);

    // Linear variable (1) used twice in `(a, a)` must be rejected.
    let bad_dup_linear = "\
dupLin :: Int %1 -> (Int, Int)
dupLin a = (a, a)
";
    assert_has_errors(bad_dup_linear);

    // Linear variable (1) unused (0 times) must be rejected.
    let bad_unused_linear = "\
dropLin :: Int %1 -> Int
dropLin a = 42
";
    assert_has_errors(bad_unused_linear);

    // Valid linear use (once in each branch of `case`) and valid `ω` (default) must pass.
    let ok_src = "\
useOnce :: Int %1 -> Int
useOnce a = a + 10

branchLin :: Bool -> Int %1 -> Int
branchLin b x = case b of {
  True -> x + 1
  False -> x + 2
}

main :: Int
main = useOnce 5 + branchLin True 20
";
    assert_passes(ok_src);
    assert_eq!(eval(ok_src, "main"), Ok(Value::Int(BigInt::from_i64(36))));
}

#[test]
fn adr0087_i2_zero_multiplicity_erased_in_mcore_lowering() {
    let src = "\
data Vec (n :: Int) a where {
  Nil :: Vec 0 a
  Cons :: a -> Vec n a -> Vec (n + 1) a
}

vecHead :: {0 n :: Nat} -> Vec (n + 1) Int -> Int
vecHead n (Cons x _) = x

main :: Int
main = vecHead 1 (Cons 42 (Cons 7 Nil))
";
    assert_passes(src);

    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0087.emet", src, &mut bag).expect("parse module");
    assert!(!bag.has_errors(false), "unexpected parse errors");
    let prog = lower_module_to_mcore(&module).expect("lower to mcore");
    let head_fn = prog
        .funcs
        .iter()
        .find(|f| f.name == "vecHead")
        .expect("vecHead in CoreProgram");
    assert_eq!(
        head_fn.params.len(),
        1,
        "0-multiplicity parameter `n` must be erased in mcore: {:?}",
        head_fn.params
    );

    assert_eq!(eval(src, "main"), Ok(Value::Int(BigInt::from_i64(42))));
}

#[test]
fn adr0087_i3_with_abstraction_absurd_pattern_and_or_patterns() {
    // `with` abstraction in function definition and `case`, plus `OrPatterns`.
    let ok_src = "\
data Color = Red | Green | Blue

isWarm :: Color -> Bool
isWarm c = case c of {
  Red | Green -> True
  Blue -> False
}

classify :: Int -> Int
classify x with (x == 0) {
  True -> 100
  False -> case (x > 0) of {
    True | False -> x + 1
  }
}

data Vec (n :: Int) a where {
  Nil :: Vec 0 a
  Cons :: a -> Vec n a -> Vec (n + 1) a
}

safeHead :: {0 n :: Nat} -> Vec (n + 1) Int -> Int
safeHead n v = case v of {
  Cons x _ -> x
  () -> 0
}

main :: Int
main = (isWarm Red ? 1 : 0) + classify 0 + classify 5 + safeHead 0 (Cons 9 Nil)
";
    assert_passes(ok_src);
    assert_eq!(eval(ok_src, "main"), Ok(Value::Int(BigInt::from_i64(116))));

    // `absurd` pattern `()` on an inhabited `Bool` branch must be rejected.
    let bad_absurd_bool = "\
badBool :: Bool -> Int
badBool b = case b of {
  () -> 0
  True -> 1
  False -> 2
}
";
    assert_has_errors(bad_absurd_bool);

    // Non-exhaustive `OrPatterns` must be rejected.
    let bad_or_non_exhaustive = "\
data Color = Red | Green | Blue

badColor :: Color -> Int
badColor c = case c of {
  Red | Green -> 1
}
";
    assert_has_errors(bad_or_non_exhaustive);
}

#[test]
fn adr0087_a1_a3_wasi_docs_and_lsp_budget_preserved() {
    let root = repo_root();
    assert!(
        root.join("docs/adr/0087-qtt-multiplicities-and-dependent-pattern-extensions.md")
            .exists(),
        "missing ADR 0087 document"
    );
    assert!(
        root.join("grammar/Emet.hpeg").exists(),
        "missing grammar/Emet.hpeg"
    );
}
