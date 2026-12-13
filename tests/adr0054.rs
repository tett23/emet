//! ADR 0054: polymorphic functions receive the standard class instance chosen
//! by the type checker, in both the direct evaluator and mSSA.

use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::Diagnostic;
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;

fn direct(source: &str) -> Result<Value, Vec<Diagnostic>> {
    compile_and_eval(
        "adr0054.emet",
        source,
        "main",
        Vec::new(),
        &EvalConfig::default(),
    )
    .map(|outcome| outcome.value)
    .map_err(|bag| bag.resolve())
}

fn compiled(source: &str) -> Result<Value, Vec<Diagnostic>> {
    compile_and_run_compiled(
        "adr0054.emet",
        source,
        "main",
        Vec::new(),
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map(|outcome| outcome.value)
    .map_err(|bag| bag.resolve())
}

/// Runs `source` on both paths and asserts that each returns `expected`.
fn assert_both(name: &str, source: &str, expected: &Value) {
    let direct = direct(source);
    let compiled = compiled(source);
    assert_eq!(direct.as_ref(), Ok(expected), "{name}: direct evaluator");
    assert_eq!(compiled.as_ref(), Ok(expected), "{name}: mSSA");
}

fn int(number: i64) -> Value {
    Value::Int(BigInt::from_i64(number))
}

fn string(text: &str) -> Value {
    Value::String(text.into())
}

fn data(ctor_name: &str, fields: Vec<Value>) -> Value {
    Value::Data {
        type_name: "Maybe".into(),
        ctor_name: ctor_name.into(),
        type_module: None,
        fields,
        field_names: None,
    }
}

fn just(value: Value) -> Value {
    data("Just", vec![value])
}

fn nothing() -> Value {
    data("Nothing", vec![])
}

#[test]
fn adr0054_i1_a1_constrained_calls() {
    // The ADR's reproduction: `choose True` used as `List Unit`.
    let list = r#"
import std::Alternative

choose :: Alternative f => Bool -> f Unit
choose condition = Alternative.guard condition

pub main :: List Unit
main = choose True
"#;
    assert_both("choose List", list, &Value::List(vec![Value::Unit]));

    // The same body as `Maybe Unit`.
    let maybe = r#"
import std::Alternative

choose :: Alternative f => Bool -> f Unit
choose condition = Alternative.guard condition

pub main :: Maybe Unit
main = choose True
"#;
    assert_both("choose Maybe", maybe, &just(Value::Unit));

    // One body used at both types in one program, compared with the
    // monomorphic definitions.
    let both = r#"
import std::Alternative

choose :: Alternative f => Bool -> f Unit
choose condition = Alternative.guard condition

chooseList :: Bool -> List Unit
chooseList condition = Alternative.guard condition

chooseMaybe :: Bool -> Maybe Unit
chooseMaybe condition = Alternative.guard condition

asList :: List Unit -> List Unit
asList values = values

asMaybe :: Maybe Unit -> Maybe Unit
asMaybe value = value

pub main :: ((List Unit, List Unit), (Maybe Unit, Maybe Unit), (List Unit, Maybe Unit))
main = (
  (asList (choose True), chooseList True),
  (asMaybe (choose False), chooseMaybe False),
  (asList (choose False), asMaybe (choose True))
)
"#;
    assert_both(
        "choose List and Maybe",
        both,
        &Value::Tuple(vec![
            Value::Tuple(vec![
                Value::List(vec![Value::Unit]),
                Value::List(vec![Value::Unit]),
            ]),
            Value::Tuple(vec![nothing(), nothing()]),
            Value::Tuple(vec![Value::List(vec![]), just(Value::Unit)]),
        ]),
    );

    // The standard `show` through a `Show a` constraint at two types.
    let render = r#"
render :: Show a => a -> String
render value = show value

number :: Int
number = (-1) + 4

ratio :: Rat
ratio = 1.5

pub main :: (String, String, String)
main = (render number, render ratio, show number)
"#;
    assert_both(
        "render Show",
        render,
        &Value::Tuple(vec![string("3"), string("3/2"), string("3")]),
    );

    // A constrained function calling another constrained function.
    let nested = r#"
import std::Alternative

choose :: Alternative f => Bool -> f Unit
choose condition = Alternative.guard condition

chooseNot :: Alternative g => Bool -> g Unit
chooseNot condition = choose (condition == False)

render :: Show a => a -> String
render value = show value

describe :: Show b => b -> String
describe value = "<" ++ render value ++ ">"

number :: Int
number = (-1) + 4

pub main :: (List Unit, Maybe Unit, String)
main = (chooseNot False, chooseNot True, describe number)
"#;
    assert_both(
        "nested constrained calls",
        nested,
        &Value::Tuple(vec![
            Value::List(vec![Value::Unit]),
            nothing(),
            string("<3>"),
        ]),
    );
}

#[test]
fn adr0054_i2_kleisli_category() {
    let maybe = r#"
import std::Arrow
import std::Category

polyCid :: Monad m => Kleisli m Int Int
polyCid = Category.cid

number :: Int
number = (-1) + 4

pub main :: Maybe Int
main = Arrow.runKleisli polyCid number
"#;
    assert_both("polyCid Maybe", maybe, &just(int(3)));

    // Both instances in one run, compared with the monad's `pure` that a
    // concrete `Kleisli` arrow applies.
    let both = r#"
import std::Arrow
import std::Category

polyCid :: Monad m => Kleisli m Int Int
polyCid = Category.cid

number :: Int
number = (-1) + 4

asMaybe :: Maybe Int -> Maybe Int
asMaybe value = value

asList :: List Int -> List Int
asList values = values

same :: Int -> Int
same value = value

pureMaybe :: Int -> Maybe Int
pureMaybe value = Arrow.runKleisli (Arrow.arr same) value

pureList :: Int -> List Int
pureList value = Arrow.runKleisli (Arrow.arr same) value

pub main :: ((Maybe Int, Maybe Int), (List Int, List Int))
main = (
  (asMaybe (Arrow.runKleisli polyCid number), pureMaybe number),
  (asList (Arrow.runKleisli polyCid number), pureList number)
)
"#;
    assert_both(
        "polyCid Maybe and List",
        both,
        &Value::Tuple(vec![
            Value::Tuple(vec![just(int(3)), just(int(3))]),
            Value::Tuple(vec![Value::List(vec![int(3)]), Value::List(vec![int(3)])]),
        ]),
    );
}

#[test]
fn adr0054_i3_partial_application() {
    let source = r#"
import std::Alternative

guardBoth :: Alternative f => Bool -> Bool -> f Unit
guardBoth first second = Alternative.guard (first && second)

labelWith :: Show a => String -> a -> String
labelWith prefix value = prefix ++ show value

useList :: (Bool -> List Unit) -> List Unit
useList run = run True

useMaybe :: (Bool -> Maybe Unit) -> Maybe Unit
useMaybe run = run True

useInt :: (Int -> String) -> String
useInt run = run ((-1) + 4)

useRat :: (Rat -> String) -> String
useRat run = run 1.5

pub main :: (List Unit, Maybe Unit, Maybe Unit, String, String)
main = (
  useList (guardBoth True),
  useMaybe (guardBoth True),
  useMaybe (guardBoth False),
  useInt (labelWith "i="),
  useRat (labelWith "r=")
)
"#;
    assert_both(
        "partial application",
        source,
        &Value::Tuple(vec![
            Value::List(vec![Value::Unit]),
            just(Value::Unit),
            nothing(),
            string("i=3"),
            string("r=3/2"),
        ]),
    );
}
