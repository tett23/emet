use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::{Diagnostic, DiagnosticBag};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;

fn check(source: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module("adr0052.emet", source, &mut bag) {
        emet::check::check_module("adr0052.emet", source, &module, &mut bag);
    }
    bag
}

fn evaluate(source: &str) -> Result<Value, Vec<Diagnostic>> {
    compile_and_eval(
        "adr0052.emet",
        source,
        "main",
        Vec::new(),
        &EvalConfig::default(),
    )
    .map(|result| result.value)
    .map_err(|bag| bag.resolve())
}

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

#[test]
fn adr0052_i1_a1_pure_adapters() {
    let positive = r#"
import std::Data::Profunctor
inc :: Int -> Int
inc x = x + 1
twice :: Int -> Int
twice x = x * 2
pub main :: Int
main = Profunctor.dimap inc twice inc 3
"#;
    assert_eq!(evaluate(positive).unwrap(), int(10));
    let compiled = compile_and_run_compiled(
        "adr0052.emet",
        positive,
        "main",
        Vec::new(),
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .unwrap();
    assert_eq!(compiled.value, int(10));

    let adapter = r#"
import std::Data::Profunctor
import std::Data::Functor::Contravariant

effect Tick {
  tick :: Int -> Int
}
tickOnce :: Int -> <Tick> Int
tickOnce n = perform tick n
identity :: Int -> Int
identity n = n
nonzero :: Int -> Bool
nonzero n = n /= 0
"#;

    for (expr, output) in [
        ("Profunctor.dimap tickOnce identity identity", "Int -> Int"),
        ("Profunctor.dimap identity tickOnce identity", "Int -> Int"),
        ("Profunctor.lmap tickOnce identity", "Int -> Int"),
        ("Profunctor.rmap tickOnce identity", "Int -> Int"),
        (
            "Contravariant.contramap tickOnce (Predicate nonzero)",
            "Predicate Int",
        ),
    ] {
        let source = format!("{adapter}\nmain :: Unit -> <Tick> ({output})\nmain () = {expr}\n");
        let errors = check(&source).resolve();
        assert!(
            errors
                .iter()
                .any(|diag| diag.message().contains("effect") && diag.code().as_str() == "E04001"),
            "{expr}: {errors:?}"
        );
        assert!(
            !errors.iter().any(|diag| diag.code().as_str() == "E02902"),
            "{errors:?}"
        );
    }
}

#[test]
fn adr0052_i2_extract_duplicate() {
    let source = r#"
import std::Control::Comonad
main :: (NonEmpty Int, Int)
main = (
  Comonad.extract (Comonad.duplicate (NonEmpty 10 [20])),
  Comonad.extract (Comonad.extract (Comonad.duplicate (NonEmpty 10 [20])))
)
"#;
    let xs = Value::Data {
        type_name: "NonEmpty".into(),
        ctor_name: "NonEmpty".into(),
        type_module: None,
        fields: vec![int(10), Value::List(vec![int(20)])],
        field_names: None,
    };
    assert_eq!(evaluate(source).unwrap(), Value::Tuple(vec![xs, int(10)]));
}

#[test]
fn adr0052_i3_immediate_effects() {
    let source = r#"
import std::Data::Bifunctor
import std::Control::Comonad

effect Tick {
  tick :: Int -> Int
}

tickOnce :: Int -> <Tick> Int
tickOnce n = perform tick n
tickPair :: (Int, Int) -> <Tick> Int
tickPair (first, second) = perform tick (first + second)
bif :: Unit -> <Tick> (Int, Int)
bif () = Bifunctor.bimap tickOnce tickOnce (1, 2)
com :: Unit -> <Tick> (Int, Int)
com () = Comonad.extend tickPair (1, 2)
main :: ((Int, Int), (Int, Int))
main = (
  handle (bif ()) with {
    return value -> value
    tick n -> resume (n + 10)
  },
  handle (com ()) with {
    return value -> value
    tick n -> resume (n + 20)
  }
)
"#;
    let accepted = check(source);
    assert!(!accepted.has_errors(false), "{:?}", accepted.resolve());
    assert_eq!(
        evaluate(source).unwrap(),
        Value::Tuple(vec![
            Value::Tuple(vec![int(11), int(12)]),
            Value::Tuple(vec![int(1), int(23)])
        ])
    );
    let inferred_effect = source.replace("Unit -> <Tick>", "Unit ->");
    let inferred = check(&inferred_effect);
    assert!(!inferred.has_errors(false), "{:?}", inferred.resolve());
    assert_eq!(
        evaluate(&inferred_effect).unwrap(),
        evaluate(source).unwrap()
    );

    let explicit_pure = source.replace("Unit -> <Tick>", "Unit -> <>");
    let errors = check(&explicit_pure).resolve();
    assert!(
        errors
            .iter()
            .filter(|diag| diag.message().contains("effect"))
            .count()
            >= 2,
        "{errors:?}"
    );
}
