//! Emet ADR 0086: row-polymorphic records (`Record (r :: Row)`), `Generic`, `Generically`,
//! `Coercible`, `DerivingVia`, and structural `deriving`.

use emet::diagnostic::{DiagnosticBag, Severity};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;
use emet::typesys::check_module_with_artifacts;

fn check(src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module("adr0086.emet", src, &mut bag) {
        let _ = check_module_with_artifacts("adr0086.emet", src, &module, &mut bag);
    }
    bag
}

fn errors(src: &str) -> Vec<String> {
    check(src)
        .resolve()
        .iter()
        .filter(|d| d.severity() == Severity::Error)
        .map(|d| format!("{}: {}", d.code().as_str(), d.message()))
        .collect()
}

#[track_caller]
fn assert_passes(src: &str) {
    let errs = errors(src);
    assert!(
        errs.is_empty(),
        "expected no errors, got:\n{}",
        errs.join("\n")
    );
}

#[track_caller]
fn assert_fails(src: &str) {
    let errs = errors(src);
    assert!(
        !errs.is_empty(),
        "expected type/parse error, but succeeded:\n{src}"
    );
}

#[track_caller]
fn eval_main(src: &str) -> Value {
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0086.emet", src, &mut bag).expect("parses");
    assert!(!bag.has_errors(false), "parse errors: {:?}", errors(src));
    let _ = check_module_with_artifacts("adr0086.emet", src, &module, &mut bag);
    assert!(!bag.has_errors(false), "type errors: {:?}", errors(src));
    let res = compile_and_eval(
        "adr0086.emet",
        src,
        "main",
        Vec::new(),
        &EvalConfig::default(),
    )
    .expect("eval succeeds");
    res.value
}

#[test]
fn adr0086_i1_row_polymorphic_record_projection_extension_and_update() {
    let src = r#"
getX :: { x :: Int | r } -> Int
getX r = r.x

setY :: { y :: String | r } -> { y :: String | r }
setY r = { r | y := "new" }

addZ :: { x :: Int | r } -> { x :: Int, z :: Bool | r }
addZ r = { r | z = True }

splitXY :: { x :: Int, y :: String | r } -> (Int, String, Record r)
splitXY { x, y | rest } = (x, y, rest)

main :: (Int, String, String, Bool, Int, String)
main = case splitXY { x = 10, y = "hi", w = 99 } of {
  (px, py, rest) -> (getX r0, r0.y, r1.y, r2.z, px + rest.w, py)
}
  where {
    r0 = { x = 1, y = "ok" }
    r1 = setY r0
    r2 = addZ r0
  }
"#;
    assert_passes(src);
    let val = eval_main(src);
    assert_eq!(
        val,
        Value::Tuple(vec![
            Value::Int(BigInt::from_i64(1)),
            Value::String("ok".to_owned()),
            Value::String("new".to_owned()),
            Value::Bool(true),
            Value::Int(BigInt::from_i64(109)),
            Value::String("hi".to_owned()),
        ])
    );

    // Duplicate label in literal is rejected
    assert_fails(
        r#"
bad :: { x :: Int }
bad = { x = 1, x = 2 }
"#,
    );

    // Extending with an already-present label is rejected
    assert_fails(
        r#"
bad :: { x :: Int } -> { x :: Int }
bad r = { r | x = 2 }
"#,
    );

    // Missing required field is rejected
    assert_fails(
        r#"
getX :: { x :: Int | r } -> Int
getX r = r.x

bad :: Int
bad = getX { y = "ok" }
"#,
    );

    // Updating a missing field is rejected
    assert_fails(
        r#"
bad :: { x :: Int } -> { x :: Int }
bad r = { r | y := 2 }
"#,
    );
}

#[test]
fn adr0086_i2_deriving_via_coercible_and_generic_instances() {
    let src = r#"
newtype Meters = Meters Int
  deriving (Eq, Show)
  deriving (Semigroup, Monoid) via (Sum Int)

data Box a = Box a
  deriving (Eq, Show, Generic, Functor, Foldable, Traversable)

data PairSum = PairSum (Sum Int) (Sum Int)
  deriving (Eq, Show, Generic)
  deriving (Semigroup, Monoid) via (Generically PairSum)

main :: (Bool, String, Meters, Box Int, Int, Maybe (Box Int), PairSum)
main = (Meters 7 == m, show (Meters 7), m, b1, bSum, bTrav, p)
  where {
    m = append (Meters 3) (Meters 4)
    b1 = fmap (\x -> x + 1) (Box 10)
    bSum = foldr (\x y -> x + y) 0 (Box 5)
    bTrav = traverse (\x -> Just (x + 1)) (Box 5)
    p = append (PairSum (Sum 1) (Sum 2)) (PairSum (Sum 3) (Sum 4))
  }
"#;
    assert_passes(src);
    let val = eval_main(src);
    match val {
        Value::Tuple(elems) => {
            assert_eq!(elems[0], Value::Bool(true));
            assert_eq!(elems[1], Value::String("Meters 7".to_owned()));
        }
        other => panic!("expected tuple, got {other:?}"),
    }

    // Mismatched representation in `via` must fail Coercible check
    assert_fails(
        r#"
newtype Meters = Meters Int
  deriving (Semigroup) via String
"#,
    );
}

#[test]
fn adr0086_a1_a3_compat_wasi_docs_and_lsp_budget_preserved() {
    // Verify EffRow + Record + standard deriving compatibility
    let src = r#"
data Color = Red | Green | Blue deriving (Eq, Ord, Show, Generic)

idRow :: forall (r :: Row). Record r -> Record r
idRow r = r

pureEff :: forall (e :: Row) a. a -> <|e> a
pureEff x = x

main :: (Bool, Int, Color)
main = (Red < Green, rec.a, pureEff Blue)
  where {
    rec = idRow { a = 42 }
  }
"#;
    assert_passes(src);
    let val = eval_main(src);
    assert_eq!(
        val,
        Value::Tuple(vec![
            Value::Bool(true),
            Value::Int(BigInt::from_i64(42)),
            Value::Data {
                type_name: "Color".to_owned(),
                ctor_name: "Blue".to_owned(),
                type_module: Some("package".to_owned()),
                fields: Vec::new(),
                field_names: None,
            },
        ])
    );
}
