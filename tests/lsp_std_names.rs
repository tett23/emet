//! The qualified names of the standard library in the language server: completion after
//! `Module.`, hover on `Module.name`, and the jump to a definition that has no file.
//!
//! Each question goes both to `emet lsp` (`LspServer`) and to the embedded query
//! `emet_ide_query_cbor`. They need a parser backend (`LIBPEGHS` or `PEG_HS`).

use std::collections::{BTreeMap, BTreeSet};

use emet::cbor::{encode_cbor, parse_cbor};
use emet::ffi::{
    EmetBytes, emet_buffer_free, emet_engine_free, emet_engine_new, emet_ide_query_cbor,
};
use emet::json::JsonValue;
use emet::lsp::LspServer;
use emet::stdlib::{all_module_names, module_exports};

const URI: &str = "file:///lsp_std_names/input.emet";

fn string(text: &str) -> JsonValue {
    JsonValue::String(text.to_owned())
}

fn object(fields: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn number(n: usize) -> JsonValue {
    JsonValue::Number(n.to_string())
}

/// The source without its `|`, and the line and the column of the `|`.
fn cursor(marked: &str) -> (String, usize, usize) {
    let at = marked.find('|').expect("a cursor");
    let before = &marked[..at];
    let line = before.matches('\n').count();
    let column = at - before.rfind('\n').map_or(0, |i| i + 1);
    (marked.replacen('|', "", 1), line, column)
}

/// The answer of `emet lsp` to `textDocument/<method>` at the `|`.
fn ask_server(method: &str, marked: &str) -> JsonValue {
    let (text, line, column) = cursor(marked);
    let mut server = LspServer::new();
    let _ = server.handle_message(&object(vec![
        ("jsonrpc", string("2.0")),
        ("method", string("textDocument/didOpen")),
        (
            "params",
            object(vec![(
                "textDocument",
                object(vec![
                    ("uri", string(URI)),
                    ("languageId", string("emet")),
                    ("version", number(1)),
                    ("text", string(&text)),
                ]),
            )]),
        ),
    ]));
    let replies = server.handle_message(&object(vec![
        ("jsonrpc", string("2.0")),
        ("id", number(2)),
        ("method", string(&format!("textDocument/{method}"))),
        (
            "params",
            object(vec![
                ("textDocument", object(vec![("uri", string(URI))])),
                (
                    "position",
                    object(vec![("line", number(line)), ("character", number(column))]),
                ),
            ]),
        ),
    ]));
    let reply = replies
        .iter()
        .find(|m| m.get("id").is_some())
        .expect("a reply");
    assert!(reply.get("error").is_none(), "{method}: {reply:?}");
    reply.get("result").cloned().unwrap_or(JsonValue::Null)
}

/// The answer of `emet_ide_query_cbor` to `kind` at the `|` of `src/main.emet`, in a package
/// that also has the modules `others`.
fn ask_embedded(kind: &str, marked: &str, others: &[(&str, &str)]) -> JsonValue {
    let (text, line, column) = cursor(marked);
    let manifest = "[package]\nname = \"p\"\nversion = \"0.1.0\"\nentry = \"src/main.emet\"\n";
    let mut files = vec![
        ("emet.toml", string(manifest)),
        ("src/main.emet", string(&text)),
    ];
    files.extend(others.iter().map(|(path, src)| (*path, string(src))));
    let request = encode_cbor(&object(vec![
        ("kind", string(kind)),
        ("file", string("src/main.emet")),
        ("files", object(files)),
        ("line", number(line)),
        ("character", number(column)),
    ]))
    .expect("encode the request");
    let engine = emet_engine_new();
    let mut out = EmetBytes::empty();
    let code =
        unsafe { emet_ide_query_cbor(engine, request.as_ptr(), request.len(), &raw mut out) };
    let answer = parse_cbor(unsafe { std::slice::from_raw_parts(out.ptr, out.len) })
        .expect("decode the answer");
    unsafe {
        emet_buffer_free(out);
        emet_engine_free(engine);
    }
    assert_eq!(code, 0, "{kind}: {answer:?}");
    answer.get("result").cloned().unwrap_or(JsonValue::Null)
}

/// The labels and the details of a list of completions. A label is in the list once.
fn details(items: &JsonValue) -> BTreeMap<String, Option<String>> {
    let items = items.as_array().expect("a list of completions");
    let by_label: BTreeMap<_, _> = items
        .iter()
        .map(|item| {
            let text = |key| item.get(key).and_then(JsonValue::as_str).map(str::to_owned);
            (text("label").expect("a label"), text("detail"))
        })
        .collect();
    assert_eq!(by_label.len(), items.len(), "a repeated label: {items:?}");
    by_label
}

/// The completions at the `|`, which are the same on both paths.
fn completions(marked: &str) -> BTreeMap<String, Option<String>> {
    let answer = ask_server("completion", marked);
    let server = details(answer.get("items").expect("items"));
    let embedded = details(&ask_embedded("completions", marked, &[]));
    assert_eq!(server, embedded, "{marked}");
    server
}

/// The text of the hover at the `|`, which is the same on both paths.
fn hover(marked: &str) -> String {
    let server = ask_server("hover", marked);
    let server = server
        .get("contents")
        .and_then(|c| c.get("value"))
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_owned();
    let embedded = ask_embedded("hover", marked, &[]);
    let embedded = embedded
        .get("contents")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    assert_eq!(server, embedded, "{marked}");
    server
}

fn typed(name: &str, ty: &str) -> BTreeMap<String, Option<String>> {
    BTreeMap::from([(name.to_owned(), Some(ty.to_owned()))])
}

#[test]
fn completes_functions_without_an_import() {
    assert_eq!(
        completions("f :: List Int -> Nat\nf xs = List.le| xs\n"),
        typed("length", "List a -> Nat")
    );
    assert_eq!(
        completions("f xs = Data.Map.insertWi|"),
        module_exports("Map")
            .iter()
            .filter(|e| e.name.starts_with("insertWi"))
            .map(|e| (e.name.to_owned(), Some(e.signature.to_owned())))
            .collect()
    );
}

/// Every module offers all its functions, and each name that it offers has a type.
#[test]
fn completes_every_standard_module_with_types() {
    for module in all_module_names() {
        let answer = ask_server("completion", &format!("import std::List\n\nf = {module}.|"));
        let offered = details(answer.get("items").expect("items"));
        let missing: BTreeSet<_> = module_exports(module)
            .iter()
            .map(|e| e.name)
            .filter(|name| !offered.contains_key(*name))
            .collect();
        assert!(missing.is_empty(), "{module} leaves out {missing:?}");
        let untyped: Vec<_> = offered.iter().filter(|(_, ty)| ty.is_none()).collect();
        assert!(untyped.is_empty(), "{module}: no type for {untyped:?}");
    }
}

#[test]
fn completes_imported_modules() {
    for import in [
        "import std::List\n",
        "import std::List::*\n",
        "import std::List ()\n",
    ] {
        for qualifier in ["List.", "List::"] {
            assert_eq!(
                completions(&format!("{import}\nf xs = {qualifier}leng|")),
                typed("length", "List a -> Nat"),
                "{import}{qualifier}"
            );
        }
    }
}

/// A constructor is offered when the file can use it: those of `Maybe` always, and those of
/// `Tree` with the import.
#[test]
fn completes_constructors_that_the_file_can_use() {
    assert_eq!(completions("f = Maybe.Ju|"), typed("Just", "a -> Maybe a"));
    assert_eq!(completions("f = Bool.Tr|"), typed("True", "Bool"));
    assert_eq!(completions("f = Tree.Nod|"), BTreeMap::new());
    assert_eq!(
        completions("import std::Tree\n\nf = Tree.Nod|"),
        typed("Node", "a -> List (Tree a) -> (Tree a)")
    );
}

#[test]
fn completes_nothing_for_other_qualifiers() {
    for qualifier in ["Nowhere", "Nowhere.List", "builtin", "Sequence.List"] {
        assert_eq!(
            completions(&format!("f = {qualifier}.|")),
            BTreeMap::new(),
            "{qualifier}"
        );
    }
}

/// The name of a module of the package does not offer the standard module of that name.
#[test]
fn keeps_the_completions_of_user_modules() {
    let list = [("src/List.emet", "pub lemon :: Nat\nlemon = 1\n")];
    let ask = |marked: &str| details(&ask_embedded("completions", marked, &list));
    assert_eq!(ask("import package::List\n\nf = List.le|"), BTreeMap::new());
    assert!(ask("import package::List\n\nf = List::le|").contains_key("lemon"));
}

#[test]
fn hovers_show_the_type_of_a_qualified_name() {
    for source in [
        "f :: List Int -> Nat\nf xs = List.len|gth xs\n",
        "f :: List Int -> Nat\nf xs = List::len|gth xs\n",
        "f :: List Int -> Nat\nf xs = Data.List.len|gth xs\n",
        "import std::List\n\nf :: List Int -> Nat\nf xs = List.len|gth xs\n",
    ] {
        assert_eq!(hover(source), "`List.length :: List a -> Nat`", "{source}");
    }
    for source in [
        "f :: Nat -> Maybe Nat\nf x = Maybe.Ju|st x\n",
        "import std::Maybe\n\nf :: Nat -> Maybe Nat\nf x = Maybe.Ju|st x\n",
    ] {
        assert_eq!(hover(source), "`Maybe.Just :: a -> Maybe a`", "{source}");
    }
    assert_eq!(hover("f :: Nat\nf = List.nowh|ere\n"), "");
}

/// The standard library has no file to jump to, so the answer is empty and not an error.
#[test]
fn definitions_of_standard_names_are_empty() {
    for source in [
        "f :: List Int -> Nat\nf xs = List.len|gth xs\n",
        "import std::List\n\nf :: List Int -> Nat\nf xs = List.len|gth xs\n",
        "f :: Nat -> Maybe Nat\nf x = Maybe.Ju|st x\n",
        "import std::Maybe\n\nf :: Nat -> Maybe Nat\nf x = Maybe.Ju|st x\n",
    ] {
        assert_eq!(ask_server("definition", source), JsonValue::Null);
        assert_eq!(ask_embedded("definition", source, &[]), JsonValue::Null);
        assert_eq!(ask_server("typeDefinition", source), JsonValue::Null);
    }
}
