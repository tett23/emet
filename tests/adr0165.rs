//! Emet ADR 0165: evaluator values share their elements, and evaluating a whole
//! value, comparing values and returning a value count a step for each element.

use std::path::Path;
use std::sync::Arc;

use emet::diagnostic::DiagnosticBag;
use emet::embed::{
    EmbedEngine, HostCallContext, HostFunctionSpec, HostModuleSpec, MemorySourceProvider,
};
use emet::eval::{EvalConfig, EvalResult, Value, compile_and_eval};
use emet::numeric::BigInt;

const FILE: &str = "adr0165.emet";

const CONTAINERS: &str = "\
import std::Map
import std::IntMap
import std::Sequence
import std::Array

";

const TREE: &str = "\
data Tree = Leaf | Node Tree Tree deriving (Eq)

grow :: Int -> Tree -> Tree
grow n t = n <= 0 ? t : grow (n - 1) (Node t t)

left :: Tree -> Int
left Leaf = 1
left (Node l _) = left l

";

fn run(src: &str, step_limit: Option<u64>) -> Result<EvalResult, String> {
    let mut config = EvalConfig::default();
    if let Some(limit) = step_limit {
        config.step_limit = limit;
    }
    compile_and_eval(FILE, src, "main", vec![], &config).map_err(|bag| render(&bag))
}

fn render(bag: &DiagnosticBag) -> String {
    let codes: Vec<_> = bag
        .resolve()
        .iter()
        .map(|d| format!("{} {}", d.code().as_str(), d.message()))
        .collect();
    codes.join("\n")
}

fn int(src: &str) -> String {
    match run(src, None)
        .unwrap_or_else(|e| panic!("{e}\n{src}"))
        .value
    {
        Value::Int(n) => n.to_string(),
        other => panic!("{other:?}\n{src}"),
    }
}

fn steps(src: &str) -> u64 {
    run(src, None)
        .unwrap_or_else(|e| panic!("{e}\n{src}"))
        .stats
        .steps
}

/// The steps of `main = {expr}` with the declarations `decls`.
fn main_steps(decls: &str, ty: &str, expr: &str) -> u64 {
    steps(&format!("{decls}\npub main :: {ty}\nmain = {expr}\n"))
}

fn assert_stops(src: &str) {
    match run(src, Some(1_000_000)) {
        Err(e) => assert!(e.contains("E04100"), "{e}\n{src}"),
        Ok(_) => panic!("finished\n{src}"),
    }
}

#[test]
fn adr0165_i1_i2_nested_values_grow_linearly() {
    for depth in [0, 1, 1000] {
        assert_eq!(
            int(&format!(
                "\
grow :: Int -> (a, a) -> Int
grow n p = n <= 0 ? 1 : grow (n - 1) (p, p)

pub main :: Int
main = grow {depth} (0, 0)
"
            )),
            "1",
            "tuple {depth}"
        );
        assert_eq!(
            int(&format!(
                "{TREE}pub main :: Int\nmain = left (grow {depth} Leaf)\n"
            )),
            "1",
            "constructor {depth}"
        );
        assert_eq!(
            int(&format!(
                "\
twice :: (Int -> Int) -> (Int -> Int) -> Int -> Int
twice f g x = f (g x)

inc :: Int -> Int
inc x = x + 1

grow :: Int -> (Int -> Int) -> Int
grow n f = n <= 0 ? 1 : grow (n - 1) (twice f f)

pub main :: Int
main = grow {depth} inc
"
            )),
            "1",
            "partial application {depth}"
        );
    }
}

#[test]
fn adr0165_i2_only_elements_count_as_steps() {
    assert_eq!(
        main_steps("", "(Int, Int, Int)", "(1, 2, 3)"),
        TUPLE_STEPS_BEFORE + 6
    );
    assert_eq!(main_steps("", "Int", "1"), INT_STEPS_BEFORE);
    assert_eq!(main_steps("", "Bool", "1 == 2"), NUMBER_EQ_STEPS_BEFORE);
    assert_eq!(
        main_steps("", "Bool", "(1, 2, 3) == (1, 2, 3)"),
        TUPLE_EQ_STEPS_BEFORE + 3
    );
    assert_eq!(
        main_steps("", "Bool", "(1, 2, 3) == (1, 3, 3)"),
        TUPLE_EQ_STEPS_BEFORE + 2
    );
    assert_eq!(
        main_steps("", "Bool", "[1, 2, 3] == [1, 2, 3]"),
        LIST_EQ_STEPS_BEFORE + 3
    );
}

/// The steps of the programs above before the ADR (commit `4bc7515`).
const TUPLE_STEPS_BEFORE: u64 = 10;
const INT_STEPS_BEFORE: u64 = 4;
const NUMBER_EQ_STEPS_BEFORE: u64 = 8;
const TUPLE_EQ_STEPS_BEFORE: u64 = 20;
const LIST_EQ_STEPS_BEFORE: u64 = 20;
const LAZY_EQ_STEPS_BEFORE: u64 = 30;
const LAZY_SORT_STEPS_BEFORE: u64 = 38;
const LAZY_SORT_3_STEPS_BEFORE: u64 = 46;

#[test]
fn adr0165_i2_a_retry_does_not_count_pairs_again() {
    assert_eq!(
        main_steps("", "Bool", "1 : lazy (2 : lazy [3]) == [1, 2, 3]"),
        LAZY_EQ_STEPS_BEFORE + 3
    );
    // One comparison of the two lists: three pairs.
    assert_eq!(
        main_steps(
            "import std::List\n",
            "Int",
            "List.length (List.sort [1 : lazy (2 : lazy [3]), [1, 2, 3]])"
        ),
        LAZY_SORT_STEPS_BEFORE + 3
    );
    // Two comparisons. While a tail is pending, no further pair counts.
    assert_eq!(
        main_steps(
            "import std::List\n",
            "Int",
            "List.length (List.sort [1 : lazy (2 : lazy [3]), [1, 2, 3], [1, 2, 3]])"
        ),
        LAZY_SORT_3_STEPS_BEFORE + 6
    );
}

#[test]
fn adr0165_i3_changing_a_shared_value_keeps_the_other() {
    assert_eq!(
        int("\
setX :: { x :: Int, y :: Int } -> Int -> { x :: Int, y :: Int }
setX r v = { r | x := v }

num :: { x :: Int, y :: Int } -> Int
num r = 10 * r.x + r.y

both :: { x :: Int, y :: Int } -> Int
both r = 100 * num r + num (setX r 3)

pub main :: Int
main = both { x = 1, y = 2 }
"),
        "1232"
    );
    assert_eq!(
        int("\
import std::Tuple

num :: (Int, Int) -> Int
num (a, b) = 10 * a + b

both :: (Int, Int) -> Int
both p = 100 * num (Tuple.swap p) + num p

pub main :: Int
main = both (1, 2)
"),
        "2112"
    );
}

#[test]
fn adr0165_i5_trees_stop_at_the_step_limit() {
    assert_stops(&format!("{TREE}pub main :: Tree\nmain = grow 60 Leaf\n"));
    assert_stops(&format!(
        "{TREE}pub main :: Bool\nmain = grow 60 Leaf == grow 60 Leaf\n"
    ));
}

#[test]
fn adr0165_i5_containers_stop_at_the_step_limit() {
    for (ty, value) in [
        ("Map Int T", "Map.fromList [(one, t), (two, t)]"),
        ("IntMap T", "IntMap.fromList [(one, t), (two, t)]"),
        ("Seq T", "Sequence.fromList [t, t]"),
        ("Maybe (Array Int T)", "Array.listArray (one, two) [t, t]"),
    ] {
        let decls = format!(
            "{CONTAINERS}data T = L | N ({ty}) deriving (Eq)

one :: Int
one = 1

two :: Int
two = 2

grow :: Int -> T -> T
grow n t = n <= 0 ? t : grow (n - 1) (N ({value}))

"
        );
        assert_stops(&format!("{decls}pub main :: T\nmain = grow 60 L\n"));
        assert_stops(&format!(
            "{decls}pub main :: Bool\nmain = grow 60 L == grow 60 L\n"
        ));
    }
}

/// The host receives a converted value, which shares nothing.
#[test]
fn adr0165_i5_an_argument_of_a_host_function_stops_at_the_step_limit() {
    let mut engine = EmbedEngine::new();
    engine.register_host_module(HostModuleSpec {
        module_name: "Host".to_owned(),
        opaque_types: Vec::new(),
        functions: vec![HostFunctionSpec {
            name: "one".to_owned(),
            signature: "a -> Int".to_owned(),
            arity: 1,
            required_effect: None,
            callback: Arc::new(|_ctx: &mut HostCallContext<'_>, _args: &[Value]| {
                Ok(Value::Int(BigInt::from_i64(1)))
            }),
        }],
        effects: Vec::new(),
    });
    let mut provider = MemorySourceProvider::new();
    let _ = provider.insert(
        "emet.toml",
        "[package]\nname = \"adr0165\"\nversion = \"0.1.0\"\n",
    );
    let _ = provider.insert(
        "src/main.emet",
        "\
import Host
import std::Map

data T = L | N (Map Int T)

one :: Int
one = 1

two :: Int
two = 2

grow :: Int -> T -> T
grow n t = n <= 0 ? t : grow (n - 1) (N (Map.fromList [(one, t), (two, t)]))

pub call :: Int -> Int
call n = Host.one (grow n L)
",
    );
    let program = engine.load_project(Path::new("."), &provider).unwrap();
    let call = |n: i64| {
        let config = EvalConfig {
            step_limit: 1_000_000,
            ..EvalConfig::default()
        };
        program.call_function_with_config("call", vec![Value::Int(BigInt::from_i64(n))], &config)
    };
    assert_eq!(
        call(2).unwrap().result.value,
        Value::Int(BigInt::from_i64(1))
    );
    let err = render(&call(60).unwrap_err());
    assert!(err.contains("E04100"), "{err}");
}
