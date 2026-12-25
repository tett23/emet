use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use emet::check::check_module;
use emet::compiler::BuildConfig;
use emet::compiler::mcore_ir::{FrontendCoreModule, MCORE_BIN_MAGIC, compile_source_to_mcore_ir};
use emet::diagnostic::{Diagnostic, DiagnosticBag, DiagnosticCode};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::explain::DiagnosticRegistry;
use emet::json::JsonValue;
use emet::lsp::LspServer;
use emet::numeric::{BigInt, BigNat, Unmetered};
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

#[test]
fn adr0036_i1_all_eleven_list_and_string_functions_typecheck_and_propagate_effects() {
    // 1. All 11 functions typecheck under `import std::List` and `import std::String`,
    //    and both `List.foldl` and `String.map` propagate `<|e>` algebraic effects.
    let src = "\
import std::List
import std::String

effect Bump {
  bumpChar :: Char -> Char
}

effect Step {
  addStep :: Int -> Int
}

bumpFn :: Char -> <Bump> Char
bumpFn c = perform bumpChar c

foldFn :: Int -> Int -> <Step> Int
foldFn acc x = perform addStep (acc + x)

idChar :: Char -> Char
idChar c = c

sumStep :: Int -> Int -> Int
sumStep acc x = acc + x

mapEff :: String -> <Bump> String
mapEff s = String.map bumpFn s

foldEff :: List Int -> <Step> Int
foldEff xs = List.foldl foldFn 0 xs

pub main :: (Maybe String, Int, Bool, List Int, String, String, String, String, String, String, Maybe Nat, String, Int)
main = (
  List.at 1 [\"a\", \"b\"],
  List.foldl sumStep 0 [1, 2, 3],
  List.isEmpty [],
  List.range 2 4,
  String.fromChar 'あ',
  String.fromInt (-42),
  String.fromNat 0,
  String.fromRat (1 / 3),
  String.join \", \" [\"x\", \"y\"],
  String.map idChar \"ab\",
  String.toNat \"007\",
  handle (mapEff \"ab\") with {
    return r -> r
    bumpChar c -> resume (c == 'a' ? 'A' : c)
  },
  handle (foldEff [10, 20]) with {
    return r -> r
    addStep v -> resume (v + 1)
  }
)
";
    let bag = check_source("adr0036_i1.emet", src);
    let diags = bag.resolve();
    assert!(
        !bag.has_errors(false),
        "all 11 functions and effect propagation must typecheck: {diags:?}"
    );
    let val = eval_main("adr0036_i1.emet", src, "main", &EvalConfig::default())
        .expect("eval adr0036_i1 main");
    assert_eq!(
        val,
        Value::Tuple(vec![
            just(Value::String("b".to_owned())),
            Value::Int(BigInt::from_i64(6)),
            Value::Bool(true),
            Value::List(vec![
                Value::Int(BigInt::from_i64(2)),
                Value::Int(BigInt::from_i64(3)),
                Value::Int(BigInt::from_i64(4)),
            ]),
            Value::String("あ".to_owned()),
            Value::String("-42".to_owned()),
            Value::String("0".to_owned()),
            Value::String("0.33333333333333333".to_owned()),
            Value::String("x, y".to_owned()),
            Value::String("ab".to_owned()),
            just(Value::Nat(BigNat::from_u64(7))),
            Value::String("Ab".to_owned()),
            Value::Int(BigInt::from_i64(32)),
        ])
    );

    // 2. Qualified `String.map` resolves to `String.map` (not `List.map` from `Prelude`),
    //    and non-Prelude exports (`fromRat`, `join`, `toNat`) are available under `import std::String`.
    let explicit_src = "\
import std::String

keep :: Char -> Char
keep c = c

pub main :: (String, String, String, Maybe Nat)
main = (String.map keep \"hi\", fromRat (1 / 4), join \",\" [\"a\", \"b\"], toNat \"007\")
";
    let explicit_bag = check_source("adr0036_explicit_map.emet", explicit_src);
    assert!(
        !explicit_bag.has_errors(false),
        "`import std::String` must typecheck qualified `String.map` and non-Prelude exports: {:?}",
        explicit_bag.resolve()
    );
    let explicit_val = eval_main(
        "adr0036_explicit_map.emet",
        explicit_src,
        "main",
        &EvalConfig::default(),
    )
    .expect("eval String.map and String exports");
    assert_eq!(
        explicit_val,
        Value::Tuple(vec![
            Value::String("hi".to_owned()),
            Value::String("0.25".to_owned()),
            Value::String("a,b".to_owned()),
            just(Value::Nat(BigNat::from_u64(7))),
        ])
    );

    // 3. `stdlib/List.emet` and `stdlib/String.emet` parse cleanly and declare all 11 functions as `pub`.
    let list_mod = parsed_stdlib_module("List").expect("parsed stdlib/List.emet");
    let string_mod = parsed_stdlib_module("String").expect("parsed stdlib/String.emet");

    let list_pubs: BTreeSet<String> = list_mod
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
    for expected in ["at", "foldl", "isEmpty", "range"] {
        assert!(
            list_pubs.contains(expected),
            "stdlib/List.emet must publicly declare `{expected}`"
        );
    }

    let string_pubs: BTreeSet<String> = string_mod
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
    for expected in [
        "fromChar", "fromInt", "fromNat", "fromRat", "join", "map", "toNat",
    ] {
        assert!(
            string_pubs.contains(expected),
            "stdlib/String.emet must publicly declare `{expected}`"
        );
    }
}

#[test]
fn adr0036_i2_boundary_inputs_and_golem_semantics_exact_results() {
    let boundary_src = "\
import std::List
import std::String

keep :: Char -> Char
keep c = c

pub testListAt :: (Maybe String, Maybe String, Maybe String, Maybe String, Maybe String)
testListAt = (
  List.at 0 [\"a\", \"b\"],
  List.at 1 [\"a\", \"b\"],
  List.at 5 [\"a\"],
  List.at 0 [],
  List.at 340282366920938463463374607431768211456 [\"a\", \"b\"]
)

pub testIsEmptyAndRange :: (Bool, Bool, List Int, List Int, List Int, List Int)
testIsEmptyAndRange = (
  List.isEmpty [],
  List.isEmpty [1],
  List.range 3 1,
  List.range 3 3,
  List.range 2 4,
  List.range (-2) 1
)

pub testFromNumbers :: (String, String, String, String, String, String)
testFromNumbers = (
  String.fromChar 'あ',
  String.fromInt 0,
  String.fromInt (-42),
  String.fromInt 123456789012345678901234567890,
  String.fromNat 0,
  String.fromNat 987654321098765432109876543210
)

pub testFromRat :: (String, String, String, String, String, String, String, String, String)
testFromRat = (
  String.fromRat 0,
  String.fromRat (4 / 2),
  String.fromRat (-10 / 2),
  String.fromRat (1 / 4),
  String.fromRat (-3 / 20),
  String.fromRat (1 / 200),
  String.fromRat (1 / 3),
  String.fromRat (-2 / 3),
  String.fromRat (10 / 3)
)

pub testFromRatLarge :: (String, String)
testFromRatLarge = (
  String.fromRat (1000000000000000000 / 3),
  String.fromRat (1 / 10000000000)
)

pub testJoinMapToNat :: (String, String, String, String, String, Maybe Nat, Maybe Nat, Maybe Nat, Maybe Nat, Maybe Nat, Maybe Nat, Maybe Nat, Maybe Nat)
testJoinMapToNat = (
  String.join \", \" [\"x\", \"y\"],
  String.join \",\" [],
  String.join \"\" [\"a\", \"b\", \"c\"],
  String.map keep \"\",
  String.map keep \"ab\",
  String.toNat \"0\",
  String.toNat \"007\",
  String.toNat \"123456789012345678901234567890\",
  String.toNat \"\",
  String.toNat \"-1\",
  String.toNat \"+7\",
  String.toNat \" 7\",
  String.toNat \"１２\"
)
";
    let cfg = EvalConfig::default();

    assert_eq!(
        eval_main("b.emet", boundary_src, "testListAt", &cfg).expect("testListAt"),
        Value::Tuple(vec![
            just(Value::String("a".to_owned())),
            just(Value::String("b".to_owned())),
            nothing(),
            nothing(),
            nothing(),
        ])
    );

    assert_eq!(
        eval_main("b.emet", boundary_src, "testIsEmptyAndRange", &cfg)
            .expect("testIsEmptyAndRange"),
        Value::Tuple(vec![
            Value::Bool(true),
            Value::Bool(false),
            Value::List(vec![]),
            Value::List(vec![Value::Int(BigInt::from_i64(3))]),
            Value::List(vec![
                Value::Int(BigInt::from_i64(2)),
                Value::Int(BigInt::from_i64(3)),
                Value::Int(BigInt::from_i64(4)),
            ]),
            Value::List(vec![
                Value::Int(BigInt::from_i64(-2)),
                Value::Int(BigInt::from_i64(-1)),
                Value::Int(BigInt::from_i64(0)),
                Value::Int(BigInt::from_i64(1)),
            ]),
        ])
    );

    assert_eq!(
        eval_main("b.emet", boundary_src, "testFromNumbers", &cfg).expect("testFromNumbers"),
        Value::Tuple(vec![
            Value::String("あ".to_owned()),
            Value::String("0".to_owned()),
            Value::String("-42".to_owned()),
            Value::String("123456789012345678901234567890".to_owned()),
            Value::String("0".to_owned()),
            Value::String("987654321098765432109876543210".to_owned()),
        ])
    );

    assert_eq!(
        eval_main("b.emet", boundary_src, "testFromRat", &cfg).expect("testFromRat"),
        Value::Tuple(vec![
            Value::String("0".to_owned()),
            Value::String("2".to_owned()),
            Value::String("-5".to_owned()),
            Value::String("0.25".to_owned()),
            Value::String("-0.15".to_owned()),
            Value::String("0.005".to_owned()),
            Value::String("0.33333333333333333".to_owned()),
            Value::String("-0.66666666666666667".to_owned()),
            Value::String("3.3333333333333333".to_owned()),
        ])
    );

    assert_eq!(
        eval_main("b.emet", boundary_src, "testFromRatLarge", &cfg).expect("testFromRatLarge"),
        Value::Tuple(vec![
            Value::String("333333333333333333".to_owned()),
            Value::String("0.0000000001".to_owned()),
        ])
    );

    let big_nat = BigNat::from_decimal("123456789012345678901234567890", &mut Unmetered).unwrap();
    assert_eq!(
        eval_main("b.emet", boundary_src, "testJoinMapToNat", &cfg).expect("testJoinMapToNat"),
        Value::Tuple(vec![
            Value::String("x, y".to_owned()),
            Value::String("".to_owned()),
            Value::String("abc".to_owned()),
            Value::String("".to_owned()),
            Value::String("ab".to_owned()),
            just(Value::Nat(BigNat::from_u64(0))),
            just(Value::Nat(BigNat::from_u64(7))),
            just(Value::Nat(big_nat)),
            nothing(),
            nothing(),
            nothing(),
            nothing(),
            nothing(),
        ])
    );

    // `List.range` exceeding remaining step budget halts with E04100 before allocating.
    let range_oom_src = "\
import std::List
pub main :: List Int
main = List.range 1 1000000000000
";
    let range_err = eval_main("range_oom.emet", range_oom_src, "main", &cfg)
        .expect_err("oversized List.range must fail with E04100");
    assert!(
        range_err
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E04100")),
        "expected E04100, got: {range_err:?}"
    );

    // `String.fromRat` with exact finite decimal k = 1000 succeeds, k = 1001 fails with E04108,
    // and tiny non-finite rational exceeding 1000 rounded fractional digits also fails with E04108.
    let ten_1000 = format!("1{}", "0".repeat(1000));
    let ten_1001 = format!("1{}", "0".repeat(1001));
    let rat_ok_src = format!(
        "\
import std::String
pub main :: String
main = String.fromRat (1 / {ten_1000})
"
    );
    let rat_ok = eval_main("rat_1000.emet", &rat_ok_src, "main", &cfg)
        .expect("k = 1000 finite decimal must succeed");
    assert_eq!(rat_ok, Value::String(format!("0.{}1", "0".repeat(999))));

    let rat_err_finite_src = format!(
        "\
import std::String
pub main :: String
main = String.fromRat (1 / {ten_1001})
"
    );
    let rat_err_finite = eval_main("rat_1001.emet", &rat_err_finite_src, "main", &cfg)
        .expect_err("k = 1001 finite decimal must fail with E04108");
    assert!(
        rat_err_finite
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E04108")),
        "expected E04108 for k=1001, got: {rat_err_finite:?}"
    );

    let rat_err_nonfinite_src = format!(
        "\
import std::String
pub main :: String
main = String.fromRat (1 / (3 * {ten_1000}))
"
    );
    let rat_err_nonfinite = eval_main("rat_nf_1001.emet", &rat_err_nonfinite_src, "main", &cfg)
        .expect_err("tiny non-finite decimal > 1000 digits must fail with E04108");
    assert!(
        rat_err_nonfinite
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E04108")),
        "expected E04108 for tiny non-finite, got: {rat_err_nonfinite:?}"
    );
}

#[test]
fn adr0036_a1_eval_compiler_and_stdlib_catalog_parity() {
    // 1. STD_EXPORTS metadata for all 11 functions (`prelude_unqualified: false` for new 10,
    //    `String.map` registered as `is_effectful: true` with `<|e>`).
    let expected_list = ["at", "foldl", "isEmpty", "range"];
    for name in expected_list {
        let sig = lookup_qualified("List", name)
            .unwrap_or_else(|| panic!("List.{name} missing from STD_EXPORTS"));
        if name != "foldl" {
            assert!(
                !sig.prelude_unqualified,
                "List.{name} must have prelude_unqualified: false"
            );
        }
    }
    let expected_string = [
        ("fromChar", false),
        ("fromInt", false),
        ("fromNat", false),
        ("fromRat", false),
        ("join", false),
        ("map", true),
        ("toNat", false),
    ];
    for (name, is_eff) in expected_string {
        let sig = lookup_qualified("String", name)
            .unwrap_or_else(|| panic!("String.{name} missing from STD_EXPORTS"));
        assert!(
            !sig.prelude_unqualified,
            "String.{name} must have prelude_unqualified: false"
        );
        assert_eq!(
            sig.is_effectful, is_eff,
            "String.{name} is_effectful mismatch"
        );
        if is_eff {
            assert_eq!(sig.effect_row, Some("<|e>"));
            assert_eq!(
                sig.signature,
                "(Char -> <|e> Char) -> String -> <|e> String"
            );
        }
    }

    let prelude_names: BTreeSet<&str> = prelude_exports().iter().map(|e| e.name).collect();
    for no_prelude in [
        "at", "isEmpty", "range", "fromChar", "fromInt", "fromNat", "fromRat", "join", "toNat",
    ] {
        assert!(
            !prelude_names.contains(no_prelude),
            "{no_prelude} must not leak into Prelude"
        );
    }
    assert!(
        !prelude_exports()
            .iter()
            .any(|e| e.canonical == "String.map"),
        "String.map must not be registered in Prelude"
    );

    // 2. Every function among the 11 lowers to an MCOR builtin or function via mcore/mcore_ir.
    //    `String.fromChar` and `String.join` lower to the helpers that they share with
    //    `Text` (Emet ADR 0157). The operators on `Rat` do not lower, and
    //    exact integers have their own `show` (Emet ADR 0144).
    let ir_src = "\
import std::List
import std::Ratio
import std::String

step :: Int -> Int -> Int
step a b = a + b

idChar :: Char -> Char
idChar c = c

pub main :: (Maybe Int, Int, Bool, List Int, String, String, String, String, String, String, Maybe Nat)
main = (
  List.at 0 [1],
  List.foldl step 0 [1],
  List.isEmpty [],
  List.range 1 2,
  String.fromChar 'a',
  String.fromInt 1,
  String.fromNat 1,
  String.fromRat (Ratio.fromInt 1),
  String.join \",\" [\"a\"],
  String.map idChar \"a\",
  String.toNat \"1\"
)
";
    let bytes = compile_source_to_mcore_ir("adr0036_ir.emet", ir_src, &BuildConfig::default())
        .expect("compile all 11 functions to MCOR");
    assert!(bytes.starts_with(MCORE_BIN_MAGIC));
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode MCOR");
    let lowered_names: BTreeSet<&str> = decoded
        .builtins
        .iter()
        .map(|b| b.name.as_str())
        .chain(decoded.funcs.iter().map(|f| f.name.as_str()))
        .collect();
    for canonical in [
        "List.at",
        "List.foldl'",
        "List.isEmpty",
        "List.range",
        "__emet_text_singleton",
        // `String.fromInt` and `String.fromNat`.
        "__exact_to_decimal",
        "String.fromRat",
        "__emet_text_intercalate",
        "String.map",
        "String.toNat",
    ] {
        assert!(
            lowered_names.contains(canonical),
            "MCOR builtins or lowered funcs must declare `{canonical}`, got: {lowered_names:?}"
        );
    }

    // 3. `E04108` is registered in `DiagnosticRegistry::builtin()`.
    let registry = DiagnosticRegistry::builtin();
    let e04108 = registry
        .get(DiagnosticCode::from_static("E04108"))
        .expect("E04108 must be registered in DiagnosticRegistry");
    assert!(e04108.explanation.contains("1000"));
    assert!(
        all_exported_signatures()
            .iter()
            .any(|s| s.canonical == "String.fromRat")
    );
}

#[test]
fn adr0036_a2_docs_specs_lsp_budget_and_musl_preserved() {
    let root = repo_root();
    let adr0036 =
        fs::read_to_string(root.join("docs/adr/0036-golem-stdlib-list-and-string-functions.md"))
            .expect("read ADR 0036");
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("read roadmap");
    let readme = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");

    assert!(
        adr0036
            .lines()
            .any(|l| l.trim() == "Status: accepted" || l.starts_with("Status: superseded [")),
        "ADR 0036 must have Status: accepted or superseded (Emet ADR 0073)"
    );
    assert!(specs.contains("0036-golem-stdlib-list-and-string-functions.md"));
    assert!(specs.contains("E04108"));
    assert!(
        !roadmap
            .contains("Golem 連携向け `List` および `String` 標準ライブラリ関数の追加（未実装）"),
        "ADR 0036 unimplemented item must be removed from docs/roadmap.md"
    );
    assert!(readme.contains("String.fromRat") || readme.contains("List.range"));
    assert!(readme_ja.contains("String.fromRat") || readme_ja.contains("List.range"));

    // Static musl contract: Cargo.toml [dependencies] contains only `mimoid`.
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

    // LSP hover with warmed stdlib cache (latency is measured by the LSP budget
    // job and Budget CI, Emet ADR 0073).
    let _ = parsed_stdlib_modules();
    let mut server = LspServer::new();
    let _ = server.handle_message(&JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), JsonValue::Number("1".into())),
        ("method".into(), JsonValue::String("initialize".into())),
        ("params".into(), JsonValue::Object(Vec::new())),
    ]));

    let uri = "file:///tmp/adr0036_budget.emet";
    let text = "\
import std::List
import std::String

main :: String
main = String.fromRat (1 / 3)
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
                        ("line".into(), JsonValue::Number("4".into())),
                        ("character".into(), JsonValue::Number("14".into())),
                    ]),
                ),
            ]),
        ),
    ]));
}
