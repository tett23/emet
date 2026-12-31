use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use emet::cbor::{encode_cbor, parse_cbor};
use emet::diagnostic::{DiagnosticBag, DiagnosticCode};
use emet::embed::{
    AnnotationArg, AnnotationValue, EmbedEngine, HostEffectOpSpec, HostEffectSpec,
    HostFunctionSpec, HostModuleSpec, HostOpaqueTypeSpec, TypeStruct, completions_at,
    definition_at, document_symbols, hover_at, semantic_tokens,
};
use emet::eval::Value;
use emet::ffi::{
    EmetBytes, EmetEngine, emet_buffer_free, emet_engine_free, emet_engine_new,
    emet_ide_query_cbor, emet_load_memory_project, emet_program_free,
};
use emet::fmt::format_source;
use emet::json::JsonValue;
use emet::numeric::{BigInt, BigRat};
use emet::peg_json::{decode_peg_json, peg_ast_to_module};
use emet::syntax::{Decl, ImportItems, ImportTarget, parse_module};

fn ide_query_cbor(engine: *const EmetEngine, req: &JsonValue) -> (i32, JsonValue) {
    let req_bytes = encode_cbor(req).expect("encode IDE query CBOR");
    let mut resp_buf = EmetBytes::empty();
    let rc =
        unsafe { emet_ide_query_cbor(engine, req_bytes.as_ptr(), req_bytes.len(), &mut resp_buf) };
    let resp = unsafe {
        let slice = std::slice::from_raw_parts(resp_buf.ptr, resp_buf.len);
        let parsed = parse_cbor(slice).expect("decode IDE query response CBOR");
        emet_buffer_free(resp_buf);
        parsed
    };
    (rc, resp)
}

#[test]
fn adr0033_i1_annotation_syntax_parsing_stacking_and_idempotent_fmt() {
    let src = "\
@inline
@cmd(\"block\", \"price-table\", title = \"注意\", \"kebab-key\" = True, count = 3, offset = -2, ratio = 1.5, tag = :block, ch = 'x', empty = (), items = [1, \"two\", ident], pair = (False, -7))
pub f :: Int -> Int
@impl_note(\"first\")
f 0 = 0
@impl_note(\"second\")
f n = n

inline :: Int -> Int
inline x = x

block :: String -> String
block s = s

filter :: Int -> Int
filter x = x

book :: Int -> Int
book x = x

fn :: Int -> Int
fn x = x
";

    let mut bag = DiagnosticBag::new();
    let module = parse_module("test.emet", src, &mut bag)
        .unwrap_or_else(|| panic!("parse failed: {:?}", bag.resolve()));
    assert!(
        !bag.has_errors(false),
        "unexpected errors: {:?}",
        bag.resolve()
    );

    let Decl::TypeSig {
        annotations: sig_anns,
        name,
        ..
    } = &module.decls[0].node
    else {
        panic!("expected TypeSig at decl 0");
    };
    assert_eq!(name, "f");
    assert_eq!(sig_anns.len(), 2);
    assert_eq!(sig_anns[0].name, "inline");
    assert!(sig_anns[0].args.is_empty());

    assert_eq!(sig_anns[1].name, "cmd");
    assert_eq!(
        sig_anns[1].args,
        vec![
            AnnotationArg {
                key: None,
                key_quoted: false,
                value: AnnotationValue::String("block".to_owned()),
            },
            AnnotationArg {
                key: None,
                key_quoted: false,
                value: AnnotationValue::String("price-table".to_owned()),
            },
            AnnotationArg {
                key: Some("title".to_owned()),
                key_quoted: false,
                value: AnnotationValue::String("注意".to_owned()),
            },
            AnnotationArg {
                key: Some("kebab-key".to_owned()),
                key_quoted: true,
                value: AnnotationValue::Bool(true),
            },
            AnnotationArg {
                key: Some("count".to_owned()),
                key_quoted: false,
                value: AnnotationValue::Int(BigInt::from_i64(3)),
            },
            AnnotationArg {
                key: Some("offset".to_owned()),
                key_quoted: false,
                value: AnnotationValue::Int(BigInt::from_i64(-2)),
            },
            AnnotationArg {
                key: Some("ratio".to_owned()),
                key_quoted: false,
                value: AnnotationValue::Rat(BigRat::from_literal("1.5").unwrap()),
            },
            AnnotationArg {
                key: Some("tag".to_owned()),
                key_quoted: false,
                value: AnnotationValue::Symbol("block".to_owned()),
            },
            AnnotationArg {
                key: Some("ch".to_owned()),
                key_quoted: false,
                value: AnnotationValue::Char('x'),
            },
            AnnotationArg {
                key: Some("empty".to_owned()),
                key_quoted: false,
                value: AnnotationValue::Unit,
            },
            AnnotationArg {
                key: Some("items".to_owned()),
                key_quoted: false,
                value: AnnotationValue::List(vec![
                    AnnotationValue::Int(BigInt::from_i64(1)),
                    AnnotationValue::String("two".to_owned()),
                    AnnotationValue::Ident("ident".to_owned()),
                ]),
            },
            AnnotationArg {
                key: Some("pair".to_owned()),
                key_quoted: false,
                value: AnnotationValue::Tuple(vec![
                    AnnotationValue::Bool(false),
                    AnnotationValue::Int(BigInt::from_i64(-7)),
                ]),
            },
        ]
    );

    let Decl::FunEq(eq0) = &module.decls[1].node else {
        panic!("expected FunEq 0");
    };
    assert_eq!(eq0.annotations.len(), 1);
    assert_eq!(eq0.annotations[0].name, "impl_note");

    let Decl::FunEq(eq1) = &module.decls[2].node else {
        panic!("expected FunEq 1");
    };
    assert_eq!(eq1.annotations.len(), 1);
    assert_eq!(eq1.annotations[0].name, "impl_note");

    // Formatting must be lossless, put annotations on independent lines without extra spaces,
    // and be idempotent.
    let messy = "@cmd ( \"block\" , title=\"注意\" ) @inline pub f::Int->Int\nf x=x\n";
    let fmt1 = format_source("messy.emet", messy).expect("format messy");
    assert!(
        fmt1.contains("@cmd(\"block\", title = \"注意\")\n@inline\npub f :: Int -> Int\n"),
        "unexpected formatted output:\n{fmt1}"
    );
    let fmt2 = format_source("messy.emet", &fmt1).expect("format idempotent");
    assert_eq!(fmt1, fmt2);

    // Multiline stacked annotation preserves zero-indent on the following declaration.
    let multiline = "@cmd(\n  \"block\",\n  title = \"注意\"\n)\npub g :: Int -> Int\ng x = x\n";
    let m1 = format_source("multi.emet", multiline).expect("format multi");
    assert!(
        m1.ends_with(")\npub g :: Int -> Int\ng x = x\n"),
        "expected unindented decl after multiline annotation:\n{m1}"
    );
    assert_eq!(
        m1,
        format_source("multi.emet", &m1).expect("idempotent multi")
    );

    // Every top-level Decl kind accepts annotations.
    let all_decls = "\
@ann_imp
import std::List
@ann_data
data Box a = Box a
@ann_type
type Alias = Int
@ann_class
class C a where { m :: a -> Int }
@ann_eff
effect E { op :: Unit -> Unit }
@ann_inst
instance C Int where { m _ = 0 }
@ann_def
default (Int)
";
    let mut all_bag = DiagnosticBag::new();
    let all_mod = parse_module("all.emet", all_decls, &mut all_bag).expect("parse all decls");
    assert!(!all_bag.has_errors(false));
    assert_eq!(all_mod.decls.len(), 7);
    for d in &all_mod.decls {
        assert_eq!(d.node.annotations().len(), 1);
    }
    let fmt_all_1 = format_source("all.emet", all_decls).expect("format all");
    let fmt_all_2 = format_source("all.emet", &fmt_all_1).expect("format all idempotent");
    assert_eq!(fmt_all_1, fmt_all_2);
}

#[test]
fn adr0033_i2_annotation_agnostic_semantics_and_invalid_placement_rejects() {
    // Unknown annotation names and arbitrary args are accepted by parser, typechecker, and evaluator.
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"ann_agnostic\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
@totally_unknown(1, \"x\", nested = [True, :ok])
@another_custom
pub answer :: Int
answer = 42
"
        .to_owned(),
    );
    let engine = EmbedEngine::new();
    let prog = engine
        .load_memory_project(&files)
        .expect("unknown annotations must pass typecheck");
    let res = prog.call_function("answer", vec![]).expect("eval answer");
    assert_eq!(res.result.value, Value::Int(BigInt::from_i64(42)));

    // Invalid annotation forms and placements must reject with E01009.
    let invalid_cases = [
        "@\npub f = 1\n",
        "@123\npub f :: Int\nf = 1\n",
        "@Upper\npub f :: Int\nf = 1\n",
        "@data\npub f :: Int\nf = 1\n",
        "@import\npub f :: Int\nf = 1\n",
        "@ f\npub f :: Int\nf = 1\n",
        "@bad(\npub f :: Int\nf = 1\n",
        "@bad(1, )\npub f :: Int\nf = 1\n",
        "@only_ann\n",
        "f :: Int -> Int\nf x = @a x\n",
        "f :: @a Int -> Int\nf x = x\n",
        "f :: Int -> @a Int\nf x = x\n",
        "pub @a f :: Int\nf = 1\n",
    ];
    for bad in invalid_cases {
        let mut bag = DiagnosticBag::new();
        let parsed = parse_module("bad.emet", bad, &mut bag);
        assert!(
            parsed.is_none() && bag.has_errors(false),
            "expected syntax failure for:\n{bad}"
        );
        assert!(
            bag.resolve()
                .iter()
                .any(|d| d.code() == DiagnosticCode::from_static("E01009")),
            "expected E01009 for:\n{bad}\ngot: {:?}",
            bag.resolve()
        );
    }
}

#[test]
fn adr0033_i3_ide_query_annotations_and_structured_exports_cbor() {
    let mut embed = EmbedEngine::new();
    embed.register_host_module(HostModuleSpec {
        module_name: "golem::host".to_owned(),
        opaque_types: vec![
            HostOpaqueTypeSpec {
                name: "Inline".to_owned(),
                type_params: vec![],
            },
            HostOpaqueTypeSpec {
                name: "Block".to_owned(),
                type_params: vec![],
            },
        ],
        functions: vec![HostFunctionSpec {
            name: "make_block".to_owned(),
            signature: "String -> <HostEff> Block".to_owned(),
            arity: 1,
            required_effect: Some("HostEff".to_owned()),
            callback: Arc::new(|_, _| Ok(Value::Unit)),
        }],
        effects: vec![HostEffectSpec {
            name: "HostEff".to_owned(),
            ops: vec![HostEffectOpSpec {
                op: "emit".to_owned(),
                args: vec!["String".to_owned()],
                ret: "Unit".to_owned(),
            }],
        }],
    });

    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"golem_demo\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
import golem::host::*

@cmd(\"block\", \"price-table\", title = \"注意\", neg = -5, big = 99999999999999999999999, rat = 0.75, sym = :ok, ch = 'a', ident = raw_id, tup = (1, ()), xs = [1, 2])
pub priceTable :: Int -> List String -> <HostEff | e> Block
@impl_first
priceTable n xs = make_block \"ok\"
@impl_second
priceTable _ _ = make_block \"fallback\"

@helper_tag
helper :: Int -> Int
helper x = x
"
        .to_owned(),
    );

    // Check Rust EmbedEngine exports directly as well as C ABI.
    let prog = embed.load_memory_project(&files).expect("load project");
    assert_eq!(prog.exports().len(), 1);
    let exp = &prog.exports()[0];
    assert_eq!(exp.name, "priceTable");
    assert_eq!(exp.visibility, "pub");
    assert_eq!(exp.arity, 2);
    assert_eq!(exp.declaration_line, 3);
    assert_eq!(exp.annotations.len(), 3);
    assert_eq!(exp.annotations[0].name, "cmd");
    assert_eq!(exp.annotations[1].name, "impl_first");
    assert_eq!(exp.annotations[2].name, "impl_second");
    assert_eq!(
        exp.params,
        vec![
            TypeStruct::Con {
                name: "Int".to_owned(),
                args: vec![],
                origin: None,
            },
            TypeStruct::List {
                elem: Box::new(TypeStruct::Con {
                    name: "String".to_owned(),
                    args: vec![],
                    origin: None,
                }),
            },
        ]
    );
    assert_eq!(
        exp.return_type,
        TypeStruct::Con {
            name: "Block".to_owned(),
            args: vec![],
            origin: None,
        }
    );
    assert_eq!(exp.effects, vec!["HostEff".to_owned()]);
    assert_eq!(exp.open_row.as_deref(), Some("e"));

    let engine = emet_engine_new();
    // Use standalone `emet_ide_query_cbor` with host_modules via EmbedEngine wrapper or C ABI.
    let files_json = JsonValue::Object(
        files
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
            .collect(),
    );
    let ann_req = JsonValue::Object(vec![
        ("kind".into(), JsonValue::String("annotations".into())),
        ("files".into(), files_json.clone()),
        ("file".into(), JsonValue::String("src/main.emet".into())),
    ]);
    let (rc_ann, resp_ann) = ide_query_cbor(engine, &ann_req);
    assert_eq!(rc_ann, 0);
    assert_eq!(resp_ann.get("ok"), Some(&JsonValue::Bool(true)));
    let ann_items = resp_ann
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("annotations array");
    assert_eq!(ann_items.len(), 2);
    assert_eq!(
        ann_items[0]
            .get("declaration_name")
            .and_then(JsonValue::as_str),
        Some("priceTable")
    );
    assert_eq!(
        ann_items[0]
            .get("declaration_kind")
            .and_then(JsonValue::as_str),
        Some("function")
    );
    assert_eq!(
        ann_items[0].get("visibility").and_then(JsonValue::as_str),
        Some("pub")
    );
    let pt_anns = ann_items[0]
        .get("annotations")
        .and_then(JsonValue::as_array)
        .expect("priceTable annotations");
    assert_eq!(pt_anns.len(), 3);
    assert_eq!(
        pt_anns[0].get("name").and_then(JsonValue::as_str),
        Some("cmd")
    );
    assert_eq!(
        pt_anns[1].get("name").and_then(JsonValue::as_str),
        Some("impl_first")
    );
    assert_eq!(
        pt_anns[2].get("name").and_then(JsonValue::as_str),
        Some("impl_second")
    );
    let cmd_args = pt_anns[0]
        .get("args")
        .and_then(JsonValue::as_array)
        .expect("cmd args");
    // Verify typed AnnotationValue CBOR encodings: neg -> $int, big -> $int, rat -> $rat, sym -> $symbol, ch -> $char, ident -> $ident, tup -> $tuple, unit -> null
    assert_eq!(
        cmd_args[3]
            .get("value")
            .and_then(|v| v.get("$int"))
            .and_then(JsonValue::as_str),
        Some("-5")
    );
    assert_eq!(
        cmd_args[4]
            .get("value")
            .and_then(|v| v.get("$int"))
            .and_then(JsonValue::as_str),
        Some("99999999999999999999999")
    );
    assert_eq!(
        cmd_args[5]
            .get("value")
            .and_then(|v| v.get("$rat"))
            .and_then(JsonValue::as_str),
        Some("3/4")
    );
    assert_eq!(
        cmd_args[6]
            .get("value")
            .and_then(|v| v.get("$symbol"))
            .and_then(JsonValue::as_str),
        Some("ok")
    );
    assert_eq!(
        cmd_args[7]
            .get("value")
            .and_then(|v| v.get("$char"))
            .and_then(JsonValue::as_str),
        Some("a")
    );
    assert_eq!(
        cmd_args[8]
            .get("value")
            .and_then(|v| v.get("$ident"))
            .and_then(JsonValue::as_str),
        Some("raw_id")
    );
    let tup_elems = cmd_args[9]
        .get("value")
        .and_then(|v| v.get("$tuple"))
        .and_then(JsonValue::as_array)
        .expect("$tuple");
    assert_eq!(tup_elems[0], JsonValue::Number("1".into()));
    assert_eq!(tup_elems[1], JsonValue::Null);

    // Check `"exports"` over C ABI with host_modules registered via engine.
    let exp_req = JsonValue::Object(vec![
        ("kind".into(), JsonValue::String("exports".into())),
        ("files".into(), files_json),
        ("file".into(), JsonValue::String("src/main.emet".into())),
    ]);
    // Without host module in C engine, Block/HostEff are unresolved, so diagnostics are returned
    // while TypeStruct still builds from Decl::TypeSig syntax!
    let (rc_exp, resp_exp) = ide_query_cbor(engine, &exp_req);
    assert_eq!(rc_exp, 0);
    let exp_res = resp_exp.get("result").expect("exports result");
    let exports_arr = exp_res
        .get("exports")
        .and_then(JsonValue::as_array)
        .expect("exports array");
    assert_eq!(exports_arr.len(), 1);
    assert_eq!(
        exports_arr[0].get("open_row").and_then(JsonValue::as_str),
        Some("e")
    );
    assert_eq!(
        exports_arr[0]
            .get("effects")
            .and_then(JsonValue::as_array)
            .map(|a| a.len()),
        Some(1)
    );
    assert!(
        !exp_res
            .get("diagnostics")
            .and_then(JsonValue::as_array)
            .expect("diagnostics")
            .is_empty()
    );

    // With host_modules registered on EmbedEngine, query_exports resolves cleanly with 0 diagnostics.
    let (resolved_exports, resolved_bag) = embed.query_exports(&files, "src/main.emet");
    assert!(
        !resolved_bag.has_errors(false),
        "unexpected diag: {:?}",
        resolved_bag.resolve()
    );
    assert_eq!(resolved_exports.len(), 1);
    assert_eq!(resolved_exports[0].open_row.as_deref(), Some("e"));
    assert_eq!(resolved_exports[0].effects, vec!["HostEff".to_owned()]);

    unsafe {
        emet_engine_free(engine);
    }
}

#[test]
fn adr0033_i4_ide_query_imports_all_forms_cbor() {
    let src = "\
import golem::types::*
import golem::inline
import m::{a, b}
import golem::prelude ()
pub import \"./sub.emet\"
";
    let engine = emet_engine_new();
    let req = JsonValue::Object(vec![
        ("kind".into(), JsonValue::String("imports".into())),
        ("file".into(), JsonValue::String("src/main.emet".into())),
        ("source".into(), JsonValue::String(src.to_owned())),
    ]);
    let (rc, resp) = ide_query_cbor(engine, &req);
    assert_eq!(rc, 0);
    assert_eq!(resp.get("ok"), Some(&JsonValue::Bool(true)));
    let items = resp
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("imports array");
    assert_eq!(items.len(), 5);

    // 1. import golem::types::*
    assert_eq!(
        items[0].get("target_kind").and_then(JsonValue::as_str),
        Some("module")
    );
    assert_eq!(
        items[0].get("module_path"),
        Some(&JsonValue::Array(vec![
            JsonValue::String("golem".into()),
            JsonValue::String("types".into()),
        ]))
    );
    assert_eq!(items[0].get("relative_path"), Some(&JsonValue::Null));
    assert_eq!(
        items[0].get("raw_target").and_then(JsonValue::as_str),
        Some("golem::types")
    );
    assert_eq!(
        items[0].get("items").and_then(JsonValue::as_str),
        Some("all")
    );
    assert_eq!(items[0].get("empty"), Some(&JsonValue::Bool(false)));
    assert_eq!(
        items[0].get("visibility").and_then(JsonValue::as_str),
        Some("private")
    );
    assert_eq!(items[0].get("line"), Some(&JsonValue::Number("1".into())));

    // 2. import golem::inline
    assert_eq!(
        items[1].get("target_kind").and_then(JsonValue::as_str),
        Some("module")
    );
    assert_eq!(
        items[1].get("module_path"),
        Some(&JsonValue::Array(vec![
            JsonValue::String("golem".into()),
            JsonValue::String("inline".into()),
        ]))
    );
    assert_eq!(
        items[1].get("items").and_then(JsonValue::as_str),
        Some("module")
    );
    assert_eq!(items[1].get("empty"), Some(&JsonValue::Bool(false)));
    assert_eq!(items[1].get("line"), Some(&JsonValue::Number("2".into())));

    // 3. import m::{a, b}
    assert_eq!(
        items[2].get("target_kind").and_then(JsonValue::as_str),
        Some("module")
    );
    assert_eq!(
        items[2].get("items"),
        Some(&JsonValue::Object(vec![(
            "named".into(),
            JsonValue::Array(vec![
                JsonValue::String("a".into()),
                JsonValue::String("b".into()),
            ])
        )]))
    );
    assert_eq!(items[2].get("empty"), Some(&JsonValue::Bool(false)));
    assert_eq!(items[2].get("line"), Some(&JsonValue::Number("3".into())));

    // 4. import golem::prelude ()
    assert_eq!(
        items[3].get("target_kind").and_then(JsonValue::as_str),
        Some("module")
    );
    assert_eq!(
        items[3].get("items").and_then(JsonValue::as_str),
        Some("empty")
    );
    assert_eq!(items[3].get("empty"), Some(&JsonValue::Bool(true)));
    assert_eq!(items[3].get("line"), Some(&JsonValue::Number("4".into())));

    // 5. pub import "./sub.emet"
    assert_eq!(
        items[4].get("target_kind").and_then(JsonValue::as_str),
        Some("relative")
    );
    assert_eq!(items[4].get("module_path"), Some(&JsonValue::Null));
    assert_eq!(
        items[4].get("relative_path").and_then(JsonValue::as_str),
        Some("./sub.emet")
    );
    assert_eq!(
        items[4].get("raw_target").and_then(JsonValue::as_str),
        Some("./sub.emet")
    );
    assert_eq!(
        items[4].get("items").and_then(JsonValue::as_str),
        Some("module")
    );
    assert_eq!(items[4].get("empty"), Some(&JsonValue::Bool(false)));
    assert_eq!(
        items[4].get("visibility").and_then(JsonValue::as_str),
        Some("pub")
    );
    assert_eq!(items[4].get("line"), Some(&JsonValue::Number("5".into())));

    // Also verify Decl::Import AST distinguishes ImportItems variants directly.
    let mut bag = DiagnosticBag::new();
    let module = parse_module("imp.emet", src, &mut bag).expect("parse imports");
    assert_eq!(
        module
            .decls
            .iter()
            .map(|d| match &d.node {
                Decl::Import {
                    target,
                    items,
                    empty,
                    ..
                } => (target.clone(), items.clone(), *empty),
                _ => panic!("expected Import"),
            })
            .collect::<Vec<_>>(),
        vec![
            (
                ImportTarget::ModulePath(vec!["golem".into(), "types".into()]),
                ImportItems::All,
                false
            ),
            (
                ImportTarget::ModulePath(vec!["golem".into(), "inline".into()]),
                ImportItems::Module,
                false
            ),
            (
                ImportTarget::ModulePath(vec!["m".into()]),
                ImportItems::Named(vec!["a".into(), "b".into()]),
                false
            ),
            (
                ImportTarget::ModulePath(vec!["golem".into(), "prelude".into()]),
                ImportItems::Empty,
                true
            ),
            (
                ImportTarget::RelativePath("./sub.emet".into()),
                ImportItems::Module,
                false
            ),
        ]
    );

    unsafe {
        emet_engine_free(engine);
    }
}

#[test]
fn adr0033_a1_syntax_peg_fmt_and_lsp_declaration_spans_consistent() {
    // 1. peg_json decoding for annotations and ImportItems.
    let peg_json = r#"{
      "cst": {
        "type": "rule",
        "kind": "Module",
        "range": {"start": {"offset":0,"line":1,"column":1}, "end": {"offset":1,"line":1,"column":2}},
        "children": []
      },
      "ast": {
        "type": "Module",
        "constructor": "Module",
        "fields": [[
          {
            "type": "Decl",
            "constructor": "ImportDecl",
            "fields": [
              "golem::types",
              null,
              {"type": "ImportItems", "constructor": "Named", "fields": [["a", "b"]]},
              [{"type": "Annotation", "constructor": "Annotation", "fields": ["tag", []]}]
            ]
          },
          {
            "type": "Decl",
            "constructor": "TypeSigDecl",
            "fields": [
              "greet",
              {"type": "Type", "constructor": "TyCon", "fields": ["Int"]},
              "pub",
              [{
                "type": "Annotation",
                "constructor": "Annotation",
                "fields": [
                  "cmd",
                  [
                    {"type": "AnnotationArg", "constructor": "PositionalArg", "fields": [{"type": "AnnVal", "constructor": "AnnString", "fields": ["inline"]}]},
                    {"type": "AnnotationArg", "constructor": "NamedArg", "fields": ["title", {"type": "AnnVal", "constructor": "AnnString", "fields": ["hi"]}]}
                  ]
                ]
              }]
            ]
          }
        ]]
      },
      "errors": []
    }"#;
    let peg_out = decode_peg_json(peg_json).expect("decode peg json");
    let mut peg_bag = DiagnosticBag::new();
    let peg_mod = peg_ast_to_module("peg.emet", &peg_out, &mut peg_bag).expect("convert peg ast");
    assert!(!peg_bag.has_errors(false));
    assert!(matches!(
        &peg_mod.decls[0].node,
        Decl::Import { annotations, items: ImportItems::Named(names), empty: false, .. }
            if annotations.len() == 1 && names == &vec!["a".to_owned(), "b".to_owned()]
    ));
    assert!(matches!(
        &peg_mod.decls[1].node,
        Decl::TypeSig { annotations, name, .. }
            if name == "greet" && annotations.len() == 1 && annotations[0].name == "cmd"
    ));

    // 2. LSP semantic tokens, document_symbols annotations, hover, definition, completions.
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"lsp_ann\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
@cmd(\"inline\", title = \"挨拶\")
pub greet :: String -> String
@impl_doc(\"v1\")
greet s = s

main :: String
main = greet \"ok\"
"
        .to_owned(),
    );

    let sem = semantic_tokens(&files, "src/main.emet");
    assert!(!sem.is_empty(), "expected semantic tokens");

    let syms = document_symbols(&files, "src/main.emet");
    let greet_sym = syms
        .iter()
        .find(|s| s.name == "greet")
        .expect("greet symbol");
    assert_eq!(greet_sym.annotations.len(), 2);
    assert_eq!(greet_sym.annotations[0].name, "cmd");
    assert_eq!(greet_sym.annotations[1].name, "impl_doc");
    // selection_range must point at `greet` on line 1 (0-based) even with leading `@cmd(...)` on line 0.
    assert_eq!(greet_sym.selection_range.start.line, 1);

    let hover = hover_at(&files, "src/main.emet", 1, 5).expect("hover on greet");
    assert!(hover.contents.contains("String -> String"));

    let def = definition_at(&files, "src/main.emet", 6, 8).expect("definition from call site");
    assert_eq!(def.range.start.line, 1);

    let comp = completions_at(&files, "src/main.emet", 6, 9);
    assert!(comp.iter().any(|c| c.label == "greet"));

    // Also verify CBOR document_symbols carries annotations.
    let engine = emet_engine_new();
    let files_json = JsonValue::Object(
        files
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
            .collect(),
    );
    let doc_req = JsonValue::Object(vec![
        ("kind".into(), JsonValue::String("document_symbols".into())),
        ("files".into(), files_json),
        ("file".into(), JsonValue::String("src/main.emet".into())),
    ]);
    let (rc, resp) = ide_query_cbor(engine, &doc_req);
    assert_eq!(rc, 0);
    let arr = resp.get("result").and_then(JsonValue::as_array).unwrap();
    let cbor_greet = arr
        .iter()
        .find(|v| v.get("name").and_then(JsonValue::as_str) == Some("greet"))
        .unwrap();
    assert_eq!(
        cbor_greet
            .get("annotations")
            .and_then(JsonValue::as_array)
            .map(|a| a.len()),
        Some(2)
    );
    unsafe {
        emet_engine_free(engine);
    }
}

#[test]
fn adr0033_a2_p2_and_p7_host_workflow_end_to_end_via_cbor() {
    let source = "\
import golem::types::*

@cmd(\"block\", \"price-table\", title = \"価格表\")
pub priceTable :: String -> Int -> String
priceTable title n = title

@cmd(\"inline\", \"wareki\")
pub wareki :: Int -> String
wareki y = \"R\"
";
    let engine = emet_engine_new();

    // P7: check whether golem::prelude is already imported via `"imports"`.
    let imp_req = JsonValue::Object(vec![
        ("kind".into(), JsonValue::String("imports".into())),
        ("file".into(), JsonValue::String("src/main.emet".into())),
        ("source".into(), JsonValue::String(source.to_owned())),
    ]);
    let (rc_imp, resp_imp) = ide_query_cbor(engine, &imp_req);
    assert_eq!(rc_imp, 0);
    let imports = resp_imp
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("imports");
    let has_prelude = imports.iter().any(|imp| {
        imp.get("raw_target").and_then(JsonValue::as_str) == Some("golem::prelude")
            && imp.get("items").and_then(JsonValue::as_str) != Some("empty")
    });
    assert!(!has_prelude, "host decides to inject golem::prelude");

    // P2: extract command metadata and types via `"exports"` over CBOR.
    let exp_req = JsonValue::Object(vec![
        ("kind".into(), JsonValue::String("exports".into())),
        ("file".into(), JsonValue::String("src/main.emet".into())),
        ("source".into(), JsonValue::String(source.to_owned())),
    ]);
    let (rc_exp, resp_exp) = ide_query_cbor(engine, &exp_req);
    assert_eq!(rc_exp, 0);
    let exports = resp_exp
        .get("result")
        .and_then(|r| r.get("exports"))
        .and_then(JsonValue::as_array)
        .expect("exports");
    assert_eq!(exports.len(), 2);
    assert_eq!(
        exports[0]
            .get("annotations")
            .and_then(JsonValue::as_array)
            .and_then(|a| a[0].get("args"))
            .and_then(JsonValue::as_array)
            .and_then(|args| args[1].get("value"))
            .and_then(JsonValue::as_str),
        Some("price-table")
    );
    assert_eq!(
        exports[1]
            .get("annotations")
            .and_then(JsonValue::as_array)
            .and_then(|a| a[0].get("args"))
            .and_then(JsonValue::as_array)
            .and_then(|args| args[0].get("value"))
            .and_then(JsonValue::as_str),
        Some("inline")
    );

    // Also load and verify EmetProgram lifecycle succeeds on annotated source.
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"golem_p2_p7\"\nversion = \"0.1.0\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "\
@cmd(\"block\", \"price-table\")
pub priceTable :: String -> Int -> String
priceTable title _ = title
"
        .to_owned(),
    );
    let files_cbor = encode_cbor(&JsonValue::Object(
        files
            .into_iter()
            .map(|(k, v)| (k, JsonValue::String(v)))
            .collect(),
    ))
    .unwrap();
    let mut prog = std::ptr::null_mut();
    let mut diag = EmetBytes::empty();
    let load_rc = unsafe {
        emet_load_memory_project(
            engine,
            files_cbor.as_ptr(),
            files_cbor.len(),
            &mut prog,
            &mut diag,
        )
    };
    assert_eq!(load_rc, 0);
    unsafe {
        emet_buffer_free(diag);
        emet_program_free(prog);
        emet_engine_free(engine);
    }
}

#[test]
fn adr0033_a3_docs_specs_readme_and_adr0032_superseded_synced() {
    let adr32 = fs::read_to_string("docs/adr/0032-host-command-exports-and-keyword-args.md")
        .expect("read ADR 0032");
    let adr33 =
        fs::read_to_string("docs/adr/0033-declaration-annotations-and-structured-ide-queries.md")
            .expect("read ADR 0033");
    let specs = fs::read_to_string("docs/specifications.md").expect("read specs");
    let roadmap = fs::read_to_string("docs/roadmap.md").expect("read roadmap");
    let readme = fs::read_to_string("README.md").expect("read README.md");
    let readme_ja = fs::read_to_string("README.ja.md").expect("read README.ja.md");
    let cargo_toml = fs::read_to_string("Cargo.toml").expect("read Cargo.toml");

    assert!(adr32.contains("Status: superseded ["));
    assert!(adr33.contains("Status: accepted"));
    assert!(specs.contains("0033-declaration-annotations-and-structured-ide-queries.md"));
    assert!(!roadmap.contains("0033-declaration-annotations-and-structured-ide-queries.md"));
    assert!(
        readme.contains("annotations") && readme.contains("exports") && readme.contains("imports")
    );
    assert!(
        readme_ja.contains("annotations")
            && readme_ja.contains("exports")
            && readme_ja.contains("imports")
    );
    assert!(Path::new("include/emet.h").exists());
    assert!(cargo_toml.contains("mimoid"));
}
