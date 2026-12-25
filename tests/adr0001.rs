use emet::check::check_module;
use emet::diagnostic::{DiagnosticBag, DiagnosticCode, Severity};
use emet::eval::{EvalConfig, Value, compile_and_eval, eval_function};
use emet::explain::DiagnosticRegistry;
use emet::json::{DEFAULT_MAX_JSON_DEPTH, JsonValue, parse_json, parse_json_with_max_depth};
use emet::numeric::{
    BigInt, BigNat, BigRat, CoreType, NumericError, NumericValue, Unmetered, is_subtype,
    parse_numeric_literal,
};
use emet::peg_json::{decode_peg_json, peg_ast_to_module};
use emet::syntax::{parse_module, validate_source_bytes};

fn assert_all_codes_registered(diags: &[emet::diagnostic::Diagnostic]) {
    let registry = DiagnosticRegistry::builtin();
    for d in diags {
        assert!(
            registry.get(d.code()).is_some(),
            "diagnostic code {} must be registered in DiagnosticRegistry::builtin()",
            d.code()
        );
    }
}

fn has_code(diags: &[emet::diagnostic::Diagnostic], code: &'static str) -> bool {
    let target = DiagnosticCode::from_static(code);
    diags.iter().any(|d| d.code() == target)
}

fn check_source(file: &str, src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(file, src, &mut bag) {
        check_module(file, src, &module, &mut bag);
    }
    let resolved = bag.resolve();
    assert_all_codes_registered(&resolved);
    bag
}

#[test]
fn adr0001_i1_ast_invariant_across_indentation_preserving_newlines_and_parens() {
    let src_compact = "\
add :: Int -> Int -> Int
add x y = x + y

unitId :: Unit -> Unit
unitId () = ()

main :: Int
main = add 10 20
";

    let src_indented = "\
    add :: Int -> Int -> Int
        add x y = x + y

  unitId :: Unit -> Unit
      unitId () = ()

          main :: Int
    main = add 10 20
";

    let mut bag_a = DiagnosticBag::new();
    let mod_a = parse_module("a.emet", src_compact, &mut bag_a).expect("compact module parses");
    assert!(!bag_a.has_errors(false));

    let mut bag_b = DiagnosticBag::new();
    let mod_b = parse_module("b.emet", src_indented, &mut bag_b).expect("indented module parses");
    assert!(!bag_b.has_errors(false));

    assert_eq!(mod_a, mod_b, "AST must be invariant under indentation");

    // Unit literal & pattern accepted and evaluates to Unit.
    let res_unit = compile_and_eval(
        "a.emet",
        src_compact,
        "unitId",
        vec![Value::Unit],
        &EvalConfig::default(),
    )
    .expect("unitId evaluates");
    assert_eq!(res_unit.value, Value::Unit);

    let res_a = eval_function(&mod_a, "main", vec![], &EvalConfig::default()).expect("main a");
    let res_b = eval_function(&mod_b, "main", vec![], &EvalConfig::default()).expect("main b");
    assert_eq!(res_a.value, res_b.value);
    assert_eq!(res_a.value, Value::Int(BigInt::from_i64(30)));

    // Boundary: UTF-8 BOM rejected before parsing with E01001.
    let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
    bom_bytes.extend_from_slice(b"x :: Int\nx = 1\n");
    let mut bom_bag = DiagnosticBag::new();
    assert!(validate_source_bytes("bom.emet", &bom_bytes, &mut bom_bag).is_none());
    let bom_diags = bom_bag.resolve();
    assert_all_codes_registered(&bom_diags);
    assert!(has_code(&bom_diags, "E01001"));

    // Boundary: CRLF rejected before parsing with E01001.
    let crlf_bytes = b"x :: Int\r\nx = 1\r\n";
    let mut crlf_bag = DiagnosticBag::new();
    assert!(validate_source_bytes("crlf.emet", crlf_bytes, &mut crlf_bag).is_none());
    let crlf_diags = crlf_bag.resolve();
    assert_all_codes_registered(&crlf_diags);
    assert!(has_code(&crlf_diags, "E01001"));

    // Boundary: invalid UTF-8 rejected before parsing with E01001.
    let bad_utf8 = [b'x', b' ', 0xFF, b'\n'];
    let mut utf8_bag = DiagnosticBag::new();
    assert!(validate_source_bytes("bad.emet", &bad_utf8, &mut utf8_bag).is_none());
    assert!(has_code(&utf8_bag.resolve(), "E01001"));
}

#[test]
fn adr0001_i2_where_zero_arg_and_lazy_memoize_once_and_detect_cycles() {
    // Left-to-right strict argument evaluation order + short-circuit && / ||.
    // `loopVal` reaches itself through `g`, which the check of Emet ADR 0135
    // leaves to the run (`loopVal = loopVal` is `E02126` before the run).
    let strict_order_src = "\
pair :: Int -> Int -> (Int, Int)
pair x y = (x, y)

shortAnd :: Bool -> Int -> Bool
shortAnd b n = b && (n % 0 == 0)

shortOr :: Bool -> Int -> Bool
shortOr b n = b || (n % 0 == 0)

leftFirst :: Int
leftFirst = fstPair (pair (1 % 0) loopVal)
  where {
    loopVal = g 0
    g n = loopVal + n
  }

fstPair :: (Int, Int) -> Int
fstPair (a, _) = a
";
    // leftFirst evaluates left arg (1 / 0 -> E04103) before right arg (loopVal -> E04102).
    let left_err = compile_and_eval(
        "order.emet",
        strict_order_src,
        "leftFirst",
        vec![],
        &EvalConfig::default(),
    )
    .expect_err("left-to-right strict evaluation hits 1 / 0 first");
    let left_diags = left_err.resolve();
    assert_all_codes_registered(&left_diags);
    assert!(has_code(&left_diags, "E04103"), "got {left_diags:?}");

    let and_res = compile_and_eval(
        "order.emet",
        strict_order_src,
        "shortAnd",
        vec![Value::Bool(false), Value::Int(BigInt::from_i64(1))],
        &EvalConfig::default(),
    )
    .expect("&& short-circuits false");
    assert_eq!(and_res.value, Value::Bool(false));

    let or_res = compile_and_eval(
        "order.emet",
        strict_order_src,
        "shortOr",
        vec![Value::Bool(true), Value::Int(BigInt::from_i64(1))],
        &EvalConfig::default(),
    )
    .expect("|| short-circuits true");
    assert_eq!(or_res.value, Value::Bool(true));

    // Unreferenced lazy expression & lazy argument + single memoization check.
    let lazy_src = "\
keepFirst :: Int -> lazy Int -> Int
keepFirst a b = a

useTwice :: lazy Int -> Int
useTwice x = x + x

fib :: Int -> Int
fib n = n <= 1 ? n : fib (n - 1) + fib (n - 2)

testUnusedLazyArg :: Int
testUnusedLazyArg = keepFirst 42 (1 % 0)

testUnusedLazyExpr :: Int
testUnusedLazyExpr = keepFirst 7 (lazy (1 % 0))

testWhereOnce :: Int -> Int
testWhereOnce n = n + shared + shared
  where {
    shared = 10 * 3 + 1
  }

testLazyOnce :: Int -> Int
testLazyOnce n = useTwice (fib n)
";

    let unused_arg = compile_and_eval(
        "lazy.emet",
        lazy_src,
        "testUnusedLazyArg",
        vec![],
        &EvalConfig::default(),
    )
    .expect("unused lazy parameter must not evaluate 1 / 0");
    assert_eq!(unused_arg.value, Value::Int(BigInt::from_i64(42)));

    let unused_expr = compile_and_eval(
        "lazy.emet",
        lazy_src,
        "testUnusedLazyExpr",
        vec![],
        &EvalConfig::default(),
    )
    .expect("unused lazy expr must not evaluate 1 / 0");
    assert_eq!(unused_expr.value, Value::Int(BigInt::from_i64(7)));

    let trace_cfg = EvalConfig {
        record_trace: true,
        ..EvalConfig::default()
    };
    let where_once = compile_and_eval(
        "lazy.emet",
        lazy_src,
        "testWhereOnce",
        vec![Value::Int(BigInt::from_i64(3))],
        &trace_cfg,
    )
    .expect("where binding evaluates");
    assert_eq!(where_once.value, Value::Int(BigInt::from_i64(65)));
    let shared_evals = where_once
        .stats
        .trace
        .iter()
        .filter(|entry| entry.as_str() == "thunk:shared")
        .count();
    assert_eq!(
        shared_evals, 1,
        "where binding `shared` must be evaluated at most once, trace: {:?}",
        where_once.stats.trace
    );

    let lazy_once = compile_and_eval(
        "lazy.emet",
        lazy_src,
        "testLazyOnce",
        vec![Value::Int(BigInt::from_i64(8))],
        &trace_cfg,
    )
    .expect("lazy arg evaluates once");
    assert_eq!(lazy_once.value, Value::Int(BigInt::from_i64(42)));
    let fib_calls = lazy_once
        .stats
        .trace
        .iter()
        .filter(|entry| entry.as_str() == "call:fib")
        .count();
    let direct_fib = compile_and_eval(
        "lazy.emet",
        lazy_src,
        "fib",
        vec![Value::Int(BigInt::from_i64(8))],
        &trace_cfg,
    )
    .expect("direct fib");
    let single_fib_calls = direct_fib
        .stats
        .trace
        .iter()
        .filter(|entry| entry.as_str() == "call:fib")
        .count();
    assert_eq!(
        fib_calls, single_fib_calls,
        "lazy argument (fib 8) must only evaluate once in useTwice"
    );

    // Cycle detection in where 0-arg binding and explicit lazy binding.
    // `loop = loop` and `lazy x = y; lazy y = x` are `E02126` before the run
    // and are tested in `tests/adr0135.rs` (Emet ADR 0135); these cycles
    // pass through `lazy` or a function body, which only the run finds.
    let cycle_where_src = "\
badWhere :: Int
badWhere = loop
  where {
    loop = lazy loop
  }
";
    let cycle_where_err = compile_and_eval(
        "cycle_where.emet",
        cycle_where_src,
        "badWhere",
        vec![],
        &EvalConfig::default(),
    )
    .expect_err("self-cyclic where binding must fail with E04102");
    assert!(has_code(&cycle_where_err.resolve(), "E04102"));

    let cycle_lazy_src = "\
badLazy :: Int
badLazy = x
  where {
    lazy x = h 0
    h n = y + n
    lazy y = x
  }
";
    let cycle_lazy_err = compile_and_eval(
        "cycle_lazy.emet",
        cycle_lazy_src,
        "badLazy",
        vec![],
        &EvalConfig::default(),
    )
    .expect_err("mutually cyclic lazy bindings must fail with E04102");
    assert!(has_code(&cycle_lazy_err.resolve(), "E04102"));
}

#[test]
fn adr0001_i3_mutual_tail_recursion_completes_without_depth_overflow() {
    let tco_src = "\
isEven :: Int -> Bool
isEven 0 = True
isEven n = isOdd (n - 1)

isOdd :: Int -> Bool
isOdd 0 = False
isOdd n = isEven (n - 1)

sumAcc :: Int -> Int -> Int
sumAcc n acc = n == 0 ? acc : sumAcc (n - 1) (acc + step)
  where {
    step = 1
  }

nonTail :: Int -> Int
nonTail 0 = 0
nonTail n = 1 + nonTail (n - 1)
";

    let res = compile_and_eval(
        "tco.emet",
        tco_src,
        "isEven",
        vec![Value::Nat(BigNat::from_u64(120_000))],
        &EvalConfig::default(),
    )
    .expect("120,000 mutual tail calls must succeed without depth overflow");
    assert_eq!(res.value, Value::Bool(true));
    assert!(
        res.stats.tail_calls >= 120_000,
        "expected >= 120,000 tail calls, got {}",
        res.stats.tail_calls
    );
    assert!(
        res.stats.max_non_tail_depth <= 2,
        "tail calls must execute in constant frames, max_non_tail_depth={}",
        res.stats.max_non_tail_depth
    );

    let sum_res = compile_and_eval(
        "tco.emet",
        tco_src,
        "sumAcc",
        vec![
            Value::Nat(BigNat::from_u64(100_005)),
            Value::Nat(BigNat::from_u64(0)),
        ],
        &EvalConfig::default(),
    )
    .expect("100,005 ternary tail calls with where binding must succeed");
    assert_eq!(sum_res.value, Value::Int(BigInt::from_i64(100_005)));
    assert!(sum_res.stats.max_non_tail_depth <= 2);

    // Verify non-tail recursion still enforces max_non_tail_depth cleanly (E04101).
    let non_tail_err = compile_and_eval(
        "tco.emet",
        tco_src,
        "nonTail",
        vec![Value::Nat(BigNat::from_u64(10_500))],
        &EvalConfig::default(),
    )
    .expect_err("non-tail recursion beyond 10,000 must stop with E04101");
    assert!(has_code(&non_tail_err.resolve(), "E04101"));
}

#[test]
fn adr0001_i4_rejects_non_exhaustive_patterns_and_missing_otherwise_guards() {
    // Non-exhaustive case on Maybe.
    let bad_case = "\
unsafeHead :: Maybe Int -> Int
unsafeHead x = case x of {
  Just v -> v
}
";
    let bag_case = check_source("bad_case.emet", bad_case);
    assert!(bag_case.has_errors(false));
    assert!(has_code(&bag_case.resolve(), "E02103"));

    // Non-exhaustive function equations on custom ADT.
    let bad_adt = "\
data Color = Red | Green | Blue

isRed :: Color -> Bool
isRed Red = True
isRed Green = False
";
    let bag_adt = check_source("bad_adt.emet", bad_adt);
    assert!(bag_adt.has_errors(false));
    assert!(has_code(&bag_adt.resolve(), "E02103"));

    // Guard chain missing trailing otherwise with no catch-all equation.
    let bad_guard = "\
sign :: Int -> Int
sign x
  | x > 0 = 1
  | x < 0 = -1
";
    let bag_guard = check_source("bad_guard.emet", bad_guard);
    assert!(bag_guard.has_errors(false));
    assert!(has_code(&bag_guard.resolve(), "E02107"));

    // Guard chain without otherwise IS accepted when followed by unconditional equation.
    let good_guard_fallback = "\
sign :: Int -> Int
sign x
  | x > 0 = 1
  | x < 0 = -1
sign _ = 0
";
    let bag_fallback = check_source("good_guard.emet", good_guard_fallback);
    assert!(!bag_fallback.has_errors(false));

    // Unreachable branch after wildcard or otherwise -> E07100.
    let unreachable_src = "\
redundant :: Bool -> Int
redundant _ = 1
redundant True = 2

redundantGuard :: Int -> Int
redundantGuard x
  | otherwise = 0
  | x > 0 = 1
";
    let bag_unreachable = check_source("unreachable.emet", unreachable_src);
    let diags = bag_unreachable.resolve();
    assert!(
        diags
            .iter()
            .filter(|d| d.code() == DiagnosticCode::from_static("E07100"))
            .count()
            >= 2
    );
    assert!(
        diags
            .iter()
            .any(|d| matches!(d.severity(), Severity::Warning | Severity::Error))
    );
}

#[test]
fn adr0001_a1_evaluates_core_syntax_unit_and_records_from_peg_ast_json() {
    // 1. Validate RFC 8259 JSON parser (including surrogate pairs and depth guard > 256).
    let parsed = parse_json("{\"s\":\"\\uD83D\\uDE00\",\"n\":42,\"b\":true,\"z\":null}")
        .expect("valid RFC 8259 JSON");
    assert_eq!(
        parsed.get("s").and_then(JsonValue::as_str),
        Some("\u{1F600}")
    );
    assert_eq!(parsed.get("n").and_then(JsonValue::as_u64), Some(42));
    assert_eq!(parsed.get("b").and_then(JsonValue::as_bool), Some(true));

    // Depth > 256 must be rejected.
    let mut deep = String::new();
    for _ in 0..=DEFAULT_MAX_JSON_DEPTH {
        deep.push('[');
    }
    deep.push('0');
    for _ in 0..=DEFAULT_MAX_JSON_DEPTH {
        deep.push(']');
    }
    assert!(parse_json_with_max_depth(&deep, DEFAULT_MAX_JSON_DEPTH).is_err());

    // 2. Decode peg-hs rc7 { cst, ast, errors } JSON representing basic types, Unit, records,
    //    data, type aliases, where, case, and ternary ? :.
    let peg_json = r#"{
  "cst": {
    "type": "rule",
    "kind": "Module",
    "label": null,
    "range": {
      "start": { "offset": 0, "line": 1, "column": 1 },
      "end": { "offset": 10, "line": 1, "column": 11 }
    },
    "children": [
      {
        "type": "token",
        "kind": "TEXT",
        "label": null,
        "range": {
          "start": { "offset": 0, "line": 1, "column": 1 },
          "end": { "offset": 10, "line": 1, "column": 11 }
        },
        "text": "main :: ()"
      }
    ]
  },
  "ast": {
    "type": "Module",
    "constructor": "Module",
    "fields": [[
      {
        "type": "Decl",
        "constructor": "TypeAliasDecl",
        "fields": ["Title", [], { "type": "Type", "constructor": "TyCon", "fields": ["String"] }]
      },
      {
        "type": "Decl",
        "constructor": "DataDecl",
        "fields": [
          "Book",
          [],
          [
            {
              "type": "DataCtor",
              "constructor": "RecordCtor",
              "fields": [
                "Book",
                [
                  { "type": "Field", "constructor": "Field", "fields": ["title", { "type": "Type", "constructor": "TyCon", "fields": ["Title"] }] },
                  { "type": "Field", "constructor": "Field", "fields": ["year", { "type": "Type", "constructor": "TyCon", "fields": ["Nat"] }] }
                ]
              ]
            }
          ]
        ]
      },
      {
        "type": "Decl",
        "constructor": "TypeSigDecl",
        "fields": [
          "describeBook",
          {
            "type": "Type",
            "constructor": "TyFun",
            "fields": [
              { "type": "Type", "constructor": "TyCon", "fields": ["Book"] },
              {
                "type": "Type",
                "constructor": "TyFun",
                "fields": [
                  { "type": "Type", "constructor": "TyCon", "fields": ["Unit"] },
                  { "type": "Type", "constructor": "TyCon", "fields": ["String"] }
                ]
              }
            ]
          }
        ]
      },
      {
        "type": "Decl",
        "constructor": "FunEqDecl",
        "fields": [
          "describeBook",
          [
            {
              "type": "Pat",
              "constructor": "PatRecord",
              "fields": [
                "Book",
                [
                  ["title", { "type": "Pat", "constructor": "PatVar", "fields": ["t"] }],
                  ["year", { "type": "Pat", "constructor": "PatVar", "fields": ["y"] }]
                ]
              ]
            },
            { "type": "Pat", "constructor": "PatUnit", "fields": [] }
          ],
          {
            "type": "Expr",
            "constructor": "ExprTernary",
            "fields": [
              {
                "type": "Expr",
                "constructor": "ExprBinOp",
                "fields": [
                  ">=",
                  { "type": "Expr", "constructor": "ExprVar", "fields": ["y"] },
                  { "type": "Expr", "constructor": "ExprNat", "fields": ["2000"] }
                ]
              },
              {
                "type": "Expr",
                "constructor": "ExprBinOp",
                "fields": [
                  "++",
                  { "type": "Expr", "constructor": "ExprVar", "fields": ["t"] },
                  { "type": "Expr", "constructor": "ExprVar", "fields": ["suffix"] }
                ]
              },
              { "type": "Expr", "constructor": "ExprString", "fields": ["classic"] }
            ]
          },
          [
            {
              "type": "WhereBind",
              "constructor": "WhereEq",
              "fields": [
                "suffix",
                [],
                { "type": "Expr", "constructor": "ExprString", "fields": [" (modern)"] }
              ]
            }
          ]
        ]
      },
      {
        "type": "Decl",
        "constructor": "TypeSigDecl",
        "fields": ["main", { "type": "Type", "constructor": "TyCon", "fields": ["String"] }]
      },
      {
        "type": "Decl",
        "constructor": "FunEqDecl",
        "fields": [
          "main",
          [],
          {
            "type": "Expr",
            "constructor": "ExprApp",
            "fields": [
              {
                "type": "Expr",
                "constructor": "ExprApp",
                "fields": [
                  { "type": "Expr", "constructor": "ExprVar", "fields": ["describeBook"] },
                  {
                    "type": "Expr",
                    "constructor": "ExprRecord",
                    "fields": [
                      "Book",
                      [
                        ["year", { "type": "Expr", "constructor": "ExprNat", "fields": ["2024"] }],
                        ["title", { "type": "Expr", "constructor": "ExprString", "fields": ["Emet"] }]
                      ]
                    ]
                  }
                ]
              },
              { "type": "Expr", "constructor": "ExprUnit", "fields": [] }
            ]
          },
          []
        ]
      }
    ]]
  },
  "errors": []
}"#;

    let peg = decode_peg_json(peg_json).expect("valid peg-hs rc7 JSON");
    assert!(peg.errors.is_empty());
    let mut bag = DiagnosticBag::new();
    let module = peg_ast_to_module("peg.emet", &peg, &mut bag).expect("AST conversion");
    check_module("peg.emet", "", &module, &mut bag);
    assert!(
        !bag.has_errors(false),
        "unexpected diagnostics: {:?}",
        bag.resolve()
    );

    let eval_res = eval_function(&module, "main", vec![], &EvalConfig::default())
        .expect("eval main from peg JSON");
    assert_eq!(eval_res.value, Value::String("Emet (modern)".to_owned()));

    // Empty record C {} must be rejected (E01011).
    let empty_record_src = "\
data Empty = Empty {}
";
    let empty_rec_bag = check_source("empty_rec.emet", empty_record_src);
    assert!(has_code(&empty_rec_bag.resolve(), "E01011"));

    // Symbol literals (:name and :"text") and String != List Char.
    let sym_src = "\
tag :: Symbol
tag = :accent

label :: Symbol
label = :\"heading\"

badStr :: List Char
badStr = \"abc\"
";
    let sym_bag = check_source("sym.emet", sym_src);
    assert!(has_code(&sym_bag.resolve(), "E02101"));
}

#[test]
fn adr0001_a2_checks_numeric_widening_and_rejects_chained_comparisons() {
    // Subtype hierarchy Nat <: Int <: Rat including covariant containers.
    assert!(is_subtype(&CoreType::Nat, &CoreType::Int));
    assert!(is_subtype(&CoreType::Nat, &CoreType::Rat));
    assert!(is_subtype(&CoreType::Int, &CoreType::Rat));
    assert!(!is_subtype(&CoreType::Rat, &CoreType::Int));
    assert!(is_subtype(
        &CoreType::List(Box::new(CoreType::Nat)),
        &CoreType::List(Box::new(CoreType::Rat))
    ));
    assert!(is_subtype(
        &CoreType::Maybe(Box::new(CoreType::Int)),
        &CoreType::Maybe(Box::new(CoreType::Rat))
    ));
    assert!(is_subtype(
        &CoreType::Tuple(vec![CoreType::Nat, CoreType::Int]),
        &CoreType::Tuple(vec![CoreType::Int, CoreType::Rat])
    ));

    // Exact arbitrary-precision arithmetic (no floats).
    let huge = BigNat::from_decimal("123456789012345678901234567890", &mut Unmetered)
        .expect("huge BigNat");
    let two = BigNat::from_u64(2);
    assert_eq!(
        huge.checked_mul(&two, &mut Unmetered).unwrap().to_string(),
        "246913578024691357802469135780"
    );
    let r1 = BigRat::from_literal("0.1").expect("0.1");
    let r2 = BigRat::from_literal("0.2").expect("0.2");
    let r3 = BigRat::from_literal("0.3").expect("0.3");
    assert_eq!(r1.checked_add(&r2, &mut Unmetered).unwrap(), r3);
    assert_eq!(
        BigRat::from_literal("1e-3").unwrap(),
        BigRat::new(BigInt::from_i64(1), BigNat::from_u64(1000), &mut Unmetered).unwrap()
    );

    // Reject invalid numeric literals (.5, 1., 1E3).
    assert!(matches!(
        parse_numeric_literal(".5"),
        Err(NumericError::InvalidLiteral(_))
    ));
    assert!(matches!(
        parse_numeric_literal("1."),
        Err(NumericError::InvalidLiteral(_))
    ));
    assert!(matches!(
        parse_numeric_literal("1E3"),
        Err(NumericError::InvalidLiteral(_))
    ));
    assert!(matches!(
        parse_numeric_literal("42"),
        Ok(NumericValue::Nat(_))
    ));

    // Module-level type check with widening & exact rational evaluation.
    let widen_src = "\
asRat :: Rat -> Rat
asRat x = x

listRat :: List Rat
listRat = [1, 2, -3]

calc :: Rat
calc = asRat 5 + (0.1 + 0.2)
";
    let widen_bag = check_source("widen.emet", widen_src);
    assert!(
        !widen_bag.has_errors(false),
        "widening must typecheck: {:?}",
        widen_bag.resolve()
    );
    let calc_res = compile_and_eval(
        "widen.emet",
        widen_src,
        "calc",
        vec![],
        &EvalConfig::default(),
    )
    .expect("calc evaluates");
    assert_eq!(
        calc_res.value,
        Value::Rat(
            BigRat::new(BigInt::from_i64(53), BigNat::from_u64(10), &mut Unmetered).unwrap()
        )
    );

    // Reject chained non-associative comparisons (`1 < x < 3`).
    let chained_cmp_src = "\
inRange :: Int -> Bool
inRange x = 1 < x < 3
";
    let chained_bag = check_source("chained.emet", chained_cmp_src);
    assert!(has_code(&chained_bag.resolve(), "E01007"));

    // Reject unparenthesized `?` in ternary true branch (E01010).
    let bad_ternary_src = "\
badTern :: Bool -> Bool -> Int
badTern c b = c ? b ? 1 : 2 : 3
";
    let bad_tern_bag = check_source("tern.emet", bad_ternary_src);
    assert!(has_code(&bad_tern_bag.resolve(), "E01010"));

    // Invalid literal in source -> E01003.
    let bad_lit_src = "\
x :: Rat
x = .5
";
    let bad_lit_bag = check_source("bad_lit.emet", bad_lit_src);
    assert!(has_code(&bad_lit_bag.resolve(), "E01003"));
}

#[test]
fn adr0001_a3_rejects_disallowed_keywords_and_invalid_where_positions() {
    // Disallowed reserved keywords: as, if, then, else, for, while, let, standalone in.
    for kw_src in [
        "f :: Int -> Int\nf x = if x > 0 then 1 else 0\n",
        "f :: Int -> Int\nf x = let y = x in y\n",
        "f :: Int -> Int\nf x = for x\n",
        "f :: Int -> Int\nf x = while x\n",
        "f :: Int -> Int\nf x = x as Int\n",
        "f :: Int -> Int\nf x = x in x\n",
    ] {
        let bag = check_source("kw.emet", kw_src);
        assert!(
            has_code(&bag.resolve(), "E01004"),
            "expected E01004 for:\n{kw_src}\ngot: {:?}",
            bag.resolve()
        );
    }

    // `assume ... in` is allowed as syntax keyword (not E01004).
    let assume_src = "\
pos :: Int -> Int
pos x = assume (x > 0) in x
";
    let assume_bag = check_source("assume.emet", assume_src);
    assert!(!has_code(&assume_bag.resolve(), "E01004"));

    // Unreserved Golem-related identifiers and types (ADR 0031 supersedes E01013 exclusion).
    let golem_src = "\
data Inline = Text String
type Blocks = List Inline
pub inline :: Int -> Int
inline x = x
";
    let golem_bag = check_source("golem.emet", golem_src);
    let golem_diags = golem_bag.resolve();
    assert!(!has_code(&golem_diags, "E01013"));
    assert!(!golem_bag.has_errors(false));

    let golem_ir_src = "\
g :: Inline.Inline -> Int
g x = 0
";
    let golem_ir_bag = check_source("golem_ir.emet", golem_ir_src);
    assert!(!has_code(&golem_ir_bag.resolve(), "E01013"));

    // Invalid `where` positions -> E01008.
    let non_last_where = "\
f :: Int -> Int
f 0 = a
  where {
    a = 1
  }
f n = n
";
    assert!(has_code(
        &check_source("w1.emet", non_last_where).resolve(),
        "E01008"
    ));

    let where_in_case = "\
f :: Bool -> Int
f b = case b of {
  True -> x
    where {
      x = 1
    }
  False -> 0
}
";
    assert!(has_code(
        &check_source("w2.emet", where_in_case).resolve(),
        "E01008"
    ));

    let nested_where = "\
f :: Int -> Int
f n = a
  where {
    a = b
      where {
        b = 1
      }
  }
";
    assert!(has_code(
        &check_source("w3.emet", nested_where).resolve(),
        "E01008"
    ));

    // Function argument pattern variables must NOT be visible inside `where` -> E02102.
    let param_leak_where = "\
f :: Int -> Int
f n = a
  where {
    a = n + 1
  }
";
    assert!(has_code(
        &check_source("w4.emet", param_leak_where).resolve(),
        "E02102"
    ));

    // Missing top-level signature -> E01005.
    let missing_sig = "f x = x\n";
    assert!(has_code(
        &check_source("nosig.emet", missing_sig).resolve(),
        "E01005"
    ));

    // Non-contiguous equations -> E02106.
    let non_contig = "\
f :: Int -> Int
g :: Int -> Int
f 0 = 1
g x = x
f n = n
";
    assert!(has_code(
        &check_source("noncontig.emet", non_contig).resolve(),
        "E02106"
    ));

    // Arity mismatch -> E02105.
    let arity_mismatch = "\
f :: Int -> Int -> Int
f 0 = 1
f x y = x + y
";
    assert!(has_code(
        &check_source("arity.emet", arity_mismatch).resolve(),
        "E02105"
    ));

    // Unterminated string and invalid scalar escape -> E01002 and E01006.
    let bad_str = "s :: String\ns = \"unterminated\n";
    assert!(has_code(
        &check_source("str.emet", bad_str).resolve(),
        "E01002"
    ));

    let bad_esc = "s :: String\ns = \"\\u{D800}\"\n";
    assert!(has_code(
        &check_source("esc.emet", bad_esc).resolve(),
        "E01006"
    ));
}
