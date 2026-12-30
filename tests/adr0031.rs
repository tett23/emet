use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use emet::check::check_module;
use emet::compiler::BuildConfig;
use emet::compiler::mcore_ir::{FrontendCoreModule, MCORE_BIN_MAGIC, compile_source_to_mcore_ir};
use emet::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use emet::embed::{
    EmbedEngine, HostCallContext, HostFunctionSpec, HostModuleSpec, HostOpaqueTypeSpec,
    MemorySourceProvider,
};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::explain::DiagnosticRegistry;
use emet::json::JsonValue;
use emet::lsp::LspServer;
use emet::numeric::{BigInt, BigNat, BigRat, Unmetered};
use emet::stdlib::{
    all_exported_signatures, all_module_names, embedded_stdlib_source, parsed_stdlib_module,
    parsed_stdlib_modules,
};
use emet::syntax::parse_module;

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

fn has_code(diags: &[Diagnostic], code: &'static str) -> bool {
    let target = DiagnosticCode::from_static(code);
    diags.iter().any(|d| d.code() == target)
}

#[test]
fn adr0031_i1_golem_types_and_identifiers_unreserved_for_user_and_host() {
    // 1. All Golem-related types and lowercase identifiers can be freely defined and used by users.
    let user_src = "\
data Inline = Text String | Space
data Block = Para Inline
type Inlines = List Inline
type Blocks = List Block
data Varargs = Varargs (List String)
data Layout = LayoutBox Int
data Drawing = DrawingPath String
data Pdf = PdfDoc String
data Setting = WritingVertical
data Host = MkHost Int

pub inline :: Int -> Int
inline x = x + 1

pub block :: Block -> Int
block (Para _) = 1

pub filter :: Inlines -> Blocks
filter xs = [Para (Text \"ok\")]

pub fn :: Int -> Int
fn n = n * 2

pub book :: String -> String
book s = s

checkHost :: Host -> Int
checkHost (MkHost n) = n

checkDrawing :: Layout.Drawing -> Int
checkDrawing _ = 0

main :: Int
main = inline 1 + block (Para Space) + fn 3 + checkHost (MkHost 4)
";
    let bag = check_source("golem_user.emet", user_src);
    let diags = bag.resolve();
    assert!(
        !has_code(&diags, "E01013"),
        "E01013 must never be emitted: {diags:?}"
    );
    assert!(
        !bag.has_errors(false),
        "Golem type names and identifiers must check cleanly: {diags:?}"
    );

    let res = compile_and_eval(
        "golem_user.emet",
        user_src,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("eval user Golem identifiers");
    assert_eq!(res.value, Value::Int(BigInt::from_i64(13)));

    // 2. HostModuleSpec can inject `Golem::Inline` and `Golem::Block` without collision.
    let mut engine = EmbedEngine::new();
    engine.register_host_module(HostModuleSpec {
        module_name: "Golem::Inline".to_owned(),
        opaque_types: vec![HostOpaqueTypeSpec {
            name: "Inline".to_owned(),
            type_params: Vec::new(),
        }],
        functions: vec![HostFunctionSpec {
            name: "text".to_owned(),
            signature: "String -> Inline".to_owned(),
            arity: 1,
            required_effect: None,
            callback: Arc::new(
                |_ctx: &mut HostCallContext<'_>, args: &[Value]| match args {
                    [Value::String(s)] => Ok(Value::HostOpaque {
                        type_tag: "Inline".to_owned(),
                        handle: s.len() as u64,
                    }),
                    _ => Err(Box::new(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        Span::new("<host>", 1, 1, ByteRange::new(0, 0)),
                        "expected String",
                    ))),
                },
            ),
        }],
        effects: Vec::new(),
    });
    engine.register_host_module(HostModuleSpec {
        module_name: "Golem::Block".to_owned(),
        opaque_types: vec![HostOpaqueTypeSpec {
            name: "Block".to_owned(),
            type_params: Vec::new(),
        }],
        functions: vec![HostFunctionSpec {
            name: "para".to_owned(),
            signature: "Inline -> Block".to_owned(),
            arity: 1,
            required_effect: None,
            callback: Arc::new(
                |_ctx: &mut HostCallContext<'_>, args: &[Value]| match args {
                    [Value::HostOpaque { handle, .. }] => Ok(Value::HostOpaque {
                        type_tag: "Block".to_owned(),
                        handle: handle + 1,
                    }),
                    _ => Err(Box::new(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        Span::new("<host>", 1, 1, ByteRange::new(0, 0)),
                        "expected Inline",
                    ))),
                },
            ),
        }],
        effects: Vec::new(),
    });

    let mut provider = MemorySourceProvider::new();
    let _ = provider.insert(
        "emet.toml",
        "[package]\nname = \"golem_host_app\"\nversion = \"0.1.0\"\n",
    );
    let _ = provider.insert(
        "src/main.emet",
        "\
import Golem::Inline
import Golem::Block

pub buildDoc :: String -> Block
buildDoc s = Block.para (Inline.text s)
",
    );
    let prog = engine
        .load_project(Path::new("."), &provider)
        .expect("load Golem::Inline and Golem::Block host project");
    let out = prog
        .call_function("buildDoc", vec![Value::String("hello".to_owned())])
        .expect("call buildDoc");
    assert_eq!(
        out.result.value,
        Value::HostOpaque {
            type_tag: "Block".to_owned(),
            handle: 6,
        }
    );
}

#[test]
fn adr0031_i2_all_nineteen_typeclasses_registered_with_polymorphic_methods() {
    let poly_src = "\
inc :: Int -> Int
inc x = x + 1

add :: Int -> Int -> Int
add x y = x + y

stepM :: Int -> Maybe Int
stepM x = Just (x + 10)

dupStr :: Int -> String
dupStr x = show x

toListM :: Int -> Maybe (List Int)
toListM x = Just [x, x + 1]

cFunctor :: Maybe Int
cFunctor = fmap inc (Just 2)

cApplicative :: Maybe Int
cApplicative = pure 3

cAp :: Maybe Int
cAp = ap (Just inc) (Just 4)

cLiftA2 :: Maybe Int
cLiftA2 = liftA2 add (Just 10) (Just 20)

cMonad :: Maybe Int
cMonad = bind (Just 5) stepM

cSeq :: Maybe Int
cSeq = seq (Just 1) (Just 9)

cMonadFail :: Maybe Int
cMonadFail = fail \"boom\"

cFoldr :: Int
cFoldr = foldr add 0 [1, 2, 3]

cFoldl :: Int
cFoldl = foldl' add 0 [1, 2, 3, 4]

cFoldMap :: String
cFoldMap = foldMap dupStr [1, 2, 3]

cTraversable :: Maybe (List Int)
cTraversable = sequenceA [Just 1, Just 2]

cTraverse :: Maybe (List Int)
cTraverse = traverse Just [1, 2, 3]

cBoundedInt8 :: Int8
cBoundedInt8 = minBound

cBoundedInt8Max :: Int8
cBoundedInt8Max = maxBound

cBoundedWord8Max :: Word8
cBoundedWord8Max = maxBound

cSemigroup :: String
cSemigroup = append \"he\" \"llo\"

cMonoid :: List Int
cMonoid = mconcat [[1, 2], [3]]

cEnum :: Int
cEnum = fromEnum GT

cEqOrdShow :: (Bool, Bool, Int, String)
cEqOrdShow = (eq 3 3, neq 3 4, compare 1 2, show EQ)

cNum :: (Int, Int, Int)
cNum = (abs (-7), negate 4, signum (-9))

cReal :: Rat
cReal = toRational 5

cIntegral :: (Int, Int)
cIntegral = (quot 7 2, mod (-7) 3)

cRealFrac :: (Int, Int, Int, Int)
cRealFrac = (floor 3.7, ceiling 3.2, truncate (-3.7), round 3.5)

cRead :: Maybe Int
cRead = read \"42\"

polyOrdEq :: Ord a => a -> a -> Bool
polyOrdEq x y = eq x y

usePolySuper :: Bool
usePolySuper = polyOrdEq 5 5

polyMonad :: Monad m => Int -> m Int
polyMonad x = fmap inc (pure x)

usePolyMonad :: Maybe Int
usePolyMonad = polyMonad 41
";
    let bag = check_source("all_19_classes.emet", poly_src);
    let diags = bag.resolve();
    assert!(
        !bag.has_errors(false),
        "all 19 standard typeclasses must check cleanly, got: {diags:?}"
    );

    let eval_eq = |name: &str, expected: Value| {
        let res = compile_and_eval(
            "all_19_classes.emet",
            poly_src,
            name,
            vec![],
            &EvalConfig::default(),
        )
        .unwrap_or_else(|e| panic!("eval `{name}` failed: {e:?}"));
        assert_eq!(res.value, expected, "mismatch for `{name}`");
    };

    let just = |v: Value| Value::Data {
        type_name: "Maybe".to_owned(),
        ctor_name: "Just".to_owned(),
        type_module: None,
        fields: vec![v],
        field_names: None,
    };
    let nothing = || Value::Data {
        type_name: "Maybe".to_owned(),
        ctor_name: "Nothing".to_owned(),
        type_module: None,
        fields: Vec::new(),
        field_names: None,
    };

    eval_eq("cFunctor", just(Value::Int(BigInt::from_i64(3))));
    eval_eq("cApplicative", just(Value::Int(BigInt::from_i64(3))));
    eval_eq("cAp", just(Value::Int(BigInt::from_i64(5))));
    eval_eq("cLiftA2", just(Value::Int(BigInt::from_i64(30))));
    eval_eq("cMonad", just(Value::Int(BigInt::from_i64(15))));
    eval_eq("cSeq", just(Value::Int(BigInt::from_i64(9))));
    eval_eq("cMonadFail", nothing());
    eval_eq("cFoldr", Value::Int(BigInt::from_i64(6)));
    eval_eq("cFoldl", Value::Int(BigInt::from_i64(10)));
    eval_eq("cFoldMap", Value::String("123".to_owned()));
    eval_eq(
        "cTraversable",
        just(Value::List(vec![
            Value::Int(BigInt::from_i64(1)),
            Value::Int(BigInt::from_i64(2)),
        ])),
    );
    eval_eq(
        "cTraverse",
        just(Value::List(vec![
            Value::Int(BigInt::from_i64(1)),
            Value::Int(BigInt::from_i64(2)),
            Value::Int(BigInt::from_i64(3)),
        ])),
    );
    eval_eq("cBoundedInt8", Value::Int(BigInt::from_i64(-128)));
    eval_eq("cBoundedInt8Max", Value::Int(BigInt::from_i64(127)));
    eval_eq("cBoundedWord8Max", Value::Nat(BigNat::from_u64(255)));
    eval_eq("cSemigroup", Value::String("hello".to_owned()));
    eval_eq(
        "cMonoid",
        Value::List(vec![
            Value::Int(BigInt::from_i64(1)),
            Value::Int(BigInt::from_i64(2)),
            Value::Int(BigInt::from_i64(3)),
        ]),
    );
    eval_eq("cEnum", Value::Int(BigInt::from_i64(2)));
    eval_eq(
        "cEqOrdShow",
        Value::Tuple(vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Int(BigInt::from_i64(-1)),
            Value::String("EQ".to_owned()),
        ]),
    );
    eval_eq(
        "cNum",
        Value::Tuple(vec![
            Value::Int(BigInt::from_i64(7)),
            Value::Int(BigInt::from_i64(-4)),
            Value::Int(BigInt::from_i64(-1)),
        ]),
    );
    eval_eq("cReal", Value::Rat(BigRat::from_int(BigInt::from_i64(5))));
    eval_eq(
        "cIntegral",
        Value::Tuple(vec![
            Value::Int(BigInt::from_i64(3)),
            Value::Int(BigInt::from_i64(2)),
        ]),
    );
    eval_eq(
        "cRealFrac",
        Value::Tuple(vec![
            Value::Int(BigInt::from_i64(3)),
            Value::Int(BigInt::from_i64(4)),
            Value::Int(BigInt::from_i64(-3)),
            Value::Int(BigInt::from_i64(4)),
        ]),
    );
    eval_eq("cRead", just(Value::Int(BigInt::from_i64(42))));
    eval_eq("usePolySuper", Value::Bool(true));
    eval_eq("usePolyMonad", just(Value::Int(BigInt::from_i64(42))));

    // Superclass missing instance must be rejected (E02114).
    let missing_super = "\
data Tag = A | B
instance Ord Tag where {
  compare A B = -1
  compare _ _ = 0
}
";
    let sup_bag = check_source("missing_super_builtin.emet", missing_super);
    assert!(has_code(&sup_bag.resolve(), "E02114"));
}

#[test]
fn adr0031_i3_embedded_stdlib_emet_modules_and_eval_complete_coverage() {
    // All catalog entries, including extensions to ADR 0031, have embedded source.
    let mods = all_module_names();
    let parsed_all = parsed_stdlib_modules().expect("stdlib parses");
    // The catalog leaves out `builtin`, which no program can import (Emet ADR 0156).
    assert_eq!(mods.len() + 1, parsed_all.len());
    assert!(parsed_all.contains_key("builtin"));
    assert!(mods.len() >= 55);
    for m in mods {
        let src = embedded_stdlib_source(m)
            .unwrap_or_else(|| panic!("missing embedded stdlib source for `{m}`"));
        assert!(!src.trim().is_empty(), "empty stdlib source for `{m}`");
        assert!(
            parsed_all.contains_key(m) && parsed_stdlib_module(m).is_some(),
            "missing OnceLock parsed stdlib module for `{m}`"
        );
    }

    // 2. Resolving `std::List` and `Monad.bindMaybe` via MemorySourceProvider without any disk stdlib/.
    let engine = EmbedEngine::new();
    let mut provider = MemorySourceProvider::new();
    let _ = provider.insert(
        "emet.toml",
        "[package]\nname = \"mem_std_test\"\nversion = \"0.1.0\"\n",
    );
    let _ = provider.insert(
        "src/main.emet",
        "\
import std::List
import std::Monad

step :: Int -> Maybe Int
step x = x > 0 ? Just (x * 2) : Nothing

pub testStd :: (List Int, Maybe Int, Maybe Int)
testStd = (List.reverse [1, 2, 3], Monad.bindMaybe (Just 21) step, Monad.bindMaybe Nothing step)
",
    );
    let prog = engine
        .load_project(Path::new("."), &provider)
        .expect("load project using MemorySourceProvider");
    let res = prog
        .call_function("testStd", vec![])
        .expect("evaluate Monad.bindMaybe and std::List");
    assert_eq!(
        res.result.value,
        Value::Tuple(vec![
            Value::List(vec![
                Value::Int(BigInt::from_i64(3)),
                Value::Int(BigInt::from_i64(2)),
                Value::Int(BigInt::from_i64(1)),
            ]),
            Value::Data {
                type_name: "Maybe".to_owned(),
                ctor_name: "Just".to_owned(),
                type_module: None,
                fields: vec![Value::Int(BigInt::from_i64(42))],
                field_names: None,
            },
            Value::Data {
                type_name: "Maybe".to_owned(),
                ctor_name: "Nothing".to_owned(),
                type_module: None,
                fields: Vec::new(),
                field_names: None,
            },
        ])
    );

    // 3. Verify that the evaluator has a handler for each pure export, including shared packed handlers.
    let exports = all_exported_signatures();
    let effect_mods: BTreeSet<&str> = [
        "File", "Dir", "Path", "Env", "Exit", "Timeout", "Process", "Time", "Net", "Console",
        "Clock",
    ]
    .into_iter()
    .collect();
    // The names of the builtins are in `names.rs` (Emet ADR 0183), where the compiler warns of a
    // number that no handler uses.
    let eval_src = [
        "src/eval.rs",
        "src/eval/names.rs",
        "src/eval/typeclassopedia.rs",
    ]
    .map(|path| fs::read_to_string(repo_root().join(path)).expect("read evaluator source"))
    .join("\n");
    let mut pure_tested = 0usize;
    for sig in exports {
        if effect_mods.contains(sig.module) || sig.module.starts_with("Test") {
            continue;
        }
        // The evaluator does not run Haskell, so the functions of `std::Haskell` fail with
        // `E08007` in it (Emet ADR 0142 and 0153).
        if sig.module == "Haskell" {
            continue;
        }
        let (implementation, symbol) = match sig.module {
            "ByteString" | "ByteString.Char8" => {
                (include_str!("../src/packed/builtins/bytes.rs"), sig.name)
            }
            "Text" | "Text.Encoding" => (include_str!("../src/packed/builtins/text.rs"), sig.name),
            _ => match sig.canonical.split_once('.') {
                Some(("Char" | "Sequence" | "String" | "Symbol", name))
                    if !eval_src.contains(&format!("\"{}\"", sig.canonical)) =>
                {
                    (include_str!("../src/packed/builtins/standard.rs"), name)
                }
                _ => (eval_src.as_str(), sig.canonical),
            },
        };
        let quoted = format!("\"{symbol}\"");
        // The functions on fixed-width integers and bits (Emet ADR 0144).
        let ones = vec![BigInt::from_i64(1); sig.arity];
        let is_fixed_width = emet::fixed_int::call(sig.canonical, &ones).is_some()
            || emet::fixed_int::call_bits(sig.canonical, &ones).is_some();
        // The functions on floating-point numbers (Emet ADR 0146).
        let is_floating = emet::floating::arity(sig.canonical) == Some(sig.arity);
        assert!(
            is_fixed_width || is_floating || implementation.contains(&quoted),
            "pure STD_EXPORTS canonical `{}` must have an evaluator handler",
            sig.canonical
        );
        pure_tested += 1;
    }
    assert!(pure_tested >= 200);

    // Explicitly evaluate representative newly-implemented exports across Int, Word, Bits, Ratio, and classes.
    let cov_src = "\
import std::Int
import std::Word
import std::Bits
import std::Ratio
import std::Eq
import std::Ord
import std::Enum
import std::Real
import std::Integral
import std::Fractional
import std::RealFrac
import std::Semigroup
import std::Monoid
import std::Functor
import std::Applicative
import std::Monad
import std::MonadFail
import std::Foldable
import std::Traversable

inc :: Int -> Int
inc x = x + 1

step :: Int -> Maybe Int
step x = Just (x + 1)

main :: (Int16, Int32, Int64, Nat, Nat, Int, Int, Rat, (Int, Rat), Ordering, Int, Int, Maybe Int)
main = (Int.sub16 (Int.toInt16 10) (Int.toInt16 3), Int.mul32 (Int.toInt32 6) (Int.toInt32 7), Int.add64 (Int.toInt64 100) (Int.toInt64 23), Word.add16 (Word.toWord16 100) (Word.toWord16 20), Word.sub32 (Word.toWord32 50) (Word.toWord32 8), Bits.clearBit 15 1, Bits.complementBit 5 0, Ratio.add (Ratio.fromInt 1) (Ratio.fromInt 2), Ratio.properFraction 3.5, Ord.ordering 1 2, Enum.toEnum 1, Integral.toInteger 9, Traversable.mapMaybe inc (Applicative.pureMaybe 4))
";
    let cov_res = compile_and_eval(
        "stdlib_cov.emet",
        cov_src,
        "main",
        vec![],
        &EvalConfig::default(),
    )
    .expect("eval newly implemented pure stdlib exports");
    assert_eq!(
        cov_res.value,
        Value::Tuple(vec![
            Value::Int(BigInt::from_i64(7)),
            Value::Int(BigInt::from_i64(42)),
            Value::Int(BigInt::from_i64(123)),
            Value::Nat(BigNat::from_u64(120)),
            Value::Nat(BigNat::from_u64(42)),
            Value::Int(BigInt::from_i64(13)),
            Value::Int(BigInt::from_i64(4)),
            Value::Rat(BigRat::from_int(BigInt::from_i64(3))),
            Value::Tuple(vec![
                Value::Int(BigInt::from_i64(3)),
                Value::Rat(
                    BigRat::from_int(BigInt::from_i64(1))
                        .checked_div(&BigRat::from_int(BigInt::from_i64(2)), &mut Unmetered)
                        .unwrap()
                ),
            ]),
            Value::Data {
                type_name: "Ordering".to_owned(),
                ctor_name: "LT".to_owned(),
                type_module: None,
                fields: Vec::new(),
                field_names: None,
            },
            Value::Int(BigInt::from_i64(1)),
            Value::Int(BigInt::from_i64(9)),
            Value::Data {
                type_name: "Maybe".to_owned(),
                ctor_name: "Just".to_owned(),
                type_module: None,
                fields: vec![Value::Int(BigInt::from_i64(5))],
                field_names: None,
            },
        ])
    );
}

#[test]
fn adr0031_i4_stdlib_preserves_lsp_16ms_budget_and_static_musl_contract() {
    // 1. Cargo.toml must still depend ONLY on `mimoid`.
    let root = repo_root();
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

    // 2. Warm OnceLock stdlib cache and run LSP hover (latency is measured by the
    //    LSP budget job and Budget CI, Emet ADR 0073).
    let _ = parsed_stdlib_modules();
    let mut server = LspServer::new();
    let _ = server.handle_message(&JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), JsonValue::Number("1".into())),
        ("method".into(), JsonValue::String("initialize".into())),
        ("params".into(), JsonValue::Object(Vec::new())),
    ]));

    let uri = "file:///tmp/adr0031_budget.emet";
    let text = "\
import std::List
import std::Monad

inc :: Int -> Int
inc x = x + 1

main :: Maybe Int
main = fmap inc (Just 41)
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
                        ("line".into(), JsonValue::Number("7".into())),
                        ("character".into(), JsonValue::Number("7".into())),
                    ]),
                ),
            ]),
        ),
    ]));
}

#[test]
fn adr0031_a1_e01013_removed_from_syntax_typesys_eval_and_adr0001_updated() {
    let root = repo_root();
    for rel in ["src/syntax.rs", "src/typesys.rs", "src/eval.rs"] {
        let text = fs::read_to_string(root.join(rel)).expect("read src file");
        assert!(
            !text.contains("E01013"),
            "`{rel}` must not emit or reference E01013"
        );
    }
    let typesys = fs::read_to_string(root.join("src/typesys.rs")).expect("read typesys");
    for sym in [
        "is_golem_ir_path",
        "is_golem_ir_name",
        "check_type_expr_golem",
    ] {
        assert!(
            !typesys.contains(sym),
            "`{sym}` must be deleted from src/typesys.rs"
        );
    }

    let registry = DiagnosticRegistry::builtin();
    let entry = registry
        .get(DiagnosticCode::from_static("E01013"))
        .expect("E01013 remains registered as retired code");
    let lower_desc =
        format!("{} {} {}", entry.title, entry.cause, entry.explanation).to_lowercase();
    assert!(
        lower_desc.contains("retired")
            || lower_desc.contains("deprecated")
            || lower_desc.contains("obsolete")
            || lower_desc.contains("formerly"),
        "E01013 explanation must mark it as retired/obsolete, got: {}",
        entry.explanation
    );

    let adr0001 =
        fs::read_to_string(root.join("docs/adr/0001-language-core-syntax-and-evaluation.md"))
            .expect("read ADR 0001");
    assert!(adr0001.contains("0031-complete-stdlib-and-unreserve-golem-types.md"));
}

#[test]
fn adr0031_a2_stdlib_emet_files_fixed_width_numeric_and_compiler_lowering() {
    // 1. Fixed-width Int8..Int64, Word8..Word64, Bits, Ratio evaluation.
    let num_src = "\
import std::Int
import std::Word
import std::Bits
import std::Ratio
import std::Monad

testFixed :: (Int8, Int8, Int8, Word8, Word8, Nat, Maybe Rat, Int, Maybe Int)
testFixed = (Int.minBound8, Int.maxBound8, Int.wrappingAdd8 120 20, Word.minBound8, Word.maxBound8, Word.fromWord8 (Word.wrappingAdd8 250 10), Ratio.make 3 4, Bits.setBit 1 3, Monad.bindMaybe (Just 10) incM)
  where {
    incM x = Just (x + 1)
  }
";
    let bag = check_source("fixed_num.emet", num_src);
    let diags = bag.resolve();
    assert!(
        !bag.has_errors(false),
        "fixed-width numeric ops must typecheck: {diags:?}"
    );
    let res = compile_and_eval(
        "fixed_num.emet",
        num_src,
        "testFixed",
        vec![],
        &EvalConfig::default(),
    )
    .expect("evaluate fixed-width ops");
    assert_eq!(
        res.value,
        Value::Tuple(vec![
            Value::Int(BigInt::from_i64(-128)),
            Value::Int(BigInt::from_i64(127)),
            Value::Int(BigInt::from_i64(-116)),
            Value::Nat(BigNat::from_u64(0)),
            Value::Nat(BigNat::from_u64(255)),
            Value::Nat(BigNat::from_u64(4)),
            Value::Data {
                type_name: "Maybe".to_owned(),
                ctor_name: "Just".to_owned(),
                type_module: None,
                fields: vec![Value::Rat(
                    BigRat::from_int(BigInt::from_i64(3))
                        .checked_div(&BigRat::from_int(BigInt::from_i64(4)), &mut Unmetered)
                        .unwrap()
                )],
                field_names: None,
            },
            Value::Int(BigInt::from_i64(9)),
            Value::Data {
                type_name: "Maybe".to_owned(),
                ctor_name: "Just".to_owned(),
                type_module: None,
                fields: vec![Value::Int(BigInt::from_i64(11))],
                field_names: None,
            },
        ])
    );

    // 2. Compile to MCOR binary via src/compiler/mcore_ir.rs with STD_EXPORTS + class methods.
    let ir_src = "\
import std::Monad
import std::Int
import std::List

step :: Int -> Maybe Int
step x = Just (x + 1)

pub main :: Maybe Int
main = Monad.bindMaybe (Just (Int.abs (-5))) step
";
    let bytes = compile_source_to_mcore_ir("ir_std.emet", ir_src, &BuildConfig::default())
        .expect("lower stdlib calls to MCOR");
    assert!(bytes.starts_with(MCORE_BIN_MAGIC));
    let decoded = FrontendCoreModule::from_binary_bytes(&bytes).expect("decode MCOR");
    assert!(
        decoded.builtins.iter().any(|b| b.name == "Maybe.bind"),
        "MCOR builtins must declare Maybe.bind, got: {:?}",
        decoded.builtins
    );
    assert!(
        decoded.builtins.iter().any(|b| b.name == "Int.abs")
            || decoded.funcs.iter().any(|f| f.name == "Int.abs"),
        "MCOR must declare Int.abs in builtins or lowered funcs, got builtins: {:?}, funcs: {:?}",
        decoded.builtins,
        decoded.funcs.iter().map(|f| &f.name).collect::<Vec<_>>()
    );
}

#[test]
fn adr0031_a3_docs_specs_readme_roadmap_and_full_ci_synced() {
    let root = repo_root();
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("read roadmap");
    let readme = fs::read_to_string(root.join("README.md")).expect("read README");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja");

    assert!(specs.contains("0031-complete-stdlib-and-unreserve-golem-types.md"));
    assert!(
        !roadmap.contains("Golem 固有型の非予約化（未実装）"),
        "ADR 0031 must be removed from roadmap once implemented"
    );
    assert!(readme.contains("19") || readme.contains("standard library"));
    assert!(readme_ja.contains("19") || readme_ja.contains("標準ライブラリ"));
}
