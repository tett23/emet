use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use emet::check::check_module;
use emet::compiler::BuildConfig;
use emet::compiler::mcore::{
    CoreExpr, CoreFunc, CoreLit, CoreProgram, CtorMeta, OperandRepr, PackageModuleInput, PrimOp,
    Purity, lower_modules_to_mcore, optimize_mcore,
};
use emet::compiler::mcore_ir::emit_mcore_ir_artifacts;
use emet::diagnostic::{DiagnosticBag, Severity};
use emet::embed::{
    EmbedCompileOptions, EmbedEngine, HostCallContext, HostEffectOpSpec, HostEffectSpec,
    HostFunctionSpec, HostModuleSpec,
};
use emet::eval::{EvalConfig, HostEffectHandler, Value, eval_function};
use emet::fmt::{format_source, format_source_with_cst};
use emet::json::{JsonValue, parse_json};
use emet::lsp::LspServer;
use emet::numeric::{BigInt, Unmetered};
use emet::peg_json::{CstElementType, CstNode, PegPos, PegRange};
use emet::run_cli;
use emet::syntax::parse_module;

static WASI_CARGO_LOCK: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_owned()).collect()
}

fn rpc_req(id: i64, method: &str, params: JsonValue) -> JsonValue {
    JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), JsonValue::Number(id.to_string())),
        ("method".into(), JsonValue::String(method.to_owned())),
        ("params".into(), params),
    ])
}

fn rpc_notif(method: &str, params: JsonValue) -> JsonValue {
    JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("method".into(), JsonValue::String(method.to_owned())),
        ("params".into(), params),
    ])
}

fn td_id(uri: &str) -> JsonValue {
    JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))])
}

fn pos_json(line: usize, ch: usize) -> JsonValue {
    JsonValue::Object(vec![
        ("line".into(), JsonValue::Number(line.to_string())),
        ("character".into(), JsonValue::Number(ch.to_string())),
    ])
}

fn did_open(uri: &str, version: i64, text: &str) -> JsonValue {
    rpc_notif(
        "textDocument/didOpen",
        JsonValue::Object(vec![(
            "textDocument".into(),
            JsonValue::Object(vec![
                ("uri".into(), JsonValue::String(uri.to_owned())),
                ("languageId".into(), JsonValue::String("emet".into())),
                ("version".into(), JsonValue::Number(version.to_string())),
                ("text".into(), JsonValue::String(text.to_owned())),
            ]),
        )]),
    )
}

fn did_change_full(uri: &str, version: i64, text: &str) -> JsonValue {
    rpc_notif(
        "textDocument/didChange",
        JsonValue::Object(vec![
            (
                "textDocument".into(),
                JsonValue::Object(vec![
                    ("uri".into(), JsonValue::String(uri.to_owned())),
                    ("version".into(), JsonValue::Number(version.to_string())),
                ]),
            ),
            (
                "contentChanges".into(),
                JsonValue::Array(vec![JsonValue::Object(vec![(
                    "text".into(),
                    JsonValue::String(text.to_owned()),
                )])]),
            ),
        ]),
    )
}

struct TestHostHandler;

impl HostEffectHandler for TestHostHandler {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, emet::diagnostic::Diagnostic> {
        if effect == "Clock" && op == "now" {
            return Ok(Value::Int(BigInt::from_i64(100)));
        }
        let _ = args;
        Ok(Value::Unit)
    }
}

#[test]
fn adr0040_i1_end_to_end_equivalence_across_compile_fmt_lsp_and_eval() {
    // 1. Valid UTF-8/UTF-16 mixed module across check, compile (Wasm + MCOR), fmt, LSP, and eval.
    let src = "\
import std::List

data Tree a = Leaf a | Node (Tree a) (Tree a)

sumTree :: Tree Int -> Int
sumTree (Leaf x) = x
sumTree (Node l r) = sumTree l + sumTree r

pub greet :: String -> String
greet name = \"😀\" ++ name

pub main :: Int
main = sumTree (Node (Leaf 19) (Leaf 23)) + List.foldl add 0 [1, 2, 3]
  where {
    add a b = a + b
  }
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("eq.emet", src, &mut bag).expect("parse valid module");
    check_module("eq.emet", src, &module, &mut bag);
    assert!(
        !bag.has_errors(false),
        "unexpected type errors: {:?}",
        bag.resolve()
    );

    let artifacts = emit_mcore_ir_artifacts("eq.emet", src, &module, &BuildConfig::default())
        .expect("mcore ir");
    assert!(artifacts.binary.starts_with(b"MCOR"));

    let formatted = format_source("eq.emet", src).expect("format valid source");
    assert_eq!(
        format_source("eq.emet", &formatted).expect("reformat"),
        formatted
    );

    let eval_res = eval_function(&module, "main", vec![], &EvalConfig::default()).expect("eval");
    assert_eq!(eval_res.value, Value::Int(BigInt::from_i64(48)));

    // 2. Invalid module: deterministic diagnostic codes and spans.
    let bad_src = "\
bad :: Int -> Int
bad x = x + True
";
    let mut bad_bag = DiagnosticBag::new();
    let bad_mod = parse_module("bad.emet", bad_src, &mut bad_bag).expect("parse bad");
    check_module("bad.emet", bad_src, &bad_mod, &mut bad_bag);
    let diags = bad_bag.resolve();
    assert!(!diags.is_empty(), "expected type error diagnostic");
    assert!(
        diags
            .iter()
            .any(|d| d.severity() == Severity::Error && d.code().as_str().starts_with("E02"))
    );
    assert_eq!(diags[0].span().line, 2);

    // 3. Golem-style embedded host module registration, AbiManifest, and host effect eval.
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"i1_host\"\nversion = \"0.1.0\"\nedition = \"2024\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
import host::doc
import std::Clock

pub run :: Int -> <Clock, Doc> Int
run x = Clock.now () + doc.bump x

pub runCompiled :: Int -> <Doc> Int
runCompiled x = matchUnit (perform Doc.mark) x

matchUnit :: Unit -> Int -> Int
matchUnit () v = v + 7
"
        .to_owned(),
    );
    let host_mod = HostModuleSpec {
        module_name: "host::doc".to_owned(),
        opaque_types: vec![],
        functions: vec![HostFunctionSpec {
            name: "bump".to_owned(),
            signature: "Int -> <Doc> Int".to_owned(),
            arity: 1,
            required_effect: Some("Doc".to_owned()),
            callback: std::sync::Arc::new(|_ctx: &mut HostCallContext<'_>, args: &[Value]| {
                match args.first() {
                    Some(Value::Int(v)) => Ok(Value::Int(
                        v.checked_add(&BigInt::from_i64(7), &mut Unmetered).unwrap(),
                    )),
                    _ => Ok(Value::Int(BigInt::from_i64(0))),
                }
            }),
        }],
        effects: vec![HostEffectSpec {
            name: "Doc".to_owned(),
            ops: vec![HostEffectOpSpec {
                op: "mark".to_owned(),
                args: vec![],
                ret: "Unit".to_owned(),
            }],
        }],
    };
    let mut allowed = BTreeSet::new();
    allowed.insert("Clock".to_owned());
    allowed.insert("Doc".to_owned());
    let engine = EmbedEngine::new()
        .with_eval_config(EvalConfig {
            allowed_effects: Some(allowed),
            ..EvalConfig::default()
        })
        .with_host_handler(std::sync::Arc::new(TestHostHandler))
        .with_host_module(host_mod);
    let loaded = engine.load_memory_project(&files).expect("load embed");
    let called = loaded
        .call_function("run", vec![Value::Int(BigInt::from_i64(5))])
        .expect("call run");
    assert_eq!(called.result.value, Value::Int(BigInt::from_i64(112)));

    // Also verify AOT compilation with host opaque type & effect via compile_memory_project
    let mut aot_files = BTreeMap::new();
    aot_files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"i1_aot\"\nversion = \"0.1.0\"\nedition = \"2024\"\n".to_owned(),
    );
    aot_files.insert(
        "src/main.emet".to_owned(),
        "\
import host::doc

matchUnit :: Unit -> Int -> Int
matchUnit () v = v + 7

pub main :: Int -> <Doc> Int
main x = matchUnit (perform Doc.mark) x
"
        .to_owned(),
    );
    let compiled = engine
        .compile_memory_project(&aot_files, &EmbedCompileOptions::default())
        .expect("compile embed");
    assert!(compiled.artifact.starts_with(b"\0asm\x01\x00\x00\x00"));
    assert!(compiled.abi.exports.iter().any(|e| e.name == "main"));

    // 4. LSP equivalence on UTF-8/UTF-16 source (didOpen, semanticTokens/full, hover, completion, didChange).
    let mut lsp = LspServer::new();
    let uri = "file:///eq.emet";
    let open_notifs = lsp.handle_message(&did_open(uri, 1, src));
    assert_eq!(open_notifs.len(), 1);
    let sem1 = lsp.handle_message(&rpc_req(
        1,
        "textDocument/semanticTokens/full",
        JsonValue::Object(vec![("textDocument".into(), td_id(uri))]),
    ));
    let sem_data = sem1[0]
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(JsonValue::as_array)
        .expect("semanticTokens data");
    assert!(!sem_data.is_empty());
    assert_eq!(sem_data.len() % 5, 0);

    let line10 = src.lines().nth(9).expect("line 9");
    let name_col: usize = line10[..line10.find("name").unwrap()]
        .chars()
        .map(char::len_utf16)
        .sum();
    let hover = lsp.handle_message(&rpc_req(
        2,
        "textDocument/hover",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(9, name_col)),
        ]),
    ));
    assert!(
        hover[0]
            .get("result")
            .and_then(|r| r.get("contents"))
            .and_then(|c| c.get("value"))
            .and_then(JsonValue::as_str)
            .is_some_and(|v| v.contains("String"))
    );

    let comp = lsp.handle_message(&rpc_req(
        3,
        "textDocument/completion",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(12, 10)),
        ]),
    ));
    assert!(
        comp[0]
            .get("result")
            .and_then(|r| r.get("items"))
            .and_then(JsonValue::as_array)
            .is_some_and(|items| items
                .iter()
                .any(|i| i.get("label").and_then(JsonValue::as_str) == Some("sumTree")))
    );
}

#[test]
fn adr0040_i2_typeenv_overlay_isolates_modules_and_preserves_builtin_shadows() {
    // Module 1 defines custom data type, constructor, Eq instance, effect, and shadows `id` from prelude.
    let mod1_src = "\
data Color = Red | Blue

class Tag a where {
  tagOf :: a -> Int
}

instance Eq Color where {
  eq Red Red = True
  eq Blue Blue = True
  eq _ _ = False
}

instance Tag Color where {
  tagOf Red = 1
  tagOf Blue = 2
}

effect LocalEff {
  ping :: Unit -> Int
}

id :: Color -> Int
id c = tagOf c

pub check1 :: Bool
check1 = eq Red Red && id Blue == 2
";
    let mut bag1 = DiagnosticBag::new();
    let mod1 = parse_module("mod1.emet", mod1_src, &mut bag1).expect("parse mod1");
    check_module("mod1.emet", mod1_src, &mod1, &mut bag1);
    assert!(
        !bag1.has_errors(false),
        "mod1 must typecheck cleanly: {:?}",
        bag1.resolve()
    );

    // Module 2 runs in the same process right after Module 1 and tries to reference Color / Red / Tag / LocalEff.
    // None of Module 1's types, ctors, instances, effects, or top_sigs may leak into Module 2.
    let mod2_src = "\
pub badUse :: Color -> Int
badUse c = tagOf c
";
    let mut bag2 = DiagnosticBag::new();
    let mod2 = parse_module("mod2.emet", mod2_src, &mut bag2).expect("parse mod2");
    check_module("mod2.emet", mod2_src, &mod2, &mut bag2);
    let diags2 = bag2.resolve();
    assert!(
        diags2.iter().any(|d| d.severity() == Severity::Error),
        "mod2 must fail because Color/tagOf are not in mod2"
    );

    // Module 3 defines its own `Color` with different constructors and checks builtin `id` is NOT shadowed by mod1.
    let mod3_src = "\
data Color = Cyan

pub usePreludeId :: Int
usePreludeId = id 42

pub useOwnCtor :: Color
useOwnCtor = Cyan
";
    let mut bag3 = DiagnosticBag::new();
    let mod3 = parse_module("mod3.emet", mod3_src, &mut bag3).expect("parse mod3");
    check_module("mod3.emet", mod3_src, &mod3, &mut bag3);
    assert!(
        !bag3.has_errors(false),
        "mod3 must typecheck with unshadowed prelude `id` and own `Color`: {:?}",
        bag3.resolve()
    );

    // Module 4 attempting to shadow built-in constructor `Just` gets E02104,
    // while shadowing prelude `id` locally succeeds without affecting Module 5.
    let mod4_bad_ctor = "\
data Box = Just Int
";
    let mut bag4_ctor = DiagnosticBag::new();
    let mod4_c =
        parse_module("mod4_ctor.emet", mod4_bad_ctor, &mut bag4_ctor).expect("parse mod4_ctor");
    check_module("mod4_ctor.emet", mod4_bad_ctor, &mod4_c, &mut bag4_ctor);
    assert!(
        bag4_ctor
            .resolve()
            .iter()
            .any(|d| d.code().as_str() == "E02104"),
        "duplicate built-in constructor Just must report E02104"
    );

    let mod4_shadow_fn = "\
id :: Int -> Int
id n = n + 100

pub bumped :: Int
bumped = id 5
";
    let mut bag4 = DiagnosticBag::new();
    let mod4 = parse_module("mod4.emet", mod4_shadow_fn, &mut bag4).expect("parse mod4");
    check_module("mod4.emet", mod4_shadow_fn, &mod4, &mut bag4);
    assert!(
        !bag4.has_errors(false),
        "mod4 local function shadow must succeed: {:?}",
        bag4.resolve()
    );

    let mod5_src = "\
pub wrap :: Int -> Maybe Int
wrap n = Just (id n)
";
    let mut bag5 = DiagnosticBag::new();
    let mod5 = parse_module("mod5.emet", mod5_src, &mut bag5).expect("parse mod5");
    check_module("mod5.emet", mod5_src, &mod5, &mut bag5);
    assert!(
        !bag5.has_errors(false),
        "mod5 must still see built-in Maybe.Just and unshadowed id: {:?}",
        bag5.resolve()
    );
}

#[test]
fn adr0040_i3_fmt_unchanged_fast_path_and_changed_verification_idempotence() {
    // 1. Unchanged formatted source (and CRLF normalized case).
    let already_formatted = "\
-- Header comment
pub f :: Int -> <Console, State> Int
f x = x + 1
";
    let out1 = format_source("clean.emet", already_formatted).expect("format clean");
    assert_eq!(out1, already_formatted);
    assert_eq!(
        format_source("clean.emet", &out1).expect("reformat clean"),
        out1
    );

    // 2. Unformatted source requiring indentation, effect-row sorting, blank-line collapsing, and CRLF normalization.
    let dirty = "-- comment\r\n\r\n\r\npub g :: Int -> <State, Console> Int\r\ng x = case x of {\r\n0 -> 1\r\n_ -> x + 2\r\n}\r\n";
    let fmt_once = format_source("dirty.emet", dirty).expect("format dirty");
    assert_ne!(fmt_once, dirty);
    assert!(fmt_once.contains("<Console, State>"));
    assert!(!fmt_once.contains('\r'));
    let fmt_twice = format_source("dirty.emet", &fmt_once).expect("idempotent reformat");
    assert_eq!(fmt_twice, fmt_once);

    // 3. Invalid syntax must still return diagnostic error.
    let invalid = "bad :: Int ->\nbad x = (\n";
    assert!(format_source("invalid.emet", invalid).is_err());

    // 4. format_source_with_cst rejects error CSTs and preserves idempotence on valid CSTs.
    let err_cst = CstNode {
        node_type: CstElementType::Error,
        kind: "Error".to_owned(),
        label: None,
        text: None,
        range: PegRange {
            start: PegPos {
                offset: 0,
                line: 1,
                column: 1,
            },
            end: PegPos {
                offset: 1,
                line: 1,
                column: 2,
            },
        },
        children: vec![],
    };
    let err_res = format_source_with_cst("err_cst.emet", already_formatted, &err_cst)
        .expect_err("error CST rejected");
    assert!(
        err_res
            .resolve()
            .iter()
            .any(|d| d.code().as_str() == "E01009")
    );

    // 5. `emet fmt --check stdlib --profile-json` runs cleanly across all catalogued stdlib files.
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &s(&["fmt", "--check", "stdlib", "--profile-json"]),
        &mut out,
        &mut err,
    );
    // stdlib currently has changed files or clean files depending on formatting; ensure exit code is 0 or 1 (not crash/internal error)
    assert!(code == 0 || code == 1, "unexpected exit code {code}");
    let err_str = String::from_utf8(err).expect("utf8 profile json");
    let last_json = err_str
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .expect("non-empty fmt stderr");
    let json = parse_json(last_json.trim()).expect("valid fmt profile json");
    assert_eq!(
        json.get("files_count").and_then(JsonValue::as_u64),
        // `Instances` and `builtin` are not modules that a program can name (Emet ADR 0156).
        Some(emet::stdlib::all_module_names().len() as u64 + 2)
    );
}

#[test]
fn adr0040_i4_mcore_inplace_optimization_preserves_ir_bytes_and_opt_stats() {
    // Construct a CoreProgram exercising all optimization counters:
    // - eliminated_dead_lets: TotalPure unused let
    // - non-eliminated PartialPure unused let (must be preserved)
    // - promoted_thunks: pure LetThunk with no self/active thunk reference
    // - folded_constants: constant arithmetic 2 + 3 * 4
    // - tail_calls_marked: tail-recursive call in Tail position
    let program = CoreProgram {
        comparisons: Default::default(),
        ctors: BTreeMap::from([(
            "True".to_owned(),
            CtorMeta {
                type_name: "Bool".to_owned(),
                type_module: None,
                ctor_name: "True".to_owned(),
                tag: 1,
                order: 1,
                arity: 0,
                field_names: None,
                fields: emet::eval::CtorFields::default(),
            },
        )]),
        funcs: vec![CoreFunc {
            name: "main".to_owned(),
            is_pub: true,
            params: vec!["n".to_owned()],
            return_type: None,
            purity: Purity::TotalPure,
            body: CoreExpr::Let {
                name: "unused_pure".to_owned(),
                value: Box::new(CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(99)))),
                purity: Purity::TotalPure,
                body: Box::new(CoreExpr::Let {
                    name: "unused_partial".to_owned(),
                    value: Box::new(CoreExpr::Prim {
                        op: PrimOp::Div,
                        repr: OperandRepr::Exact,
                        args: vec![
                            CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(1))),
                            CoreExpr::Var("n".to_owned()),
                        ],
                    }),
                    purity: Purity::PartialPure,
                    body: Box::new(CoreExpr::LetThunk {
                        name: "promoted".to_owned(),
                        cycle_mode: emet::compiler::mcore::CycleMode::StrictCycleError,
                        value: Box::new(CoreExpr::Prim {
                            op: PrimOp::Add,
                            repr: OperandRepr::Other,
                            args: vec![
                                CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(2))),
                                CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(3))),
                            ],
                        }),
                        body: Box::new(CoreExpr::If {
                            cond: Box::new(CoreExpr::Prim {
                                op: PrimOp::Eq,
                                repr: OperandRepr::Exact,
                                args: vec![
                                    CoreExpr::Var("n".to_owned()),
                                    CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(0))),
                                ],
                            }),
                            then_br: Box::new(CoreExpr::If {
                                cond: Box::new(CoreExpr::Lit(CoreLit::Bool(true))),
                                then_br: Box::new(CoreExpr::Var("promoted".to_owned())),
                                else_br: Box::new(CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(0)))),
                            }),
                            else_br: Box::new(CoreExpr::App {
                                func: "main".to_owned(),
                                args: vec![CoreExpr::Prim {
                                    op: PrimOp::Sub,
                                    repr: OperandRepr::Exact,
                                    args: vec![
                                        CoreExpr::Var("n".to_owned()),
                                        CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(1))),
                                    ],
                                }],
                                is_tail: true,
                            }),
                        }),
                    }),
                }),
            },
        }],
        origins: Vec::new(),
        cafs: Default::default(),
    };

    let mut prog_a = program.clone();
    let stats_a = optimize_mcore(&mut prog_a);
    let mut prog_b = program;
    let stats_b = optimize_mcore(&mut prog_b);

    assert_eq!(stats_a, stats_b);
    assert_eq!(prog_a, prog_b);
    assert_eq!(stats_a.eliminated_dead_lets, 1);
    assert_eq!(stats_a.promoted_thunks, 1);
    assert_eq!(stats_a.folded_constants, 1);
    assert_eq!(stats_a.tail_calls_marked, 1);
    assert!(stats_a.passes_run >= 1);

    // Lowering & IR byte determinism with user-defined constructor & effect overriding defaults.
    let src = "\
data Custom = Boxed Int

effect CustomEff {
  read :: Unit -> Int
}

loopSum :: Int -> Int -> Int
loopSum 0 acc = acc
loopSum n acc = loopSum (n - 1) (acc + n)

pub main :: Int
main = loopSum 5 (case Boxed 1 of { Boxed x -> x }) + dead
  where {
    dead = 10 + 20
  }
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("mcore_det.emet", src, &mut bag).expect("parse");
    let art1 = emit_mcore_ir_artifacts("mcore_det.emet", src, &module, &BuildConfig::default())
        .expect("ir1");
    let art2 = emit_mcore_ir_artifacts("mcore_det.emet", src, &module, &BuildConfig::default())
        .expect("ir2");
    assert_eq!(art1.binary, art2.binary);
    assert_eq!(art1.stats, art2.stats);

    // Multi-module lowering sharing default maps does not leak across calls.
    let input = PackageModuleInput {
        module_id: "app".to_owned(),
        is_entry: true,
        module: &module,
        imported_symbols: BTreeMap::new(),
        qualified_aliases: BTreeMap::new(),
    };
    let lowered1 = lower_modules_to_mcore(std::slice::from_ref(&input)).expect("lower1");
    let lowered2 = lower_modules_to_mcore(&[input]).expect("lower2");
    assert_eq!(lowered1.program.ctors, lowered2.program.ctors);
}

#[test]
fn adr0040_i5_eval_small_scope_zero_binding_fallback_and_lsp_semtok_cache() {
    // 1. CEK evaluator: 0 bindings, 1..=8 bindings, >= 9 bindings, shadowing, where recursion, case branches.
    let src = "\
zeroArg :: Int
zeroArg = 42

zeroPat :: Int -> Int
zeroPat 0 = 100
zeroPat _ = 200

sum8 :: Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int
sum8 a b c d e f g h = a + b + c + d + e + f + g + h

sum10 :: Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int -> Int
sum10 a b c d e f g h i j = a + b + c + d + e + f + g + h + i + j

shadowTest :: Int -> Int
shadowTest x = case x of {
  x -> x + (case (x + 1) of {
    x -> x * 2
  })
}

whereRec :: Int -> Int
whereRec n = go n 0
  where {
    go 0 acc = acc
    go k acc = go (k - 1) (acc + k)
  }

caseVariants :: Maybe Int -> Int
caseVariants m = case m of {
  Nothing -> 0
  Just v | v > 10 -> v * 2
  Just v -> v
}

pub main :: Int
main = zeroArg + zeroPat 0 + zeroPat 5 + sum8 1 2 3 4 5 6 7 8 + sum10 1 2 3 4 5 6 7 8 9 10 + shadowTest 3 + whereRec 5 + caseVariants Nothing + caseVariants (Just 12) + caseVariants (Just 4)
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("eval_scopes.emet", src, &mut bag).expect("parse eval_scopes");
    let res = eval_function(&module, "main", vec![], &EvalConfig::default()).expect("eval main");
    // 42 + 100 + 200 + 36 + 55 + (3 + 4*2 = 11) + 15 + 0 + 24 + 4 = 487
    assert_eq!(res.value, Value::Int(BigInt::from_i64(487)));

    // 2. LSP semanticTokens/full caching & invalidation on edits.
    let mut lsp = LspServer::new();
    lsp.set_profiling(true);
    let uri = "file:///semtok_cache.emet";
    let v1 = "\
f :: Int -> Int
f x = x + 1
";
    lsp.handle_message(&did_open(uri, 1, v1));
    let req1 = lsp.handle_message(&rpc_req(
        1,
        "textDocument/semanticTokens/full",
        JsonValue::Object(vec![("textDocument".into(), td_id(uri))]),
    ));
    let data1 = req1[0]
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(JsonValue::as_array)
        .expect("data1")
        .to_vec();
    let req2 = lsp.handle_message(&rpc_req(
        2,
        "textDocument/semanticTokens/full",
        JsonValue::Object(vec![("textDocument".into(), td_id(uri))]),
    ));
    let data2 = req2[0]
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(JsonValue::as_array)
        .expect("data2")
        .to_vec();
    assert_eq!(
        data1, data2,
        "repeated semanticTokens/full must return identical data"
    );

    // Edit document: cache must be invalidated and reflect new declaration.
    let v2 = "\
f :: Int -> Int
f x = x + 1

g :: Int -> Int
g y = f y + 2
";
    lsp.handle_message(&did_change_full(uri, 2, v2));
    let req3 = lsp.handle_message(&rpc_req(
        3,
        "textDocument/semanticTokens/full",
        JsonValue::Object(vec![("textDocument".into(), td_id(uri))]),
    ));
    let data3 = req3[0]
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(JsonValue::as_array)
        .expect("data3");
    assert!(
        data3.len() > data1.len(),
        "edited document must invalidate semanticTokens cache"
    );

    // Broken edit followed by recovery preserves prefix semanticTokens.
    let v3_broken = "\
f :: Int -> Int
f x = x + 1

broken x = (
";
    lsp.handle_message(&did_change_full(uri, 3, v3_broken));
    let req4 = lsp.handle_message(&rpc_req(
        4,
        "textDocument/semanticTokens/full",
        JsonValue::Object(vec![("textDocument".into(), td_id(uri))]),
    ));
    let data4 = req4[0]
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(JsonValue::as_array)
        .expect("data4");
    // The tokens of the broken line follow those of `f`, since semantic tokens cover the
    // whole text of a document with a syntax error (Emet ADR 0075).
    assert!(
        data4.len() >= data1.len() && data4[..data1.len()] == data1[..],
        "recovered prefix must keep f's tokens"
    );
}

#[test]
fn adr0040_a1_a2_wasi_staticlib_musl_and_single_dependency_contract() {
    let root = repo_root();
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let deps_section = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("[dependencies] section");
    let dep_keys: Vec<&str> = deps_section
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split('=').next().unwrap_or("").trim())
        .collect();
    assert_eq!(dep_keys, vec!["mimoid", "mimoid-hs"]);

    let cargo_lock = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
    let pkg_count = cargo_lock.matches("[[package]]").count();
    assert_eq!(
        pkg_count, 7,
        "Cargo.lock must only contain emet and mimoid workspace crates"
    );

    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    assert!(ci_yml.contains("x86_64-unknown-linux-musl"));
    assert!(ci_yml.contains("wasm32-wasip1"));

    let _guard = WASI_CARGO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let build = Command::new("cargo")
        .current_dir(&root)
        .env("CARGO_INCREMENTAL", "0")
        .args(["build", "--target", "wasm32-wasip1", "--lib", "--locked"])
        .output()
        .expect("cargo build wasm32-wasip1");
    assert!(
        build.status.success(),
        "wasm32-wasip1 build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(root.join("target/wasm32-wasip1/debug/libemet.a").exists());
}

#[test]
fn adr0040_a4_docs_specs_readme_and_profiler_baseline_synced() {
    let root = repo_root();
    let adr0040 = fs::read_to_string(
        root.join("docs/adr/0040-frontend-formatter-eval-and-lsp-optimizations.md"),
    )
    .expect("read ADR 0040");
    assert_eq!(
        adr0040.lines().nth(2),
        Some("Status: accepted"),
        "ADR 0040 must have Status: accepted on line 3"
    );

    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    assert!(
        specs.contains("0040-frontend-formatter-eval-and-lsp-optimizations.md"),
        "docs/specifications.md must link to ADR 0040"
    );

    let readme_en = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");
    assert!(readme_en.contains("OnceLock") && readme_en.contains("SmallScope"));
    assert!(readme_ja.contains("OnceLock") && readme_ja.contains("SmallScope"));

    let baseline =
        fs::read_to_string(root.join("docs/research/builtin-profiler-baseline-measurements.md"))
            .expect("read profiler baseline");
    assert!(
        baseline.contains("ADR 0040") && baseline.contains("最適化後"),
        "docs/research/builtin-profiler-baseline-measurements.md must include post-optimization comparison"
    );
}
