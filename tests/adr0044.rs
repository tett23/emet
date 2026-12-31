use emet::compiler::mcore_ir::compile_source_to_mcore_ir;
use emet::compiler::{BuildConfig, compile_and_run_compiled};
use emet::diagnostic::{Diagnostic, DiagnosticBag};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::json::parse_json;
use emet::lsp::LspServer;
use emet::numeric::BigInt;
use emet::stdlib::{lookup_qualified, parsed_stdlib_module, prelude_exports};
use emet::syntax::parse_module;

fn evaluate(source: &str) -> Result<Value, Vec<Diagnostic>> {
    compile_and_eval(
        "adr0044.emet",
        source,
        "main",
        Vec::new(),
        &EvalConfig::default(),
    )
    .map(|outcome| outcome.value)
    .map_err(|errors| errors.resolve())
}

fn int(number: i64) -> Value {
    Value::Int(BigInt::from_i64(number))
}

fn data(ctor_name: &str, type_name: &str, fields: Vec<Value>) -> Value {
    Value::Data {
        type_name: type_name.into(),
        ctor_name: ctor_name.into(),
        type_module: None,
        fields,
        field_names: None,
    }
}

fn just(value: Value) -> Value {
    data("Just", "Maybe", vec![value])
}

fn nothing() -> Value {
    data("Nothing", "Maybe", vec![])
}

#[test]
fn adr0044_i1_alternative_monad_plus_and_contravariant() {
    let source = r#"
import std::Control::Applicative
import std::Control::Monad
import std::Data::Functor::Contravariant
import std::String

bigger :: Int -> Bool
bigger n = n > 2
size :: String -> Int
size s = String.length s

main :: (Maybe Int, List Int, Maybe Unit, Maybe (Maybe Int), Maybe Int, List Int, Bool)
main = (
  Applicative.alt Nothing (Just 7),
  Monad.mplus [1] [2],
  Applicative.guard False,
  Applicative.optional Nothing,
  Applicative.asum [Nothing, Just 9, Just 10],
  Monad.msum [[1], [], [2]],
  Contravariant.getPredicate (Contravariant.contramap size (Predicate bigger)) "abc"
)
"#;
    assert_eq!(
        evaluate(source).unwrap(),
        Value::Tuple(vec![
            just(int(7)),
            Value::List(vec![int(1), int(2)]),
            nothing(),
            just(nothing()),
            just(int(9)),
            Value::List(vec![int(1), int(2)]),
            Value::Bool(true),
        ])
    );
}

#[test]
fn adr0044_i2_tuples_pure_functions_and_effect_rejection() {
    let source = r#"
import std::Data::Bifunctor
import std::Data::Profunctor
import std::Control::Comonad
import std::Control::Category
import std::Data::Semigroupoid
import std::Control::Arrow
import std::String

inc :: Int -> Int
inc x = x + 1
dec :: Int -> Int
dec x = x - 1
negateInt :: Int -> Int
negateInt x = -x
size :: String -> Int
size s = String.length s

main :: ((Int, String), Int, String, Int, Int, (Int, Int))
main = (
  Bifunctor.bimap inc show (1, 2),
  Comonad.extract (Comonad.extract (Comonad.duplicate (NonEmpty 10 [20]))),
  Profunctor.dimap size show inc "ab",
  Category.cid 42,
  Semigroupoid.comp negateInt String.length "abc",
  Arrow.splitA inc dec (1, 5)
)
"#;
    assert_eq!(
        evaluate(source).unwrap(),
        Value::Tuple(vec![
            Value::Tuple(vec![int(2), Value::String("2".into())]),
            int(10),
            Value::String("3".into()),
            int(42),
            int(-3),
            Value::Tuple(vec![int(2), int(4)]),
        ])
    );
    let effectful = r#"
import std::Data::Semigroupoid
effect Tick {
  tick :: Int -> Int
}
tickOnce :: Int -> <Tick> Int
tickOnce x = perform tick x
main :: Int -> Int
main = Semigroupoid.comp id tickOnce
"#;
    let diagnostics = evaluate(effectful).unwrap_err();
    assert!(
        diagnostics
            .iter()
            .any(|diag| diag.code().as_str() == "E04001" && diag.message().contains("effect")),
        "{diagnostics:?}"
    );
}

#[test]
fn adr0044_i3_kleisli_and_lazy_fixed_points() {
    let source = r#"
import std::Control::Arrow
import std::Control::Monad::Fix

factStep :: (Int -> Int) -> Maybe (Int -> Int)
factStep recur = Just (fact recur)
fact :: lazy (Int -> Int) -> Int -> Int
fact recur n = n == 0 ? ((-1) + 2) : n * recur (n - 1)
leftInput :: Either Int String
leftInput = Left three
three :: Int
three = 3

main :: (Maybe Int, Int, Maybe (Either Int String))
main = (applyMaybe (MonadFix.mfix factStep) 5, Arrow.loopA feedback 5, Arrow.runKleisli (Arrow.leftA liftMaybe) leftInput) where {
  applyMaybe :: Maybe (Int -> Int) -> Int -> Maybe Int
  applyMaybe value n = case value of {
    Just f -> Just (f n)
    Nothing -> Nothing
  }
  feedback :: (Int, Int) -> (Int, Int)
  feedback (n, _) = (n + 1, n)
  liftMaybe :: Kleisli Maybe Int Int
  liftMaybe = Kleisli Just
}
"#;
    assert_eq!(
        evaluate(source).unwrap(),
        Value::Tuple(vec![
            just(int(120)),
            int(6),
            just(data("Left", "Either", vec![int(3)])),
        ])
    );
    let strict_cycle = r#"
import std::Control::Monad::Fix
strictCycle :: Int -> Maybe Int
strictCycle n = Just (n + 1)
pub main :: Maybe Int
main = MonadFix.mfix strictCycle
"#;
    let compiled_fixed = r#"
import std::Control::Arrow
import std::Control::Monad::Fix
factStep :: (Int -> Int) -> Maybe (Int -> Int)
factStep recur = Just (fact recur)
fact :: lazy (Int -> Int) -> Int -> Int
fact recur n = n == 0 ? ((-1) + 2) : n * recur (n - 1)
applyMaybe :: Maybe (Int -> Int) -> Int -> Maybe Int
applyMaybe value n = case value of {
  Just f -> Just (f n)
  Nothing -> Nothing
}
feedback :: (Int, Int) -> (Int, Int)
feedback (n, _) = (n + 1, n)
identityLoop :: Kleisli Maybe (Int, Int) (Int, Int)
identityLoop = Kleisli Just
five :: Int
five = (-1) + 6
pub main :: (Maybe Int, Int, Maybe Int)
main = (
  applyMaybe (MonadFix.mfix factStep) five,
  Arrow.loopA feedback five,
  Arrow.runKleisli (Arrow.loopA identityLoop) five
)
"#;
    let compiled = |program| {
        compile_and_run_compiled(
            "adr0044_vm.emet",
            program,
            "main",
            Vec::new(),
            &EvalConfig::default(),
            &BuildConfig::default(),
        )
        .map(|r| r.value)
        .map_err(|bag| bag.resolve())
    };
    let expected = Value::Tuple(vec![just(int(120)), int(6), just(int(5))]);
    assert_eq!(evaluate(compiled_fixed).unwrap(), expected);
    assert_eq!(compiled(compiled_fixed).unwrap(), expected);
    let vm_errors = compiled(strict_cycle).unwrap_err();
    assert!(
        vm_errors
            .iter()
            .any(|diag| diag.code().as_str() == "E04102"),
        "{vm_errors:?}"
    );
    let diagnostics = evaluate(strict_cycle).unwrap_err();
    assert!(
        diagnostics
            .iter()
            .any(|diag| diag.code().as_str() == "E04102"),
        "{diagnostics:?}"
    );

    let lower = r#"
import std::Control::Category
pub main :: Int
main = Category.cid 42
"#;
    assert!(
        !compile_source_to_mcore_ir("adr0044_ir.emet", lower, &BuildConfig::default())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn adr0044_i4_prelude_is_unchanged_and_lsp_resolves_methods() {
    let prelude = prelude_exports();
    assert_eq!(prelude.len(), 124);
    for name in ["first", "alt", "mfix", "loopA", "appA"] {
        assert!(!prelude.iter().any(|sig| sig.name == name));
    }
    assert_eq!(
        evaluate("main :: Int\nmain = first where {\nfirst :: Int\nfirst = 1\n}\n").unwrap(),
        int(1)
    );
    let implicit_method = "main :: Maybe Int\nmain = alt Nothing (Just 7)\n";
    assert!(evaluate(implicit_method).is_err());
    let implicit_wrapper = "main :: Identity Int\nmain = Identity 1\n";
    assert!(evaluate(implicit_wrapper).is_err());
    let imported_wrapper = format!("import std::Data::Functor::Identity\n{implicit_wrapper}");
    assert_eq!(
        evaluate(&imported_wrapper).unwrap(),
        data("Identity", "Identity", vec![int(1)])
    );

    let mut server = LspServer::new();
    let mut response = |json: &str| server.handle_message(&parse_json(json).unwrap());
    let _ = response(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let _ = response(
        r#"{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":"file:///tmp/adr0044.emet","languageId":"emet","version":1,"text":"import std::Control::Arrow\nmain :: (Int, Int) -> (Int, Int)\nmain = Arrow.firstA id\n"}}}"#,
    );
    let hover = response(
        r#"{"jsonrpc":"2.0","id":2,"method":"textDocument/hover","params":{"textDocument":{"uri":"file:///tmp/adr0044.emet"},"position":{"line":2,"character":15}}}"#,
    );
    assert!(
        format!("{hover:?}").contains("Arrow.firstA") && format!("{hover:?}").contains("->"),
        "{hover:?}"
    );
}

#[test]
fn adr0044_a1_embedded_modules_and_hierarchical_aliases() {
    for (module, alias, method) in [
        ("Alternative", "Control.Applicative", "alt"),
        ("MonadPlus", "Control.Monad", "mplus"),
        ("MonadFix", "Control.Monad.Fix", "mfix"),
        ("Contravariant", "Data.Functor.Contravariant", "contramap"),
        ("Bifunctor", "Data.Bifunctor", "bimap"),
        ("Profunctor", "Data.Profunctor", "dimap"),
        ("Comonad", "Control.Comonad", "extract"),
        ("Semigroupoid", "Data.Semigroupoid", "comp"),
        ("Category", "Control.Category", "cid"),
        ("Arrow", "Control.Arrow", "arr"),
        ("Identity", "Data.Functor.Identity", "runIdentity"),
    ] {
        assert!(parsed_stdlib_module(module).is_some(), "{module}");
        assert!(parsed_stdlib_module(alias).is_some(), "{alias}");
        assert_eq!(
            lookup_qualified(module, method).unwrap().canonical,
            lookup_qualified(alias, method).unwrap().canonical,
            "{module}/{alias}"
        );
    }
    let source = "import std::Control::Arrow\nimport std::Data::Functor::Identity\n";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0044_aliases.emet", source, &mut bag).unwrap();
    emet::check::check_module("adr0044_aliases.emet", source, &module, &mut bag);
    assert!(!bag.has_errors(false), "{:?}", bag.resolve());
}

#[test]
fn adr0044_i3_mssa_standard_instances() {
    let cases = [
        (
            "Kleisli leftA",
            r#"
import std::Control::Arrow
lifted :: Kleisli Maybe Int Int
lifted = Kleisli Just
n :: Int
n = (-1) + 4
leftInput :: Either Int String
leftInput = Left n
rightInput :: Either Int String
rightInput = Right "text"
pub main :: (Maybe (Either Int String), Maybe (Either Int String))
main = (
  Arrow.runKleisli (Arrow.leftA lifted) leftInput,
  Arrow.runKleisli (Arrow.leftA lifted) rightInput
)
"#,
        ),
        (
            "Identity extract",
            r#"
import std::Control::Comonad
import std::Data::Functor::Identity
pub main :: Int
main = Comonad.extract (Identity 4)
"#,
        ),
        (
            "NonEmpty extract",
            r#"
import std::Control::Comonad
pub main :: Int
main = Comonad.extract (NonEmpty 10 [20])
"#,
        ),
        (
            "Predicate contramap",
            r#"
import std::Data::Functor::Contravariant
inc :: Int -> Int
inc n = n + 1
bigger :: Int -> Bool
bigger n = n > 2
pub main :: Bool
main = Contravariant.getPredicate (Contravariant.contramap inc (Predicate bigger)) 2
"#,
        ),
        (
            "Op comp",
            r#"
import std::Data::Functor::Contravariant
import std::Data::Semigroupoid
inc :: Int -> Int
inc n = n + 1
twice :: Int -> Int
twice n = n * 2
pub main :: Int
main = Contravariant.getOp (Semigroupoid.comp (Op inc) (Op twice)) 3
"#,
        ),
        (
            "Maybe Alternative",
            r#"
import std::Alternative
pub main :: Maybe Bool
main = Alternative.alt Nothing (Just True)
"#,
        ),
        (
            "List MonadPlus",
            r#"
import std::MonadPlus
pub main :: List Bool
main = MonadPlus.mplus [True] [False]
"#,
        ),
        (
            "Tuple Bifunctor",
            r#"
import std::Data::Bifunctor
invert :: Bool -> Bool
invert x = x == False
pub main :: (Bool, Bool)
main = Bifunctor.bimap invert invert (False, True)
"#,
        ),
        (
            "NonEmpty Comonad",
            r#"
import std::Control::Comonad
headOf :: NonEmpty Bool -> Bool
headOf values = Comonad.extract values
pub main :: NonEmpty Bool
main = Comonad.extend headOf (NonEmpty True [False, True])
"#,
        ),
        (
            "List guard",
            r#"
import std::Alternative
pub main :: List Unit
main = Alternative.guard True
"#,
        ),
        (
            "Maybe guard",
            r#"
import std::Control::Applicative
pub main :: Maybe Unit
main = Applicative.guard False
"#,
        ),
        (
            "Alternative and MonadPlus default and fold",
            r#"
import std::Alternative
import std::MonadPlus
pub main :: (List Bool, Maybe Bool, Maybe Bool, List Bool, List Bool)
main = (empty, mzero, asum (NonEmpty Nothing [Just True]), msum [[True], [False]], asum [])
"#,
        ),
        (
            "Identity fmap and show",
            r#"
import std::Data::Functor::Identity
pub main :: (Identity Bool, String)
main = (fmap not (Identity True), show (Identity True))
"#,
        ),
        (
            "Maybe and List optional",
            r#"
import std::Control::Applicative
pub main :: (Maybe (Maybe Int), List (Maybe Bool))
main = (optional Nothing, optional [True, False])
"#,
        ),
        (
            "Profunctor with String.length and show",
            r#"
import std::Data::Profunctor
import std::String
inc :: Int -> Int
inc n = n + 1
size :: String -> Int
size s = String.length s
pub main :: String
main = Profunctor.dimap size show inc "éb"
"#,
        ),
        (
            "Pure and Kleisli arr",
            r#"
import std::Arrow
inc :: Int -> Int
inc n = n + 1
number :: Int
number = (-1) + 4
pub main :: (Int, Maybe Int)
main = (Arrow.arr inc number, Arrow.runKleisli (Arrow.arr inc) number)
"#,
        ),
        (
            "Pure and Kleisli fanin",
            r#"
import std::Arrow
other :: String -> String
other _ = "ok"
liftLeft :: Int -> Maybe String
liftLeft n = Just (show n)
liftRight :: String -> Maybe String
liftRight _ = Nothing
number :: Int
number = (-1) + 4
left :: Either Int String
left = Left number
right :: Either Int String
right = Right "x"
pub main :: (String, String, Maybe String, Maybe String)
main = (
  Arrow.fanin show other left,
  Arrow.fanin show other right,
  Arrow.runKleisli (Arrow.fanin (Kleisli liftLeft) (Kleisli liftRight)) left,
  Arrow.runKleisli (Arrow.fanin (Kleisli liftLeft) (Kleisli liftRight)) right
)
"#,
        ),
        (
            "Pure splitA",
            r#"
import std::Control::Arrow
inc :: Int -> Int
inc x = x + 1
dec :: Int -> Int
dec x = x - 1
pub main :: (Int, Int)
main = Arrow.splitA inc dec (1, 5)
"#,
        ),
        (
            "Kleisli Maybe splitA",
            r#"
import std::Control::Arrow
addOne :: Int -> Maybe Int
addOne n = Just (n + 1)
addTwo :: Int -> Maybe Int
addTwo n = Just (n + 2)
a :: Kleisli Maybe Int Int
a = Kleisli addOne
b :: Kleisli Maybe Int Int
b = Kleisli addTwo
first :: Int
first = (-1) + 2
second :: Int
second = (-1) + 6
pub main :: Maybe (Int, Int)
main = Arrow.runKleisli (Arrow.splitA a b) (first, second)
"#,
        ),
        (
            "Identity liftA2",
            r#"
import std::Data::Functor::Identity
add :: Int -> Int -> Int
add x y = x + y
pub main :: Int
main = Identity.runIdentity (liftA2 add (Identity 1) (Identity 2))
"#,
        ),
        (
            "Pure Category",
            r#"
import std::Control::Category
pub main :: Int
main = Category.cid 42
"#,
        ),
    ];
    let mut failures = Vec::new();
    for (name, source) in cases {
        let direct = evaluate(source).map_err(|bag| format!("{name} direct: {bag:?}"));
        let compiled = compile_and_run_compiled(
            "adr0044_instances.emet",
            source,
            "main",
            Vec::new(),
            &EvalConfig::default(),
            &BuildConfig::default(),
        )
        .map(|value| value.value)
        .map_err(|bag| format!("{name} mSSA: {:?}", bag.resolve()));
        match (direct, compiled) {
            (Ok(direct), Ok(compiled)) if direct == compiled => {}
            (Ok(direct), Ok(compiled)) => {
                failures.push(format!("{name}: direct {direct:?}, mSSA {compiled:?}"))
            }
            (Err(error), _) | (_, Err(error)) => failures.push(error),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn adr0044_i1_guard_resolves_each_result_type() {
    let source = r#"
import std::Alternative
requireList :: List Unit -> List Unit
requireList values = values
asMaybe :: Bool -> Maybe Unit
asMaybe = guard
pub main :: (List Unit, List Unit, Maybe Unit, Maybe Unit)
main = (requireList (guard True), guard False, asMaybe True, Alternative.guard False)
"#;
    let compiled = compile_and_run_compiled(
        "adr0044_guard.emet",
        source,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .unwrap();
    let expected = Value::Tuple(vec![
        Value::List(vec![Value::Unit]),
        Value::List(vec![]),
        just(Value::Unit),
        nothing(),
    ]);
    assert_eq!(evaluate(source).unwrap(), expected);
    assert_eq!(compiled.value, expected);
}

fn arrow_results(
    source: &str,
) -> (
    Result<Value, Vec<Diagnostic>>,
    Result<Value, Vec<Diagnostic>>,
) {
    let direct = evaluate(source);
    let compiled = compile_and_run_compiled(
        "adr0044_arrow_methods.emet",
        source,
        "main",
        Vec::new(),
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map(|outcome| outcome.value)
    .map_err(|bag| bag.resolve());
    (direct, compiled)
}

#[test]
fn adr0044_i3_arrow_apply() {
    let pure = r#"
import std::Control::Arrow
inc :: Int -> Int
inc x = x + 1
input :: Int
input = (-1) + 4
pub main :: Int
main = Arrow.appA (inc, input)
"#;
    let kleisli = r#"
import std::Control::Arrow
lifted :: Int -> Maybe Int
lifted x = Just (x + 2)
k :: Kleisli Maybe Int Int
k = Kleisli lifted
input :: Int
input = (-1) + 4
pub main :: Maybe Int
main = Arrow.runKleisli Arrow.appA (k, input)
"#;
    let expected_pure = int(4);
    let expected_kleisli = just(int(5));
    assert_eq!(
        (arrow_results(pure), arrow_results(kleisli)),
        (
            (Ok(expected_pure.clone()), Ok(expected_pure)),
            (Ok(expected_kleisli.clone()), Ok(expected_kleisli)),
        )
    );
}

#[test]
fn adr0044_i3_kleisli_arrow_zero() {
    let source = r#"
import std::Control::Arrow
emptyList :: Kleisli List Int Int
emptyList = Arrow.zeroArrow
pub main :: (List Int, Maybe Int)
main = (Arrow.runKleisli emptyList 3, Arrow.runKleisli Arrow.zeroArrow 3)
"#;
    let expected = Value::Tuple(vec![Value::List(vec![]), nothing()]);
    assert_eq!(arrow_results(source), (Ok(expected.clone()), Ok(expected)));
}

#[test]
fn adr0044_i3_kleisli_arrow_plus() {
    let source = r#"
import std::Control::Arrow
leftValues :: Int -> List Int
leftValues x = [x, x + 1]
rightValues :: Int -> List Int
rightValues x = [x + 2]
firstMaybe :: Int -> Maybe Int
firstMaybe x = x > 0 ? Just (x + 1) : Nothing
secondMaybe :: Int -> Maybe Int
secondMaybe x = Just (x + 2)
combine :: Kleisli Maybe Int Int
combine = Arrow.plusArrow (Kleisli firstMaybe) (Kleisli secondMaybe)
positive :: Int
positive = (-1) + 4
zero :: Int
zero = (-1) + 1
pub main :: (List Int, Maybe Int, Maybe Int)
main = (Arrow.runKleisli (Arrow.plusArrow (Kleisli leftValues) (Kleisli rightValues)) positive,
  Arrow.runKleisli combine positive, Arrow.runKleisli combine zero)
"#;
    let expected = Value::Tuple(vec![
        Value::List(vec![int(3), int(4), int(5)]),
        just(int(4)),
        just(int(2)),
    ]);
    assert_eq!(arrow_results(source), (Ok(expected.clone()), Ok(expected)));
}

#[test]
fn adr0044_i2_i3_arrow_and_category_vm_parity() {
    let cases = [
        (
            "firstA",
            r#"
import std::Arrow
inc :: Int -> Int
inc n = n + 1
number :: Int
number = (-1) + 4
pub main :: (Int, Bool)
main = Arrow.firstA inc (number, False)
"#,
        ),
        (
            "secondA",
            r#"
import std::Arrow
inc :: Int -> Int
inc n = n + 1
number :: Int
number = (-1) + 4
pub main :: (Bool, Int)
main = Arrow.secondA inc (False, number)
"#,
        ),
        (
            "fanout",
            r#"
import std::Arrow
inc :: Int -> Int
inc n = n + 1
number :: Int
number = (-1) + 4
pub main :: (Int, String)
main = Arrow.fanout inc show number
"#,
        ),
        (
            "splitChoice",
            r#"
import std::Arrow
inc :: Int -> Int
inc n = n + 1
number :: Int
number = (-1) + 4
inp :: Either Int Int
inp = Left number
pub main :: Either Int Int
main = Arrow.splitChoice inc inc inp
"#,
        ),
        (
            "Kleisli comp",
            r#"
import std::Arrow
import std::Semigroupoid
inc :: Int -> Maybe Int
inc n = Just (n + 1)
step :: Kleisli Maybe Int Int
step = Kleisli inc
number :: Int
number = (-1) + 4
pub main :: Maybe Int
main = Arrow.runKleisli (Semigroupoid.comp step step) number
"#,
        ),
        (
            "Kleisli cid",
            r#"
import std::Arrow
import std::Category
number :: Int
number = (-1) + 4
pub main :: Maybe Int
main = Arrow.runKleisli Category.cid number
"#,
        ),
        (
            "Kleisli List composition",
            r#"
import std::Arrow
import std::Semigroupoid
branch :: Int -> List Int
branch n = [n, n + 1]
step :: Kleisli List Int Int
step = Kleisli branch
number :: Int
number = (-1) + 4
pub main :: List Int
main = Arrow.runKleisli (Semigroupoid.comp step step) number
"#,
        ),
        (
            "Kleisli arrow combinators",
            r#"
import std::Arrow
inc :: Int -> Maybe Int
inc n = Just (n + 1)
alwaysNothing :: Int -> Maybe Int
alwaysNothing _ = Nothing
step :: Kleisli Maybe Int Int
step = Kleisli inc
absent :: Kleisli Maybe Int Int
absent = Kleisli alwaysNothing
number :: Int
number = (-1) + 4
inp :: Either Int Int
inp = Right number
pub main :: (Maybe (Int, Bool), Maybe (Bool, Int), Maybe (Int, Int), Maybe (Either Int Int))
main = (Arrow.runKleisli (Arrow.firstA step) (number, False),
        Arrow.runKleisli (Arrow.secondA step) (False, number),
        Arrow.runKleisli (Arrow.fanout absent step) number,
        Arrow.runKleisli (Arrow.splitChoice absent step) inp)
"#,
        ),
        (
            "Op cid",
            r#"
import std::Category
import std::Contravariant
number :: Int
number = (-1) + 4
pub main :: Int
main = Contravariant.getOp Category.cid number
"#,
        ),
        (
            "Pure cid as a value",
            r#"
import std::Category
applyIdentity :: (Int -> Int) -> Int
applyIdentity f = f ((-1) + 4)
pub main :: Int
main = applyIdentity Category.cid
"#,
        ),
        (
            "Choice preserves the monad of a composed product arrow",
            r#"
import std::Arrow
import std::Semigroupoid
inc :: Int -> Maybe Int
inc n = Just (n + 1)
step :: Kleisli Maybe Int Int
step = Kleisli inc
input :: Either (Int, Bool) String
input = Right "unchanged"
pub main :: Maybe (Either (Int, Bool) String)
main = Arrow.runKleisli (Arrow.leftA (Arrow.firstA (Semigroupoid.comp step step))) input
"#,
        ),
    ];
    let mut mismatches = Vec::new();
    for (name, source) in cases {
        let direct = evaluate(source);
        let compiled = compile_and_run_compiled(
            "adr0044_arrow_category.emet",
            source,
            "main",
            Vec::new(),
            &EvalConfig::default(),
            &BuildConfig::default(),
        )
        .map(|result| result.value)
        .map_err(|bag| bag.resolve());
        match (direct, compiled) {
            (Ok(direct), Ok(compiled)) if direct == compiled => {}
            (direct, compiled) => {
                mismatches.push(format!("{name}: direct {direct:?}, VM {compiled:?}"))
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
