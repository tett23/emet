//! Emet ADR 0072: the language server reuses the parses of top-level declarations.
//!
//! The tests compare the tree, the syntax errors, the diagnostics and the module that the
//! reuse builds with those of a parse of the whole later version. They need a parser
//! backend (`LIBPEGHS` or `PEG_HS`), as the other tests of the parser do.

use std::cell::Cell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use emet::cst::cst_to_module;
use emet::diagnostic::{Diagnostic, DiagnosticBag};
use emet::json::JsonValue;
use emet::lsp::{LspServer, ParsedPrefix, parsed_prefix};
use emet::parser_backend::{HostParser, load_libpeghs, parse_source, set_parser_callback};
use emet::peg_json::{CstNode, LoadedPegGrammar, PegParseOutput, PegSyntaxError};
use emet::reparse::{ElementKind, ElementTable, Reparsed, full_parse, reparse};
use emet::syntax::{Module, parse_module};

const URI: &str = "file:///adr0072/input.emet";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

// ---------------------------------------------------------------------------
// Comparison helpers
// ---------------------------------------------------------------------------

/// The kind, the children, the leaf text and the offsets of two trees, without the
/// lines and columns (ADR 0072 I1).
fn same_tree(a: &CstNode, b: &CstNode) -> Result<(), String> {
    let mut stack = vec![(a, b)];
    while let Some((x, y)) = stack.pop() {
        let head = |n: &CstNode| {
            (
                n.node_type,
                n.kind.clone(),
                n.label.clone(),
                n.text.clone(),
                n.range.start.offset,
                n.range.end.offset,
                n.children.len(),
            )
        };
        if head(x) != head(y) {
            return Err(format!("{:?} != {:?}", head(x), head(y)));
        }
        stack.extend(x.children.iter().zip(y.children.iter()));
    }
    Ok(())
}

/// The syntax errors by label and offset (ADR 0072 I2).
fn error_set(errors: &[PegSyntaxError]) -> Vec<(Option<String>, usize)> {
    let mut set: Vec<_> = errors
        .iter()
        .map(|e| (e.label.clone(), e.range.start.offset))
        .collect();
    set.sort();
    set
}

/// The diagnostics and the module that `cst_to_module` makes of a table (ADR 0072 I3).
fn convert(table: &ElementTable) -> (Vec<Diagnostic>, Option<Module>) {
    let mut bag = DiagnosticBag::new();
    let module = cst_to_module(URI, table.text(), table.cst(), &table.errors(), &mut bag);
    (bag.resolve(), module)
}

fn backend(source: &str) -> Result<PegParseOutput, DiagnosticBag> {
    parse_source(source)
}

fn table_of(text: &str) -> ElementTable {
    full_parse(text, &backend).expect("a parser backend (LIBPEGHS or PEG_HS)")
}

/// Checks ADR 0072 I1, I2 and I3 for the reuse result of `next`.
fn assert_same_as_full(reused: &ElementTable, next: &str, context: &str) {
    let full = table_of(next);
    assert_eq!(reused.text(), next, "{context}: text");
    if let Err(diff) = same_tree(reused.cst(), full.cst()) {
        panic!("{context}: I1 tree differs: {diff}\n--- text ---\n{next}");
    }
    assert_eq!(
        error_set(&reused.errors()),
        error_set(&full.errors()),
        "{context}: I2 syntax errors\n--- text ---\n{next}"
    );
    let (reused_diags, reused_module) = convert(reused);
    let (full_diags, full_module) = convert(&full);
    assert_eq!(
        reused_diags, full_diags,
        "{context}: I3 diagnostics\n--- text ---\n{next}"
    );
    assert_eq!(
        reused_module, full_module,
        "{context}: I3 module\n--- text ---\n{next}"
    );
}

/// Checks ADR 0072 I3a: the module of a document with syntax errors is the module of the
/// text before the first `Item` with a syntax error.
fn assert_prefix_module(reused: &mut ElementTable, context: &str) {
    let full = table_of(reused.text());
    let has_errors = {
        let mut bag = DiagnosticBag::new();
        let _ = cst_to_module(URI, full.text(), full.cst(), &full.errors(), &mut bag);
        bag.has_errors(false)
    };
    if !has_errors {
        return;
    }
    let first_error_item = full
        .elements()
        .iter()
        .find(|e| e.kind == ElementKind::Item && !e.errors.is_empty())
        .map_or(full.text().len(), |e| e.range.start);
    let boundaries: Vec<usize> = full
        .elements()
        .iter()
        .map(|e| e.range.start)
        .chain([full.text().len()])
        .collect();
    let text = reused.text().to_owned();
    let prefix: ParsedPrefix = parsed_prefix(URI, reused);
    let cut = prefix.prefix_source.len();
    assert!(
        text.starts_with(&prefix.prefix_source),
        "{context}: I3a prefix is not a prefix of the text"
    );
    assert!(
        cut <= first_error_item,
        "{context}: I3a prefix {cut} goes past the first Item with a syntax error {first_error_item}\n--- text ---\n{text}"
    );
    assert!(
        cut == 0 || boundaries.contains(&cut),
        "{context}: I3a prefix {cut} is not cut at an element\n--- text ---\n{text}"
    );
    let mut bag = DiagnosticBag::new();
    let expected = parse_module(URI, &prefix.prefix_source, &mut bag).unwrap_or_default();
    assert_eq!(
        prefix.module, expected,
        "{context}: I3a module of the prefix\n--- prefix ---\n{}",
        prefix.prefix_source
    );
    let mut full_bag = DiagnosticBag::new();
    let _ = cst_to_module(URI, full.text(), full.cst(), &full.errors(), &mut full_bag);
    assert_eq!(
        prefix.syntax_errors.resolve(),
        full_bag.resolve(),
        "{context}: I3 diagnostics of the document"
    );
}

/// Applies the edit `start..end -> insert` to `text`.
fn edit(text: &str, start: usize, end: usize, insert: &str) -> String {
    format!("{}{insert}{}", &text[..start], &text[end..])
}

/// Reuses `before` for `after` with a parser that counts its calls.
fn reuse(before: &str, after: &str) -> (Reparsed, usize) {
    let calls = Cell::new(0usize);
    let counting = |s: &str| {
        calls.set(calls.get() + 1);
        backend(s)
    };
    let reparsed = reparse(table_of(before), after, &counting).expect("reparse");
    (reparsed, calls.get())
}

fn functions(n: usize) -> String {
    (1..=n)
        .map(|i| format!("f{i:02} :: Int -> Int\nf{i:02} x = x + {i}\n"))
        .collect()
}

// ---------------------------------------------------------------------------
// Property test (ADR 0072 I1, I2, I3, I3a)
// ---------------------------------------------------------------------------

struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % (n.max(1) as u64)).unwrap_or(0)
    }
}

fn emet_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            emet_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "emet") {
            out.push(p);
        }
    }
}

/// The sources of `stdlib/` and of the records of ADR 0063, up to 3,000 bytes.
fn corpus() -> Vec<(String, String)> {
    let root = repo_root();
    let mut files = Vec::new();
    emet_files(&root.join("stdlib"), &mut files);
    emet_files(&root.join("tests/fixtures/adr0063/sources"), &mut files);
    files
        .into_iter()
        .filter_map(|p| {
            let text = std::fs::read_to_string(&p).ok()?;
            (text.len() <= 3000 && !text.contains('\r') && !text.starts_with('\u{FEFF}'))
                .then(|| (p.display().to_string(), text))
        })
        .collect()
}

const SNIPPETS: &[&str] = &[
    "(",
    ")",
    "\n",
    "  ",
    "--",
    "\"",
    "'",
    "[",
    "]",
    "{",
    "}",
    "x",
    " = ",
    "\n  ",
    "| ",
    "+ ",
    "where",
    "f x = 1\n",
    "-- c\n",
    " (y",
    "\"s\"",
];

fn char_floor(text: &str, at: usize) -> usize {
    (0..=at.min(text.len()))
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0)
}

fn random_edit(rng: &mut SplitMix, text: &str) -> String {
    let at = char_floor(text, rng.below(text.len() + 1));
    if rng.below(3) == 0 && at < text.len() {
        let end = char_floor(text, at + 1 + rng.below(24)).max(at);
        let end = if end == at {
            text[at..].chars().next().map_or(at, |c| at + c.len_utf8())
        } else {
            end
        };
        edit(text, at, end, "")
    } else {
        edit(text, at, at, SNIPPETS[rng.below(SNIPPETS.len())])
    }
}

/// ADR 0072 I1, I2, I3, I3a: reusing the previous version gives the tree, the syntax
/// errors, the diagnostics and the module of a parse of the whole later version, for
/// random insertions and deletions in the sources of `stdlib/` and of ADR 0063.
#[test]
fn adr0072_i1_i2_i3_i3a_reuse_equals_a_whole_parse_for_random_edits() {
    let sources: usize = std::env::var("EMET_ADR0072_SOURCES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(24);
    let steps = 4;
    let corpus = corpus();
    assert!(!corpus.is_empty(), "no sources");
    let mut rng = SplitMix(0x0072_0072);
    for _ in 0..sources {
        let (name, source) = &corpus[rng.below(corpus.len())];
        let mut table = table_of(source);
        for step in 0..steps {
            let next = random_edit(&mut rng, table.text());
            let context = format!("{name} step {step}");
            let reparsed = reparse(table, &next, &backend).expect("reparse");
            assert!(
                reparsed.range_parses + reparsed.full_parses <= 4,
                "{context}: I4 {} range parses and {} whole parses",
                reparsed.range_parses,
                reparsed.full_parses
            );
            let mut reused = reparsed.table;
            assert_same_as_full(&reused, &next, &context);
            assert_prefix_module(&mut reused, &context);
            table = reused;
        }
    }
}

/// ADR 0072 I1, I2, I3: every insertion of a snippet and every deletion of one
/// character in a document with errors where one declaration ends and the next begins. An
/// error there belongs to either of them, and the reuse must not report it twice.
#[test]
fn adr0072_i1_i2_i3_errors_between_two_declarations() {
    for text in ["default (String)\nx }:", "x }}\n}\ny :: Int\n"] {
        for at in 0..=text.len() {
            let insertions = SNIPPETS.iter().map(|s| edit(text, at, at, s));
            let deletions = (at < text.len()).then(|| edit(text, at, at + 1, ""));
            for next in insertions.chain(deletions) {
                for (before, after) in [(text, next.as_str()), (next.as_str(), text)] {
                    let (reparsed, _) = reuse(before, after);
                    assert_same_as_full(&reparsed.table, after, &format!("{before:?}"));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The rows of the boundary table
// ---------------------------------------------------------------------------

/// ADR 0072 I1, I2, I3: one character added to an empty document.
#[test]
fn adr0072_i1_i2_i3_one_character_in_an_empty_document() {
    let (reparsed, calls) = reuse("", "f");
    assert!(calls <= 4);
    assert_same_as_full(&reparsed.table, "f", "empty + 1");
}

/// ADR 0072 I1, I2, I3, I4: a character changed in the first element parses a range with
/// an anchor.
#[test]
fn adr0072_i1_i2_i3_i4_change_in_the_first_element_uses_the_anchor() {
    let before = functions(8);
    let after = edit(&before, 0, 1, "g");
    let (reparsed, calls) = reuse(&before, &after);
    assert_eq!(
        (reparsed.range_parses, reparsed.full_parses, calls),
        (1, 0, 1)
    );
    assert_same_as_full(&reparsed.table, &after, "first element");
}

/// ADR 0072 I1, I3: a character changed in the last element parses to the end.
#[test]
fn adr0072_i1_i3_change_in_the_last_element_parses_to_the_end() {
    let before = functions(8);
    let at = before.rfind("x + 8").expect("x + 8") + 4;
    let after = edit(&before, at, at + 1, "9");
    let (reparsed, calls) = reuse(&before, &after);
    assert_eq!(
        (reparsed.range_parses, reparsed.full_parses, calls),
        (1, 0, 1)
    );
    assert_same_as_full(&reparsed.table, &after, "last element");
}

/// ADR 0072 I1, I2, I4, I5: an unclosed `(` swallows the anchor and the range widens;
/// when the recovery of a syntax error swallows the rest of the document, the whole
/// document is parsed in the end.
#[test]
fn adr0072_i1_i2_i4_i5_unclosed_parenthesis_widens_the_range() {
    let before = functions(12);
    let at = before.find("x + 3").expect("x + 3");
    let after = edit(&before, at, at, "(");
    let (reparsed, calls) = reuse(&before, &after);
    assert!(reparsed.range_parses >= 2, "the range did not widen");
    assert!(calls <= 4, "{calls} parses");
    assert_same_as_full(&reparsed.table, &after, "unclosed (");

    let swallowing = edit(&before, at + 1, at + 1, " ) (");
    let (reparsed, calls) = reuse(&before, &swallowing);
    assert_eq!(
        (reparsed.range_parses, reparsed.full_parses, calls),
        (3, 1, 4)
    );
    assert_same_as_full(&reparsed.table, &swallowing, "unclosed ( after an error");
}

/// ADR 0072 I1, I3: spaces at the head of a line make it continue the element before.
#[test]
fn adr0072_i1_i3_indented_line_continues_the_element_before() {
    let before = "f x = x\n+ 1\ng = 2\nh = 3\ni = 4\n";
    let at = before.find("+ 1").expect("+ 1");
    let after = edit(before, at, at, "  ");
    let (reparsed, calls) = reuse(before, &after);
    assert!(calls <= 4);
    assert_same_as_full(&reparsed.table, &after, "indent");
    let before = functions(6);
    let at = before.find("f03 x").expect("f03 x");
    let after = edit(&before, at, at, "  ");
    let (reparsed, calls) = reuse(&before, &after);
    assert!(calls <= 4);
    assert_same_as_full(&reparsed.table, &after, "indent a declaration");
}

/// ADR 0072 I1, I2, I3: a deletion across two elements.
#[test]
fn adr0072_i1_i2_i3_deletion_across_two_elements() {
    let before = functions(8);
    let start = before.find("x + 3").expect("x + 3");
    let end = before.find("f05 ::").expect("f05 ::") + 3;
    let after = edit(&before, start, end, "");
    let (reparsed, calls) = reuse(&before, &after);
    assert!(calls <= 4);
    assert_same_as_full(&reparsed.table, &after, "delete across");
}

/// ADR 0072 I2, I3: fixing the element with a syntax error removes the error.
#[test]
fn adr0072_i2_i3_fixing_a_syntax_error() {
    let clean = functions(8);
    let at = clean.find("x + 4").expect("x + 4") + 4;
    let broken = edit(&clean, at, at, " )");
    let (reparsed, calls) = reuse(&broken, &clean);
    assert!(calls <= 4);
    assert!(reparsed.table.errors().is_empty());
    assert_same_as_full(&reparsed.table, &clean, "fix");
}

/// ADR 0072 I2, I3, I3a, I4: a syntax error in the middle of a clean document type-checks
/// only the elements before it, with at most four parses.
#[test]
fn adr0072_i2_i3_i3a_i4_syntax_error_in_the_middle() {
    let clean = functions(8);
    let at = clean.find("x + 4").expect("x + 4") + 4;
    let broken = edit(&clean, at, at, " )");
    let (reparsed, calls) = reuse(&clean, &broken);
    assert!(calls <= 4, "{calls} parses");
    assert!(!reparsed.table.errors().is_empty());
    let mut table = reparsed.table;
    assert_same_as_full(&table, &broken, "break");
    assert_prefix_module(&mut table, "break");
    let prefix = parsed_prefix(URI, &mut table);
    let f04 = broken.find("f04 x").expect("f04 x");
    assert_eq!(prefix.prefix_source, &broken[..f04]);
}

// ---------------------------------------------------------------------------
// ADR 0072 I4, I5: counting parser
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

fn notif(method: &str, params: JsonValue) -> JsonValue {
    JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("method".into(), JsonValue::String(method.to_owned())),
        ("params".into(), params),
    ])
}

fn did_open(uri: &str, text: &str) -> JsonValue {
    notif(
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

fn did_change(uri: &str, version: i64, text: &str) -> JsonValue {
    notif(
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

/// The parses that one `didChange` runs, and the notifications it sends.
fn count_did_change(
    server: &mut LspServer,
    uri: &str,
    version: i64,
    text: &str,
) -> (usize, String) {
    CALLS.with(|c| c.set(0));
    let out = server.handle_message(&did_change(uri, version, text));
    let calls = CALLS.with(Cell::get);
    let rendered = out
        .iter()
        .map(emet::json::render_json)
        .collect::<Vec<_>>()
        .join("\n");
    (calls, rendered)
}

fn diagnostics_of_fresh_server(uri: &str, text: &str) -> String {
    let mut fresh = LspServer::new();
    fresh
        .handle_message(&did_open(uri, text))
        .iter()
        .map(emet::json::render_json)
        .collect::<Vec<_>>()
        .join("\n")
        .replace("\"version\":1", "\"version\":V")
}

/// ADR 0072 I4, I5: a counting host parser sees at most four parses per `didChange`, also
/// for documents with syntax errors, and the language server publishes the diagnostics
/// of a server that parsed the whole document.
#[test]
fn adr0072_i4_i5_did_change_parses_at_most_four_times() {
    install_counting_host();
    let uri = "file:///adr0072/bench.emet";
    let bench = std::fs::read_to_string(repo_root().join("tests/fixtures/lsp_bench_202.emet"))
        .expect("lsp_bench_202.emet");
    let mut server = LspServer::new();
    let _ = server.handle_message(&did_open(uri, &bench));

    let line = bench.find("fn050 x = fn049 x + 1").expect("fn050");
    let one_char = edit(&bench, line + 20, line + 21, "2");
    let unclosed = edit(&bench, line + 10, line + 10, "(");
    let swallowing = edit(&bench, line + 10, line + 10, ") (");
    let broken = edit(&bench, line, line + 21, "fn050 x = fn049 x + )");
    let broken_again = edit(&broken, line + 200, line + 201, "9");
    let cases = [
        ("one character", one_char.as_str()),
        ("unclosed (", unclosed.as_str()),
        ("back to the bench", bench.as_str()),
        ("unclosed ( after an error", swallowing.as_str()),
        ("back to the bench again", bench.as_str()),
        ("syntax error", broken.as_str()),
        ("edit after the syntax error", broken_again.as_str()),
        ("fix", bench.as_str()),
    ];
    for (version, (name, text)) in (2..).zip(cases) {
        let (calls, published) = count_did_change(&mut server, uri, version, text);
        assert!(calls <= 4, "{name}: {calls} parses");
        assert_eq!(
            published.replace(&format!("\"version\":{version}"), "\"version\":V"),
            diagnostics_of_fresh_server(uri, text),
            "{name}: diagnostics"
        );
    }
}

/// ADR 0072 I5: the result of a range whose anchor does not match never enters the tree,
/// while an accepted range does. Each range parse marks its first node with its number.
#[test]
fn adr0072_i5_rejected_ranges_do_not_enter_the_tree() {
    let before = functions(12);
    let marks_in = |n: &CstNode| {
        let mut marks = Vec::new();
        let mut stack = vec![n];
        while let Some(m) = stack.pop() {
            if let Some((_, mark)) = m.kind.split_once("MARK") {
                marks.push(mark.parse::<usize>().expect("mark"));
            }
            stack.extend(m.children.iter());
        }
        marks
    };
    let at = before.find("x + 6").expect("x + 6");
    for (name, after) in [
        ("accepted", edit(&before, at + 4, at + 5, "9")),
        ("widened once", edit(&before, at, at, "(")),
        ("whole", edit(&before, at + 1, at + 1, " ) (")),
    ] {
        let calls = Cell::new(0usize);
        let mark = |s: &str| {
            let mut out = backend(s)?;
            calls.set(calls.get() + 1);
            if s != after
                && let Some(first) = out.cst.children.first_mut()
            {
                first.kind = format!("{}MARK{}", first.kind, calls.get());
            }
            Ok(out)
        };
        let reparsed = reparse(table_of(&before), &after, &mark).expect("reparse");
        let marks = marks_in(reparsed.table.cst());
        let expected = if reparsed.full_parses == 0 {
            vec![reparsed.range_parses]
        } else {
            Vec::new()
        };
        assert_eq!(marks, expected, "{name}: marks of the ranges in the tree");
    }
}

/// ADR 0072 (libpeghs format): `PEGHS_CBOR_CST`, or `PEGHS_CBOR` after a -1 from an older
/// libpeghs, gives the tree and the syntax errors of `PEGHS_CBOR`.
#[test]
fn adr0072_libpeghs_cst_format_gives_the_tree_of_cbor() {
    let lib = load_libpeghs(None).expect("libpeghs (set LIBPEGHS)");
    for text in ["", "f x = x + 1\n", "f x = (x +\ng = 1\n"] {
        let cst = lib
            .parse_cst_cbor_bytes(text.as_bytes())
            .expect("PEGHS_CBOR_CST");
        let cbor = lib.parse_cbor_bytes(text.as_bytes()).expect("PEGHS_CBOR");
        assert_eq!(cst.cst, cbor.cst, "{text:?}");
        assert_eq!(cst.errors, cbor.errors, "{text:?}");
        assert!(cst.ast.is_none() || lib.cst_format_rejected(), "{text:?}");
    }
    eprintln!(
        "libpeghs: PEGHS_CBOR_CST {}",
        if lib.cst_format_rejected() {
            "rejected, PEGHS_CBOR used"
        } else {
            "used"
        }
    );
}

/// ADR 0072 A2: the bench input with one syntax error is `lsp_bench_202.emet` with line 102
/// broken, and `lsp-budget.sh` selects it with `syntax-error`.
#[test]
fn adr0072_a2_syntax_error_bench_fixture() {
    let root = repo_root();
    let bench = std::fs::read_to_string(root.join("tests/fixtures/lsp_bench_202.emet"))
        .expect("lsp_bench_202.emet");
    let broken =
        std::fs::read_to_string(root.join("tests/fixtures/lsp_bench_202_syntax_error.txt"))
            .expect("lsp_bench_202_syntax_error.txt");
    let expected: String = bench
        .split_inclusive('\n')
        .enumerate()
        .map(|(i, line)| {
            if i == 101 {
                "fn050 x = fn049 x + )\n"
            } else {
                line
            }
        })
        .collect();
    assert_eq!(broken, expected);
    assert!(!table_of(&broken).errors().is_empty());
    let script =
        std::fs::read_to_string(root.join("scripts/bench/lsp-budget.sh")).expect("lsp-budget.sh");
    assert!(script.contains("syntax-error) fixture_name=lsp_bench_202_syntax_error.txt"));
    let rejected = std::process::Command::new("sh")
        .arg(root.join("scripts/bench/lsp-budget.sh"))
        .args(["didChange", "unknown-fixture"])
        .output()
        .expect("run lsp-budget.sh");
    assert!(!rejected.status.success());
}
