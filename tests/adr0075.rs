//! Emet ADR 0075: the language server uses the declarations after a syntax error for
//! symbols and name resolution.
//!
//! The tests open documents in a language server and compare its answers with the
//! declarations of the whole syntax tree. They need a parser backend (`LIBPEGHS` or
//! `PEG_HS`), as the other tests of the parser do. The recordings under
//! `tests/fixtures/adr0075/` were taken from the language server before ADR 0075.

use std::cell::Cell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

use emet::cst::cst_to_recovered_module;
use emet::diagnostic::DiagnosticBag;
use emet::json::{JsonValue, render_json};
use emet::lsp::{LspServer, ParsedPrefix, parsed_prefix};
use emet::parser_backend::{HostParser, load_libpeghs, parse_source, set_parser_callback};
use emet::peg_json::{CstElementType, CstNode, LoadedPegGrammar, PegParseOutput};
use emet::reparse::{ElementTable, full_parse};
use emet::syntax::{Decl, Module};

const URI: &str = "file:///adr0075/input.emet";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

// ---------------------------------------------------------------------------
// Parses
// ---------------------------------------------------------------------------

fn backend(source: &str) -> Result<PegParseOutput, DiagnosticBag> {
    parse_source(source)
}

fn table_of(text: &str) -> ElementTable {
    full_parse(text, &backend).expect("a parser backend (LIBPEGHS or PEG_HS)")
}

fn prefix_of(text: &str) -> ParsedPrefix {
    parsed_prefix(URI, &mut table_of(text))
}

fn has_error(n: &CstNode) -> bool {
    let mut stack = vec![n];
    while let Some(m) = stack.pop() {
        if m.node_type == CstElementType::Error {
            return true;
        }
        stack.extend(m.children.iter());
    }
    false
}

/// The `TopDecl` nodes of the whole tree that contain no error node, in order.
fn error_free_top_decls(root: &CstNode) -> Vec<&CstNode> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind.strip_suffix("_N").unwrap_or(&n.kind) == "TopDecl" {
            if !has_error(n) {
                out.push(n);
            }
        } else {
            stack.extend(n.children.iter().rev());
        }
    }
    out
}

fn decl_name(d: &Decl) -> Option<String> {
    match d {
        Decl::TypeSig { name, .. } => Some(name.clone()),
        Decl::FunEq(eq) => Some(eq.name.clone()),
        _ => None,
    }
}

fn function_names(module: &Module) -> Vec<String> {
    let mut names: Vec<String> = module
        .decls
        .iter()
        .filter_map(|d| decl_name(&d.node))
        .collect();
    names.dedup();
    names
}

// ---------------------------------------------------------------------------
// Language server messages
// ---------------------------------------------------------------------------

fn message(id: Option<u64>, method: &str, params: JsonValue) -> JsonValue {
    let mut fields = vec![("jsonrpc".into(), JsonValue::String("2.0".into()))];
    if let Some(id) = id {
        fields.push(("id".into(), JsonValue::Number(id.to_string())));
    }
    fields.push(("method".into(), JsonValue::String(method.to_owned())));
    fields.push(("params".into(), params));
    JsonValue::Object(fields)
}

fn text_document(uri: &str) -> (String, JsonValue) {
    (
        "textDocument".into(),
        JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))]),
    )
}

fn did_open(uri: &str, text: &str) -> JsonValue {
    message(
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

fn at(uri: &str, method: &str, line: usize, character: usize) -> JsonValue {
    message(
        Some(1),
        method,
        JsonValue::Object(vec![
            text_document(uri),
            (
                "position".into(),
                JsonValue::Object(vec![
                    ("line".into(), JsonValue::Number(line.to_string())),
                    ("character".into(), JsonValue::Number(character.to_string())),
                ]),
            ),
        ]),
    )
}

fn whole(uri: &str, method: &str) -> JsonValue {
    message(Some(1), method, JsonValue::Object(vec![text_document(uri)]))
}

fn render(out: &[JsonValue]) -> String {
    out.iter().map(render_json).collect::<Vec<_>>().join("\n")
}

/// Opens `text` in a new server and returns it with the published diagnostics.
fn open(text: &str) -> (LspServer, String) {
    let mut server = LspServer::new();
    let published = render(&server.handle_message(&did_open(URI, text)));
    (server, published)
}

fn result_of(server: &mut LspServer, request: &JsonValue) -> JsonValue {
    server
        .handle_message(request)
        .into_iter()
        .next()
        .and_then(|r| r.get("result").cloned())
        .unwrap_or(JsonValue::Null)
}

fn symbol_names(server: &mut LspServer) -> Vec<String> {
    let result = result_of(server, &whole(URI, "textDocument/documentSymbol"));
    result
        .as_array()
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s.get("name").and_then(JsonValue::as_str))
        .map(str::to_owned)
        .collect()
}

fn completion_labels(result: &JsonValue) -> Vec<String> {
    let items = result
        .as_array()
        .or_else(|| result.get("items").and_then(JsonValue::as_array))
        .unwrap_or_default();
    items
        .iter()
        .filter_map(|i| i.get("label").and_then(JsonValue::as_str))
        .map(str::to_owned)
        .collect()
}

/// The zero-based line and UTF-16 column of the byte offset `offset` of ASCII `text`.
fn position(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset];
    let line = before.matches('\n').count();
    let column = before.rfind('\n').map_or(offset, |i| offset - i - 1);
    (line, column)
}

fn recording(name: &str) -> String {
    let path = repo_root().join("tests/fixtures/adr0075").join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .trim_end()
        .to_owned()
}

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

/// One function without a syntax error.
const ONE_FUNCTION: &str = "inc :: Int -> Int\ninc x = x + 1\n";

/// A syntax error in the first declaration, and two functions after it.
const BROKEN_FIRST: &str = "broken x = let\n\nfirst :: Int -> Int\nfirst x = x\n\nsecond :: Int -> Int\nsecond y = first y\n";

/// Two functions, and a syntax error in the last declaration.
const BROKEN_LAST: &str = "first :: Int -> Int\nfirst x = x\n\nsecond :: Int -> Int\nsecond y = first y\n\nbroken x = let\n";

/// A syntax error, a function that uses a later one, and the later one.
const HOVER_LATER: &str = "broken x = let\n\nuser :: Int -> Int\nuser x = helper x\n\nhelper :: Int -> Int\nhelper x = x\n";

/// A syntax error, then a function with a type error.
const TYPE_ERROR_AFTER: &str = "broken x = let\n\nbad :: Int\nbad = True\n";

/// A function with a type error before a syntax error, and one with a type error after it.
const TYPE_ERRORS_AROUND: &str =
    "early :: Int\nearly = True\n\nbroken x = let\n\nlate :: Int\nlate = True\n";

// ---------------------------------------------------------------------------
// I1
// ---------------------------------------------------------------------------

/// ADR 0075 I1: an empty document recovers no declaration and has no symbol.
#[test]
fn adr0075_i1_empty_document_has_no_symbols() {
    let prefix = prefix_of("");
    assert_eq!(prefix.recovered, Module::default());
    assert_eq!(prefix.recovered, prefix.module);
    let (mut server, _) = open("");
    assert_eq!(symbol_names(&mut server), Vec::<String>::new());
}

/// The answers to the requests that ADR 0075 changes, for `ONE_FUNCTION`.
fn one_function_answers() -> String {
    let (mut server, published) = open(ONE_FUNCTION);
    let use_of_x = ONE_FUNCTION.rfind("x + 1").expect("x + 1");
    let (line, column) = position(ONE_FUNCTION, use_of_x);
    let (end_line, end_column) = position(ONE_FUNCTION, use_of_x + 4);
    [
        published,
        render_json(&result_of(
            &mut server,
            &whole(URI, "textDocument/documentSymbol"),
        )),
        render_json(&result_of(
            &mut server,
            &whole(URI, "textDocument/semanticTokens/full"),
        )),
        render_json(&result_of(
            &mut server,
            &at(URI, "textDocument/hover", line, column),
        )),
        render_json(&result_of(
            &mut server,
            &at(URI, "textDocument/completion", end_line, end_column),
        )),
    ]
    .join("\n")
}

/// ADR 0075 I1: for a function without a syntax error, `recovered` is `module`, and the
/// diagnostics, symbols, semantic tokens, hover and completion are those recorded before
/// ADR 0075.
#[test]
fn adr0075_i1_error_free_function_answers_as_before() {
    let prefix = prefix_of(ONE_FUNCTION);
    assert_eq!(prefix.recovered, prefix.module);
    assert_eq!(one_function_answers(), recording("i1_one_function.txt"));
}

// ---------------------------------------------------------------------------
// I2, I3
// ---------------------------------------------------------------------------

/// ADR 0075 I2: the declarations of `recovered` are those of the error-free `TopDecl`
/// nodes of the whole tree, one for one and in order.
fn assert_recovered_matches_tree(text: &str) {
    let table = table_of(text);
    let prefix = parsed_prefix(URI, &mut table.clone());
    let tops = error_free_top_decls(table.cst());
    assert_eq!(
        prefix.recovered.decls.len(),
        tops.len(),
        "{text:?}: declarations of `recovered` and error-free `TopDecl`s"
    );
    for (decl, top) in prefix.recovered.decls.iter().zip(&tops) {
        assert!(
            top.range.start.offset <= decl.span.start && decl.span.end <= top.range.end.offset,
            "{text:?}: {:?} lies outside the `TopDecl` at {}..{}",
            decl.span,
            top.range.start.offset,
            top.range.end.offset
        );
        assert_eq!(
            &text[decl.span.start..decl.span.end],
            text[top.range.start.offset..top.range.end.offset].trim(),
            "{text:?}: text of the declaration"
        );
    }
}

/// ADR 0075 I2, I3: with a syntax error in the first declaration, the symbols are the two
/// functions after it.
#[test]
fn adr0075_i2_i3_symbols_after_syntax_error() {
    assert_recovered_matches_tree(BROKEN_FIRST);
    let prefix = prefix_of(BROKEN_FIRST);
    assert!(prefix.syntax_errors.has_errors(false));
    assert_eq!(function_names(&prefix.recovered), ["first", "second"]);
    let (mut server, _) = open(BROKEN_FIRST);
    assert_eq!(symbol_names(&mut server), ["first", "second"]);
}

/// ADR 0075 I2, I3: with a syntax error in the last declaration, the symbols are all the
/// functions before it.
#[test]
fn adr0075_i2_i3_symbols_before_syntax_error_in_last_declaration() {
    assert_recovered_matches_tree(BROKEN_LAST);
    let prefix = prefix_of(BROKEN_LAST);
    assert!(prefix.syntax_errors.has_errors(false));
    assert_eq!(function_names(&prefix.recovered), ["first", "second"]);
    let (mut server, _) = open(BROKEN_LAST);
    assert_eq!(symbol_names(&mut server), ["first", "second"]);
}

/// ADR 0075 I2: hover on a name that refers to a function after the declaration with the
/// syntax error shows the type declaration of that function.
#[test]
fn adr0075_i2_hover_resolves_function_after_syntax_error() {
    assert_recovered_matches_tree(HOVER_LATER);
    let (mut server, _) = open(HOVER_LATER);
    let use_of_helper = HOVER_LATER.find("helper x\n").expect("helper x");
    let (line, column) = position(HOVER_LATER, use_of_helper + 2);
    let hover = render_json(&result_of(
        &mut server,
        &at(URI, "textDocument/hover", line, column),
    ));
    assert!(
        hover.contains("helper :: Int -> Int"),
        "hover on `helper`: {hover}"
    );
    let definition = result_of(
        &mut server,
        &at(URI, "textDocument/definition", line, column),
    );
    let declared = HOVER_LATER.find("helper :: Int").expect("helper ::");
    let (decl_line, _) = position(HOVER_LATER, declared);
    let target_line = definition
        .as_array()
        .and_then(|a| a.first())
        .unwrap_or(&definition)
        .get("range")
        .and_then(|r| r.get("start"))
        .and_then(|s| s.get("line"))
        .map(render_json);
    assert!(
        target_line == Some(decl_line.to_string())
            || target_line == Some((decl_line + 1).to_string()),
        "definition of `helper`: {}",
        render_json(&definition)
    );
}

/// The parse of `text` with the root of the tree turned into an error node, as a parse
/// that recovers from nothing gives it.
fn whole_failure(text: &str) -> ElementTable {
    let failing = |s: &str| {
        let mut out = backend(s)?;
        out.cst.node_type = CstElementType::Error;
        Ok(out)
    };
    full_parse(text, &failing).expect("a parser backend (LIBPEGHS or PEG_HS)")
}

/// ADR 0075 I2, I3: a document whose root is an error node recovers no declaration and
/// has no symbol.
#[test]
fn adr0075_i2_i3_whole_failure_has_no_symbols() {
    let text = "first :: Int -> Int\nfirst x = x\n}\nsecond :: Int -> Int\nsecond y = y\n";
    // A root that is an error node, with the syntax errors of a broken declaration.
    let table = whole_failure(text);
    let errors = backend("f x = let\n").expect("parse").errors;
    assert!(!errors.is_empty());
    let mut bag = DiagnosticBag::new();
    let recovered = cst_to_recovered_module(URI, text, table.cst(), &errors, &mut bag);
    assert_eq!(recovered, Module::default());

    // With the grammar of this build, the symbols are the names of `recovered`, and none
    // when the root of the tree is an error node.
    let native = table_of(text);
    let prefix = parsed_prefix(URI, &mut native.clone());
    let (mut server, _) = open(text);
    let names = symbol_names(&mut server);
    assert_eq!(names, function_names(&prefix.recovered));
    if native.cst().node_type == CstElementType::Error {
        assert_eq!(names, Vec::<String>::new());
    }
}

// ---------------------------------------------------------------------------
// I4: counting parser
// ---------------------------------------------------------------------------

thread_local! {
    static CALLS: Cell<usize> = const { Cell::new(0) };
}

fn grammar() -> &'static LoadedPegGrammar {
    static GRAMMAR: OnceLock<LoadedPegGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| load_libpeghs(None).expect("libpeghs (set LIBPEGHS)"))
}

unsafe extern "C" fn counting_parse(
    _user: *mut c_void,
    source: *const u8,
    source_len: usize,
    out_cbor: *mut *mut u8,
    out_len: *mut usize,
) -> i32 {
    CALLS.with(|c| c.set(c.get() + 1));
    let input = unsafe { std::slice::from_raw_parts(source, source_len) };
    match grammar().parse_cbor_payload(input) {
        Ok(bytes) => {
            let boxed = bytes.into_boxed_slice();
            unsafe {
                *out_len = boxed.len();
                *out_cbor = Box::into_raw(boxed).cast::<u8>();
            }
            0
        }
        Err(_) => 7,
    }
}

unsafe extern "C" fn counting_free(_user: *mut c_void, ptr: *mut u8, len: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
}

fn install_counting_host() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let _ = grammar();
        set_parser_callback(HostParser::new(
            counting_parse,
            counting_free,
            std::ptr::null_mut(),
        ));
    });
}

/// ADR 0075 I4: completion in a document with a syntax error offers the functions after
/// the error and calls no parser.
#[test]
fn adr0075_i4_completion_after_syntax_error_does_not_parse() {
    install_counting_host();
    let bench = std::fs::read_to_string(repo_root().join("tests/fixtures/lsp_bench_202.emet"))
        .expect("lsp_bench_202.emet");
    let line = bench.find("fn050 x = fn049 x + 1").expect("fn050");
    let cursor = line + "fn050 x = fn049 x + ".len();
    let broken = format!("{}({}", &bench[..cursor], &bench[cursor..]);
    let mut server = LspServer::new();
    let _ = server.handle_message(&did_open(URI, &broken));

    let (l, c) = position(&broken, cursor);
    CALLS.with(|calls| calls.set(0));
    let result = result_of(&mut server, &at(URI, "textDocument/completion", l, c));
    let parses = CALLS.with(Cell::get);
    let labels = completion_labels(&result);
    assert_eq!(parses, 0, "parses for one completion");
    for later in ["fn051", "fn100"] {
        assert!(
            labels.iter().any(|l| l == later),
            "completion offers `{later}`"
        );
    }
}

// ---------------------------------------------------------------------------
// I5
// ---------------------------------------------------------------------------

/// ADR 0075 I5: the type errors of a document with a syntax error are those recorded
/// before ADR 0075; a type error after the syntax error is not reported.
#[test]
fn adr0075_i5_type_errors_after_syntax_error_as_before() {
    // The type mismatches (`E02101`) published: only the one before the syntax error.
    for (name, text, mismatches) in [
        ("i5_type_error_after.txt", TYPE_ERROR_AFTER, 0),
        ("i5_type_errors_around.txt", TYPE_ERRORS_AROUND, 1),
    ] {
        let (_, published) = open(text);
        assert_eq!(published, recording(name), "{name}");
        assert_eq!(
            published.matches("\"E02101\"").count(),
            mismatches,
            "{name}: type mismatches in {published}"
        );
    }
}
