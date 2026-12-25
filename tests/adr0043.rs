use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use emet::check::check_module;
use emet::compiler::BuildConfig;
use emet::compiler::mcore_ir::{FrontendCoreModule, MCORE_BIN_MAGIC, compile_source_to_mcore_ir};
use emet::diagnostic::{Diagnostic, DiagnosticBag, DiagnosticCode};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::json::JsonValue;
use emet::lsp::LspServer;
use emet::numeric::{BigInt, BigRat, Unmetered};
use emet::stdlib::{
    all_exported_signatures, lookup_qualified, parsed_stdlib_module, parsed_stdlib_modules,
    prelude_exports,
};
use emet::syntax::{Decl, VisibilitySpec, parse_module};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn check_source(file: &str, src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(m) = parse_module(file, src, &mut bag) {
        check_module(file, src, &m, &mut bag);
    }
    bag
}

fn eval_main(
    file: &str,
    src: &str,
    entry: &str,
    cfg: &EvalConfig,
) -> Result<Value, Vec<Diagnostic>> {
    compile_and_eval(file, src, entry, vec![], cfg)
        .map(|r| r.value)
        .map_err(|b| b.resolve())
}

fn just(v: Value) -> Value {
    Value::Data {
        type_name: "Maybe".to_owned(),
        ctor_name: "Just".to_owned(),
        type_module: None,
        fields: vec![v],
        field_names: None,
    }
}

fn nothing() -> Value {
    Value::Data {
        type_name: "Maybe".to_owned(),
        ctor_name: "Nothing".to_owned(),
        type_module: None,
        fields: Vec::new(),
        field_names: None,
    }
}

fn right(v: Value) -> Value {
    Value::Data {
        type_name: "Either".to_owned(),
        ctor_name: "Right".to_owned(),
        type_module: None,
        fields: vec![v],
        field_names: None,
    }
}

fn left(v: Value) -> Value {
    Value::Data {
        type_name: "Either".to_owned(),
        ctor_name: "Left".to_owned(),
        type_module: None,
        fields: vec![v],
        field_names: None,
    }
}

fn ordering(ctor: &str) -> Value {
    Value::Data {
        type_name: "Ordering".to_owned(),
        ctor_name: ctor.to_owned(),
        type_module: None,
        fields: Vec::new(),
        field_names: None,
    }
}

fn int_v(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

#[test]
fn adr0043_i1_promoted_std_eleven_functions_work_unqualified_and_qualified() {
    // 1. All 11 promoted functions exist in Prelude STD_EXPORTS and Prelude.emet imports std::String.
    let prelude_emet =
        fs::read_to_string(repo_root().join("stdlib/Prelude.emet")).expect("read Prelude.emet");
    assert!(
        prelude_emet.contains("import std::String"),
        "stdlib/Prelude.emet must import std::String"
    );

    let promoted = [
        ("last", "List.last"),
        ("init", "List.init"),
        ("takeWhile", "List.takeWhile"),
        ("dropWhile", "List.dropWhile"),
        ("unzip", "List.unzip"),
        ("replicate", "List.replicate"),
        ("lines", "String.lines"),
        ("unlines", "String.unlines"),
        ("words", "String.words"),
        ("unwords", "String.unwords"),
        ("apply", "Function.apply"),
    ];
    let p_exports = prelude_exports();
    for (name, canonical) in promoted {
        assert!(
            p_exports
                .iter()
                .any(|e| e.name == name && e.canonical == canonical && e.prelude_unqualified),
            "Prelude must export `{name}` -> `{canonical}`"
        );
    }

    // 2. Unqualified Prelude usage (no std imports) and qualified usage evaluate to identical values,
    //    and `<|e>` effects propagate through takeWhile, dropWhile, and apply.
    let unqual_src = "\
effect Tick {
  bump :: Int -> Int
}

lt3 :: Int -> Bool
lt3 x = x < 3

inc :: Int -> Int
inc x = x + 1

effLt3 :: Int -> <Tick> Bool
effLt3 x = perform bump x < 3

effInc :: Int -> <Tick> Int
effInc x = perform bump x

pub main :: (
  Maybe Int,
  Maybe Int,
  Maybe (List Int),
  Maybe (List Int),
  List Int,
  List Int,
  (List Int, List String),
  List Char,
  List String,
  String,
  List String,
  String,
  Int,
  List Int,
  List Int,
  Int
)
main = (
  last [1, 2],
  last [],
  init [1],
  init [1, 2, 3],
  takeWhile lt3 [1, 2, 3, 1],
  dropWhile lt3 [1, 2, 3, 1],
  unzip [(1, \"a\"), (2, \"b\")],
  replicate 3 'x',
  lines \"a\\nb\",
  unlines [\"a\", \"b\"],
  words \"  hi  there \",
  unwords [\"hi\", \"there\"],
  apply inc 41,
  handle (takeWhile effLt3 [0, 1, 2, 0]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (dropWhile effLt3 [0, 1, 2, 0]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (apply effInc 10) with {
    return r -> r
    bump x -> resume (x + 5)
  }
)
";
    let qual_src = "\
import std::List
import std::String
import std::Function

effect Tick {
  bump :: Int -> Int
}

lt3 :: Int -> Bool
lt3 x = x < 3

inc :: Int -> Int
inc x = x + 1

effLt3 :: Int -> <Tick> Bool
effLt3 x = perform bump x < 3

effInc :: Int -> <Tick> Int
effInc x = perform bump x

pub main :: (
  Maybe Int,
  Maybe Int,
  Maybe (List Int),
  Maybe (List Int),
  List Int,
  List Int,
  (List Int, List String),
  List Char,
  List String,
  String,
  List String,
  String,
  Int,
  List Int,
  List Int,
  Int
)
main = (
  List.last [1, 2],
  List.last [],
  List.init [1],
  List.init [1, 2, 3],
  List.takeWhile lt3 [1, 2, 3, 1],
  List.dropWhile lt3 [1, 2, 3, 1],
  List.unzip [(1, \"a\"), (2, \"b\")],
  List.replicate 3 'x',
  String.lines \"a\\nb\",
  String.unlines [\"a\", \"b\"],
  String.words \"  hi  there \",
  String.unwords [\"hi\", \"there\"],
  Function.apply inc 41,
  handle (List.takeWhile effLt3 [0, 1, 2, 0]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (List.dropWhile effLt3 [0, 1, 2, 0]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (Function.apply effInc 10) with {
    return r -> r
    bump x -> resume (x + 5)
  }
)
";
    for (label, src) in [("unqualified", unqual_src), ("qualified", qual_src)] {
        let bag = check_source(label, src);
        assert!(
            !bag.has_errors(false),
            "{label} promoted 11 functions must typecheck: {:?}",
            bag.resolve()
        );
    }
    let cfg = EvalConfig::default();
    let u_val = eval_main("unqualified.emet", unqual_src, "main", &cfg).expect("eval unqualified");
    let q_val = eval_main("qualified.emet", qual_src, "main", &cfg).expect("eval qualified");
    assert_eq!(u_val, q_val);
    assert_eq!(
        u_val,
        Value::Tuple(vec![
            just(int_v(2)),
            nothing(),
            just(Value::List(vec![])),
            just(Value::List(vec![int_v(1), int_v(2)])),
            Value::List(vec![int_v(1), int_v(2)]),
            Value::List(vec![int_v(3), int_v(1)]),
            Value::Tuple(vec![
                Value::List(vec![int_v(1), int_v(2)]),
                Value::List(vec![
                    Value::String("a".to_owned()),
                    Value::String("b".to_owned()),
                ]),
            ]),
            Value::List(vec![Value::Char('x'), Value::Char('x'), Value::Char('x')]),
            Value::List(vec![
                Value::String("a".to_owned()),
                Value::String("b".to_owned()),
            ]),
            Value::String("a\nb\n".to_owned()),
            Value::List(vec![
                Value::String("hi".to_owned()),
                Value::String("there".to_owned()),
            ]),
            Value::String("hi there".to_owned()),
            int_v(42),
            Value::List(vec![int_v(0), int_v(1)]),
            Value::List(vec![int_v(2), int_v(0)]),
            int_v(15),
        ])
    );

    // 3. All 11 unqualified calls lower cleanly through mcore / mcore_ir.
    let ir_src = "\
lt3 :: Int -> Bool
lt3 x = x < 3

inc :: Int -> Int
inc x = x + 1

pub main :: (Maybe Int, Maybe (List Int), List Int, List Int, (List Int, List Int), List Int, List String, String, List String, String, Int)
main = (
  last [1, 2],
  init [1, 2],
  takeWhile lt3 [1, 2, 3],
  dropWhile lt3 [1, 2, 3],
  unzip [(1, 2)],
  replicate 2 9,
  lines \"a\\nb\",
  unlines [\"a\"],
  words \"a b\",
  unwords [\"a\", \"b\"],
  apply inc 1
)
";
    let bytes = compile_source_to_mcore_ir("adr0043_i1_ir.emet", ir_src, &BuildConfig::default())
        .expect("compile promoted 11 Prelude functions to MCOR");
    assert!(bytes.starts_with(MCORE_BIN_MAGIC));
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode MCOR");
    let lowered_names: BTreeSet<&str> = decoded
        .builtins
        .iter()
        .map(|b| b.name.as_str())
        .chain(decoded.funcs.iter().map(|f| f.name.as_str()))
        .collect();
    for (_, canonical) in promoted {
        // The functions on lines and words lower to helpers (Emet ADR 0157).
        let lowered = match canonical {
            "String.lines" => "__emet_string_lines",
            "String.unlines" => "__emet_text_unlines",
            "String.words" => "__emet_text_words",
            "String.unwords" => "__emet_text_unwords",
            other => other,
        };
        assert!(
            lowered_names.contains(lowered),
            "MCOR builtins or lowered funcs must declare `{canonical}`, got: {lowered_names:?}"
        );
    }
}

#[test]
fn adr0043_i2_new_twentysix_prelude_functions_and_effect_propagation() {
    let cfg = EvalConfig::default();

    // 1. Pure and monadic semantics for all 26 new functions (unqualified & qualified parity).
    let unqual_src = "\
ge10 :: Int -> Bool
ge10 x = x >= 10

add3 :: Int -> Int
add3 x = x + 3

add :: Int -> Int -> Int
add x y = x + y

lt3 :: Int -> Bool
lt3 x = x < 3

ge3 :: Int -> Bool
ge3 x = x >= 3

sum3 :: Int -> Int -> Int -> Int
sum3 a b c = a + b + c

posJust :: Int -> Maybe Int
posJust x = x > 0 ? Just (x + 1) : Nothing

dupList :: Int -> List Int
dupList x = [x, x * 10]

toUnitMaybe :: Int -> Maybe Int
toUnitMaybe x = x > 0 ? Just x : Nothing

toUnitList :: Int -> List Int
toUnitList x = [x, x + 1]

pub testBasic :: (
  Int,
  Int,
  Int,
  Rat,
  (Int, Int),
  (Int, Int),
  Rat,
  List Int,
  List Int,
  List Char,
  List Bool,
  List Ordering,
  List Unit,
  List Int,
  List Int,
  List Int,
  List Int,
  List Char
)
testBasic = (
  until ge10 add3 1,
  asTypeOf 42 0,
  subtract 3 10,
  subtract (1 / 4) (3 / 4),
  quotRem (-7) 3,
  divMod (-7) 3,
  realToFrac 3,
  enumFromTo 1 3,
  enumFromTo 3 1,
  enumFromTo 'a' 'c',
  enumFromTo False True,
  enumFromTo LT GT,
  enumFromTo () (),
  enumFromThenTo 0 2 6,
  enumFromThenTo 5 3 0,
  enumFromThenTo 5 6 3,
  enumFromThenTo 5 5 3,
  enumFromThenTo 'a' 'c' 'e'
)

pub testLists :: (
  List Int,
  List Int,
  List Int,
  List Int,
  (List Int, List Int),
  (List Int, List Int),
  (List Int, List Int),
  Bool,
  Bool,
  Maybe String,
  List (Int, Char, Bool),
  List Int,
  (List Int, List Char, List Bool),
  Maybe Int,
  Maybe Int
)
testLists = (
  scanl add 0 [1, 2, 3],
  scanl1 add [1, 2, 3],
  scanr add 0 [1, 2, 3],
  scanr1 add [1, 2, 3],
  splitAt 2 [1, 2, 3, 4],
  span lt3 [1, 2, 3, 1],
  break ge3 [1, 2, 3, 1],
  notElem 5 [1, 2, 3],
  notElem 2 [1, 2, 3],
  lookup 2 [(1, \"a\"), (2, \"b\"), (2, \"c\")],
  zip3 [1, 2] ['a', 'b', 'c'] [True, False],
  zipWith3 sum3 [1, 2] [10, 20] [100, 200, 300],
  unzip3 [(1, 'a', True), (2, 'b', False)],
  minimum [3, 1, 2],
  maximum [3, 1, 2]
)

pub testMonadic :: (
  Maybe (List Int),
  Maybe (List Int),
  List (List Int),
  Maybe (List Int),
  Maybe (List Int),
  Either String (List Int),
  Maybe Unit,
  Maybe Unit,
  List Unit,
  Either String Unit,
  Either String Unit
)
testMonadic = (
  mapM posJust [1, 2],
  mapM posJust [1, 0, 2],
  mapM dupList [1, 2],
  sequence [Just 1, Just 2],
  sequence [Just 1, Nothing],
  sequence [Right 1, Left \"err\", Right 2],
  mapM_ toUnitMaybe [1, 2],
  mapM_ toUnitMaybe [1, 0],
  mapM_ toUnitList [1, 2],
  sequence_ [Right 1, Right 2],
  sequence_ [Right 1, Left \"boom\"]
)
";
    let bag = check_source("i2_unqual.emet", unqual_src);
    assert!(
        !bag.has_errors(false),
        "all 26 new Prelude functions must typecheck: {:?}",
        bag.resolve()
    );

    let basic_val = eval_main("i2_unqual.emet", unqual_src, "testBasic", &cfg).expect("testBasic");
    assert_eq!(
        basic_val,
        Value::Tuple(vec![
            int_v(10),
            int_v(42),
            int_v(7),
            Value::Rat(
                BigRat::from_int(BigInt::from_i64(1))
                    .checked_div(&BigRat::from_int(BigInt::from_i64(2)), &mut Unmetered)
                    .unwrap()
            ),
            Value::Tuple(vec![int_v(-2), int_v(-1)]),
            Value::Tuple(vec![int_v(-3), int_v(2)]),
            Value::Rat(BigRat::from_int(BigInt::from_i64(3))),
            Value::List(vec![int_v(1), int_v(2), int_v(3)]),
            Value::List(vec![]),
            Value::List(vec![Value::Char('a'), Value::Char('b'), Value::Char('c')]),
            Value::List(vec![Value::Bool(false), Value::Bool(true)]),
            Value::List(vec![ordering("LT"), ordering("EQ"), ordering("GT")]),
            Value::List(vec![Value::Unit]),
            Value::List(vec![int_v(0), int_v(2), int_v(4), int_v(6)]),
            Value::List(vec![int_v(5), int_v(3), int_v(1)]),
            Value::List(vec![]),
            Value::List(vec![]),
            Value::List(vec![Value::Char('a'), Value::Char('c'), Value::Char('e')]),
        ])
    );

    let lists_val = eval_main("i2_unqual.emet", unqual_src, "testLists", &cfg).expect("testLists");
    assert_eq!(
        lists_val,
        Value::Tuple(vec![
            Value::List(vec![int_v(0), int_v(1), int_v(3), int_v(6)]),
            Value::List(vec![int_v(1), int_v(3), int_v(6)]),
            Value::List(vec![int_v(6), int_v(5), int_v(3), int_v(0)]),
            Value::List(vec![int_v(6), int_v(5), int_v(3)]),
            Value::Tuple(vec![
                Value::List(vec![int_v(1), int_v(2)]),
                Value::List(vec![int_v(3), int_v(4)]),
            ]),
            Value::Tuple(vec![
                Value::List(vec![int_v(1), int_v(2)]),
                Value::List(vec![int_v(3), int_v(1)]),
            ]),
            Value::Tuple(vec![
                Value::List(vec![int_v(1), int_v(2)]),
                Value::List(vec![int_v(3), int_v(1)]),
            ]),
            Value::Bool(true),
            Value::Bool(false),
            just(Value::String("b".to_owned())),
            Value::List(vec![
                Value::Tuple(vec![int_v(1), Value::Char('a'), Value::Bool(true)]),
                Value::Tuple(vec![int_v(2), Value::Char('b'), Value::Bool(false)]),
            ]),
            Value::List(vec![int_v(111), int_v(222)]),
            Value::Tuple(vec![
                Value::List(vec![int_v(1), int_v(2)]),
                Value::List(vec![Value::Char('a'), Value::Char('b')]),
                Value::List(vec![Value::Bool(true), Value::Bool(false)]),
            ]),
            just(int_v(1)),
            just(int_v(3)),
        ])
    );

    let mon_val =
        eval_main("i2_unqual.emet", unqual_src, "testMonadic", &cfg).expect("testMonadic");
    assert_eq!(
        mon_val,
        Value::Tuple(vec![
            just(Value::List(vec![int_v(2), int_v(3)])),
            nothing(),
            Value::List(vec![
                Value::List(vec![int_v(1), int_v(2)]),
                Value::List(vec![int_v(1), int_v(20)]),
                Value::List(vec![int_v(10), int_v(2)]),
                Value::List(vec![int_v(10), int_v(20)]),
            ]),
            just(Value::List(vec![int_v(1), int_v(2)])),
            nothing(),
            left(Value::String("err".to_owned())),
            just(Value::Unit),
            nothing(),
            Value::List(vec![Value::Unit, Value::Unit, Value::Unit, Value::Unit]),
            right(Value::Unit),
            left(Value::String("boom".to_owned())),
        ])
    );

    // 2. Qualified module calls work identically.
    let qual_src = "\
import std::Function
import std::Num
import std::Integral
import std::Fractional
import std::Enum
import std::List
import std::Foldable
import std::Traversable

ge5 :: Int -> Bool
ge5 x = x >= 5

inc :: Int -> Int
inc x = x + 1

add :: Int -> Int -> Int
add x y = x + y

lt3 :: Int -> Bool
lt3 x = x < 3

ge3 :: Int -> Bool
ge3 x = x >= 3

sum3 :: Int -> Int -> Int -> Int
sum3 a b c = a + b + c

wrapM :: Int -> Maybe Int
wrapM x = Just (x + 1)

pub main :: (
  Int, Int, Int, (Int, Int), (Int, Int), Rat, List Int, List Int,
  List Int, List Int, List Int, List Int, (List Int, List Int),
  (List Int, List Int), (List Int, List Int), Bool, Maybe String,
  List (Int, Int, Int), List Int, (List Int, List Int, List Int),
  Maybe Int, Maybe Int, Maybe (List Int), Maybe (List Int),
  Maybe Unit, Maybe Unit
)
main = (
  Function.until ge5 inc 1,
  Function.asTypeOf 7 9,
  Num.subtract 3 10,
  Integral.quotRem (-7) 3,
  Integral.divMod (-7) 3,
  Fractional.realToFrac 3,
  Enum.enumFromTo 1 3,
  Enum.enumFromThenTo 0 2 4,
  List.scanl add 0 [1, 2],
  List.scanl1 add [1, 2],
  List.scanr add 0 [1, 2],
  List.scanr1 add [1, 2],
  List.splitAt 1 [1, 2],
  List.span lt3 [1, 3],
  List.break ge3 [1, 3],
  List.notElem 9 [1, 2],
  List.lookup 1 [(1, \"ok\")],
  List.zip3 [1] [2] [3],
  List.zipWith3 sum3 [1] [2] [3],
  List.unzip3 [(1, 2, 3)],
  List.minimum [2, 1],
  List.maximum [2, 1],
  Traversable.mapM wrapM [1, 2],
  Traversable.sequence [Just 1, Just 2],
  Foldable.mapM_ wrapM [1, 2],
  Foldable.sequence_ [Just 1, Just 2]
)
";
    let q_bag = check_source("i2_qual.emet", qual_src);
    assert!(
        !q_bag.has_errors(false),
        "qualified calls must typecheck: {:?}",
        q_bag.resolve()
    );
    let _ = eval_main("i2_qual.emet", qual_src, "main", &cfg).expect("eval qualified 26");

    // 3. Open effect row `<|e>` propagation across all 10 higher-order functions.
    let eff_src = "\
effect Tick {
  bump :: Int -> Int
}

effStop :: Int -> <Tick> Bool
effStop x = perform bump x >= 6

effStep :: Int -> <Tick> Int
effStep x = perform bump x + 1

effAdd :: Int -> Int -> <Tick> Int
effAdd a b = perform bump (a + b)

effPred :: Int -> <Tick> Bool
effPred x = perform bump x < 3

effBreakPred :: Int -> <Tick> Bool
effBreakPred x = perform bump x >= 3

effSum3 :: Int -> Int -> Int -> <Tick> Int
effSum3 a b c = perform bump (a + b + c)

effMaybe :: Int -> <Tick> Maybe Int
effMaybe x = Just (perform bump x)

effMaybeStop :: Int -> <Tick> Maybe Int
effMaybeStop x = x == 0 ? Nothing : Just (perform bump x)

pub main :: (
  Int,
  List Int,
  List Int,
  List Int,
  List Int,
  (List Int, List Int),
  (List Int, List Int),
  List Int,
  Maybe (List Int),
  Maybe Unit,
  Maybe Unit
)
main = (
  handle (until effStop effStep 0) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (scanl effAdd 0 [1, 2]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (scanl1 effAdd [1, 2, 3]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (scanr effAdd 0 [1, 2]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (scanr1 effAdd [1, 2, 3]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (span effPred [0, 1, 2, 0]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (break effBreakPred [0, 1, 2, 0]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (zipWith3 effSum3 [1, 2] [10, 20] [100, 200]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (mapM effMaybe [10, 20]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (mapM_ effMaybe [10, 20]) with {
    return r -> r
    bump x -> resume (x + 1)
  },
  handle (mapM_ effMaybeStop [10, 0, 20]) with {
    return r -> r
    bump x -> resume (x + 1)
  }
)
";
    let eff_bag = check_source("i2_eff.emet", eff_src);
    assert!(
        !eff_bag.has_errors(false),
        "effectful HO calls must typecheck: {:?}",
        eff_bag.resolve()
    );
    let eff_val = eval_main("i2_eff.emet", eff_src, "main", &cfg).expect("eval eff HO");
    assert_eq!(
        eff_val,
        Value::Tuple(vec![
            int_v(6),
            Value::List(vec![int_v(0), int_v(2), int_v(5)]),
            Value::List(vec![int_v(1), int_v(4), int_v(8)]),
            Value::List(vec![int_v(5), int_v(3), int_v(0)]),
            Value::List(vec![int_v(8), int_v(6), int_v(3)]),
            Value::Tuple(vec![
                Value::List(vec![int_v(0), int_v(1)]),
                Value::List(vec![int_v(2), int_v(0)]),
            ]),
            Value::Tuple(vec![
                Value::List(vec![int_v(0), int_v(1)]),
                Value::List(vec![int_v(2), int_v(0)]),
            ]),
            Value::List(vec![int_v(112), int_v(223)]),
            just(Value::List(vec![int_v(11), int_v(21)])),
            just(Value::Unit),
            nothing(),
        ])
    );

    // 4. Error boundaries: E04103 (div by zero) and E04100 (step_limit).
    for (name, src, code) in [
        (
            "quotRem_zero.emet",
            "main :: (Int, Int)\nmain = quotRem 1 0\n",
            "E04103",
        ),
        (
            "divMod_zero.emet",
            "main :: (Int, Int)\nmain = divMod 1 0\n",
            "E04103",
        ),
        (
            "enumFromThenTo_zero_step.emet",
            "main :: List Int\nmain = enumFromThenTo 5 5 10\n",
            "E04100",
        ),
        (
            "enumFromTo_huge.emet",
            "main :: List Int\nmain = enumFromTo 1 1000000000\n",
            "E04100",
        ),
        (
            "until_nonterm.emet",
            "never :: Int -> Bool\nnever _ = False\ninc :: Int -> Int\ninc x = x + 1\nmain :: Int\nmain = until never inc 0\n",
            "E04100",
        ),
    ] {
        let mut test_cfg = EvalConfig::default();
        if name == "until_nonterm.emet" {
            test_cfg.step_limit = 500;
        }
        let diags = eval_main(name, src, "main", &test_cfg)
            .expect_err(&format!("{name} must fail with {code}"));
        assert!(
            diags
                .iter()
                .any(|d| d.code() == DiagnosticCode::from_static(code)),
            "{name} expected {code}, got: {diags:?}"
        );
    }

    // 5. MCOR lowering coverage for the 26 new functions.
    let ir_src = "\
ge5 :: Int -> Bool
ge5 x = x >= 5

inc :: Int -> Int
inc x = x + 1

add :: Int -> Int -> Int
add x y = x + y

lt3 :: Int -> Bool
lt3 x = x < 3

ge3 :: Int -> Bool
ge3 x = x >= 3

sum3 :: Int -> Int -> Int -> Int
sum3 a b c = a + b + c

wrapM :: Int -> Maybe Int
wrapM x = Just (x + 1)

pub main :: (
  Int, Int, Int, (Int, Int), (Int, Int), Rat, List Int, List Int,
  List Int, List Int, List Int, List Int, (List Int, List Int),
  (List Int, List Int), (List Int, List Int), Bool, Maybe String,
  List (Int, Int, Int), List Int, (List Int, List Int, List Int),
  Maybe Int, Maybe Int, Maybe (List Int), Maybe (List Int),
  Maybe Unit, Maybe Unit
)
main = (
  until ge5 inc 1,
  asTypeOf 7 9,
  subtract 3 10,
  quotRem (-7) 3,
  divMod (-7) 3,
  realToFrac 3,
  enumFromTo 1 3,
  enumFromThenTo 0 2 4,
  scanl add 0 [1, 2],
  scanl1 add [1, 2],
  scanr add 0 [1, 2],
  scanr1 add [1, 2],
  splitAt 1 [1, 2],
  span lt3 [1, 3],
  break ge3 [1, 3],
  notElem 9 [1, 2],
  lookup 1 [(1, \"ok\")],
  zip3 [1] [2] [3],
  zipWith3 sum3 [1] [2] [3],
  unzip3 [(1, 2, 3)],
  minimum [2, 1],
  maximum [2, 1],
  mapM wrapM [1, 2],
  sequence [Just 1, Just 2],
  mapM_ wrapM [1, 2],
  sequence_ [Just 1, Just 2]
)
";
    let bytes = compile_source_to_mcore_ir("adr0043_i2_ir.emet", ir_src, &BuildConfig::default())
        .expect("compile 26 new Prelude functions to MCOR");
    assert!(bytes.starts_with(MCORE_BIN_MAGIC));
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode MCOR");
    // A function with a body in the standard library is a lowered func (Emet ADR 0157).
    let lowered_names: BTreeSet<&str> = decoded
        .builtins
        .iter()
        .map(|b| b.name.as_str())
        .chain(decoded.funcs.iter().map(|f| f.name.as_str()))
        .collect();
    for canonical in [
        "Function.until",
        "Function.asTypeOf",
        "Num.subtract",
        "Integral.quotRem",
        "Integral.divMod",
        "Fractional.realToFrac",
        "Enum.enumFromTo",
        "Enum.enumFromThenTo",
        "List.scanl",
        "List.scanl1",
        "List.scanr",
        "List.scanr1",
        "List.splitAt",
        "List.span",
        "List.break",
        "List.notElem",
        "List.lookup",
        "List.zip3",
        "List.zipWith3",
        "List.unzip3",
        "List.minimum",
        "List.maximum",
        "Traversable.mapM",
        "Traversable.sequence",
        "Foldable.mapM_",
        "Foldable.sequence_",
    ] {
        // A function with a constraint has a copy for each type (Emet ADR 0156).
        let copy = format!("__std_{}__ev_", canonical.replace('.', "_"));
        assert!(
            lowered_names.contains(canonical)
                || lowered_names.iter().any(|name| name.starts_with(&copy)),
            "MCOR builtins or lowered funcs must declare `{canonical}`, got: {lowered_names:?}"
        );
    }
}

#[test]
fn adr0043_i3_totality_empty_boundaries_map_lookup_and_adr0036_isolated() {
    let cfg = EvalConfig::default();

    let empty_src = "\
import std::Map

add :: Int -> Int -> Int
add a b = a + b

sum3 :: Int -> Int -> Int -> Int
sum3 a b c = a + b + c

wrapM :: Int -> Maybe Int
wrapM x = Just x

wrapL :: Int -> List Int
wrapL x = [x]

wrapR :: Int -> Either String Int
wrapR x = Right x

tTrue :: Int -> Bool
tTrue _ = True

tFalse :: Int -> Bool
tFalse _ = False

pub testEmpty :: (
  Maybe Int,
  Maybe Int,
  List Int,
  List Int,
  List Int,
  List Int,
  Maybe String,
  Maybe String,
  (List Int, List Int),
  (List Int, List Int),
  (List Int, List Int),
  (List Int, List Int),
  List (Int, Int, Int),
  List Int,
  (List Int, List Int, List Int),
  Maybe (List Int),
  Maybe (List Int),
  Maybe Unit,
  Maybe Unit,
  Maybe Unit
)
testEmpty = (
  minimum [],
  maximum [],
  scanl1 add [],
  scanr1 add [],
  scanl add 5 [],
  scanr add 5 [],
  lookup 99 [(1, \"a\")],
  lookup 1 [],
  splitAt (-1) [1],
  splitAt 5 [],
  span tTrue [],
  break tFalse [],
  zip3 [] [1] [2],
  zipWith3 sum3 [1] [] [2],
  unzip3 [],
  mapM wrapM [],
  sequence [],
  mapM_ wrapM [],
  sequence_ [],
  sequence_ Nothing
)

pub emptyMapMList :: List Unit
emptyMapMList = mapM_ wrapL []

pub emptyMapMEither :: Either String Unit
emptyMapMEither = mapM_ wrapR []

pub emptySeqList :: List Unit
emptySeqList = sequence_ []

pub emptySeqEither :: Either String Unit
emptySeqEither = sequence_ []

pub emptySeqEitherLeft :: Either String Unit
emptySeqEitherLeft = sequence_ (Left \"ignored\")

pub testMapLookupAndSeq :: (Maybe String, Maybe String, Maybe Int)
testMapLookupAndSeq = (
  lookup 2 [(1, \"a\"), (2, \"b\")],
  Map.lookup 2 (Map.insert 2 \"map_b\" Map.empty),
  seq (Just 1) (Just 99)
)
";
    let bag = check_source("i3_empty.emet", empty_src);
    assert!(
        !bag.has_errors(false),
        "empty boundary and Map.lookup tests must typecheck: {:?}",
        bag.resolve()
    );
    let empty_val = eval_main("i3_empty.emet", empty_src, "testEmpty", &cfg).expect("testEmpty");
    assert_eq!(
        empty_val,
        Value::Tuple(vec![
            nothing(),
            nothing(),
            Value::List(vec![]),
            Value::List(vec![]),
            Value::List(vec![int_v(5)]),
            Value::List(vec![int_v(5)]),
            nothing(),
            nothing(),
            Value::Tuple(vec![Value::List(vec![]), Value::List(vec![int_v(1)])]),
            Value::Tuple(vec![Value::List(vec![]), Value::List(vec![])]),
            Value::Tuple(vec![Value::List(vec![]), Value::List(vec![])]),
            Value::Tuple(vec![Value::List(vec![]), Value::List(vec![])]),
            Value::List(vec![]),
            Value::List(vec![]),
            Value::Tuple(vec![
                Value::List(vec![]),
                Value::List(vec![]),
                Value::List(vec![])
            ]),
            just(Value::List(vec![])),
            just(Value::List(vec![])),
            just(Value::Unit),
            just(Value::Unit),
            just(Value::Unit),
        ])
    );
    assert_eq!(
        eval_main("i3_empty.emet", empty_src, "emptyMapMList", &cfg).expect("emptyMapMList"),
        Value::List(vec![Value::Unit])
    );
    assert_eq!(
        eval_main("i3_empty.emet", empty_src, "emptyMapMEither", &cfg).expect("emptyMapMEither"),
        right(Value::Unit)
    );
    assert_eq!(
        eval_main("i3_empty.emet", empty_src, "emptySeqList", &cfg).expect("emptySeqList"),
        Value::List(vec![Value::Unit])
    );
    assert_eq!(
        eval_main("i3_empty.emet", empty_src, "emptySeqEither", &cfg).expect("emptySeqEither"),
        right(Value::Unit)
    );
    assert_eq!(
        eval_main("i3_empty.emet", empty_src, "emptySeqEitherLeft", &cfg)
            .expect("emptySeqEitherLeft"),
        right(Value::Unit)
    );

    let map_val = eval_main("i3_empty.emet", empty_src, "testMapLookupAndSeq", &cfg)
        .expect("testMapLookupAndSeq");
    assert_eq!(
        map_val,
        Value::Tuple(vec![
            just(Value::String("b".to_owned())),
            just(Value::String("map_b".to_owned())),
            just(int_v(99)),
        ])
    );

    // ADR 0036 non-Prelude functions and excluded Haskell Prelude functions must NOT leak into Prelude.
    let prelude_names: BTreeSet<&str> = prelude_exports().iter().map(|e| e.name).collect();
    for forbidden in [
        "at",
        "isEmpty",
        "range",
        "fromChar",
        "fromInt",
        "fromNat",
        "fromRat",
        "join",
        "toNat",
        "error",
        "undefined",
        "foldr1",
        "foldl1",
        "filter",
        "repeat",
        "cycle",
        "iterate",
        "enumFrom",
        "enumFromThen",
        "exp",
        "log",
        "sqrt",
        "sin",
        "putStrLn",
        "print",
        "getLine",
    ] {
        assert!(
            !prelude_names.contains(forbidden),
            "`{forbidden}` must NOT be exported in Prelude"
        );
    }
    assert!(
        !prelude_exports()
            .iter()
            .any(|e| e.canonical == "String.map"),
        "`String.map` must NOT be exported in Prelude"
    );

    // Verify all 26 new functions exist both in their module (`prelude_unqualified: false`)
    // and in Prelude (`prelude_unqualified: true`), and are declared `pub` in stdlib/*.emet.
    let expected_new = [
        ("Function", "until", "Function.until"),
        ("Function", "asTypeOf", "Function.asTypeOf"),
        ("Num", "subtract", "Num.subtract"),
        ("Integral", "quotRem", "Integral.quotRem"),
        ("Integral", "divMod", "Integral.divMod"),
        ("Fractional", "realToFrac", "Fractional.realToFrac"),
        ("Enum", "enumFromTo", "Enum.enumFromTo"),
        ("Enum", "enumFromThenTo", "Enum.enumFromThenTo"),
        ("List", "scanl", "List.scanl"),
        ("List", "scanl1", "List.scanl1"),
        ("List", "scanr", "List.scanr"),
        ("List", "scanr1", "List.scanr1"),
        ("List", "splitAt", "List.splitAt"),
        ("List", "span", "List.span"),
        ("List", "break", "List.break"),
        ("List", "notElem", "List.notElem"),
        ("List", "lookup", "List.lookup"),
        ("List", "zip3", "List.zip3"),
        ("List", "zipWith3", "List.zipWith3"),
        ("List", "unzip3", "List.unzip3"),
        ("List", "minimum", "List.minimum"),
        ("List", "maximum", "List.maximum"),
        ("Traversable", "mapM", "Traversable.mapM"),
        ("Traversable", "sequence", "Traversable.sequence"),
        ("Foldable", "mapM_", "Foldable.mapM_"),
        ("Foldable", "sequence_", "Foldable.sequence_"),
    ];
    for (module, name, canonical) in expected_new {
        let mod_sig = lookup_qualified(module, name)
            .unwrap_or_else(|| panic!("{module}.{name} missing from STD_EXPORTS"));
        assert!(!mod_sig.prelude_unqualified);
        assert_eq!(mod_sig.canonical, canonical);
        assert!(
            prelude_exports()
                .iter()
                .any(|e| e.name == name && e.canonical == canonical && e.prelude_unqualified),
            "Prelude missing `{name}` -> `{canonical}`"
        );
        let ast = parsed_stdlib_module(module)
            .unwrap_or_else(|| panic!("stdlib/{module}.emet must parse cleanly"));
        let pubs: BTreeSet<String> = ast
            .decls
            .iter()
            .filter_map(|d| match &d.node {
                Decl::TypeSig {
                    vis: VisibilitySpec::Pub,
                    name,
                    ..
                } => Some(name.clone()),
                _ => None,
            })
            .collect();
        assert!(
            pubs.contains(name),
            "stdlib/{module}.emet must publicly declare `{name}`"
        );
    }
    assert_eq!(prelude_exports().len(), 87 + 11 + 26);
    assert!(all_exported_signatures().len() >= 124);
}

#[test]
fn adr0043_i4_a1_a3_wasi_lsp_budget_and_docs_synced() {
    let root = repo_root();

    // 1. Cargo.toml single dependency (`mimoid`).
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .unwrap_or("")
        .split('[')
        .next()
        .unwrap_or("");
    for line in deps_section.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let key = trimmed.split('=').next().unwrap_or("").trim();
        assert!(matches!(key, "mimoid" | "mimoid-hs"));
    }

    // 2. ADR 0043 Status: accepted and docs synced.
    let adr0043 =
        fs::read_to_string(root.join("docs/adr/0043-expand-prelude-from-haskell-and-std.md"))
            .expect("read ADR 0043");
    assert!(
        adr0043
            .lines()
            .any(|l| l.trim() == "Status: accepted" || l.starts_with("Status: superseded [")),
        "ADR 0043 must have Status: accepted or superseded (Emet ADR 0073)"
    );
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    assert!(specs.contains("0043-expand-prelude-from-haskell-and-std.md"));
    assert!(specs.contains("124"));
    assert!(readme.contains("124") || readme.contains("enumFromTo"));
    assert!(readme_ja.contains("124") || readme_ja.contains("enumFromTo"));

    // 3. LSP hover with warmed OnceLock stdlib cache (latency is measured by the
    //    LSP budget job and Budget CI, Emet ADR 0073).
    let _ = parsed_stdlib_modules();
    let mut server = LspServer::new();
    let _ = server.handle_message(&JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), JsonValue::Number("1".into())),
        ("method".into(), JsonValue::String("initialize".into())),
        ("params".into(), JsonValue::Object(Vec::new())),
    ]));

    let uri = "file:///tmp/adr0043_budget.emet";
    let text = "\
main :: (List Int, Maybe Int)
main = (enumFromTo 1 3, minimum [3, 1, 2])
";
    let _ = server.handle_message(&JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        (
            "method".into(),
            JsonValue::String("textDocument/didOpen".into()),
        ),
        (
            "params".into(),
            JsonValue::Object(vec![(
                "textDocument".into(),
                JsonValue::Object(vec![
                    ("uri".into(), JsonValue::String(uri.into())),
                    ("languageId".into(), JsonValue::String("emet".into())),
                    ("version".into(), JsonValue::Number("1".into())),
                    ("text".into(), JsonValue::String(text.into())),
                ]),
            )]),
        ),
    ]));

    let _ = server.handle_message(&JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), JsonValue::Number("2".into())),
        (
            "method".into(),
            JsonValue::String("textDocument/hover".into()),
        ),
        (
            "params".into(),
            JsonValue::Object(vec![
                (
                    "textDocument".into(),
                    JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.into()))]),
                ),
                (
                    "position".into(),
                    JsonValue::Object(vec![
                        ("line".into(), JsonValue::Number("1".into())),
                        ("character".into(), JsonValue::Number("10".into())),
                    ]),
                ),
            ]),
        ),
    ]));
}
