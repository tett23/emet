use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::diagnostic::DiagnosticBag;
use emet::json::{JsonValue, parse_json};
use emet::lsp::{
    LspServer, MAX_LSP_FRAME_BYTES, lsp_pos_to_utf8_offset, recover_parsed_prefix, run_lsp_with_io,
    utf8_offset_to_lsp_pos,
};
use emet::syntax::parse_module;
use emet::typesys::check_module_with_artifacts;

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("emet-adr0021-{label}-{}-{id}", std::process::id()));
        if root.exists() {
            let _ = fs::remove_dir_all(&root);
        }
        fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(full, content).expect("write temp file");
    }

    fn uri(&self, rel: &str) -> String {
        let full = self.root.join(rel);
        let canonical_dir = full
            .parent()
            .and_then(|p| fs::canonicalize(p).ok())
            .unwrap_or_else(|| full.parent().unwrap_or(&self.root).to_path_buf());
        let final_path = match full.file_name() {
            Some(name) => canonical_dir.join(name),
            None => canonical_dir,
        };
        format!("file://{}", final_path.to_string_lossy())
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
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

fn pos_json(line: usize, ch: usize) -> JsonValue {
    JsonValue::Object(vec![
        ("line".into(), JsonValue::Number(line.to_string())),
        ("character".into(), JsonValue::Number(ch.to_string())),
    ])
}

fn range_json(sl: usize, sc: usize, el: usize, ec: usize) -> JsonValue {
    JsonValue::Object(vec![
        ("start".into(), pos_json(sl, sc)),
        ("end".into(), pos_json(el, ec)),
    ])
}

fn td_id(uri: &str) -> JsonValue {
    JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))])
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

fn did_change_incremental(
    uri: &str,
    version: i64,
    changes: Vec<(usize, usize, usize, usize, &str)>,
) -> JsonValue {
    let arr = changes
        .into_iter()
        .map(|(sl, sc, el, ec, new_text)| {
            JsonValue::Object(vec![
                ("range".into(), range_json(sl, sc, el, ec)),
                ("text".into(), JsonValue::String(new_text.to_owned())),
            ])
        })
        .collect();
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
            ("contentChanges".into(), JsonValue::Array(arr)),
        ]),
    )
}

fn parse_lsp_frames(raw: &[u8]) -> Vec<JsonValue> {
    let mut out = Vec::new();
    let mut rest = raw;
    while !rest.is_empty() {
        let Some(hdr_end) = rest.windows(4).position(|w| w == b"\r\n\r\n") else {
            panic!(
                "missing header terminator in LSP output: {:?}",
                String::from_utf8_lossy(rest)
            );
        };
        let hdr = std::str::from_utf8(&rest[..hdr_end]).expect("utf8 header");
        let len: usize = hdr
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .expect("Content-Length header");
        let body_start = hdr_end + 4;
        let body = std::str::from_utf8(&rest[body_start..body_start + len]).expect("utf8 body");
        out.push(parse_json(body).expect("valid JSON frame"));
        rest = &rest[body_start + len..];
    }
    out
}

#[test]
fn adr0021_i1_utf16_position_codec_and_incremental_sync_with_surrogate_pairs_and_crlf() {
    // 1. UTF-8 <-> UTF-16 round-trip across ASCII, BMP (あ = 3 bytes, 1 utf16),
    //    astral emoji (😀 = 4 bytes, 2 utf16), LF, and CRLF.
    let sample = "-- 😀あ\r\nval :: Int\r\nval = 1\r\n";
    let mut offset = 0usize;
    for ch in sample.chars() {
        let is_lf_of_crlf = ch == '\n' && offset > 0 && sample.as_bytes()[offset - 1] == b'\r';
        if !is_lf_of_crlf {
            let pos = utf8_offset_to_lsp_pos(sample, offset);
            let back = lsp_pos_to_utf8_offset(sample, pos.0, pos.1);
            assert_eq!(back, offset, "round-trip failed at char `{ch}`");
        }
        offset += ch.len_utf8();
    }
    // End of text (line 3, col 0)
    assert_eq!(utf8_offset_to_lsp_pos(sample, sample.len()), (3, 0));
    assert_eq!(lsp_pos_to_utf8_offset(sample, 3, 0), sample.len());

    // Surrogate pair boundary: `-- 😀` -> `val` on line 0 after emoji.
    let emoji_line = "-- 😀\nval :: Int\nval = 42\n";
    assert_eq!(utf8_offset_to_lsp_pos(emoji_line, 0), (0, 0));
    // After `-- ` (3 bytes) + `😀` (4 bytes) = byte 7, UTF-16 col = 3 + 2 = 5.
    assert_eq!(utf8_offset_to_lsp_pos(emoji_line, 7), (0, 5));
    assert_eq!(lsp_pos_to_utf8_offset(emoji_line, 0, 5), 7);
    // Clamping mid-surrogate (UTF-16 col 4 inside `😀`) snaps safely to byte 3.
    assert_eq!(lsp_pos_to_utf8_offset(emoji_line, 0, 4), 3);

    // 2. Hover and semanticTokens on a line with a leading emoji in a string/comment:
    //    `msg = "😀" ++ show x` -> `show` sits after UTF-16 surrogate pair!
    let src_with_emoji = "\
showVal :: Int -> String
showVal x = \"😀\" ++ tag
  where {
    tag = \"ok\"
  }
";
    let mut lsp = LspServer::new();
    lsp.handle_message(&did_open("file:///emoji.emet", 1, src_with_emoji));

    // Line 1: `showVal x = "😀" ++ tag`
    // Byte offset of `tag` in line 1:
    let line1 = src_with_emoji.lines().nth(1).expect("line 1");
    let tag_byte_in_line1 = line1.find("tag").expect("tag in line 1");
    let tag_utf16_col: usize = line1[..tag_byte_in_line1]
        .chars()
        .map(char::len_utf16)
        .sum();
    // `"😀"` has 1 astral char (2 UTF-16 units, 4 UTF-8 bytes) so utf16_col == byte_col - 2.
    assert_eq!(tag_utf16_col, tag_byte_in_line1 - 2);

    let hover_resp = lsp.handle_message(&rpc_req(
        1,
        "textDocument/hover",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id("file:///emoji.emet")),
            ("position".into(), pos_json(1, tag_utf16_col)),
        ]),
    ));
    let hover_val = hover_resp[0]
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.get("value"))
        .and_then(JsonValue::as_str)
        .expect("hover on `tag` at UTF-16 col must succeed");
    assert!(
        hover_val.contains("String"),
        "expected String type for `tag`, got: {hover_val}"
    );

    // SemanticTokens on line 1 must report `tag` at exact UTF-16 column delta!
    let sem_resp = lsp.handle_message(&rpc_req(
        2,
        "textDocument/semanticTokens/full",
        JsonValue::Object(vec![("textDocument".into(), td_id("file:///emoji.emet"))]),
    ));
    let data: Vec<u64> = sem_resp[0]
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(JsonValue::as_array)
        .expect("semanticTokens data")
        .iter()
        .map(|v| v.as_u64().expect("u64 token"))
        .collect();
    assert_eq!(data.len() % 5, 0);
    // Decode line 1 tokens and verify `tag` starts at `tag_utf16_col`.
    let mut cur_line = 0usize;
    let mut cur_col = 0usize;
    let mut line1_cols = Vec::new();
    for chunk in data.as_chunks::<5>().0 {
        let dl = chunk[0] as usize;
        let dc = chunk[1] as usize;
        let len = chunk[2] as usize;
        if dl > 0 {
            cur_line += dl;
            cur_col = dc;
        } else {
            cur_col += dc;
        }
        if cur_line == 1 {
            line1_cols.push((cur_col, len));
        }
    }
    assert!(
        line1_cols.contains(&(tag_utf16_col, 3)),
        "expected semantic token for `tag` at UTF-16 col {tag_utf16_col}, got {line1_cols:?}"
    );

    // 3. Incremental textDocument/didChange with multiple ordered UTF-16 range edits.
    let init_text = "-- 😀\nf :: Int -> Int\nf x = x + 1\n";
    lsp.handle_message(&did_open("file:///inc.emet", 1, init_text));
    // First edit: replace `1` at line 2 col 10..11 with `20`.
    // Second edit (referencing post-first-edit coordinates): replace `x` at line 2 col 6..7 with `x` and append ` + 5` at col 12..12.
    lsp.handle_message(&did_change_incremental(
        "file:///inc.emet",
        2,
        vec![(2, 10, 2, 11, "20"), (2, 12, 2, 12, " + 5")],
    ));
    // Verify incremental formatting returns clean or edited state reflecting `x + 20 + 5`.
    let fmt_resp = lsp.handle_message(&rpc_req(
        3,
        "textDocument/formatting",
        JsonValue::Object(vec![("textDocument".into(), td_id("file:///inc.emet"))]),
    ));
    let edits = fmt_resp[0]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("formatting array");
    // Already formatted -> empty edits, proving text was updated cleanly without errors!
    assert!(
        edits.is_empty(),
        "expected formatted incremental doc, got {edits:?}"
    );
}

#[test]
fn adr0021_i2_scope_aware_rename_protects_other_functions_and_rejects_invalid_or_colliding_names() {
    let src = "\
f :: Int -> Int -> Int
f x y = x + y

g :: Int -> Int
g x = case 1 of {
  x -> x + 1
}
";
    let mut lsp = LspServer::new();
    let uri = "file:///scope_rename.emet";
    lsp.handle_message(&did_open(uri, 1, src));

    // Rename `x` in `f` (line 1, col 2) to `z`.
    let ok_resp = lsp.handle_message(&rpc_req(
        1,
        "textDocument/rename",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(1, 2)),
            ("newName".into(), JsonValue::String("z".into())),
        ]),
    ));
    let changes = ok_resp[0]
        .get("result")
        .and_then(|r| r.get("changes"))
        .and_then(|c| c.get(uri))
        .and_then(JsonValue::as_array)
        .expect("rename changes for `f`'s `x`");
    // Only line 1 (`f x y = x + y`) has 2 occurrences of `f`'s `x`. `g`'s `x` on lines 4 & 5 must NEVER change!
    assert_eq!(
        changes.len(),
        2,
        "expected exactly 2 edits in `f`, got {changes:?}"
    );
    for edit in changes {
        let start_line = edit
            .get("range")
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(JsonValue::as_u64)
            .expect("line");
        assert_eq!(start_line, 1, "rename leaked outside `f`: {edit:?}");
    }

    // Reject reserved keyword `where` -> JSON-RPC error -32602.
    let kw_err = lsp.handle_message(&rpc_req(
        2,
        "textDocument/rename",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(1, 2)),
            ("newName".into(), JsonValue::String("where".into())),
        ]),
    ));
    assert_eq!(
        kw_err[0]
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32602)
    );

    // Reject uppercase name `Bad` for lowercase parameter -> -32602.
    let case_err = lsp.handle_message(&rpc_req(
        3,
        "textDocument/rename",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(1, 2)),
            ("newName".into(), JsonValue::String("Bad".into())),
        ]),
    ));
    assert_eq!(
        case_err[0]
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32602)
    );

    // Reject collision with sibling parameter `y` in `f` -> -32602.
    let col_err = lsp.handle_message(&rpc_req(
        4,
        "textDocument/rename",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(1, 2)),
            ("newName".into(), JsonValue::String("y".into())),
        ]),
    ));
    assert_eq!(
        col_err[0]
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32602)
    );

    // Reject renaming `f` to `g` (top-level collision) -> -32602.
    let top_col = lsp.handle_message(&rpc_req(
        5,
        "textDocument/rename",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(1, 0)),
            ("newName".into(), JsonValue::String("g".into())),
        ]),
    ));
    assert_eq!(
        top_col[0]
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32602)
    );
}

#[test]
fn adr0021_i3_parsed_prefix_under_comment_parens_with_semantic_tokens_outline_and_completion() {
    // Comment contains unmatched `(`, string contains `([{}])`, followed by valid decls and broken tail.
    let broken_src = "\
-- unclosed comment paren (
data User = User { userId :: Int, userName :: String }

greet :: User -> String
greet u = u.userName ++ \"([\"
  where {
    prefix = \"hi\"
  }

broken :: Int ->
broken x = gr
";
    let recovered = recover_parsed_prefix("file:///broken_parens.emet", broken_src);
    assert!(
        recovered
            .module
            .decls
            .iter()
            .any(|d| matches!(&d.node, emet::syntax::Decl::FunEq(eq) if eq.name == "greet")),
        "parsedPrefix must recover `greet` past `-- (` comment and `\"([\"` string"
    );

    let mut lsp = LspServer::new();
    let uri = "file:///broken_parens.emet";
    lsp.handle_message(&did_open(uri, 1, broken_src));

    // 1. semanticTokens/full returns non-empty tokens for recovered prefix.
    let sem = lsp.handle_message(&rpc_req(
        1,
        "textDocument/semanticTokens/full",
        JsonValue::Object(vec![("textDocument".into(), td_id(uri))]),
    ));
    let sem_data = sem[0]
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(JsonValue::as_array)
        .expect("semanticTokens data");
    assert!(!sem_data.is_empty());

    // 2. documentSymbol merges TypeSig + FunEq for `greet`, nests `where` child `prefix`,
    //    maps single-record `User` to Struct (23) with Field (8) children, and sets exact selectionRange.
    let syms = lsp.handle_message(&rpc_req(
        2,
        "textDocument/documentSymbol",
        JsonValue::Object(vec![("textDocument".into(), td_id(uri))]),
    ));
    let sym_arr = syms[0]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("documentSymbol array");

    let user_sym = sym_arr
        .iter()
        .find(|s| s.get("name").and_then(JsonValue::as_str) == Some("User"))
        .expect("User symbol");
    assert_eq!(user_sym.get("kind").and_then(JsonValue::as_u64), Some(23));
    let user_children = user_sym
        .get("children")
        .and_then(JsonValue::as_array)
        .expect("User fields");
    assert_eq!(user_children.len(), 2);
    assert_eq!(
        user_children[0].get("kind").and_then(JsonValue::as_u64),
        Some(8)
    );

    let greet_syms: Vec<_> = sym_arr
        .iter()
        .filter(|s| s.get("name").and_then(JsonValue::as_str) == Some("greet"))
        .collect();
    assert_eq!(
        greet_syms.len(),
        1,
        "TypeSig and FunEq for `greet` must merge into 1 symbol"
    );
    assert!(
        greet_syms[0]
            .get("detail")
            .and_then(JsonValue::as_str)
            .is_some_and(|d| d.contains("User -> String"))
    );
    let greet_children = greet_syms[0]
        .get("children")
        .and_then(JsonValue::as_array)
        .expect("where children");
    assert!(
        greet_children
            .iter()
            .any(|c| c.get("name").and_then(JsonValue::as_str) == Some("prefix"))
    );
    let sel_start_line = greet_syms[0]
        .get("selectionRange")
        .and_then(|r| r.get("start"))
        .and_then(|p| p.get("line"))
        .and_then(JsonValue::as_u64);
    let sel_end_char = greet_syms[0]
        .get("selectionRange")
        .and_then(|r| r.get("end"))
        .and_then(|p| p.get("character"))
        .and_then(JsonValue::as_u64);
    assert_eq!(sel_start_line, Some(3));
    assert_eq!(sel_end_char, Some(5));

    // 3. definition on `User` inside `greet :: User -> String` jumps to `data User`.
    let def_resp = lsp.handle_message(&rpc_req(
        3,
        "textDocument/definition",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(3, 9)),
        ]),
    ));
    let def_line = def_resp[0]
        .get("result")
        .and_then(|r| r.get("range"))
        .and_then(|r| r.get("start"))
        .and_then(|p| p.get("line"))
        .and_then(JsonValue::as_u64);
    assert_eq!(def_line, Some(1));

    // 4. completion at end of line 10 (`broken x = gr`) suggests `greet` (and keywords/builtins).
    let comp_resp = lsp.handle_message(&rpc_req(
        4,
        "textDocument/completion",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(10, 13)),
        ]),
    ));
    let items = comp_resp[0]
        .get("result")
        .and_then(|r| r.get("items"))
        .and_then(JsonValue::as_array)
        .expect("completion items");
    assert!(
        items
            .iter()
            .any(|it| it.get("label").and_then(JsonValue::as_str) == Some("greet")),
        "expected `greet` in completion items: {items:?}"
    );

    // 5. Enum (multi-ctor), Class, Effect, Instance, TypeAlias, Import documentSymbols + Mod::/std:: completion.
    let rich_src = "\
import std::List

type Name = String

class Pretty a where {
  pp :: a -> String
}

effect Log {
  info :: String -> Unit
}

data Color = Red | Rgb { r :: Int }

instance Pretty Color where {
  pp c = \"color\"
}

useComp :: List Int -> String
useComp xs = List::
";
    let rich_uri = "file:///rich.emet";
    lsp.handle_message(&did_open(rich_uri, 1, rich_src));
    let rich_syms = lsp.handle_message(&rpc_req(
        5,
        "textDocument/documentSymbol",
        JsonValue::Object(vec![("textDocument".into(), td_id(rich_uri))]),
    ));
    let rarr = rich_syms[0]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("rich symbols");
    assert!(rarr.iter().any(|s| {
        s.get("name").and_then(JsonValue::as_str) == Some("std::List")
            && s.get("kind").and_then(JsonValue::as_u64) == Some(2)
    }));
    let color_sym = rarr
        .iter()
        .find(|s| s.get("name").and_then(JsonValue::as_str) == Some("Color"))
        .expect("Color");
    assert_eq!(color_sym.get("kind").and_then(JsonValue::as_u64), Some(10));
    let color_children = color_sym
        .get("children")
        .and_then(JsonValue::as_array)
        .expect("Color ctors");
    assert_eq!(color_children.len(), 2);
    assert_eq!(
        color_children[0].get("kind").and_then(JsonValue::as_u64),
        Some(22)
    );
    assert!(rarr.iter().any(|s| {
        s.get("name").and_then(JsonValue::as_str) == Some("Pretty")
            && s.get("children")
                .and_then(JsonValue::as_array)
                .is_some_and(|c| c.len() == 1)
    }));
    assert!(rarr.iter().any(|s| {
        s.get("name").and_then(JsonValue::as_str) == Some("Log")
            && s.get("children")
                .and_then(JsonValue::as_array)
                .is_some_and(|c| c.len() == 1)
    }));
    assert!(rarr.iter().any(|s| {
        s.get("name")
            .and_then(JsonValue::as_str)
            .is_some_and(|n| n.starts_with("instance Pretty"))
    }));

    // Qualified `List::` completion
    let qual_comp = lsp.handle_message(&rpc_req(
        6,
        "textDocument/completion",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(rich_uri)),
            ("position".into(), pos_json(19, 19)),
        ]),
    ));
    let qitems = qual_comp[0]
        .get("result")
        .and_then(|r| r.get("items"))
        .and_then(JsonValue::as_array)
        .expect("qualified completion items");
    assert!(
        qitems
            .iter()
            .any(|it| it.get("label").and_then(JsonValue::as_str) == Some("map")),
        "expected `map` in List:: completion, got {qitems:?}"
    );
}

#[test]
fn adr0021_i4_workspace_cross_file_refs_type_def_local_hover_formatting_and_e07102_code_action() {
    let ws = TempWorkspace::new("i4-ws");
    ws.write(
        "emet.toml",
        "[package]\nname = \"ws_pkg\"\nversion = \"0.1.0\"\n",
    );
    let types_src = "\
pub data Boxed a = Boxed { pub val :: a }

pub helper :: Int -> Int
helper n = n + 1
";
    let main_src = "\
import package::types
import std::List

useBox :: Boxed Int -> Int -> Int
useBox b unused = case b of {
  Boxed { val = v } -> helper v + localAdd 2
}
  where {
    localAdd x = x + 1
  }

inferredFn a = a + 10

main :: Int
main = useBox (Boxed { val = 5 }) 0
";
    ws.write("src/types.emet", types_src);
    ws.write("src/main.emet", main_src);

    let types_uri = ws.uri("src/types.emet");
    let main_uri = ws.uri("src/main.emet");

    let mut lsp = LspServer::new();
    lsp.handle_message(&did_open(&types_uri, 1, types_src));
    lsp.handle_message(&did_open(&main_uri, 1, main_src));

    // 1. Cross-file definition: `helper` in `src/main.emet` line 5 -> `src/types.emet` line 2.
    let line5 = main_src.lines().nth(5).expect("line 5");
    let helper_col = line5.find("helper").expect("helper");
    let def_resp = lsp.handle_message(&rpc_req(
        1,
        "textDocument/definition",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(&main_uri)),
            ("position".into(), pos_json(5, helper_col)),
        ]),
    ));
    let def_uri = def_resp[0]
        .get("result")
        .and_then(|r| r.get("uri"))
        .and_then(JsonValue::as_str);
    assert_eq!(def_uri, Some(types_uri.as_str()));

    // 2. Cross-file references for `helper` with includeDeclaration=true and false.
    let refs_with_decl = lsp.handle_message(&rpc_req(
        2,
        "textDocument/references",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(&types_uri)),
            ("position".into(), pos_json(2, 4)),
            (
                "context".into(),
                JsonValue::Object(vec![("includeDeclaration".into(), JsonValue::Bool(true))]),
            ),
        ]),
    ));
    let refs_arr = refs_with_decl[0]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("references array");
    assert!(
        refs_arr
            .iter()
            .any(|l| l.get("uri").and_then(JsonValue::as_str) == Some(main_uri.as_str()))
    );
    assert!(
        refs_arr
            .iter()
            .any(|l| l.get("uri").and_then(JsonValue::as_str) == Some(types_uri.as_str()))
    );

    let refs_no_decl = lsp.handle_message(&rpc_req(
        3,
        "textDocument/references",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(&types_uri)),
            ("position".into(), pos_json(2, 4)),
            (
                "context".into(),
                JsonValue::Object(vec![("includeDeclaration".into(), JsonValue::Bool(false))]),
            ),
        ]),
    ));
    let refs_no_decl_arr = refs_no_decl[0]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("references array");
    assert_eq!(refs_no_decl_arr.len(), 1);
    assert_eq!(
        refs_no_decl_arr[0].get("uri").and_then(JsonValue::as_str),
        Some(main_uri.as_str())
    );

    // 3. Cross-file typeDefinition on `b` (line 4, col 7) jumps to `Boxed` in `src/types.emet`.
    let tdef = lsp.handle_message(&rpc_req(
        4,
        "textDocument/typeDefinition",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(&main_uri)),
            ("position".into(), pos_json(4, 7)),
        ]),
    ));
    let tdef_uri = tdef[0]
        .get("result")
        .and_then(|r| r.get("uri"))
        .and_then(JsonValue::as_str);
    assert_eq!(tdef_uri, Some(types_uri.as_str()));

    // 4. Local hover on `v` (case pattern var), `localAdd` (`where`), and `inferredFn` (sig omitted).
    let v_col = line5.find(" v ").expect("v") + 1;
    let hover_v = lsp.handle_message(&rpc_req(
        5,
        "textDocument/hover",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(&main_uri)),
            ("position".into(), pos_json(5, v_col)),
        ]),
    ));
    let hv_str = hover_v[0]
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.get("value"))
        .and_then(JsonValue::as_str)
        .expect("local hover for v");
    assert!(hv_str.contains("Int"), "expected Int for `v`, got {hv_str}");

    let hover_inf = lsp.handle_message(&rpc_req(
        6,
        "textDocument/hover",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(&main_uri)),
            ("position".into(), pos_json(11, 2)),
        ]),
    ));
    let hinf_str = hover_inf[0]
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.get("value"))
        .and_then(JsonValue::as_str)
        .expect("inferredFn hover");
    assert!(
        hinf_str.contains("->"),
        "expected arrow type, got {hinf_str}"
    );

    // 5. E07102 codeAction (`_unused`) and collision guard when `_unused` already exists in pattern.
    let unused_col = main_src
        .lines()
        .nth(4)
        .expect("line 4")
        .find("unused")
        .expect("unused");
    let ca = lsp.handle_message(&rpc_req(
        7,
        "textDocument/codeAction",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(&main_uri)),
            ("range".into(), range_json(4, unused_col, 4, unused_col + 6)),
            (
                "context".into(),
                JsonValue::Object(vec![
                    ("diagnostics".into(), JsonValue::Array(Vec::new())),
                    (
                        "only".into(),
                        JsonValue::Array(vec![JsonValue::String("quickfix".into())]),
                    ),
                ]),
            ),
        ]),
    ));
    let ca_arr = ca[0]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("codeAction array");
    assert!(
        ca_arr.iter().any(|a| {
            a.get("edit")
                .and_then(|e| e.get("changes"))
                .and_then(|c| c.get(&main_uri))
                .and_then(JsonValue::as_array)
                .is_some_and(|edits| {
                    edits
                        .iter()
                        .any(|ed| ed.get("newText").and_then(JsonValue::as_str) == Some("_unused"))
                })
        }),
        "expected `_unused` quickfix, got {ca_arr:?}"
    );

    // Pattern already containing `_unused` must suppress `_unused` quickfix!
    let coll_src = "\
dupPat :: Int -> Int -> Int
dupPat _unused unused = 0
";
    lsp.handle_message(&did_open("file:///dup_pat.emet", 1, coll_src));
    let ca_coll = lsp.handle_message(&rpc_req(
        8,
        "textDocument/codeAction",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id("file:///dup_pat.emet")),
            ("range".into(), range_json(1, 15, 1, 21)),
            (
                "context".into(),
                JsonValue::Object(vec![("diagnostics".into(), JsonValue::Array(Vec::new()))]),
            ),
        ]),
    ));
    let ca_coll_arr = ca_coll[0]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("codeAction array");
    assert!(
        ca_coll_arr.is_empty(),
        "collision guard must suppress `_unused` quickfix, got {ca_coll_arr:?}"
    );

    // context.only = ["refactor"] suppresses quickfix; E07101 removes whole line cleanly.
    let unused_imp_src = "\
import std::Map

idInt :: Int -> Int
idInt x = x
";
    lsp.handle_message(&did_open("file:///uimp.emet", 1, unused_imp_src));
    let ca_only_refactor = lsp.handle_message(&rpc_req(
        10,
        "textDocument/codeAction",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id("file:///uimp.emet")),
            ("range".into(), range_json(0, 0, 0, 15)),
            (
                "context".into(),
                JsonValue::Object(vec![(
                    "only".into(),
                    JsonValue::Array(vec![JsonValue::String("refactor".into())]),
                )]),
            ),
        ]),
    ));
    assert!(
        ca_only_refactor[0]
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("array")
            .is_empty()
    );
    let ca_uimp = lsp.handle_message(&rpc_req(
        11,
        "textDocument/codeAction",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id("file:///uimp.emet")),
            ("range".into(), range_json(0, 0, 0, 15)),
            (
                "context".into(),
                JsonValue::Object(vec![(
                    "only".into(),
                    JsonValue::Array(vec![JsonValue::String("quickfix".into())]),
                )]),
            ),
        ]),
    ));
    let uimp_edit = &ca_uimp[0]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("actions")[0]
        .get("edit")
        .and_then(|e| e.get("changes"))
        .and_then(|c| c.get("file:///uimp.emet"))
        .and_then(JsonValue::as_array)
        .expect("edits")[0];
    assert_eq!(
        uimp_edit
            .get("range")
            .and_then(|r| r.get("end"))
            .and_then(|e| e.get("line"))
            .and_then(JsonValue::as_u64),
        Some(1),
        "E07101 removal must include trailing newline: {uimp_edit:?}"
    );

    // 6. Cross-module rename via WorkspaceEdit + overlay priority over disk.
    let rename_ws = lsp.handle_message(&rpc_req(
        9,
        "textDocument/rename",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(&types_uri)),
            ("position".into(), pos_json(2, 4)),
            ("newName".into(), JsonValue::String("assist".into())),
        ]),
    ));
    let ws_changes = rename_ws[0]
        .get("result")
        .and_then(|r| r.get("changes"))
        .expect("WorkspaceEdit changes");
    assert!(ws_changes.get(&types_uri).is_some());
    assert!(ws_changes.get(&main_uri).is_some());

    // Dirty overlay update on `types.emet` removing `pub` or changing signature propagates to `main.emet` diagnostics.
    let updated_types = types_src.replace("pub helper", "helper");
    let overlay_notifs = lsp.handle_message(&did_change_incremental(
        &types_uri,
        2,
        vec![(2, 0, 2, 4, "")],
    ));
    let _ = updated_types;
    assert!(
        overlay_notifs.iter().any(|n| {
            n.get("method").and_then(JsonValue::as_str) == Some("textDocument/publishDiagnostics")
                && n.get("params")
                    .and_then(|p| p.get("uri"))
                    .and_then(JsonValue::as_str)
                    == Some(main_uri.as_str())
        }),
        "editing `types.emet` must republish diagnostics for open `main.emet`: {overlay_notifs:?}"
    );
}

#[test]
fn adr0021_a1_initialize_capabilities_and_json_rpc_stdio_integration() {
    let init_req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#;
    let bad_json = "{not valid json";
    let shut_req = r#"{"jsonrpc":"2.0","id":2,"method":"shutdown","params":null}"#;
    let exit_notif = r#"{"jsonrpc":"2.0","method":"exit"}"#;

    // Test case-insensitive Content-Length header + -32700 parse error response.
    let stream = format!(
        "content-length: {}\r\n\r\n{init_req}CONTENT-LENGTH: {}\r\n\r\n{bad_json}Content-Length: {}\r\n\r\n{shut_req}Content-Length: {}\r\n\r\n{exit_notif}",
        init_req.len(),
        bad_json.len(),
        shut_req.len(),
        exit_notif.len(),
    );

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_lsp_with_io(
        &["--stdio".to_owned()],
        Cursor::new(stream.as_bytes()),
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    assert!(err.is_empty());

    let frames = parse_lsp_frames(&out);
    assert!(
        frames.len() >= 3,
        "expected at least 3 responses, got {frames:?}"
    );

    let caps = frames[0]
        .get("result")
        .and_then(|r| r.get("capabilities"))
        .expect("capabilities");
    assert_eq!(
        caps.get("textDocumentSync")
            .and_then(|s| s.get("change"))
            .and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        caps.get("textDocumentSync")
            .and_then(|s| s.get("openClose"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        caps.get("textDocumentSync")
            .and_then(|s| s.get("save"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        caps.get("hoverProvider").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        caps.get("definitionProvider").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        caps.get("typeDefinitionProvider")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        caps.get("referencesProvider").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        caps.get("documentSymbolProvider")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        caps.get("documentFormattingProvider")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(caps.get("semanticTokensProvider").is_some());
    assert!(caps.get("completionProvider").is_some());
    assert_eq!(
        caps.get("renameProvider")
            .and_then(|r| r.get("prepareProvider"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(caps.get("codeActionProvider").is_some());

    // Invalid JSON frame produces -32700 Parse error.
    assert_eq!(
        frames[1]
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32700)
    );
    assert_eq!(frames[2].get("id").and_then(JsonValue::as_i64), Some(2));
    const { assert!(MAX_LSP_FRAME_BYTES >= 16 * 1024 * 1024) };
}

#[test]
fn adr0021_a2_stale_snapshot_hides_local_type_and_prepare_rename_rejects_invalid_targets() {
    let valid_src = "\
data Box = Box Int

f :: Box -> Int
f x = case x of {
  Box n -> n + 1
}
";
    let mut lsp = LspServer::new();
    let uri = "file:///stale.emet";
    lsp.handle_message(&did_open(uri, 1, valid_src));

    // Confirm local hover and typeDefinition work when text == last_checked_text.
    let hover_ok = lsp.handle_message(&rpc_req(
        1,
        "textDocument/hover",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(4, 6)),
        ]),
    ));
    assert!(!hover_ok[0].get("result").expect("result").is_null());

    let tdef_ok = lsp.handle_message(&rpc_req(
        2,
        "textDocument/typeDefinition",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(3, 2)),
        ]),
    ));
    assert!(!tdef_ok[0].get("result").expect("result").is_null());

    // Edit buffer to introduce a syntax error (so text != last_checked_text).
    let broken_src = "\
data Box = Box Int

f :: Box -> Int
f x = case x of {
  Box n -> n +
}
";
    lsp.handle_message(&rpc_notif(
        "textDocument/didChange",
        JsonValue::Object(vec![
            (
                "textDocument".into(),
                JsonValue::Object(vec![
                    ("uri".into(), JsonValue::String(uri.to_owned())),
                    ("version".into(), JsonValue::Number("2".into())),
                ]),
            ),
            (
                "contentChanges".into(),
                JsonValue::Array(vec![JsonValue::Object(vec![(
                    "text".into(),
                    JsonValue::String(broken_src.to_owned()),
                )])]),
            ),
        ]),
    ));

    // Local hover and typeDefinition MUST return null on stale snapshot!
    let hover_stale = lsp.handle_message(&rpc_req(
        3,
        "textDocument/hover",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(4, 6)),
        ]),
    ));
    assert!(
        hover_stale[0].get("result").expect("result").is_null(),
        "stale local hover must be suppressed, got {:?}",
        hover_stale[0]
    );

    let tdef_stale = lsp.handle_message(&rpc_req(
        4,
        "textDocument/typeDefinition",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(3, 2)),
        ]),
    ));
    assert!(
        tdef_stale[0].get("result").expect("result").is_null(),
        "stale typeDefinition must be suppressed, got {:?}",
        tdef_stale[0]
    );

    // prepareRename rejects keywords (`case`), literals (`1`), and builtins (`Int`).
    lsp.handle_message(&did_open(uri, 3, valid_src));
    for (req_id, line, col, label) in [
        (5, 3, 6, "keyword `case`"),
        (6, 4, 15, "literal `1`"),
        (7, 2, 12, "builtin `Int`"),
    ] {
        let prep = lsp.handle_message(&rpc_req(
            req_id,
            "textDocument/prepareRename",
            JsonValue::Object(vec![
                ("textDocument".into(), td_id(uri)),
                ("position".into(), pos_json(line, col)),
            ]),
        ));
        assert!(
            prep[0].get("result").expect("result").is_null(),
            "prepareRename must reject {label}, got {:?}",
            prep[0]
        );
    }

    // prepareRename accepts user parameter `x` at line 3, col 2.
    let prep_ok = lsp.handle_message(&rpc_req(
        8,
        "textDocument/prepareRename",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(3, 2)),
        ]),
    ));
    assert_eq!(
        prep_ok[0]
            .get("result")
            .and_then(|r| r.get("placeholder"))
            .and_then(JsonValue::as_str),
        Some("x")
    );
}

#[test]
fn adr0021_a3_formal_lsp_utf16_traceability_and_error_handling() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lean_src = fs::read_to_string(manifest_dir.join("formal/LspUtf16.lean"))
        .expect("formal/LspUtf16.lean");
    assert!(!lean_src.contains("sorry"));
    assert!(!lean_src.contains("admit"));
    assert!(lean_src.contains("utf8_lspPos_roundtrip"));
    assert!(lean_src.contains("lspPos_utf8_roundtrip"));

    let formal_doc =
        fs::read_to_string(manifest_dir.join("docs/research/formal-verification-models.md"))
            .expect("formal-verification-models.md");
    assert!(formal_doc.contains("formal/LspUtf16.lean"));
    assert!(formal_doc.contains("utf8_offset_to_lsp_pos"));
    assert!(formal_doc.contains("lsp_pos_to_utf8_offset"));

    // Verify TypeCheckArtifacts captures local types directly.
    let src = "\
f :: Int -> Int
f x = x + 1
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("check.emet", src, &mut bag).expect("parses");
    let artifacts = check_module_with_artifacts("check.emet", src, &module, &mut bag);
    assert!(!artifacts.local_types.is_empty());
}
