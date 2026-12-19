use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::ptr;

use emet::cbor::{encode_cbor, parse_cbor};
use emet::embed::{
    EmbedEngine, HostEffectOpSpec, HostEffectSpec, HostFunctionSpec, HostModuleSpec,
    HostOpaqueTypeSpec,
};
use emet::eval::EvalConfig;
use emet::ffi::{
    EmetBytes, EmetEngine, emet_buffer_free, emet_bytes_new, emet_engine_free, emet_engine_new,
    emet_engine_register_host_module_cbor, emet_ide_query_cbor,
};
use emet::json::JsonValue;

unsafe fn bytes_to_cbor(buf: EmetBytes) -> JsonValue {
    assert!(!buf.ptr.is_null(), "expected non-null CBOR buffer");
    let slice = unsafe { std::slice::from_raw_parts(buf.ptr, buf.len) };
    let val = parse_cbor(slice).expect("parse CBOR response");
    unsafe { emet_buffer_free(buf) };
    val
}

unsafe extern "C" fn dummy_host_fn_cb(
    _user_data: *mut c_void,
    _module_ptr: *const u8,
    _module_len: usize,
    _fn_ptr: *const u8,
    _fn_len: usize,
    _args_ptr: *const u8,
    _args_len: usize,
    out_result_cbor: *mut EmetBytes,
) -> i32 {
    let encoded = encode_cbor(&JsonValue::String("ok".into())).expect("encode reply");
    unsafe {
        *out_result_cbor = emet_bytes_new(encoded.as_ptr(), encoded.len());
    }
    0
}

fn golem_host_cbor_spec() -> JsonValue {
    JsonValue::Object(vec![
        ("module_name".into(), JsonValue::String("golem_host".into())),
        (
            "opaque_types".into(),
            JsonValue::Array(vec![JsonValue::Object(vec![
                ("name".into(), JsonValue::String("Inline".into())),
                ("type_params".into(), JsonValue::Array(Vec::new())),
            ])]),
        ),
        (
            "functions".into(),
            JsonValue::Array(vec![
                JsonValue::Object(vec![
                    ("name".into(), JsonValue::String("mkInline".into())),
                    (
                        "signature".into(),
                        JsonValue::String("String -> Inline".into()),
                    ),
                    ("arity".into(), JsonValue::Number("1".into())),
                    ("required_effect".into(), JsonValue::Null),
                ]),
                JsonValue::Object(vec![
                    ("name".into(), JsonValue::String("readFile".into())),
                    (
                        "signature".into(),
                        JsonValue::String("String -> <GolemFile> String".into()),
                    ),
                    ("arity".into(), JsonValue::Number("1".into())),
                    (
                        "required_effect".into(),
                        JsonValue::String("GolemFile".into()),
                    ),
                ]),
            ]),
        ),
        (
            "effects".into(),
            JsonValue::Array(vec![JsonValue::Object(vec![
                ("name".into(), JsonValue::String("GolemFile".into())),
                (
                    "ops".into(),
                    JsonValue::Array(vec![JsonValue::Object(vec![
                        ("op".into(), JsonValue::String("exists".into())),
                        (
                            "args".into(),
                            JsonValue::Array(vec![JsonValue::String("String".into())]),
                        ),
                        ("ret".into(), JsonValue::String("Bool".into())),
                    ])]),
                ),
            ])]),
        ),
    ])
}

fn new_golem_engine() -> *mut EmetEngine {
    let engine = emet_engine_new();
    assert!(!engine.is_null());
    let spec_bytes = encode_cbor(&golem_host_cbor_spec()).expect("encode host spec");
    let mut out = EmetBytes::empty();
    let rc = unsafe {
        emet_engine_register_host_module_cbor(
            engine,
            spec_bytes.as_ptr(),
            spec_bytes.len(),
            Some(dummy_host_fn_cb),
            ptr::null_mut(),
            &mut out,
        )
    };
    if rc != 0 {
        let resp = unsafe { bytes_to_cbor(out) };
        panic!("register host module failed (rc={rc}): {resp:?}");
    }
    if !out.ptr.is_null() {
        unsafe { emet_buffer_free(out) };
    }
    engine
}

fn query_ide(engine: *const EmetEngine, req: &JsonValue) -> (i32, JsonValue) {
    let req_bytes = encode_cbor(req).expect("encode ide req");
    let mut out = EmetBytes::empty();
    let rc = unsafe { emet_ide_query_cbor(engine, req_bytes.as_ptr(), req_bytes.len(), &mut out) };
    let resp = unsafe { bytes_to_cbor(out) };
    (rc, resp)
}

fn files_to_json(files: &BTreeMap<String, String>) -> JsonValue {
    JsonValue::Object(
        files
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
            .collect(),
    )
}

fn base_golem_files(main_src: &str) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"user\"\nversion = \"0.1.0\"\nentry = \"src/main.emet\"\n\n[dependencies]\ngolem = { path = \"deps/golem\" }\n".to_owned(),
    );
    files.insert(
        "deps/golem/emet.toml".to_owned(),
        "[package]\nname = \"golem\"\nversion = \"0.1.0\"\nentry = \"src/prelude.emet\"\n"
            .to_owned(),
    );
    files.insert(
        "deps/golem/src/prelude.emet".to_owned(),
        "import golem_host::*\n\npub makeText :: String -> Inline\nmakeText s = mkInline s\n\npub loadText :: String -> <GolemFile> String\nloadText p = readFile p\n\npub fileExists :: String -> <GolemFile> Bool\nfileExists p = perform GolemFile.exists p\n".to_owned(),
    );
    files.insert("src/main.emet".to_owned(), main_src.to_owned());
    files
}

fn diag_codes(resp: &JsonValue) -> Vec<String> {
    resp.get("result")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|d| d.get("code").and_then(JsonValue::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn adr0122_i1_i2_lint_resolves_host_modules_and_reports_real_warnings() {
    let engine = new_golem_engine();

    let clean_src = "\
import golem_host::*
import golem::prelude::*

pub render :: String -> <GolemFile> Inline
render path = makeText (loadText path)
";
    let clean_files = base_golem_files(clean_src);
    let (rc, resp) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("lint".into())),
            ("files".into(), files_to_json(&clean_files)),
        ]),
    );
    assert_eq!(rc, 0, "lint failed: {resp:?}");
    let codes = diag_codes(&resp);
    for forbidden in ["E01009", "E01014", "E03006", "E02102", "E04002"] {
        assert!(
            !codes.iter().any(|c| c == forbidden),
            "unexpected {forbidden} in lint diagnostics: {codes:?} (full: {resp:?})"
        );
    }

    let warn_src = "\
import golem_host::*
import golem::prelude::*

pub render :: String -> Int -> <GolemFile> Inline
render path unusedParam = makeText (loadText path)
";
    let warn_files = base_golem_files(warn_src);
    let (rc2, resp2) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("lint".into())),
            ("files".into(), files_to_json(&warn_files)),
        ]),
    );
    assert_eq!(rc2, 0, "lint with warning failed: {resp2:?}");
    let codes2 = diag_codes(&resp2);
    for forbidden in ["E01009", "E01014", "E03006", "E02102", "E04002"] {
        assert!(
            !codes2.iter().any(|c| c == forbidden),
            "unexpected {forbidden} in lint diagnostics: {codes2:?}"
        );
    }
    assert!(
        codes2.iter().any(|c| c == "E07102"),
        "expected unused parameter warning E07102, got: {codes2:?} (full: {resp2:?})"
    );

    unsafe { emet_engine_free(engine) };
}

#[test]
fn adr0122_i3_ide_queries_use_host_modules() {
    let engine = new_golem_engine();

    let src = "\
import golem_host::*

helper :: String -> Inline
helper s = mkInline s

pub main :: String -> <GolemFile> Inline
main path = helper (readFile path)
";
    let files = base_golem_files(src);
    let files_val = files_to_json(&files);

    // 1. hover on `helper` usage (line 6, char 16)
    let (rc, hover_resp) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("hover".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val.clone()),
            ("line".into(), JsonValue::Number("6".into())),
            ("character".into(), JsonValue::Number("16".into())),
        ]),
    );
    assert_eq!(rc, 0, "hover failed: {hover_resp:?}");
    let hover_text = hover_resp
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(
        hover_text.contains("String -> Inline"),
        "expected hover to resolve `helper :: String -> Inline` via golem_host, got: {hover_resp:?}"
    );

    // 2. hover on `readFile` usage (line 6, char 24)
    let (rc, rf_hover) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("hover".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val.clone()),
            ("line".into(), JsonValue::Number("6".into())),
            ("character".into(), JsonValue::Number("24".into())),
        ]),
    );
    assert_eq!(rc, 0, "hover readFile failed: {rf_hover:?}");
    let rf_text = rf_hover
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(
        rf_text.contains("GolemFile"),
        "expected hover on host fn `readFile` to include `GolemFile`, got: {rf_hover:?}"
    );

    // 3. definition on `helper` usage
    let (rc, def_resp) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("definition".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val.clone()),
            ("line".into(), JsonValue::Number("6".into())),
            ("character".into(), JsonValue::Number("16".into())),
        ]),
    );
    assert_eq!(rc, 0, "definition failed: {def_resp:?}");
    let def_line = def_resp
        .get("result")
        .and_then(|r| r.get("range"))
        .and_then(|r| r.get("start"))
        .and_then(|p| p.get("line"))
        .and_then(JsonValue::as_u64);
    assert_eq!(
        def_line,
        Some(2),
        "expected definition of `helper` on line 2, got: {def_resp:?}"
    );

    // 4. completions include host functions `mkInline` and `readFile` (empty prefix after `= `)
    let (rc, comp_resp) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("completions".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val.clone()),
            ("line".into(), JsonValue::Number("6".into())),
            ("character".into(), JsonValue::Number("12".into())),
        ]),
    );
    assert_eq!(rc, 0, "completions failed: {comp_resp:?}");
    let labels: Vec<&str> = comp_resp
        .get("result")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|i| i.get("label").and_then(JsonValue::as_str))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        labels.contains(&"helper") && labels.contains(&"mkInline") && labels.contains(&"readFile"),
        "expected completions to contain helper, mkInline, readFile; got: {labels:?}"
    );

    // 5. document_symbols, semantic_tokens, references, inlay_hints, type_definition, rename, code_actions
    let (rc, syms) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("document_symbols".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val.clone()),
        ]),
    );
    assert_eq!(rc, 0);
    assert!(
        syms.get("result")
            .and_then(JsonValue::as_array)
            .is_some_and(|a| !a.is_empty()),
        "expected non-empty document_symbols: {syms:?}"
    );

    let (rc, toks) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("semantic_tokens".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val.clone()),
        ]),
    );
    assert_eq!(rc, 0);
    assert!(
        toks.get("result")
            .and_then(JsonValue::as_array)
            .is_some_and(|a| !a.is_empty()),
        "expected non-empty semantic_tokens: {toks:?}"
    );

    let (rc, refs) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("references".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val.clone()),
            ("line".into(), JsonValue::Number("6".into())),
            ("character".into(), JsonValue::Number("16".into())),
        ]),
    );
    assert_eq!(rc, 0);
    assert!(
        refs.get("result")
            .and_then(JsonValue::as_array)
            .is_some_and(|a| a.len() >= 2),
        "expected references for `helper`: {refs:?}"
    );

    let (rc, rename_resp) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("rename".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val.clone()),
            ("line".into(), JsonValue::Number("6".into())),
            ("character".into(), JsonValue::Number("16".into())),
            ("new_name".into(), JsonValue::String("wrapInline".into())),
        ]),
    );
    assert_eq!(rc, 0, "rename failed: {rename_resp:?}");

    let (rc, _tdef) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("type_definition".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val.clone()),
            ("line".into(), JsonValue::Number("6".into())),
            ("character".into(), JsonValue::Number("16".into())),
        ]),
    );
    assert_eq!(rc, 0);

    let (rc, _actions) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("code_actions".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val.clone()),
            ("line".into(), JsonValue::Number("0".into())),
            ("character".into(), JsonValue::Number("0".into())),
            ("end_line".into(), JsonValue::Number("6".into())),
            ("end_character".into(), JsonValue::Number("30".into())),
        ]),
    );
    assert_eq!(rc, 0);

    let (rc, _hints) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("inlay_hints".into())),
            ("file".into(), JsonValue::String("src/main.emet".into())),
            ("files".into(), files_val),
            ("line".into(), JsonValue::Number("0".into())),
            ("character".into(), JsonValue::Number("0".into())),
            ("end_line".into(), JsonValue::Number("6".into())),
            ("end_character".into(), JsonValue::Number("30".into())),
        ]),
    );
    assert_eq!(rc, 0);

    unsafe { emet_engine_free(engine) };
}

#[test]
fn adr0122_i4_lint_enforces_allowed_effects() {
    let engine = new_golem_engine();
    let src = "\
import golem_host::*
import golem::prelude::*

pub render :: String -> <GolemFile> Inline
render path = makeText (loadText path)
";
    let files = base_golem_files(src);

    // Allowed: GolemFile
    let (rc_ok, resp_ok) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("lint".into())),
            ("files".into(), files_to_json(&files)),
            (
                "allowed_effects".into(),
                JsonValue::Array(vec![JsonValue::String("GolemFile".into())]),
            ),
        ]),
    );
    assert_eq!(rc_ok, 0);
    let ok_codes = diag_codes(&resp_ok);
    assert!(
        !ok_codes.iter().any(|c| c == "E04010"),
        "unexpected E04010 when GolemFile is allowed: {ok_codes:?} (full: {resp_ok:?})"
    );

    // Disallowed: only Other allowed
    let (rc_deny, resp_deny) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("lint".into())),
            ("files".into(), files_to_json(&files)),
            (
                "allowed_effects".into(),
                JsonValue::Array(vec![JsonValue::String("Other".into())]),
            ),
        ]),
    );
    assert_eq!(rc_deny, 0);
    let deny_codes = diag_codes(&resp_deny);
    assert!(
        deny_codes.iter().any(|c| c == "E04010"),
        "expected E04010 when GolemFile is disallowed: {deny_codes:?} (full: {resp_deny:?})"
    );

    // Disallowed: empty allowed_effects
    let (rc_empty, resp_empty) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("lint".into())),
            ("files".into(), files_to_json(&files)),
            ("allowed_effects".into(), JsonValue::Array(Vec::new())),
        ]),
    );
    assert_eq!(rc_empty, 0);
    let empty_codes = diag_codes(&resp_empty);
    assert!(
        empty_codes.iter().any(|c| c == "E04010"),
        "expected E04010 when allowed_effects is empty: {empty_codes:?}"
    );

    unsafe { emet_engine_free(engine) };

    // Also verify engine-level default allowed_effects is inherited when omitted.
    let spec = HostModuleSpec {
        module_name: "golem_host".to_owned(),
        opaque_types: vec![HostOpaqueTypeSpec {
            name: "Inline".to_owned(),
            type_params: Vec::new(),
        }],
        functions: vec![HostFunctionSpec {
            name: "readFile".to_owned(),
            signature: "String -> <GolemFile> String".to_owned(),
            arity: 1,
            required_effect: Some("GolemFile".to_owned()),
            callback: std::sync::Arc::new(|_, _| Ok(emet::eval::Value::String("ok".to_owned()))),
        }],
        effects: vec![HostEffectSpec {
            name: "GolemFile".to_owned(),
            ops: vec![HostEffectOpSpec {
                op: "exists".to_owned(),
                args: vec!["String".to_owned()],
                ret: "Bool".to_owned(),
            }],
        }],
    };
    let cfg = EvalConfig {
        allowed_effects: Some(BTreeSet::from(["Other".to_owned()])),
        ..EvalConfig::default()
    };
    let rust_engine = EmbedEngine::new()
        .with_eval_config(cfg)
        .with_host_module(spec);
    let mut direct_files = BTreeMap::new();
    direct_files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"user\"\nversion = \"0.1.0\"\nentry = \"src/main.emet\"\n".to_owned(),
    );
    direct_files.insert(
        "src/main.emet".to_owned(),
        "import golem_host::*\n\npub f :: String -> <GolemFile> String\nf p = readFile p\n"
            .to_owned(),
    );
    let bag = emet::lint::lint_project_with_provider_and_host_options(
        std::path::Path::new(""),
        &emet::embed::MemorySourceProvider::from_files(direct_files).expect("mem"),
        rust_engine.host_modules(),
        rust_engine.eval_config().closure_only,
        rust_engine.eval_config().allowed_effects.as_ref(),
    );
    assert!(
        bag.resolve().iter().any(|d| d.code().as_str() == "E04010"),
        "expected E04010 from engine allowed_effects, got: {:?}",
        bag.resolve()
    );
}

#[test]
fn adr0122_i5_topological_fallback_preserves_host_modules() {
    let engine = new_golem_engine();
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"user\"\nversion = \"0.1.0\"\nentry = \"src/main.emet\"\n".to_owned(),
    );
    files.insert(
        "src/main.emet".to_owned(),
        "import golem_host::*\nimport missing_mod\n\npub f :: String -> <GolemFile> Inline\nf p = mkInline (readFile p)\n".to_owned(),
    );
    let (rc, resp) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("lint".into())),
            ("files".into(), files_to_json(&files)),
        ]),
    );
    assert_eq!(rc, 0, "lint failed: {resp:?}");
    let diags = resp
        .get("result")
        .and_then(JsonValue::as_array)
        .map(|a| a.to_vec())
        .unwrap_or_default();
    assert!(
        diags.iter().any(|d| {
            d.get("code").and_then(JsonValue::as_str) == Some("E03006")
                && d.get("message")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|m| m.contains("missing_mod"))
        }),
        "expected E03006 for missing_mod, got: {diags:?}"
    );
    for forbidden in ["E01009", "E01014"] {
        assert!(
            !diags
                .iter()
                .any(|d| d.get("code").and_then(JsonValue::as_str) == Some(forbidden)),
            "unexpected {forbidden} in fallback lint diagnostics: {diags:?}"
        );
    }
    let host_errors: Vec<&JsonValue> = diags
        .iter()
        .filter(|d| {
            let code = d.get("code").and_then(JsonValue::as_str).unwrap_or("");
            let msg = d.get("message").and_then(JsonValue::as_str).unwrap_or("");
            matches!(code, "E02102" | "E04002" | "E07101")
                && (msg.contains("golem_host")
                    || msg.contains("GolemFile")
                    || msg.contains("mkInline")
                    || msg.contains("readFile")
                    || msg.contains("Inline"))
        })
        .collect();
    assert!(
        host_errors.is_empty(),
        "unexpected host-related diagnostics during topological fallback: {host_errors:?} (all: {diags:?})"
    );
    unsafe { emet_engine_free(engine) };
}

#[test]
fn type_definition_preserves_type_aliases_with_host_modules() {
    let engine = new_golem_engine();
    let mut files = BTreeMap::new();
    files.insert(
        "emet.toml".to_owned(),
        "[package]\nname = \"user\"\nversion = \"0.1.0\"\nentry = \"src/prices.emet\"\n\n[dependencies]\ngolem = { path = \"deps/golem\" }\n".to_owned(),
    );
    files.insert(
        "deps/golem/emet.toml".to_owned(),
        "[package]\nname = \"golem\"\nversion = \"0.1.0\"\nentry = \"src/prelude.emet\"\n"
            .to_owned(),
    );
    files.insert(
        "deps/golem/src/prelude.emet".to_owned(),
        "import golem_host::*\n\npub makeText :: String -> Inline\nmakeText s = mkInline s\n"
            .to_owned(),
    );
    files.insert(
        "src/cost.emet".to_owned(),
        "pub type Price = Nat\npub type Count = Nat\n".to_owned(),
    );
    files.insert(
        "src/prices.emet".to_owned(),
        "import golem_host::*\nimport package::cost\n\npub total :: Price -> Count -> Price\ntotal p c = p * c\n\npub renderTotal :: String -> Inline\nrenderTotal s = mkInline s\n".to_owned(),
    );
    files.insert(
        "src/caller.emet".to_owned(),
        "import package::prices\n\npub sample :: Nat\nsample = total 10 2\n".to_owned(),
    );
    let files_val = files_to_json(&files);

    // 1. Inside `src/prices.emet`, type_definition on `total` (line 3, char 4) returns [Price, Count].
    let (rc, resp) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("type_definition".into())),
            ("file".into(), JsonValue::String("src/prices.emet".into())),
            ("files".into(), files_val.clone()),
            ("line".into(), JsonValue::Number("3".into())),
            ("character".into(), JsonValue::Number("4".into())),
        ]),
    );
    assert_eq!(rc, 0, "type_definition on total failed: {resp:?}");
    let locs = resp
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("result array");
    let summary: Vec<(&str, Option<u64>)> = locs
        .iter()
        .map(|l| {
            let file = l.get("file").and_then(JsonValue::as_str).unwrap_or("");
            let line = l
                .get("range")
                .and_then(|r| r.get("start"))
                .and_then(|p| p.get("line"))
                .and_then(JsonValue::as_u64);
            (file, line)
        })
        .collect();
    assert_eq!(
        summary,
        vec![("src/cost.emet", Some(0)), ("src/cost.emet", Some(1))],
        "expected [Price@0, Count@1] in src/cost.emet, got: {resp:?}"
    );

    // 2. From `src/caller.emet` (which does NOT import `src/cost.emet`), type_definition on `total` (line 3, char 9) also returns [Price, Count].
    let (rc2, resp2) = query_ide(
        engine,
        &JsonValue::Object(vec![
            ("kind".into(), JsonValue::String("type_definition".into())),
            ("file".into(), JsonValue::String("src/caller.emet".into())),
            ("files".into(), files_val),
            ("line".into(), JsonValue::Number("3".into())),
            ("character".into(), JsonValue::Number("9".into())),
        ]),
    );
    assert_eq!(rc2, 0, "type_definition from caller failed: {resp2:?}");
    let locs2 = resp2
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("result array");
    let summary2: Vec<(&str, Option<u64>)> = locs2
        .iter()
        .map(|l| {
            let file = l.get("file").and_then(JsonValue::as_str).unwrap_or("");
            let line = l
                .get("range")
                .and_then(|r| r.get("start"))
                .and_then(|p| p.get("line"))
                .and_then(JsonValue::as_u64);
            (file, line)
        })
        .collect();
    assert_eq!(
        summary2,
        vec![("src/cost.emet", Some(0)), ("src/cost.emet", Some(1))],
        "expected [Price@0, Count@1] from caller, got: {resp2:?}"
    );

    unsafe { emet_engine_free(engine) };
}
