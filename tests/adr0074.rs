//! Emet ADR 0074: recovery from syntax errors does not make the whole module fail.
//!
//! The tests that parse need a real libpeghs (feature `peghs`, `LIBPEGHS` or
//! `PEGHS_LIB_DIR`) and do nothing without one.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use emet::cst::{GRAMMAR_SOURCE, cst_to_module, fuzz_module_root};
use emet::diagnostic::{Diagnostic, DiagnosticBag, DiagnosticCode};
use emet::peg_json::{
    CstElementType, CstNode, LibPegHs, LoadedPegGrammar, PegParseOutput, PegPos, PegRange,
    PegSyntaxError,
};

/// The grammar before Emet ADR 0074, committed as a test fixture for I1.
const GRAMMAR_BEFORE: &str = include_str!("fixtures/adr0074/Emet-before.hpeg");

fn has_real_libpeghs() -> bool {
    cfg!(feature = "peghs")
        || std::env::var_os("LIBPEGHS").is_some_and(|v| !v.is_empty())
        || std::env::var_os("PEGHS_LIB_DIR").is_some_and(|v| !v.is_empty())
}

struct Grammars {
    before: LoadedPegGrammar,
    after: LoadedPegGrammar,
}

fn grammars() -> Option<&'static Grammars> {
    static LOADED: OnceLock<Option<Grammars>> = OnceLock::new();
    LOADED
        .get_or_init(|| {
            has_real_libpeghs().then(|| {
                let lib = LibPegHs::open(None).expect("open libpeghs");
                let load = |src: &str| {
                    lib.load_grammar(src, None, &BTreeMap::new())
                        .expect("load the grammar")
                };
                Grammars {
                    before: load(GRAMMAR_BEFORE),
                    after: load(GRAMMAR_SOURCE),
                }
            })
        })
        .as_ref()
}

/// The `{ cst, ast, errors }` of `src`. The CBOR carries the value of `--format json`
/// and is decoded without the depth limit of the JSON decoder (Emet ADR 0068).
fn parse(grammar: &LoadedPegGrammar, src: &str) -> PegParseOutput {
    grammar
        .parse_cbor_bytes(src.as_bytes())
        .expect("parse with libpeghs")
}

fn root_is_module(out: &PegParseOutput) -> bool {
    out.cst.node_type == CstElementType::Rule && out.cst.kind == "Module"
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

/// The source text of the top-level declarations that hold no syntax error.
fn clean_top_decls<'a>(src: &'a str, out: &PegParseOutput) -> Vec<&'a str> {
    out.cst
        .children
        .iter()
        .filter(|c| c.kind == "TopDecl" && !has_error(c))
        .map(|c| &src[c.range.start.offset..c.range.end.offset])
        .collect()
}

fn diagnostics(src: &str, out: &PegParseOutput) -> Vec<Diagnostic> {
    let mut bag = DiagnosticBag::new();
    let _ = cst_to_module("t.emet", src, &out.cst, &out.errors, &mut bag);
    bag.resolve()
}

/// The byte offsets where `E01009` diagnostics start.
fn e01009_starts(diags: &[Diagnostic]) -> Vec<usize> {
    let code = DiagnosticCode::from_static("E01009");
    diags
        .iter()
        .filter(|d| d.code() == code)
        .map(|d| d.span().range.start)
        .collect()
}

#[test]
fn adr0074_i1_i2_empty_source() {
    let Some(g) = grammars() else { return };
    let out = parse(&g.after, "");
    assert!(root_is_module(&out), "{:?}", out.cst);
    assert!(out.errors.is_empty(), "{:?}", out.errors);
    assert_eq!(out, parse(&g.before, ""));
}

#[test]
fn adr0074_i2_i3_stray_brace_alone() {
    let Some(g) = grammars() else { return };
    let out = parse(&g.after, "}");
    assert!(root_is_module(&out), "{:?}", out.cst);
    let diags = diagnostics("}", &out);
    assert_eq!(e01009_starts(&diags), vec![0], "{diags:?}");
    let d = &diags[0];
    assert_eq!((d.span().line, d.span().column), (1, 1));
    assert_eq!(d.message(), "syntax error");
}

#[test]
fn adr0074_i2_i3_i4_stray_brace_after_import() {
    let Some(g) = grammars() else { return };
    let src = "import std::List}\n\ng :: Int -> Int\ng x = x\n";
    let out = parse(&g.after, src);
    assert!(root_is_module(&out), "{:?}", out.cst);
    let diags = diagnostics(src, &out);
    assert_eq!(e01009_starts(&diags), vec![16], "{diags:?}");
    assert_eq!(
        clean_top_decls(src, &out),
        vec!["import std::List", "g :: Int -> Int", "g x = x"]
    );
}

#[test]
fn adr0074_i2_i4_brace_closed_by_paren() {
    let Some(g) = grammars() else { return };
    let src = "f = {a 1)\n\ng :: Int -> Int\ng x = x\n";
    let out = parse(&g.after, src);
    assert!(root_is_module(&out), "{:?}", out.cst);
    assert!(!out.errors.is_empty());
    assert_eq!(
        clean_top_decls(src, &out),
        vec!["g :: Int -> Int", "g x = x"]
    );
}

#[test]
fn adr0074_i2_paren_reads_across_lines() {
    let Some(g) = grammars() else { return };
    let src = "f = ({a 1)\n\ng :: Int -> Int\ng x = x\n";
    let out = parse(&g.after, src);
    assert!(root_is_module(&out), "{:?}", out.cst);
    assert!(!out.errors.is_empty());
    assert_eq!(clean_top_decls(src, &out), vec!["g x = x"]);
}

#[test]
fn adr0074_i1_i2_unclosed_paren_at_end() {
    let Some(g) = grammars() else { return };
    let out = parse(&g.after, "f = (a");
    assert!(root_is_module(&out), "{:?}", out.cst);
    assert_eq!(out, parse(&g.before, "f = (a"));
}

#[test]
fn adr0074_i2_i3_three_stray_braces() {
    let Some(g) = grammars() else { return };
    let out = parse(&g.after, "}}}");
    assert!(root_is_module(&out), "{:?}", out.cst);
    let diags = diagnostics("}}}", &out);
    assert_eq!(e01009_starts(&diags), vec![0, 1, 2], "{diags:?}");
}

#[test]
fn adr0074_i1_fixture_sources_match_the_grammar_before() {
    let Some(g) = grammars() else { return };
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adr0063/sources");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("read the fixture sources")
        .map(|e| e.expect("fixture entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "emet"))
        .collect();
    paths.sort();
    let compared = paths
        .iter()
        .filter_map(|p| {
            let src = std::fs::read_to_string(p).expect("read a fixture source");
            let before = parse(&g.before, &src);
            before.errors.is_empty().then(|| {
                assert_eq!(
                    parse(&g.after, &src),
                    before,
                    "{} parses differently",
                    p.display()
                );
            })
        })
        .count();
    assert!(compared > 0, "no fixture source without syntax errors");
}

fn pos(offset: usize) -> PegPos {
    PegPos {
        offset,
        line: 1,
        column: offset + 1,
    }
}

fn node(
    node_type: CstElementType,
    kind: &str,
    start: usize,
    end: usize,
    children: Vec<CstNode>,
    text: Option<&str>,
) -> CstNode {
    CstNode {
        node_type,
        kind: kind.to_owned(),
        label: None,
        range: PegRange {
            start: pos(start),
            end: pos(end),
        },
        children,
        text: text.map(str::to_owned),
    }
}

/// A `Module` with an `RBrace` token among its children, directly and inside a
/// `StrayBrace` rule as the grammar writes it, converts without `E01014`.
#[test]
fn adr0074_cst_to_module_accepts_rbrace_in_module() {
    let src = "}}";
    let rbrace = |at: usize| {
        node(
            CstElementType::Token,
            "RBrace",
            at,
            at + 1,
            vec![],
            Some("}"),
        )
    };
    let error = |at: usize| node(CstElementType::Error, "ERROR", at, at, vec![], None);
    let stray = node(
        CstElementType::Rule,
        "StrayBrace",
        1,
        2,
        vec![error(1), rbrace(1)],
        None,
    );
    let root = node(
        CstElementType::Rule,
        "Module",
        0,
        2,
        vec![error(0), rbrace(0), stray],
        None,
    );
    let errors: Vec<PegSyntaxError> = [0, 1]
        .into_iter()
        .map(|at| PegSyntaxError {
            range: PegRange {
                start: pos(at),
                end: pos(at),
            },
            label: Some("e01009".to_owned()),
            message: None,
            expected: vec![],
            rendered: format!("1:{}: parse error", at + 1),
        })
        .collect();
    let mut bag = DiagnosticBag::new();
    let module = cst_to_module("t.emet", src, &root, &errors, &mut bag);
    let diags = bag.resolve();
    assert!(module.is_none());
    let e01014 = DiagnosticCode::from_static("E01014");
    assert!(diags.iter().all(|d| d.code() != e01014), "{diags:?}");
    assert_eq!(e01009_starts(&diags), vec![0, 1], "{diags:?}");
}

/// The body of the `module_root` fuzz target on its seeds and on the inputs of the table.
#[test]
fn adr0074_i2_fuzz_module_root_on_seeds() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fuzz/seeds/module_root");
    let seeds: Vec<Vec<u8>> = std::fs::read_dir(&dir)
        .expect("fuzz/seeds/module_root")
        .map(|e| std::fs::read(e.expect("seed entry").path()).expect("read a seed"))
        .collect();
    assert!(!seeds.is_empty());
    let table: [&[u8]; 7] = [
        b"",
        b"}",
        b"import std::List}\n\ng :: Int -> Int\ng x = x\n",
        b"f = {a 1)\n\ng :: Int -> Int\ng x = x\n",
        b"f = ({a 1)\n\ng :: Int -> Int\ng x = x\n",
        b"f = (a",
        b"}}}",
    ];
    let ran = seeds
        .iter()
        .map(Vec::as_slice)
        .chain(table)
        .filter_map(fuzz_module_root)
        .count();
    if has_real_libpeghs() {
        assert_eq!(ran, seeds.len() + table.len());
    }
    // Sources that `validate_source_bytes` rejects are skipped.
    assert_eq!(fuzz_module_root(b"\xEF\xBB\xBF}"), None);
    assert_eq!(fuzz_module_root(b"f = 1\r\n"), None);
    assert_eq!(fuzz_module_root(b"\xff"), None);
}
