//! ADR 0080: inlay type hints for local binders.

use std::collections::BTreeMap;

use emet::cbor::{encode_cbor, parse_cbor};
use emet::embed::{IdeInlayHint, hover_at, inlay_hints_at};
use emet::ffi::{
    EmetBytes, EmetEngine, emet_buffer_free, emet_engine_free, emet_engine_new, emet_ide_query_cbor,
};
use emet::json::JsonValue;
use emet::lsp::LspServer;

const FILE: &str = "src/main.emet";

fn files_of(src: &str) -> BTreeMap<String, String> {
    BTreeMap::from([(FILE.to_owned(), src.to_owned())])
}

fn all_hints(src: &str) -> Vec<IdeInlayHint> {
    inlay_hints_at(&files_of(src), FILE, 0, 0, 100_000, 0)
}

/// Zero-based line and UTF-16 column of the end of the first occurrence of `needle`.
fn end_of(src: &str, needle: &str) -> (usize, usize) {
    let at = src.find(needle).expect("needle in source") + needle.len();
    let before = &src[..at];
    let line = before.matches('\n').count();
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let col = before[line_start..].encode_utf16().count();
    (line, col)
}

fn positions(hints: &[IdeInlayHint]) -> Vec<(usize, usize)> {
    hints
        .iter()
        .map(|h| (h.position.line, h.position.character))
        .collect()
}

fn hint_at(hints: &[IdeInlayHint], pos: (usize, usize)) -> &IdeInlayHint {
    hints
        .iter()
        .find(|h| (h.position.line, h.position.character) == pos)
        .unwrap_or_else(|| panic!("no hint at {pos:?}; hints: {hints:?}"))
}

/// The type the hover shows for the binder whose name ends at `pos`.
fn hover_type(src: &str, pos: (usize, usize)) -> String {
    let hover = hover_at(&files_of(src), FILE, pos.0, pos.1 - 1).expect("hover on binder");
    let first = hover.contents.split("\n\n").next().expect("hover line");
    let inner = first.trim_matches('`');
    let (_, ty) = inner.split_once(" :: ").expect("`name :: type` hover");
    ty.to_owned()
}

/// The label before truncation, without the `:: ` prefix.
fn full_type(hint: &IdeInlayHint) -> String {
    let full = hint.tooltip.as_deref().unwrap_or(&hint.label);
    full.strip_prefix(":: ")
        .expect("label starts with `:: `")
        .to_owned()
}

fn assert_matches_hover(src: &str, hints: &[IdeInlayHint], pos: (usize, usize)) {
    let hint = hint_at(hints, pos);
    assert_eq!(full_type(hint), hover_type(src, pos), "hint at {pos:?}");
}

const WHERE_SRC: &str = "\
pairs :: String -> List String
pairs text = cells text
  where {
    cells line = String.split \"\\t\" line
  }
";

#[test]
fn adr0080_i3_document_with_only_argumentless_top_level_declarations_has_no_hints() {
    let src = "\
answer :: Int
answer = 42

greeting :: String
greeting = \"hi\"
";
    assert_eq!(all_hints(src), Vec::new());
}

#[test]
fn adr0080_i2_top_level_equation_parameters_get_no_hints() {
    let hints = all_hints(WHERE_SRC);
    assert!(
        !positions(&hints).contains(&end_of(WHERE_SRC, "pairs text")),
        "{hints:?}"
    );
}

#[test]
fn adr0080_i2_instance_method_parameters_get_no_hints() {
    let src = "\
class Sized a where {
  size :: a -> Int
}

data Box = Box Int

instance Sized Box where {
  size b = 1
}
";
    assert_eq!(all_hints(src), Vec::new());
}

#[test]
fn adr0080_i1_i3_where_binding_name_and_its_parameter_get_hover_types() {
    let hints = all_hints(WHERE_SRC);
    let cells = end_of(WHERE_SRC, "    cells");
    let line = end_of(WHERE_SRC, "cells line");
    assert_eq!(positions(&hints), vec![cells, line]);
    assert_matches_hover(WHERE_SRC, &hints, cells);
    assert_matches_hover(WHERE_SRC, &hints, line);
    assert_eq!(hint_at(&hints, line).label, ":: String");
}

#[test]
fn adr0080_i2_where_binding_with_signature_gets_no_hints() {
    let src = "\
pairs :: String -> List String
pairs text = cells text
  where {
    cells :: String -> List String
    cells line = String.split \"\\t\" line
  }
";
    assert_eq!(all_hints(src), Vec::new());
}

#[test]
fn adr0080_i3_where_function_with_two_equations_gets_one_name_hint() {
    let src = "\
f :: Int -> Int
f n = g n
  where {
    g 0 = 1
    g k = k
  }
";
    let hints = all_hints(src);
    let first_name = end_of(src, "    g");
    let second_name = end_of(src, "1\n    g");
    let ps = positions(&hints);
    assert!(ps.contains(&first_name), "{hints:?}");
    assert!(!ps.contains(&second_name), "{hints:?}");
    assert!(ps.contains(&end_of(src, "g k")), "{hints:?}");
    assert_eq!(ps.len(), 2, "{hints:?}");
}

#[test]
fn adr0080_i1_case_alternative_pattern_variable_gets_hover_type() {
    let src = "\
headOr :: List Int -> Int
headOr xs = case xs of {
  (y : _) -> y
  _ -> 0
}
";
    let hints = all_hints(src);
    let y = end_of(src, "(y");
    assert_eq!(positions(&hints), vec![y]);
    assert_matches_hover(src, &hints, y);
    assert_eq!(hint_at(&hints, y).label, ":: Int");
}

#[test]
fn adr0080_i1_handler_pattern_variable_gets_hover_type() {
    let src = "\
effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

pureResult :: Int
pureResult = handle (perform get ()) with {
  return x -> x
  get () -> resume 0
}
";
    let hints = all_hints(src);
    let x = end_of(src, "return x");
    assert_eq!(positions(&hints), vec![x]);
    assert_matches_hover(src, &hints, x);
}

/// The lambda parameters that Emet ADR 0079 added get hints like the other pattern
/// variables.
#[test]
fn adr0080_i1_lambda_parameter_gets_hover_type() {
    let src = "\
incAll :: List Int -> List Int
incAll xs = map (\\n -> n + 1) xs
";
    let hints = all_hints(src);
    let n = end_of(src, "\\n");
    assert_eq!(positions(&hints), vec![n]);
    assert_matches_hover(src, &hints, n);
    assert_eq!(hint_at(&hints, n).label, ":: Int");
}

#[test]
fn adr0080_i2_type_and_refinement_variables_get_no_hints() {
    let src = "\
ident :: a -> a
ident v = v

requirePos :: {n :: Int | n > 0} -> Int
requirePos m = m
";
    assert_eq!(all_hints(src), Vec::new());
}

const RANGE_SRC: &str = "\
headOr :: List Int -> Int
headOr xs = case xs of {
  (y : _) -> y
  _ -> 0
}
";

fn hints_in(start: (usize, usize), end: (usize, usize)) -> Vec<IdeInlayHint> {
    inlay_hints_at(&files_of(RANGE_SRC), FILE, start.0, start.1, end.0, end.1)
}

#[test]
fn adr0080_i3_range_starting_exactly_at_the_hint_includes_it() {
    let y = end_of(RANGE_SRC, "(y");
    assert_eq!(positions(&hints_in(y, (100, 0))), vec![y]);
}

#[test]
fn adr0080_i3_range_starting_one_character_after_the_hint_excludes_it() {
    let y = end_of(RANGE_SRC, "(y");
    assert_eq!(hints_in((y.0, y.1 + 1), (100, 0)), Vec::new());
}

#[test]
fn adr0080_i3_range_ending_exactly_at_the_hint_includes_it() {
    let y = end_of(RANGE_SRC, "(y");
    assert_eq!(positions(&hints_in((0, 0), y)), vec![y]);
}

#[test]
fn adr0080_i3_range_ending_one_character_before_the_hint_excludes_it() {
    let y = end_of(RANGE_SRC, "(y");
    assert_eq!(hints_in((0, 0), (y.0, y.1 - 1)), Vec::new());
}

#[test]
fn adr0080_i4_inlay_hints_at_returns_nothing_for_a_document_with_a_syntax_error() {
    let broken = "\
headOr :: List Int -> Int
headOr xs = case xs of {
  (y : _) -> y +
  _ -> 0
}
";
    assert_eq!(all_hints(broken), Vec::new());
}

/// A data type whose name has `len` characters, so that `:: Name` has `len + 3`.
fn long_type_src(len: usize) -> (String, String) {
    let name = format!("L{}", "o".repeat(len - 1));
    let src = format!(
        "\
data {name} = Mk Int

f :: Int -> Int
f n = n
  where {{
    boxed = Mk n
  }}
"
    );
    (src, name)
}

#[test]
fn adr0080_i5_label_of_exactly_forty_characters_is_kept_without_tooltip() {
    let (src, name) = long_type_src(37);
    let hints = all_hints(&src);
    let hint = hint_at(&hints, end_of(&src, "    boxed"));
    assert_eq!(hint.label, format!(":: {name}"));
    assert_eq!(hint.label.chars().count(), 40);
    assert_eq!(hint.tooltip, None);
    assert_matches_hover(&src, &hints, end_of(&src, "    boxed"));
}

#[test]
fn adr0080_i5_label_of_forty_one_characters_is_cut_with_full_tooltip() {
    let (src, name) = long_type_src(38);
    let hints = all_hints(&src);
    let hint = hint_at(&hints, end_of(&src, "    boxed"));
    let full = format!(":: {name}");
    let cut: String = full.chars().take(40).collect();
    assert_eq!(hint.label, format!("{cut}…"));
    assert_eq!(hint.label.chars().count(), 41);
    assert_eq!(hint.tooltip.as_deref(), Some(full.as_str()));
    assert_matches_hover(&src, &hints, end_of(&src, "    boxed"));
}

#[test]
fn adr0080_i3_positions_count_utf16_units_after_non_ascii_text() {
    // Emet identifiers are ASCII (specifications: 識別子), so the non-ASCII text
    // precedes the binder on the same line.
    let src = "\
tag :: (String, Int) -> Int
tag p = case p of {
  (\"🎉日本\", m) -> m
  _ -> 0
}
";
    let hints = all_hints(src);
    let m = end_of(src, ", m");
    // Two spaces, `(`, `"`, 🎉 (two units), 日, 本, `"`, `,`, a space, then `m`.
    assert_eq!(m, (2, 12));
    assert_eq!(positions(&hints), vec![m]);
    assert_matches_hover(src, &hints, m);
}

// ---------------------------------------------------------------------------
// Language server
// ---------------------------------------------------------------------------

fn rpc(id: Option<i64>, method: &str, params: JsonValue) -> JsonValue {
    let mut fields = vec![("jsonrpc".into(), JsonValue::String("2.0".into()))];
    if let Some(id) = id {
        fields.push(("id".into(), JsonValue::Number(id.to_string())));
    }
    fields.push(("method".into(), JsonValue::String(method.to_owned())));
    fields.push(("params".into(), params));
    JsonValue::Object(fields)
}

fn pos_json(line: usize, ch: usize) -> JsonValue {
    JsonValue::Object(vec![
        ("line".into(), JsonValue::Number(line.to_string())),
        ("character".into(), JsonValue::Number(ch.to_string())),
    ])
}

fn did_open(uri: &str, text: &str) -> JsonValue {
    rpc(
        None,
        "textDocument/didOpen",
        JsonValue::Object(vec![(
            "textDocument".into(),
            JsonValue::Object(vec![
                ("uri".into(), JsonValue::String(uri.to_owned())),
                ("languageId".into(), JsonValue::String("emet".into())),
                ("version".into(), JsonValue::Number("1".into())),
                ("text".into(), JsonValue::String(text.to_owned())),
            ]),
        )]),
    )
}

fn did_change_full(uri: &str, version: i64, text: &str) -> JsonValue {
    rpc(
        None,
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

fn inlay_request(lsp: &mut LspServer, uri: &str) -> Vec<JsonValue> {
    let out = lsp.handle_message(&rpc(
        Some(7),
        "textDocument/inlayHint",
        JsonValue::Object(vec![
            (
                "textDocument".into(),
                JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))]),
            ),
            (
                "range".into(),
                JsonValue::Object(vec![
                    ("start".into(), pos_json(0, 0)),
                    ("end".into(), pos_json(100_000, 0)),
                ]),
            ),
        ]),
    ));
    let resp = out
        .iter()
        .find(|m| m.get("id").is_some())
        .expect("inlayHint response");
    resp.get("result")
        .and_then(JsonValue::as_array)
        .expect("inlayHint result array")
        .to_vec()
}

fn as_usize(v: Option<&JsonValue>) -> usize {
    v.and_then(JsonValue::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .expect("number")
}

#[test]
fn adr0080_i4_language_server_advertises_inlay_hints_and_returns_none_after_syntax_error() {
    let mut lsp = LspServer::new();
    let init = lsp.handle_message(&rpc(Some(1), "initialize", JsonValue::Object(vec![])));
    let caps = init[0]
        .get("result")
        .and_then(|r| r.get("capabilities"))
        .expect("capabilities");
    assert_eq!(caps.get("inlayHintProvider"), Some(&JsonValue::Bool(true)));

    let uri = "file:///adr0080_i4.emet";
    lsp.handle_message(&did_open(uri, RANGE_SRC));
    let before = inlay_request(&mut lsp, uri);
    assert_eq!(before.len(), 1, "{before:?}");
    let hint = &before[0];
    assert_eq!(
        hint.get("label").and_then(JsonValue::as_str),
        Some(":: Int")
    );
    assert_eq!(as_usize(hint.get("kind")), 1);
    assert_eq!(hint.get("paddingLeft"), Some(&JsonValue::Bool(true)));
    assert_eq!(hint.get("tooltip"), None);

    let broken = RANGE_SRC.replace("-> y", "-> y +");
    lsp.handle_message(&did_change_full(uri, 2, &broken));
    assert_eq!(inlay_request(&mut lsp, uri), Vec::<JsonValue>::new());

    lsp.handle_message(&did_change_full(uri, 3, RANGE_SRC));
    assert_eq!(inlay_request(&mut lsp, uri).len(), 1);
}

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
fn adr0080_i6_language_server_and_ide_query_return_the_same_hints() {
    let (long_src, _) = long_type_src(38);
    let src = format!("{WHERE_SRC}\n{RANGE_SRC}\n{long_src}");

    let mut lsp = LspServer::new();
    let uri = "file:///adr0080_i6.emet";
    lsp.handle_message(&did_open(uri, &src));
    let from_lsp: Vec<(usize, usize, String, Option<String>)> = inlay_request(&mut lsp, uri)
        .iter()
        .map(|h| {
            let p = h.get("position").expect("position");
            (
                as_usize(p.get("line")),
                as_usize(p.get("character")),
                h.get("label")
                    .and_then(JsonValue::as_str)
                    .expect("label")
                    .to_owned(),
                h.get("tooltip")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned),
            )
        })
        .collect();
    assert_eq!(from_lsp.len(), 4, "{from_lsp:?}");

    let engine = emet_engine_new();
    let req = JsonValue::Object(vec![
        ("kind".into(), JsonValue::String("inlay_hints".into())),
        (
            "files".into(),
            JsonValue::Object(vec![(FILE.into(), JsonValue::String(src.clone()))]),
        ),
        ("file".into(), JsonValue::String(FILE.into())),
        ("line".into(), JsonValue::Number("0".into())),
        ("character".into(), JsonValue::Number("0".into())),
        ("end_line".into(), JsonValue::Number("100000".into())),
        ("end_character".into(), JsonValue::Number("0".into())),
    ]);
    let (rc, resp) = ide_query_cbor(engine, &req);
    unsafe { emet_engine_free(engine) };
    assert_eq!(rc, 0, "{resp:?}");
    let from_ffi: Vec<(usize, usize, String, Option<String>)> = resp
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("result array")
        .iter()
        .map(|h| {
            (
                as_usize(h.get("line")),
                as_usize(h.get("character")),
                h.get("label")
                    .and_then(JsonValue::as_str)
                    .expect("label")
                    .to_owned(),
                h.get("tooltip")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned),
            )
        })
        .collect();
    assert_eq!(from_lsp, from_ffi);
}
