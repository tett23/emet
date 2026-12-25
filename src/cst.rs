//! Conversion of the peg-hs syntax tree of `grammar/Emet.hpeg` into Emet's syntax types (Emet ADR 0063).
//!
//! The grammar has no actions, so peg-hs returns only the lossless syntax tree (`CstNode`).
//! [`cst_to_module`] walks that tree and builds the same [`Module`] and diagnostics as the
//! hand-written parser of `syntax.rs`. Positions come from the byte offsets of the tree and
//! the source text. A tree of an unknown shape is rejected with `E01014`; nothing here panics.

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::numeric::{
    BigInt, BigNat, BigRat, NumericError, NumericValue, parse_nat_literal, parse_numeric_literal,
};
use crate::peg_json::{CstElementType, CstNode, PegSyntaxError};
use crate::syntax::{
    Annotation, AnnotationArg, AnnotationValue, BinOp, CaseBranch, ClassMethodSig, CtorKind,
    DataCtor, Decl, DerivingViaClause, EffectOpSig, EffectRowExpr, EqBody, Expr, FunEq,
    GuardBranch, GuardCond, HandleOpClause, HandleReturnClause, ImportItems, ImportTarget,
    KindExpr, Module, Multiplicity, Pattern, RecordField, RecordUpdateOp, Spanned, TypeArithOp,
    TypeConstraint, TypeExpr, TypeLit, TypeParam, VisibilitySpec, WhereItem,
};
use crate::syntax::{LosslessTokKind, LosslessToken};

/// The text of `grammar/Emet.hpeg`, embedded in the library.
pub const GRAMMAR_SOURCE: &str = include_str!("../grammar/Emet.hpeg");

/// FNV-1a 64-bit hash of a source text, used to name recorded sources and fixtures.
#[must_use]
pub fn source_hash(source: &str) -> u64 {
    source.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Token kinds that carry no syntax: white space, comments, separators and the
/// lexemes that the hand-written lexer dropped with a diagnostic.
const TRIVIA: &[&str] = &[
    "Ws", "Comment", "Pragma", "Nl", "SepNl", "BadNum", "BadDot", "BadStr", "BadChar", "BadSym",
    "BadByte", "Semi",
];

/// A syntax tree that does not have the shape of `grammar/Emet.hpeg`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Malformed(String);

type R<T> = Result<T, Malformed>;

fn malformed<T>(what: impl Into<String>) -> R<T> {
    Err(Malformed(what.into()))
}

fn base_kind(kind: &str) -> &str {
    kind.strip_suffix("_N").unwrap_or(kind)
}

fn is_token(n: &CstNode) -> bool {
    n.node_type == CstElementType::Token
}

fn is_trivia(n: &CstNode) -> bool {
    is_token(n) && TRIVIA.contains(&n.kind.as_str())
}

/// The children of a node without trivia.
fn els(n: &CstNode) -> Vec<&CstNode> {
    n.children.iter().filter(|c| !is_trivia(c)).collect()
}

fn kind_is(n: &CstNode, kind: &str) -> bool {
    base_kind(&n.kind) == kind
}

/// The first token of a node that is not trivia, found without recursion.
fn first_token(n: &CstNode) -> Option<&CstNode> {
    let mut stack = vec![n];
    while let Some(m) = stack.pop() {
        if is_token(m) {
            if !is_trivia(m) {
                return Some(m);
            }
        } else {
            stack.extend(m.children.iter().rev());
        }
    }
    None
}

struct Cx<'a> {
    file: &'a str,
    source: &'a str,
    bag: &'a mut DiagnosticBag,
    /// Conversions computed by [`precompute`], with the diagnostics they reported.
    memo: Memo,
}

/// The conversions of the syntax tree that call each other through the nested syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Conv {
    Expr,
    Type,
    Pattern,
    Kind,
    KindAtom,
    AnnotationValue,
    FunEq,
    WhereClause,
    CaseBranch,
}

/// A computed conversion: the result and the diagnostics reported while computing it.
type Memo = std::collections::HashMap<(usize, Conv), (Box<dyn std::any::Any>, DiagnosticBag)>;

fn node_key(n: &CstNode, conv: Conv) -> (usize, Conv) {
    (std::ptr::from_ref(n) as usize, conv)
}

impl Cx<'_> {
    fn err(&mut self, code: &'static str, span: ByteRange, msg: impl Into<String>) {
        self.bag.push(Diagnostic::error(
            DiagnosticCode::from_static(code),
            Span::from_source(self.file, self.source, span.start, span.end),
            msg,
        ));
    }

    fn range(&self, n: &CstNode) -> R<ByteRange> {
        let (s, e) = (n.range.start.offset, n.range.end.offset);
        if s > e || e > self.source.len() {
            return malformed(format!(
                "range {s}..{e} of `{}` is outside the source",
                n.kind
            ));
        }
        if !self.source.is_char_boundary(s) || !self.source.is_char_boundary(e) {
            return malformed(format!("range {s}..{e} of `{}` splits a character", n.kind));
        }
        Ok(ByteRange::new(s, e))
    }

    fn text<'s>(&'s self, n: &CstNode) -> R<&'s str> {
        let r = self.range(n)?;
        Ok(&self.source[r.start..r.end])
    }

    fn first_start(&self, n: &CstNode) -> R<usize> {
        self.first_tok(n).map_or_else(
            || malformed(format!("`{}` has no token", n.kind)),
            |t| Ok(self.range(t)?.start),
        )
    }

    fn last_end(&self, n: &CstNode) -> R<usize> {
        self.last_tok(n).map_or_else(
            || malformed(format!("`{}` has no token", n.kind)),
            |t| Ok(self.range(t)?.end),
        )
    }

    fn first_tok<'n>(&self, n: &'n CstNode) -> Option<&'n CstNode> {
        first_token(n)
    }

    fn last_tok<'n>(&self, n: &'n CstNode) -> Option<&'n CstNode> {
        let mut stack = vec![n];
        while let Some(m) = stack.pop() {
            if is_token(m) {
                if !is_trivia(m) {
                    return Some(m);
                }
            } else {
                stack.extend(m.children.iter());
            }
        }
        None
    }

    fn whole(&self, n: &CstNode) -> R<ByteRange> {
        Ok(ByteRange::new(self.first_start(n)?, self.last_end(n)?))
    }
}

/// What one conversion of a syntax tree gives.
enum Converted {
    /// The module of a tree without syntax errors.
    Whole(Module),
    /// The declarations without a syntax error of a tree with syntax errors.
    Recovered(Vec<Spanned<Decl>>),
    /// Nothing: the tree is not converted, and the diagnostics say why.
    Nothing,
}

/// Converts the syntax tree and syntax errors of one parse into a [`Module`] and diagnostics.
///
/// Returns the module as `parse_module_recover` does: `None` only when the tree cannot be
/// converted (`E01014`) or the source is rejected before parsing.
pub fn cst_to_module(
    file: &str,
    source: &str,
    cst: &CstNode,
    errors: &[PegSyntaxError],
    bag: &mut DiagnosticBag,
) -> Option<Module> {
    match convert_tree(file, source, cst, errors, bag) {
        Converted::Whole(module) => Some(module),
        Converted::Recovered(_) | Converted::Nothing => None,
    }
}

/// Converts the declarations without a syntax error of one parse into a [`Module`]
/// (Emet ADR 0075).
///
/// Pushes the diagnostics that [`cst_to_module`] pushes. For a tree without syntax errors
/// it returns the module of [`cst_to_module`]; for a tree with syntax errors, the
/// `TopDecl`s that contain no error node, in order; and an empty module when the root of
/// the tree is an error node or the tree cannot be converted.
pub fn cst_to_recovered_module(
    file: &str,
    source: &str,
    cst: &CstNode,
    errors: &[PegSyntaxError],
    bag: &mut DiagnosticBag,
) -> Module {
    match convert_tree(file, source, cst, errors, bag) {
        Converted::Whole(module) => module,
        Converted::Recovered(decls) => Module { decls },
        Converted::Nothing => Module::default(),
    }
}

fn convert_tree(
    file: &str,
    source: &str,
    cst: &CstNode,
    errors: &[PegSyntaxError],
    bag: &mut DiagnosticBag,
) -> Converted {
    let mut cx = Cx {
        file,
        source,
        bag,
        memo: Memo::new(),
    };
    if cst.node_type == CstElementType::Error && !errors.is_empty() {
        // An error that nothing recovered from covers the whole input; the syntax
        // errors carry the diagnostics.
        let _ = lexical_diagnostics(&mut cx, cst).and_then(|()| syntax_errors(&mut cx, errors));
        return Converted::Nothing;
    }
    let result = lexical_diagnostics(&mut cx, cst)
        .and_then(|()| syntax_errors(&mut cx, errors))
        .and_then(|()| nesting_depth(&mut cx, cst))
        .and_then(|deep| {
            if deep {
                malformed_silent()
            } else if errors.is_empty() {
                precompute(&mut cx, cst);
                convert_module(&mut cx, cst).map(Converted::Whole)
            } else {
                // The declarations around a syntax error still report their own
                // diagnostics; `cst_to_module` drops them as `parse_module` drops the
                // module.
                precompute(&mut cx, cst);
                Ok(Converted::Recovered(recovered_decls(&mut cx, cst)))
            }
        });
    match result {
        Ok(converted) => converted,
        Err(Malformed(msg)) if msg.is_empty() => Converted::Nothing,
        Err(_) if !errors.is_empty() => Converted::Nothing,
        Err(Malformed(msg)) => {
            cx.bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01014"),
                Span::new(file, 1, 1, ByteRange::new(0, 0)),
                format!("malformed peg-hs syntax tree: {msg}"),
            ));
            Converted::Nothing
        }
    }
}

/// Parses `source` with the backend of this process and converts the tree, as
/// `syntax::parse_module_recover` does (Emet ADR 0063).
pub fn parse_module_peg(file: &str, source: &str, bag: &mut DiagnosticBag) -> Option<Module> {
    try_parse_module(file, source, bag).unwrap_or_else(|errors| {
        bag.extend_bag(errors);
        None
    })
}

fn convert_parse_output(
    file: &str,
    source: &str,
    out: &crate::peg_json::PegParseOutput,
    bag: &mut DiagnosticBag,
) -> Option<Module> {
    remember_tokens(source, &out.cst);
    cst_to_module(file, source, &out.cst, &out.errors, bag)
}

/// Parses `source` with `backend` and converts the tree without consulting or mutating
/// the process-wide parser callback (Emet ADR 0129).
#[cfg(test)]
pub(crate) fn parse_module_with_backend(
    file: &str,
    source: &str,
    backend: &crate::parser_backend::ParserBackend,
    bag: &mut DiagnosticBag,
) -> Option<Module> {
    match backend.parse(source) {
        Ok(out) => convert_parse_output(file, source, &out, bag),
        Err(errors) => {
            bag.extend_bag(errors);
            None
        }
    }
}

/// Parses `source` with the backend of this process and converts the tree.
///
/// Returns `Err` with the `E01014` diagnostics of the backend when no syntax tree could
/// be obtained, so that callers can tell a missing parser from a syntax error.
pub fn try_parse_module(
    file: &str,
    source: &str,
    bag: &mut DiagnosticBag,
) -> Result<Option<Module>, DiagnosticBag> {
    let out = crate::parser_backend::parse_source(source)?;
    Ok(convert_parse_output(file, source, &out, bag))
}

/// Token kinds of `grammar/Emet.hpeg` that only recovery and rejected lexemes produce;
/// they stand for `Other` tokens. `TEXT` is the text that peg-hs skipped.
const RECOVERY_KINDS: &[&str] = &["TEXT", "Pragma", "BadDot", "BadByte", "BadStr"];

/// The kind of lossless token that a token of the syntax tree stands for: `Ok(None)` for
/// white space, and `Err(())` for a kind that `grammar/Emet.hpeg` does not have.
fn lossless_kind(kind: &str, text: &str) -> Result<Option<LosslessTokKind>, ()> {
    Ok(Some(match kind {
        "Ws" => return Ok(None),
        "Nl" | "SepNl" => LosslessTokKind::Newline,
        "Comment" => LosslessTokKind::Comment(text.trim_end().to_owned()),
        "Lower" | "Upper" | "Wildcard" | "Unit" | "CtxPackage" | "CtxSuper" | "CtxReturn"
        | "DisallowedKw" => LosslessTokKind::Word(text.to_owned()),
        k if k.starts_with("Kw") => LosslessTokKind::Word(text.to_owned()),
        "Num" => LosslessTokKind::Number(text.to_owned()),
        "StrLit" | "CharLit" => LosslessTokKind::Quoted(text.to_owned()),
        "SymQ" | "SymId" => LosslessTokKind::Symbol(text.to_owned()),
        "LParen" => LosslessTokKind::LParen,
        "RParen" => LosslessTokKind::RParen,
        "LBracket" => LosslessTokKind::LBracket,
        "RBracket" => LosslessTokKind::RBracket,
        "LBrace" => LosslessTokKind::LBrace,
        "RBrace" => LosslessTokKind::RBrace,
        "Comma" => LosslessTokKind::Comma,
        "Semi" => LosslessTokKind::Semi,
        "Dot" => LosslessTokKind::Dot,
        "At" => LosslessTokKind::At,
        "ColonColon" | "ColonEq" | "Arrow" | "FatArrow" | "Pow" | "Concat" | "EqEq" | "Neq"
        | "Le" | "Ge" | "AndAnd" | "OrOr" | "Plus" | "Minus" | "Star" | "Slash" | "Percent"
        | "Colon" | "Lt" | "Gt" | "Eq" | "Pipe" | "Question" | "RowOpen" | "RowClose"
        | "Backslash" => LosslessTokKind::Op(text.to_owned()),
        k if RECOVERY_KINDS.contains(&k) => LosslessTokKind::Other(text.to_owned()),
        _ => return Err(()),
    }))
}

/// Splits the text of a token that only recovery produces (`TEXT`, `Bad*`, `Pragma`) at
/// newlines and white space, so that line-based readers still see its newlines.
fn push_other_tokens(out: &mut Vec<LosslessToken>, text: &str, base: usize) {
    let mut run: Option<usize> = None;
    let flush = |out: &mut Vec<LosslessToken>, run: &mut Option<usize>, end: usize| {
        if let Some(start) = run.take() {
            out.push(LosslessToken {
                kind: LosslessTokKind::Other(text[start..end].to_owned()),
                span: ByteRange::new(base + start, base + end),
            });
        }
    };
    for (i, c) in text.char_indices() {
        match c {
            '\n' => {
                flush(out, &mut run, i);
                out.push(LosslessToken {
                    kind: LosslessTokKind::Newline,
                    span: ByteRange::new(base + i, base + i + 1),
                });
            }
            ' ' | '\t' => flush(out, &mut run, i),
            _ => {
                run.get_or_insert(i);
            }
        }
    }
    flush(out, &mut run, text.len());
}

/// The tokens of a syntax tree in source order, as the formatter and the LSP read them
/// (Emet ADR 0063). White space is left out; everything else of the source is kept.
/// A token of a kind that `grammar/Emet.hpeg` does not have becomes `Other`.
pub(crate) fn lossless_tokens(cst: &CstNode) -> Vec<LosslessToken> {
    emet_lossless_tokens(cst, true).unwrap_or_default()
}

/// The tokens of a syntax tree of `grammar/Emet.hpeg`, or `None` when the tree has a token
/// of another kind, such as a tree of another grammar.
pub(crate) fn grammar_lossless_tokens(cst: &CstNode) -> Option<Vec<LosslessToken>> {
    emet_lossless_tokens(cst, false)
}

/// The tree is walked with an explicit stack (Emet ADR 0068).
fn emet_lossless_tokens(cst: &CstNode, lenient: bool) -> Option<Vec<LosslessToken>> {
    let mut out = Vec::new();
    let mut stack = vec![cst];
    while let Some(n) = stack.pop() {
        if !is_token(n) {
            stack.extend(n.children.iter().rev());
            continue;
        }
        let text = n.text.as_deref().unwrap_or("");
        let start = n.range.start.offset;
        match lossless_kind(base_kind(&n.kind), text) {
            Ok(None) => {}
            Ok(Some(LosslessTokKind::Other(_))) => push_other_tokens(&mut out, text, start),
            Ok(Some(kind)) => out.push(LosslessToken {
                kind,
                span: ByteRange::new(start, start + text.len()),
            }),
            Err(()) if lenient => push_other_tokens(&mut out, text, start),
            Err(()) => return None,
        }
    }
    Some(out)
}

type TokenCache = Vec<(u64, usize, std::rc::Rc<Vec<LosslessToken>>)>;

thread_local! {
    /// The tokens of the last few sources parsed on this thread, newest last.
    static TOKEN_CACHE: std::cell::RefCell<TokenCache> = const { std::cell::RefCell::new(Vec::new()) };
}

fn token_key(source: &str) -> (u64, usize) {
    (source_hash(source), source.len())
}

/// Keeps the tokens of a parsed source, so that the formatter and the LSP do not parse
/// the same text again for its tokens.
pub(crate) fn remember_tokens(source: &str, cst: &CstNode) -> std::rc::Rc<Vec<LosslessToken>> {
    const KEEP: usize = 4;
    let key = token_key(source);
    let tokens = std::rc::Rc::new(lossless_tokens(cst));
    TOKEN_CACHE.with_borrow_mut(|c| {
        c.retain(|(h, l, _)| (*h, *l) != key);
        if c.len() >= KEEP {
            c.remove(0);
        }
        c.push((key.0, key.1, tokens.clone()));
    });
    tokens
}

/// The tokens of `source` parsed with the backend of this process, or no tokens when no
/// backend is available. The last few results are kept per thread, since the LSP asks
/// for the tokens of the same document many times.
pub(crate) fn source_tokens(source: &str) -> std::rc::Rc<Vec<LosslessToken>> {
    let key = token_key(source);
    if let Some(hit) = TOKEN_CACHE.with_borrow(|c| {
        c.iter()
            .find(|(h, l, _)| (*h, *l) == key)
            .map(|(_, _, t)| t.clone())
    }) {
        return hit;
    }
    crate::parser_backend::parse_source(source).map_or_else(
        |_| std::rc::Rc::new(Vec::new()),
        |out| remember_tokens(source, &out.cst),
    )
}

/// The tokens of `source` that lie inside `range`, with spans relative to `range.start`.
pub(crate) fn tokens_in(source: &str, range: ByteRange) -> Vec<LosslessToken> {
    source_tokens(source)
        .iter()
        .filter(|t| t.span.start >= range.start && t.span.end <= range.end)
        .map(|t| LosslessToken {
            kind: t.kind.clone(),
            span: ByteRange::new(t.span.start - range.start, t.span.end - range.start),
        })
        .collect()
}

/// Converts one peg-hs output into a module and diagnostics.
pub fn output_to_module(
    file: &str,
    source: &str,
    out: &crate::peg_json::PegParseOutput,
    bag: &mut DiagnosticBag,
) -> Option<Module> {
    cst_to_module(file, source, &out.cst, &out.errors, bag)
}

/// The text of the leaves of a syntax tree concatenated in order, without recursion.
fn leaf_text(root: &CstNode) -> String {
    let mut out = String::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.children.is_empty() {
            out.push_str(n.text.as_deref().unwrap_or(""));
        } else {
            stack.extend(n.children.iter().rev());
        }
    }
    out
}

/// The body of the `cst_fmt` fuzz target: an arbitrary peg-hs CBOR output through
/// [`cst_to_module`] and the formatter (Emet ADR 0070).
///
/// Decodes `bytes` with [`crate::peg_json::decode_peg_cbor`], rebuilds the source from the
/// leaves of the tree, and converts the tree. When a module comes out and
/// [`crate::fmt::format_source_with_cst`] formats the source, the formatted text is
/// formatted again with [`crate::fmt::format_source`]. Returns the formatted text when that
/// second formatting ran, and `None` when an earlier step stopped.
///
/// # Panics
///
/// Panics when formatting the formatted text again does not give the same text.
pub fn fuzz_cst_format(bytes: &[u8]) -> Option<String> {
    const FILE: &str = "fuzz.emet";
    let out = crate::peg_json::decode_peg_cbor(bytes).ok()?;
    let source = leaf_text(&out.cst);
    let mut bag = DiagnosticBag::new();
    cst_to_module(FILE, &source, &out.cst, &out.errors, &mut bag)?;
    let formatted = crate::fmt::format_source_with_cst(FILE, &source, &out.cst).ok()?;
    let reformatted = crate::fmt::format_source(FILE, &formatted).ok();
    assert_eq!(
        reformatted.as_deref(),
        Some(formatted.as_str()),
        "format_source must be idempotent on the output of format_source_with_cst"
    );
    Some(formatted)
}

/// The body of the `module_root` fuzz target: the root of the syntax tree of any source
/// is `Module` (Emet ADR 0074 I2).
///
/// Validates `bytes` with [`crate::syntax::validate_source_bytes`] and parses the source
/// with the default libpeghs and the embedded grammar. Returns `None` without parsing when
/// the bytes are not a valid source or no libpeghs is loaded, and `Some(())` after the
/// check.
///
/// # Panics
///
/// Panics when the root of the syntax tree is not a `Module` rule.
pub fn fuzz_module_root(bytes: &[u8]) -> Option<()> {
    use crate::parser_backend::{Discovery, ParserBackend, select_backend};
    let source =
        crate::syntax::validate_source_bytes("fuzz.emet", bytes, &mut DiagnosticBag::new())?;
    let discovery = Discovery {
        libpeghs: None,
        peg_hs: Some(None),
    };
    let ParserBackend::LibPegHs(grammar) = select_backend(&discovery).ok()? else {
        return None;
    };
    let out = grammar.parse_cbor_bytes(source.as_bytes()).ok()?;
    assert!(
        out.cst.node_type == CstElementType::Rule && out.cst.kind == "Module",
        "the root of the syntax tree is `{}`, not `Module`",
        out.cst.kind
    );
    Some(())
}

/// Diagnostics of the trivia tokens the hand-written lexer reported and dropped, in the
/// order of the source.
fn lexical_diagnostics(cx: &mut Cx<'_>, root: &CstNode) -> R<()> {
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if is_token(n) {
            lexical_diagnostic(cx, n)?;
        } else {
            stack.extend(n.children.iter().rev());
        }
    }
    Ok(())
}

fn lexical_diagnostic(cx: &mut Cx<'_>, n: &CstNode) -> R<()> {
    {
        let r = cx.range(n)?;
        match n.kind.as_str() {
            "Pragma" => {
                let msg = if cx.source[r.start..].starts_with("#pragma") {
                    "compiler pragma directives (`#pragma`) are disallowed in Emet"
                } else {
                    "compiler pragma directives (`{-# ... #-}`) are disallowed in Emet"
                };
                cx.bag.push(
                    Diagnostic::error(
                        DiagnosticCode::from_static("E01015"),
                        Span::from_source(cx.file, cx.source, r.start, r.end),
                        msg,
                    )
                    .with_help(
                        "remove the pragma or use `@ident(...)` declaration annotations for host metadata",
                    ),
                );
            }
            "BadNum" => {
                let lexeme = &cx.source[r.start..r.end];
                cx.err("E01003", r, format!("invalid numeric literal `{lexeme}`"));
            }
            "BadDot" => {
                let lexeme = &cx.source[r.start..r.end];
                cx.err(
                    "E01003",
                    r,
                    format!("invalid numeric literal `{lexeme}` (leading dot is not allowed)"),
                );
            }
            "BadStr" => {
                let _ = lex::quoted(cx, r.start);
            }
            "BadSym" => {
                let _ = lex::quoted(cx, r.start + 1);
            }
            "BadChar" => {
                let _ = lex::char_lit(cx, r.start);
            }
            "BadByte" => {
                let ch = cx.source[r.start..].chars().next().unwrap_or('?');
                cx.err("E01009", r, format!("unexpected character `{ch}`"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The nesting limit of `syntax.rs`, counted in syntax levels (Emet ADR 0068).
const MAX_SYNTAX_DEPTH: usize = crate::syntax::MAX_SYNTAX_DEPTH;

/// The syntax levels that a node of the tree opens for itself: `case`, `perform` and
/// `handle`, which `parse_atom` of `syntax.rs` reads in `with_depth` from the keyword on,
/// and a lambda, whose parameters and body are inside its level (Emet ADR 0079).
fn own_levels(n: &CstNode) -> usize {
    usize::from(matches!(
        base_kind(&n.kind),
        "Case" | "Perform" | "Handle" | "Lambda"
    ))
}

/// The syntax levels that a node opens for each of its children `e` (trivia removed): one
/// for each child that a function of `syntax.rs` reads in `with_depth` or after
/// `enter_depth` (Emet ADR 0068, the table of functions).
fn child_levels(n: &CstNode, e: &[&CstNode]) -> Vec<usize> {
    let tok_at = |i: usize, kinds: &[&str]| {
        e.get(i)
            .is_some_and(|c| is_token(c) && kinds.contains(&c.kind.as_str()))
    };
    let at = |is: &[usize]| (0..e.len()).map(|i| usize::from(is.contains(&i))).collect();
    let rules = |keep: &dyn Fn(&CstNode) -> bool| {
        e.iter()
            .map(|c| usize::from(!is_token(c) && keep(c)))
            .collect()
    };
    match base_kind(&n.kind) {
        // finish_ternary: the true and the false branch.
        "Expr" => at(&[2, 4]),
        // finish_binop: the right operand of `||`, `&&`, `++` and `:`.
        "OrC" | "AndC" | "CatC" | "OrT" | "AndT" | "CatT" => at(&[2]),
        // parse_neg_expr, finish_pow_expr.
        "Unary" if tok_at(0, &["Minus"]) => at(&[1]),
        "Unary" if tok_at(1, &["Pow"]) => at(&[2]),
        // parse_lazy_app and the `lazy` of parse_atom.
        "LazyE" => at(&[1]),
        // parse_assume_expr: the condition and the body.
        "Assume" => at(&[1, 3]),
        // parse_paren_or_tuple_expr, finish_tuple_expr, parse_list_expr; parse_pat_atom
        // for lists and tuples; parse_paren_or_tuple_type, finish_tuple_type;
        // parse_refinement_type: the base type and the predicate.
        "Paren" | "ListE" | "PList" | "PParen" | "TParen" | "Refinement" => rules(&|_| true),
        // parse_type_alias: the type after an effect row.
        "TypeAliasBody" if e.len() == 2 => at(&[1]),
        // parse_effect_annotated_type.
        "EffType" => at(&[1]),
        // parse_dep_fun_type: the parameter and the result type.
        "DepFun" | "QttDepFun" => rules(&|c| !kind_is(c, "EffectRow")),
        // The body of `forall binders. T` (Emet ADR 0076).
        "ForallType" => at(&[e.len().saturating_sub(1)]),
        // finish_fun_type, finish_constrained_type: the type after `->` or `=>`.
        "FunType" if e.len() >= 3 => at(&[e.len() - 1]),
        // parse_type_neg, parse_type_lazy.
        "TApp" if tok_at(0, &["Minus", "KwLazy"]) => at(&[1]),
        // parse_effect_paren_arg: an element that is a type.
        "EffParen" => rules(&|c| els(c).first().is_none_or(|f| !kind_is(f, "EffLit"))),
        // parse_pat: the tail of `:`.
        "Pat" if e.len() == 3 => at(&[2]),
        // parse_pat_app and parse_pat_atom: the pattern after `lazy`.
        "PatApp" | "PLazy" if tok_at(0, &["KwLazy"]) => at(&[1]),
        // parse_record_pat: the pattern after `=`.
        "RecordPatField" => at(&[2]),
        // parse_kind_expr, parse_kind_atom.
        "Kind" => at(&[2]),
        "KindAtom" if e.len() == 3 => at(&[1]),
        // parse_annotation_value: the elements of a list or a tuple.
        "AnnValue" if tok_at(0, &["LBracket", "LParen"]) => rules(&|_| true),
        // parse_fun_eq_after_name: each `where` block.
        "FunEq" => rules(&|c| kind_is(c, "WhereClause")),
        _ => vec![0; e.len()],
    }
}

/// Reports `E01009` where `syntax.rs` exceeds [`MAX_SYNTAX_DEPTH`], at the first token of
/// the syntax whose level exceeds it, and returns whether it did. The tree is walked in
/// the order of the source with an explicit stack.
fn nesting_depth(cx: &mut Cx<'_>, root: &CstNode) -> R<bool> {
    let mut stack = vec![(root, 0usize)];
    while let Some((n, outer)) = stack.pop() {
        if is_token(n) {
            continue;
        }
        let depth = outer + own_levels(n);
        if depth > MAX_SYNTAX_DEPTH {
            let span = match first_token(n) {
                Some(t) => cx.range(t)?,
                None => error_span(cx.source, n.range.start.offset),
            };
            cx.err(
                "E01009",
                span,
                format!("syntax nesting depth exceeds maximum of {MAX_SYNTAX_DEPTH}"),
            );
            return Ok(true);
        }
        let e = els(n);
        let levels = child_levels(n, &e);
        stack.extend(e.iter().zip(levels).rev().map(|(c, l)| (*c, depth + l)));
    }
    Ok(false)
}

/// Diagnostics of the syntax errors of peg-hs. A label names the code; an error without a
/// label is `E01009`.
fn syntax_errors(cx: &mut Cx<'_>, errors: &[PegSyntaxError]) -> R<()> {
    errors.iter().try_for_each(|e| {
        let start = e.range.start.offset;
        if start > cx.source.len() {
            return malformed(format!("syntax error at {start} is outside the source"));
        }
        let code = e.label.as_deref().and_then(label_code).unwrap_or("E01009");
        let span = error_span(cx.source, start);
        let message = e.label.as_deref().map_or_else(
            || e.message.clone().unwrap_or_else(|| e.rendered.clone()),
            label_message,
        );
        cx.err(code, span, message);
        Ok(())
    })
}

/// The message of a label. Errors of one label at one position are one diagnostic.
fn label_message(label: &str) -> String {
    match label.split_once('_').map_or("", |(_, rest)| rest) {
        "trailing" => "unexpected trailing tokens on declaration line".to_owned(),
        "decl" => "expected a declaration".to_owned(),
        "kw" => "disallowed reserved keyword".to_owned(),
        _ => "syntax error".to_owned(),
    }
}

fn label_code(label: &str) -> Option<&'static str> {
    const CODES: &[&str] = &[
        "E01001", "E01002", "E01003", "E01004", "E01006", "E01007", "E01008", "E01009", "E01010",
        "E01011", "E01015", "E02101",
    ];
    let head = label.split('_').next().unwrap_or(label);
    CODES.iter().copied().find(|c| c.eq_ignore_ascii_case(head))
}

/// The span of the token that starts at `start`, as the hand-written parser reports it.
fn error_span(source: &str, start: usize) -> ByteRange {
    let start = start.min(source.len());
    let rest = &source[start..];
    let len = lex::token_len(rest);
    ByteRange::new(start, start + len)
}

/// The lexical checks of string, character and symbol literals, with the codes and
/// positions of the hand-written lexer.
mod lex {
    use super::Cx;
    use crate::diagnostic::ByteRange;

    fn is_ident_cont(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'\''
    }

    /// The length of the token at the start of `rest`, for the span of a syntax error.
    pub(super) fn token_len(rest: &str) -> usize {
        let bytes = rest.as_bytes();
        let Some(&b) = bytes.first() else {
            return 0;
        };
        if b == b'\n' {
            return 1;
        }
        if b.is_ascii_alphanumeric() || b == b'_' {
            return bytes.iter().take_while(|&&c| is_ident_cont(c)).count();
        }
        const TWO: &[&str] = &[
            "::", "->", "=>", "**", "++", "==", "/=", "<=", ">=", "&&", "||", "()",
        ];
        if TWO.iter().any(|t| rest.starts_with(t)) {
            return 2;
        }
        if b == b'"' {
            return quoted_len(rest);
        }
        if b == b':'
            && bytes
                .get(1)
                .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        {
            return 1 + bytes[1..].iter().take_while(|&&c| is_ident_cont(c)).count();
        }
        if b == b':' && bytes.get(1) == Some(&b'"') {
            return 1 + quoted_len(&rest[1..]);
        }
        rest.chars().next().map_or(1, char::len_utf8)
    }

    fn quoted_len(rest: &str) -> usize {
        let bytes = rest.as_bytes();
        let mut pos = 1;
        while pos < bytes.len() {
            match bytes[pos] {
                b'"' => return pos + 1,
                b'\n' => return pos,
                b'\\' => pos += 2,
                _ => pos += 1,
            }
        }
        bytes.len()
    }

    /// Decodes a quoted literal starting at `start` (the opening `"`), reporting `E01002`
    /// and `E01006` as the hand-written lexer does.
    pub(super) fn quoted(cx: &mut Cx<'_>, start: usize) -> Option<String> {
        let src = cx.source;
        let bytes = src.as_bytes();
        let mut pos = start + 1;
        let mut out = String::new();
        while pos < bytes.len() {
            let b = bytes[pos];
            if b == b'"' {
                return Some(out);
            }
            if b == b'\n' {
                cx.err(
                    "E01002",
                    ByteRange::new(start, pos),
                    "unterminated string literal before end of line",
                );
                return None;
            }
            if b == b'\\' {
                let esc_start = pos;
                pos += 1;
                out.push(escape(cx, esc_start, &mut pos)?);
            } else {
                let ch = src[pos..].chars().next()?;
                out.push(ch);
                pos += ch.len_utf8();
            }
        }
        cx.err(
            "E01002",
            ByteRange::new(start, pos),
            "unterminated string literal at end of file",
        );
        None
    }

    /// Decodes a character literal starting at `start` (the opening `'`).
    pub(super) fn char_lit(cx: &mut Cx<'_>, start: usize) -> Option<char> {
        let src = cx.source;
        let bytes = src.as_bytes();
        let mut pos = start + 1;
        let mut chars = Vec::new();
        while pos < bytes.len() {
            let b = bytes[pos];
            if b == b'\'' {
                if chars.len() == 1 {
                    return Some(chars[0]);
                }
                cx.err(
                    "E01006",
                    ByteRange::new(start, pos + 1),
                    "character literal must contain exactly one Unicode scalar value",
                );
                return None;
            }
            if b == b'\n' {
                cx.err(
                    "E01002",
                    ByteRange::new(start, pos),
                    "unterminated character literal before end of line",
                );
                return None;
            }
            if b == b'\\' {
                let esc_start = pos;
                pos += 1;
                chars.push(escape(cx, esc_start, &mut pos)?);
            } else {
                let ch = src[pos..].chars().next()?;
                chars.push(ch);
                pos += ch.len_utf8();
            }
        }
        cx.err(
            "E01002",
            ByteRange::new(start, pos),
            "unterminated character literal at end of file",
        );
        None
    }

    fn escape(cx: &mut Cx<'_>, esc_start: usize, pos: &mut usize) -> Option<char> {
        let src = cx.source;
        let bytes = src.as_bytes();
        let Some(&code) = bytes.get(*pos) else {
            cx.err(
                "E01002",
                ByteRange::new(esc_start, *pos),
                "unterminated escape sequence",
            );
            return None;
        };
        *pos += 1;
        match code {
            b'"' => Some('"'),
            b'\'' => Some('\''),
            b'\\' => Some('\\'),
            b'n' => Some('\n'),
            b't' => Some('\t'),
            b'u' => {
                if bytes.get(*pos) != Some(&b'{') {
                    cx.err(
                        "E01006",
                        ByteRange::new(esc_start, *pos),
                        "expected `{` after `\\u` escape",
                    );
                    return None;
                }
                *pos += 1;
                let hex_start = *pos;
                while *pos < bytes.len() && bytes[*pos] != b'}' && bytes[*pos] != b'\n' {
                    *pos += 1;
                }
                if bytes.get(*pos) != Some(&b'}') {
                    cx.err(
                        "E01006",
                        ByteRange::new(esc_start, *pos),
                        "unterminated `\\u{...}` escape",
                    );
                    return None;
                }
                let hex = &src[hex_start..*pos];
                *pos += 1;
                if hex.is_empty() || hex.len() > 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    cx.err(
                        "E01006",
                        ByteRange::new(esc_start, *pos),
                        format!("invalid Unicode escape `\\u{{{hex}}}`"),
                    );
                    return None;
                }
                let scalar = u32::from_str_radix(hex, 16).ok()?;
                if (0xD800..=0xDFFF).contains(&scalar) || scalar > 0x10_FFFF {
                    cx.err(
                        "E01006",
                        ByteRange::new(esc_start, *pos),
                        format!("invalid Unicode scalar value U+{scalar:04X}"),
                    );
                    return None;
                }
                char::from_u32(scalar)
            }
            other => {
                cx.err(
                    "E01006",
                    ByteRange::new(esc_start, *pos),
                    format!("unsupported escape sequence `\\{}`", other as char),
                );
                None
            }
        }
    }
}

// --- the conversion

fn tok(n: &CstNode, kind: &str) -> bool {
    is_token(n) && n.kind == kind
}

/// A conversion through [`Cx::memo`]: a node that [`precompute`] converted returns the
/// stored result and reports the stored diagnostics, so a conversion calls at most one
/// level of the nested syntax and the call depth does not grow with the nesting.
fn memoized<T: 'static>(
    cx: &mut Cx<'_>,
    n: &CstNode,
    conv: Conv,
    raw: fn(&mut Cx<'_>, &CstNode) -> R<T>,
) -> R<T> {
    match cx.memo.remove(&node_key(n, conv)) {
        Some((value, bag)) => match value.downcast::<R<T>>() {
            Ok(result) => {
                cx.bag.extend_bag(bag);
                *result
            }
            Err(_) => raw(cx, n),
        },
        None => raw(cx, n),
    }
}

fn expr(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<Expr>> {
    memoized(cx, n, Conv::Expr, expr_raw)
}

fn type_expr(cx: &mut Cx<'_>, n: &CstNode) -> R<Option<Spanned<TypeExpr>>> {
    memoized(cx, n, Conv::Type, type_expr_raw)
}

fn pattern(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<Pattern>> {
    memoized(cx, n, Conv::Pattern, pattern_raw)
}

fn kind_expr(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<KindExpr>> {
    memoized(cx, n, Conv::Kind, kind_expr_raw)
}

fn kind_atom(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<KindExpr>> {
    memoized(cx, n, Conv::KindAtom, kind_atom_raw)
}

fn annotation_value(cx: &mut Cx<'_>, n: &CstNode) -> R<AnnotationValue> {
    memoized(cx, n, Conv::AnnotationValue, annotation_value_raw)
}

fn fun_eq(cx: &mut Cx<'_>, n: &CstNode) -> R<FunEq> {
    memoized(cx, n, Conv::FunEq, fun_eq_raw)
}

fn where_clause(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<Vec<Spanned<WhereItem>>>> {
    memoized(cx, n, Conv::WhereClause, where_clause_raw)
}

fn case_branch(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<CaseBranch>> {
    memoized(cx, n, Conv::CaseBranch, case_branch_raw)
}

/// The conversions to compute for a node of `kind`, as the conversion of its parent will
/// ask for them.
fn conversions(kind: &str) -> &'static [Conv] {
    match kind {
        "Expr" | "OrC" | "AndC" | "CmpC" | "CatC" | "OrT" | "AndT" | "CmpT" | "CatT" | "Add"
        | "Mul" | "Unary" | "App" | "LazyE" | "Postfix" | "Paren" | "ListE" | "RecordE"
        | "AnonRecordE" | "QualE" | "ConE" | "VarE" | "ResumeE" | "LitE" | "Case" | "Perform"
        | "Handle" | "Assume" | "Lambda" => &[Conv::Expr],
        "TypeHole" | "EffType" | "QttDepFun" | "DepFun" | "FunType" | "TBin" | "TMul" | "TApp"
        | "TParen" | "TRecord" | "Refinement" | "TUnit" | "TNum" | "TLit" | "TUpper" | "TLower"
        | "ForallType" | "TRowArg" => &[Conv::Type],
        "OrPat" | "Pat" | "PatApp" | "PLazy" | "PatCon" | "PUpper" | "PWild" | "PVar" | "PLit"
        | "PNeg" | "PList" | "PParen" | "AnonRecordPat" => &[Conv::Pattern],
        "Kind" => &[Conv::Kind],
        "KindAtom" => &[Conv::KindAtom],
        "AnnValue" => &[Conv::AnnotationValue],
        "FunEq" => &[Conv::FunEq],
        "WhereClause" => &[Conv::WhereClause],
        "CaseBranch" => &[Conv::CaseBranch],
        _ => &[],
    }
}

fn compute(cx: &mut Cx<'_>, n: &CstNode, conv: Conv) -> Box<dyn std::any::Any> {
    match conv {
        Conv::Expr => Box::new(expr_raw(cx, n)),
        Conv::Type => Box::new(type_expr_raw(cx, n)),
        Conv::Pattern => Box::new(pattern_raw(cx, n)),
        Conv::Kind => Box::new(kind_expr_raw(cx, n)),
        Conv::KindAtom => Box::new(kind_atom_raw(cx, n)),
        Conv::AnnotationValue => Box::new(annotation_value_raw(cx, n)),
        Conv::FunEq => Box::new(fun_eq_raw(cx, n)),
        Conv::WhereClause => Box::new(where_clause_raw(cx, n)),
        Conv::CaseBranch => Box::new(case_branch_raw(cx, n)),
    }
}

/// Converts the nodes of the nested syntax from the leaves up, with an explicit stack,
/// and keeps each result in [`Cx::memo`] (Emet ADR 0068). The conversion of a node then
/// finds the results of its children there, so converting the tree does not recurse as
/// deep as the tree. The diagnostics of each conversion are kept with its result and
/// reported when the result is used, in the order the recursive conversion reports them.
fn precompute(cx: &mut Cx<'_>, root: &CstNode) {
    let mut stack = vec![(root, false)];
    while let Some((n, children_done)) = stack.pop() {
        if is_token(n) {
            continue;
        }
        if !children_done {
            stack.push((n, true));
            stack.extend(n.children.iter().rev().map(|c| (c, false)));
            continue;
        }
        for &conv in conversions(base_kind(&n.kind)) {
            let outer = std::mem::take(cx.bag);
            let value = compute(cx, n, conv);
            let reported = std::mem::replace(cx.bag, outer);
            cx.memo.insert(node_key(n, conv), (value, reported));
        }
    }
}

fn convert_module(cx: &mut Cx<'_>, root: &CstNode) -> R<Module> {
    if root.kind != "Module" || is_token(root) {
        return malformed(format!("root `{}` is not `Module`", root.kind));
    }
    let mut decls = Vec::new();
    for c in els(root) {
        match c.node_type {
            CstElementType::Error => {}
            _ if kind_is(c, "DeclEnd") => {}
            _ if kind_is(c, "TopDecl") => {
                if let Some(d) = top_decl(cx, c)? {
                    decls.push(d);
                }
            }
            _ => return malformed(format!("unexpected `{}` in `Module`", c.kind)),
        }
    }
    Ok(Module { decls })
}

/// Converts the declarations that contain no error node, around syntax errors. A
/// declaration that fails to convert is left out; its diagnostics stay in the bag.
fn recovered_decls(cx: &mut Cx<'_>, root: &CstNode) -> Vec<Spanned<Decl>> {
    els(root)
        .into_iter()
        .filter(|c| kind_is(c, "TopDecl") && !has_error(c))
        .filter_map(|c| top_decl(cx, c).ok().flatten())
        .collect()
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

fn top_decl(cx: &mut Cx<'_>, n: &CstNode) -> R<Option<Spanned<Decl>>> {
    let span = cx.whole(n)?;
    let mut annotations = Vec::new();
    let mut vis = VisibilitySpec::Private;
    let mut body = None;
    for c in els(n) {
        match base_kind(&c.kind) {
            "Annotation" => annotations.push(annotation(cx, c)?),
            "Vis" => vis = visibility(cx, c)?,
            _ if body.is_none() && !is_token(c) => body = Some(c),
            _ => return malformed(format!("unexpected `{}` in `TopDecl`", c.kind)),
        }
    }
    let Some(body) = body else {
        return malformed("`TopDecl` without a declaration");
    };
    let decl = match base_kind(&body.kind) {
        "ImportDecl" => Some(import_decl(cx, body, annotations, vis)?),
        "DataDecl" => data_decl(cx, body, annotations, vis, false)?,
        "NewtypeDecl" => data_decl(cx, body, annotations, vis, true)?,
        "TypeDecl" => type_decl(cx, body, annotations, vis)?,
        "ClassDecl" => class_decl(cx, body, annotations, vis)?,
        "EffectDecl" => effect_decl(cx, body, annotations, vis)?,
        "InstanceDecl" => {
            if vis != VisibilitySpec::Private {
                let kw = cx.range(first_el(body)?)?;
                cx.err(
                    "E01009",
                    ByteRange::new(span.start, kw.end),
                    "visibility modifier is not allowed on `instance` declaration",
                );
            }
            instance_decl(cx, body, annotations)?
        }
        "DefaultDecl" => {
            if vis != VisibilitySpec::Private {
                let kw = cx.range(first_el(body)?)?;
                cx.err(
                    "E01009",
                    ByteRange::new(span.start, kw.end),
                    "visibility modifier is not allowed on `default` declaration",
                );
            }
            default_decl(cx, body, annotations)?
        }
        "TypeSig" => {
            let (name, is_lazy, ty) = sig_parts(cx, body)?;
            ty.map(|ty| Decl::TypeSig {
                annotations,
                vis,
                name,
                is_lazy,
                ty,
            })
        }
        "FunEq" => {
            if vis != VisibilitySpec::Private {
                let name_tok = els(body)
                    .into_iter()
                    .find(|c| tok(c, "Lower"))
                    .map_or_else(|| malformed("`FunEq` without a name"), Ok)?;
                let name_end = cx.range(name_tok)?.end;
                cx.err(
                    "E01009",
                    ByteRange::new(span.start, name_end),
                    "visibility modifier belongs on type signature, not equation",
                );
            }
            let mut eq = fun_eq(cx, body)?;
            eq.annotations = annotations;
            Some(Decl::FunEq(eq))
        }
        other => return malformed(format!("unknown declaration `{other}`")),
    };
    Ok(decl.map(|d| Spanned::new(d, span)))
}

fn first_el(n: &CstNode) -> R<&CstNode> {
    els(n)
        .into_iter()
        .next()
        .map_or_else(|| malformed(format!("empty `{}`", n.kind)), Ok)
}

fn tok_text(cx: &Cx<'_>, n: &CstNode, kind: &str) -> R<String> {
    if !tok(n, kind) {
        return malformed(format!("expected `{kind}`, found `{}`", n.kind));
    }
    Ok(cx.text(n)?.to_owned())
}

fn is_seg(n: &CstNode) -> bool {
    tok(n, "Lower") || tok(n, "Upper") || tok(n, "DisallowedKw") || kind_is(n, "ModSeg")
}

fn seg_text(cx: &Cx<'_>, n: &CstNode) -> R<String> {
    if kind_is(n, "ModSeg") && !is_token(n) {
        return seg_text(cx, first_el(n)?);
    }
    if tok(n, "Lower") || tok(n, "Upper") || tok(n, "DisallowedKw") {
        Ok(cx.text(n)?.to_owned())
    } else {
        malformed(format!("expected a name, found `{}`", n.kind))
    }
}

fn sig_name_text(cx: &Cx<'_>, n: &CstNode) -> R<String> {
    if tok(n, "Lower") || tok(n, "DisallowedKw") {
        Ok(cx.text(n)?.to_owned())
    } else {
        malformed(format!("expected `Lower`, found `{}`", n.kind))
    }
}

// --- annotations and visibility

fn annotation(cx: &mut Cx<'_>, n: &CstNode) -> R<Annotation> {
    let e = els(n);
    let span = cx.whole(n)?;
    let name = tok_text(
        cx,
        e.get(1)
            .copied()
            .map_or_else(|| malformed("annotation name"), Ok)?,
        "Lower",
    )?;
    let mut args = Vec::new();
    if let Some(a) = e.get(2) {
        for c in els(a) {
            if kind_is(c, "AnnArg") {
                args.push(annotation_arg(cx, c)?);
            }
        }
    }
    Ok(Annotation { name, args, span })
}

fn annotation_arg(cx: &mut Cx<'_>, n: &CstNode) -> R<AnnotationArg> {
    let e = els(n);
    match e.as_slice() {
        [k, eq, v] if tok(eq, "Eq") && tok(k, "Lower") => Ok(AnnotationArg {
            key: Some(cx.text(k)?.to_owned()),
            key_quoted: false,
            value: annotation_value(cx, v)?,
        }),
        [k, eq, v] if tok(eq, "Eq") && tok(k, "StrLit") => Ok(AnnotationArg {
            key: Some(string_value(cx, k)?),
            key_quoted: true,
            value: annotation_value(cx, v)?,
        }),
        [v] => Ok(AnnotationArg {
            key: None,
            key_quoted: false,
            value: annotation_value(cx, v)?,
        }),
        _ => malformed("annotation argument"),
    }
}

fn annotation_value_raw(cx: &mut Cx<'_>, n: &CstNode) -> R<AnnotationValue> {
    let e = els(n);
    let Some(first) = e.first() else {
        return malformed("empty annotation value");
    };
    match first.kind.as_str() {
        "Lower" => Ok(AnnotationValue::Ident(cx.text(first)?.to_owned())),
        "Upper" => Ok(match cx.text(first)? {
            "True" => AnnotationValue::Bool(true),
            "False" => AnnotationValue::Bool(false),
            other => AnnotationValue::Ident(other.to_owned()),
        }),
        "Num" => number_annotation(cx, first, false),
        "Minus" => number_annotation(
            cx,
            e.get(1)
                .copied()
                .map_or_else(|| malformed("number after `-`"), Ok)?,
            true,
        ),
        "StrLit" => Ok(AnnotationValue::String(string_value(cx, first)?)),
        "CharLit" => Ok(AnnotationValue::Char(char_value(cx, first)?)),
        "SymQ" | "SymId" => Ok(AnnotationValue::Symbol(symbol_value(cx, first)?)),
        "Unit" => Ok(AnnotationValue::Unit),
        "LBracket" => Ok(AnnotationValue::List(
            e.iter()
                .filter(|c| kind_is(c, "AnnValue"))
                .map(|c| annotation_value(cx, c))
                .collect::<R<_>>()?,
        )),
        "LParen" => {
            let vals: Vec<AnnotationValue> = e
                .iter()
                .filter(|c| kind_is(c, "AnnValue"))
                .map(|c| annotation_value(cx, c))
                .collect::<R<_>>()?;
            let has_comma = e.iter().any(|c| tok(c, "Comma"));
            match (vals.len(), has_comma) {
                (0, _) => Ok(AnnotationValue::Unit),
                (1, false) => Ok(vals.into_iter().next().unwrap_or(AnnotationValue::Unit)),
                _ => Ok(AnnotationValue::Tuple(vals)),
            }
        }
        other => malformed(format!("annotation value `{other}`")),
    }
}

fn number_annotation(cx: &mut Cx<'_>, n: &CstNode, negative: bool) -> R<AnnotationValue> {
    let raw = tok_text(cx, n, "Num")?;
    let span = cx.range(n)?;
    let sign = if negative { "-" } else { "" };
    match parse_numeric_literal(&raw) {
        Ok(NumericValue::Rat(r)) => Ok(AnnotationValue::Rat(if negative { r.negate() } else { r })),
        Ok(n) => {
            let i = n.widen_to_int().expect("an integer");
            Ok(AnnotationValue::Int(if negative { i.negate() } else { i }))
        }
        Err(e) => {
            let kind = if is_rat_lexeme(&raw) {
                "rational"
            } else {
                "integer"
            };
            literal_error(cx, span, &format!("{kind} `{sign}{raw}`"), &e);
            malformed_silent()
        }
    }
}

/// A value the hand-written parser rejects after reporting it; the caller drops the item.
fn malformed_silent<T>() -> R<T> {
    Err(Malformed(String::new()))
}

fn visibility(cx: &mut Cx<'_>, n: &CstNode) -> R<VisibilitySpec> {
    let e = els(n);
    let Some(scope) = e.iter().find(|c| kind_is(c, "VisScope")) else {
        return Ok(VisibilitySpec::Pub);
    };
    let s = els(scope);
    match s.first().map(|c| c.kind.as_str()) {
        Some("CtxPackage") => Ok(VisibilitySpec::PubPackage),
        Some("CtxSuper") => Ok(VisibilitySpec::PubSuper),
        Some("KwIn") => Ok(VisibilitySpec::PubIn(
            s.iter()
                .filter(|c| is_seg(c))
                .map(|c| seg_text(cx, c))
                .collect::<R<_>>()?,
        )),
        _ => malformed("visibility scope"),
    }
}

// --- declarations

fn import_decl(
    cx: &mut Cx<'_>,
    n: &CstNode,
    annotations: Vec<Annotation>,
    vis: VisibilitySpec,
) -> R<Decl> {
    let e = els(n);
    let mut items = ImportItems::Module;
    let mut empty = false;
    let mut target = None;
    for c in e.iter().skip(1) {
        match base_kind(&c.kind) {
            "StrLit" => target = Some(ImportTarget::RelativePath(string_value(cx, c)?)),
            "ImportPath" => {
                let p = els(c);
                let segs = p
                    .iter()
                    .filter(|t| is_seg(t))
                    .map(|t| seg_text(cx, t))
                    .collect::<R<_>>()?;
                if let Some(it) = p.iter().find(|t| kind_is(t, "ImportItems")) {
                    let ie = els(it);
                    items = if ie.first().is_some_and(|t| tok(t, "Star")) {
                        ImportItems::All
                    } else {
                        ImportItems::Named(
                            ie.iter()
                                .filter(|t| is_seg(t))
                                .map(|t| seg_text(cx, t))
                                .collect::<R<_>>()?,
                        )
                    };
                }
                if find(&p, "ImportEmpty").is_some() {
                    empty = true;
                    items = ImportItems::Empty;
                }
                target = Some(ImportTarget::ModulePath(segs));
            }
            "ImportEmpty" => {
                empty = true;
                items = ImportItems::Empty;
            }
            other => return malformed(format!("unexpected `{other}` in import")),
        }
    }
    let Some(target) = target else {
        return malformed("import without a target");
    };
    Ok(Decl::Import {
        annotations,
        vis,
        target,
        items,
        empty,
    })
}

fn type_params(cx: &mut Cx<'_>, n: Option<&CstNode>) -> R<Vec<TypeParam>> {
    let Some(n) = n else {
        return Ok(Vec::new());
    };
    els(n)
        .into_iter()
        .map(|p| {
            let e = els(p);
            match e.as_slice() {
                [name] => Ok(TypeParam::unannotated(tok_text(cx, name, "Lower")?)),
                [_, name, _, kind, _] => Ok(TypeParam {
                    name: tok_text(cx, name, "Lower")?,
                    kind: Some(kind_expr(cx, kind)?),
                }),
                _ => malformed("type parameter"),
            }
        })
        .collect()
}

fn kind_expr_raw(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<KindExpr>> {
    let e = els(n);
    match e.as_slice() {
        [atom] => kind_atom(cx, atom),
        [atom, _, rest] => {
            let lhs = kind_atom(cx, atom)?;
            let rhs = kind_expr(cx, rest)?;
            let span = ByteRange::new(lhs.span.start, rhs.span.end);
            Ok(Spanned::new(
                KindExpr::Arrow(Box::new(lhs), Box::new(rhs)),
                span,
            ))
        }
        _ => malformed("kind"),
    }
}

fn kind_atom_raw(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<KindExpr>> {
    let e = els(n);
    match e.as_slice() {
        [t] if tok(t, "Star") => Ok(Spanned::new(KindExpr::Star, cx.range(t)?)),
        // `Row` is the kind of rows, not a value kind (Emet ADR 0077).
        [t] if tok(t, "Upper") && cx.text(t)? == "Row" => {
            Ok(Spanned::new(KindExpr::Row, cx.range(t)?))
        }
        [t] if tok(t, "Upper") => Ok(Spanned::new(
            KindExpr::Value(cx.text(t)?.to_owned()),
            cx.range(t)?,
        )),
        // A kind variable (Emet ADR 0078).
        [t] if tok(t, "Lower") => Ok(Spanned::new(
            KindExpr::Var(cx.text(t)?.to_owned()),
            cx.range(t)?,
        )),
        [_, inner, _] => kind_expr(cx, inner),
        _ => malformed("kind atom"),
    }
}

fn find<'a>(e: &[&'a CstNode], kind: &str) -> Option<&'a CstNode> {
    e.iter().copied().find(|c| kind_is(c, kind))
}

fn data_decl(
    cx: &mut Cx<'_>,
    n: &CstNode,
    annotations: Vec<Annotation>,
    vis: VisibilitySpec,
    is_newtype: bool,
) -> R<Option<Decl>> {
    let e = els(n);
    let name = tok_text(
        cx,
        e.get(1)
            .copied()
            .map_or_else(|| malformed("data name"), Ok)?,
        "Upper",
    )?;
    let params = type_params(cx, find(&e, "TypeParams"))?;
    let mut ctors = Vec::new();
    if let Some(w) = find(&e, "DataWhere") {
        for c in els(w).into_iter().filter(|c| kind_is(c, "GadtCtor")) {
            let ce = els(c);
            let span = cx.whole(c)?;
            let cname = tok_text(cx, ce[0], "Upper")?;
            let Some(ty) = ce.get(2) else {
                return malformed("GADT constructor without a type");
            };
            let Some(ty) = type_expr(cx, ty)? else {
                continue;
            };
            ctors.push(Spanned::new(
                DataCtor {
                    name: cname,
                    kind: CtorKind::Gadt(ty),
                },
                span,
            ));
        }
    }
    if let Some(eq) = find(&e, "DataEq") {
        for c in els(eq).into_iter().filter(|c| kind_is(c, "DataCtor")) {
            match data_ctor(cx, c)? {
                Some(ctor) => ctors.push(ctor),
                None => return Ok(None),
            }
        }
    }
    if is_newtype && let Some(c) = find(&e, "DataCtor") {
        match data_ctor(cx, c)? {
            Some(ctor) => ctors.push(ctor),
            None => return Ok(None),
        }
    }
    let mut deriving = Vec::new();
    let mut deriving_via = Vec::new();
    for d in e.iter().copied().filter(|c| kind_is(c, "Deriving")) {
        let de = els(d);
        let classes: Vec<String> = de
            .iter()
            .copied()
            .filter(|c| kind_is(c, "DerivingClasses"))
            .flat_map(els)
            .filter(|c| tok(c, "Upper"))
            .map(|c| Ok(cx.text(c)?.to_owned()))
            .collect::<R<_>>()?;
        if let Some(via_idx) = de.iter().position(|c| tok(c, "KwVia")) {
            let Some(via_node) = de.get(via_idx + 1).copied() else {
                return malformed("deriving via without type");
            };
            let Some(via_ty) = type_expr(cx, via_node)? else {
                return Ok(None);
            };
            deriving_via.push(DerivingViaClause {
                classes,
                via: via_ty,
            });
        } else {
            deriving.extend(classes);
        }
    }
    Ok(Some(Decl::Data {
        annotations,
        vis,
        name,
        params,
        ctors,
        deriving,
        deriving_via,
        is_newtype,
    }))
}

fn data_ctor(cx: &mut Cx<'_>, n: &CstNode) -> R<Option<Spanned<DataCtor>>> {
    let e = els(n);
    let span = cx.whole(n)?;
    let name = tok_text(cx, e[0], "Upper")?;
    let Some(body) = e.get(1) else {
        return malformed("constructor without a body");
    };
    let b = els(body);
    let kind = match b.first() {
        Some(t) if tok(t, "ColonColon") => {
            let Some(ty) = type_expr(
                cx,
                b.get(1)
                    .copied()
                    .map_or_else(|| malformed("GADT type"), Ok)?,
            )?
            else {
                return Ok(None);
            };
            CtorKind::Gadt(ty)
        }
        Some(t) if tok(t, "LBrace") => {
            if b.len() == 2 {
                cx.err(
                    "E01011",
                    span,
                    format!("empty record constructor `{name} {{}}` is not allowed"),
                );
                CtorKind::Record(Vec::new())
            } else {
                let mut fields = Vec::new();
                for f in b.iter().filter(|c| kind_is(c, "RecFieldDecl")) {
                    let fe = els(f);
                    let fspan = cx.whole(f)?;
                    let (fvis, rest) = match fe.first() {
                        Some(v) if kind_is(v, "Vis") => (visibility(cx, v)?, &fe[1..]),
                        _ => (VisibilitySpec::Private, &fe[..]),
                    };
                    let [fname, _, fty] = rest else {
                        return malformed("record field");
                    };
                    let Some(ty) = type_expr(cx, fty)? else {
                        return Ok(None);
                    };
                    fields.push(Spanned::new(
                        RecordField {
                            vis: fvis,
                            name: tok_text(cx, fname, "Lower")?,
                            ty,
                        },
                        fspan,
                    ));
                }
                CtorKind::Record(fields)
            }
        }
        _ => {
            let mut args = Vec::new();
            for a in &b {
                match type_expr(cx, a)? {
                    Some(t) => args.push(t),
                    None => return Ok(None),
                }
            }
            CtorKind::Positional(args)
        }
    };
    Ok(Some(Spanned::new(DataCtor { name, kind }, span)))
}

fn type_decl(
    cx: &mut Cx<'_>,
    n: &CstNode,
    annotations: Vec<Annotation>,
    vis: VisibilitySpec,
) -> R<Option<Decl>> {
    let e = els(n);
    let name = tok_text(
        cx,
        e.get(1)
            .copied()
            .map_or_else(|| malformed("type name"), Ok)?,
        "Upper",
    )?;
    let params = type_params(cx, find(&e, "TypeParams"))?;
    let Some(body) = find(&e, "TypeAliasBody") else {
        return malformed("type alias without a body");
    };
    let be = els(body);
    let ty = match be.as_slice() {
        [row] | [row, _]
            if kind_is(row, "EffectRow") && be.get(1).is_none_or(|t| kind_is(t, "TypeHole")) =>
        {
            let span = cx.whole(row)?;
            let effect = effect_row(cx, row)?;
            Spanned::new(
                TypeExpr::EffectAnnotated {
                    effect,
                    ty: Box::new(Spanned::new(TypeExpr::Unit, span)),
                },
                span,
            )
        }
        [row, inner] if kind_is(row, "EffectRow") => {
            let start = cx.first_start(row)?;
            let effect = effect_row(cx, row)?;
            let Some(inner) = type_expr(cx, inner)? else {
                return Ok(None);
            };
            let span = ByteRange::new(start, inner.span.end);
            Spanned::new(
                TypeExpr::EffectAnnotated {
                    effect,
                    ty: Box::new(inner),
                },
                span,
            )
        }
        [t] => match type_expr(cx, t)? {
            Some(t) => t,
            None => return Ok(None),
        },
        _ => return malformed("type alias body"),
    };
    Ok(Some(Decl::TypeAlias {
        annotations,
        vis,
        name,
        params,
        ty,
    }))
}

fn constraints(cx: &mut Cx<'_>, n: Option<&CstNode>) -> R<Option<Vec<Spanned<TypeConstraint>>>> {
    let Some(n) = n else {
        return Ok(Some(Vec::new()));
    };
    let Some(lhs) = els(n).first().copied() else {
        return malformed("constraints");
    };
    match type_expr(cx, lhs)? {
        Some(t) => to_constraints(cx, t),
        None => Ok(None),
    }
}

fn to_constraints(
    cx: &mut Cx<'_>,
    expr: Spanned<TypeExpr>,
) -> R<Option<Vec<Spanned<TypeConstraint>>>> {
    let items = match expr.node {
        TypeExpr::Tuple(items) => items,
        other => vec![Spanned::new(other, expr.span)],
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let span = item.span;
        let mut args = Vec::new();
        let mut cur = item.node;
        while let TypeExpr::App(f, a) = cur {
            args.push(*a);
            cur = f.node;
        }
        args.reverse();
        if let TypeExpr::Con(class_name) = cur {
            out.push(Spanned::new(TypeConstraint { class_name, args }, span));
        } else {
            cx.err(
                "E01009",
                span,
                "expected type class constraint `Class arg...`",
            );
            return Ok(None);
        }
    }
    Ok(Some(out))
}

fn class_decl(
    cx: &mut Cx<'_>,
    n: &CstNode,
    annotations: Vec<Annotation>,
    vis: VisibilitySpec,
) -> R<Option<Decl>> {
    let e = els(n);
    let Some(supers) = constraints(cx, find(&e, "Constraints"))? else {
        return Ok(None);
    };
    let name_tok = e
        .iter()
        .find(|c| tok(c, "Upper"))
        .map_or_else(|| malformed("class name"), Ok)?;
    let name = cx.text(name_tok)?.to_owned();
    let params = type_params(cx, find(&e, "TypeParams"))?;
    let mut methods = Vec::new();
    let mut defaults = Vec::new();
    if let Some(body) = find(&e, "ClassBody") {
        for item in els(body) {
            let span = cx.whole(item)?;
            match base_kind(&item.kind) {
                "MethodSig" => {
                    let (mname, _, ty) = sig_parts(cx, item)?;
                    if let Some(ty) = ty {
                        methods.push(Spanned::new(ClassMethodSig { name: mname, ty }, span));
                    }
                }
                "FunEq" => defaults.push(Spanned::new(fun_eq(cx, item)?, span)),
                other => return malformed(format!("class item `{other}`")),
            }
        }
    }
    Ok(Some(Decl::Class {
        annotations,
        vis,
        supers,
        name,
        params,
        methods,
        defaults,
    }))
}

fn effect_decl(
    cx: &mut Cx<'_>,
    n: &CstNode,
    annotations: Vec<Annotation>,
    vis: VisibilitySpec,
) -> R<Option<Decl>> {
    let e = els(n);
    let name = tok_text(
        cx,
        e.get(1)
            .copied()
            .map_or_else(|| malformed("effect name"), Ok)?,
        "Upper",
    )?;
    let params = type_params(cx, find(&e, "TypeParams"))?;
    let mut ops = Vec::new();
    if let Some(body) = find(&e, "EffectBody") {
        for item in els(body) {
            let span = cx.whole(item)?;
            let (op, _, ty) = sig_parts(cx, item)?;
            if let Some(ty) = ty {
                ops.push(Spanned::new(EffectOpSig { name: op, ty }, span));
            }
        }
    }
    Ok(Some(Decl::Effect {
        annotations,
        vis,
        name,
        params,
        ops,
    }))
}

fn instance_decl(cx: &mut Cx<'_>, n: &CstNode, annotations: Vec<Annotation>) -> R<Option<Decl>> {
    let e = els(n);
    let Some(constraints) = constraints(cx, find(&e, "Constraints"))? else {
        return Ok(None);
    };
    let Some(name_at) = e.iter().position(|c| tok(c, "Upper")) else {
        return malformed("instance class name");
    };
    let class_name = cx.text(e[name_at])?.to_owned();
    let mut args = Vec::new();
    for a in e[name_at + 1..]
        .iter()
        .take_while(|c| !is_token(c) && !kind_is(c, "InstanceBody"))
    {
        match type_expr(cx, a)? {
            Some(t) => args.push(t),
            None => return Ok(None),
        }
    }
    let mut methods = Vec::new();
    if let Some(body) = find(&e, "InstanceBody") {
        for item in els(body) {
            let span = cx.whole(item)?;
            methods.push(Spanned::new(fun_eq(cx, item)?, span));
        }
    }
    Ok(Some(Decl::Instance {
        annotations,
        constraints,
        class_name,
        args,
        methods,
    }))
}

fn default_decl(cx: &mut Cx<'_>, n: &CstNode, annotations: Vec<Annotation>) -> R<Option<Decl>> {
    let e = els(n);
    let Some(body) = find(&e, "DefaultTypes") else {
        return malformed("default without types");
    };
    let mut types = Vec::new();
    for t in els(body).into_iter().filter(|c| !is_token(c)) {
        match type_expr(cx, t)? {
            Some(t) => types.push(t),
            None => return Ok(None),
        }
    }
    Ok(Some(Decl::Default { annotations, types }))
}

/// The parts of `lazy? name :: type`: the name, whether it is lazy, and the type.
fn sig_parts(cx: &mut Cx<'_>, n: &CstNode) -> R<(String, bool, Option<Spanned<TypeExpr>>)> {
    let e = els(n);
    let is_lazy = e.first().is_some_and(|c| tok(c, "KwLazy"));
    let rest = if is_lazy { &e[1..] } else { &e[..] };
    match rest {
        [name, _, ty] => Ok((sig_name_text(cx, name)?, is_lazy, type_expr(cx, ty)?)),
        [name, _] => Ok((sig_name_text(cx, name)?, is_lazy, None)),
        _ => malformed("signature"),
    }
}

fn parse_mult_lit(cx: &Cx<'_>, n: &CstNode) -> R<Multiplicity> {
    let r = cx.range(n)?;
    let text = cx.source[r.start..r.end].trim();
    match text {
        "0" => Ok(Multiplicity::Zero),
        "1" => Ok(Multiplicity::One),
        "ω" | "w" => Ok(Multiplicity::Many),
        other => malformed(format!("unknown multiplicity `{other}`")),
    }
}

fn with_body(cx: &mut Cx<'_>, n: &CstNode) -> R<EqBody> {
    let e = els(n);
    let mut scrutinee = None;
    let mut branches = Vec::new();
    for c in e {
        if is_token(c) {
            continue;
        }
        if kind_is(c, "CaseBody") {
            for b in els(c).into_iter().filter(|x| kind_is(x, "CaseBranch")) {
                branches.push(case_branch(cx, b)?);
            }
        } else if scrutinee.is_none() {
            scrutinee = Some(expr(cx, c)?);
        }
    }
    let Some(scrutinee) = scrutinee else {
        return malformed("`with` abstraction without scrutinee");
    };
    Ok(EqBody::With {
        scrutinee: Box::new(scrutinee),
        branches,
    })
}

fn fun_eq_raw(cx: &mut Cx<'_>, n: &CstNode) -> R<FunEq> {
    let e = els(n);
    let is_lazy = e.first().is_some_and(|c| tok(c, "KwLazy"));
    let rest = if is_lazy { &e[1..] } else { &e[..] };
    let Some((name_tok, rest)) = rest.split_first() else {
        return malformed("equation without a name");
    };
    let name = tok_text(cx, name_tok, "Lower")?;
    let mut params = Vec::new();
    let mut body = None;
    let mut where_clauses = Vec::new();
    for c in rest {
        match base_kind(&c.kind) {
            "Params" => {
                for p in els(c) {
                    params.push(pattern(cx, p)?);
                }
            }
            "EqBody" => body = Some(eq_body(cx, c, "Eq")?),
            "WithBody" => body = Some(with_body(cx, c)?),
            "WhereClause" => where_clauses.push(where_clause(cx, c)?),
            other => return malformed(format!("unexpected `{other}` in equation")),
        }
    }
    if where_clauses.len() > 1 {
        cx.err(
            "E01008",
            where_clauses[1].span,
            "multiple `where` clauses on a single equation are not allowed",
        );
    }
    let Some(body) = body else {
        return malformed("equation without a body");
    };
    Ok(FunEq {
        annotations: Vec::new(),
        name,
        is_lazy,
        params,
        body,
        where_clauses,
    })
}

/// The body `= expr` or the guards of an equation or a case branch; `sep` is the token
/// between a guard and its expression.
fn eq_body(cx: &mut Cx<'_>, n: &CstNode, sep: &str) -> R<EqBody> {
    let e = els(n);
    match e.as_slice() {
        [t, x] if tok(t, sep) => Ok(EqBody::Simple(expr(cx, x)?)),
        guards => Ok(EqBody::Guarded(
            guards
                .iter()
                .map(|g| guard_branch(cx, g))
                .collect::<R<_>>()?,
        )),
    }
}

fn guard_branch(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<GuardBranch>> {
    let e = els(n);
    let span = cx.whole(n)?;
    let [_, cond, _, body] = e.as_slice() else {
        return malformed("guard");
    };
    let ce = els(cond);
    let cond = match ce.as_slice() {
        [t] if tok(t, "KwOtherwise") => Spanned::new(GuardCond::Otherwise, cx.range(t)?),
        [x] => {
            let x = expr(cx, x)?;
            let sp = x.span;
            Spanned::new(GuardCond::Expr(x), sp)
        }
        _ => return malformed("guard condition"),
    };
    Ok(Spanned::new(
        GuardBranch {
            cond,
            body: expr(cx, body)?,
        },
        span,
    ))
}

fn where_clause_raw(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<Vec<Spanned<WhereItem>>>> {
    let span = cx.whole(n)?;
    let e = els(n);
    let Some(body) = find(&e, "WhereBody") else {
        return malformed("where clause without a body");
    };
    let mut items = Vec::new();
    for item in els(body) {
        let ispan = cx.whole(item)?;
        match base_kind(&item.kind) {
            "WhereSig" => {
                let (name, is_lazy, ty) = sig_parts(cx, item)?;
                if let Some(ty) = ty {
                    items.push(Spanned::new(WhereItem::Sig { name, is_lazy, ty }, ispan));
                }
            }
            "FunEq" => {
                let eq = fun_eq(cx, item)?;
                for wc in &eq.where_clauses {
                    cx.err(
                        "E01008",
                        wc.span,
                        "nested `where` inside a `where` binding is not allowed",
                    );
                }
                items.push(Spanned::new(WhereItem::Eq(eq), ispan));
            }
            other => return malformed(format!("where item `{other}`")),
        }
    }
    Ok(Spanned::new(items, span))
}

// --- types

/// Converts a type node. `None` is a type the hand-written parser drops without a diagnostic.
fn type_expr_raw(cx: &mut Cx<'_>, n: &CstNode) -> R<Option<Spanned<TypeExpr>>> {
    let e = els(n);
    let k = base_kind(&n.kind);
    let t = match k {
        "TypeHole" => return Ok(None),
        "ForallType" => {
            let start = cx.first_start(n)?;
            let Some((body, rest)) = e.split_last() else {
                return malformed("forall type");
            };
            let mut binders = Vec::new();
            for b in rest.iter().filter(|c| kind_is(c, "ForallBinder")) {
                let be = els(b);
                binders.push(match be.as_slice() {
                    [name] => TypeParam::unannotated(tok_text(cx, name, "Lower")?),
                    [_, name, _, kind, _] => TypeParam {
                        name: tok_text(cx, name, "Lower")?,
                        kind: Some(kind_expr(cx, kind)?),
                    },
                    _ => return malformed("forall binder"),
                });
            }
            if binders.is_empty() {
                return malformed("forall without binders");
            }
            let Some(body) = type_expr(cx, body)? else {
                return Ok(None);
            };
            let span = ByteRange::new(start, body.span.end);
            Spanned::new(
                TypeExpr::Forall {
                    binders,
                    ty: Box::new(body),
                },
                span,
            )
        }
        "EffType" => {
            let [row, inner] = e.as_slice() else {
                return malformed("effect-annotated type");
            };
            let start = cx.first_start(row)?;
            let effect = effect_row(cx, row)?;
            let Some(inner) = type_expr(cx, inner)? else {
                return Ok(None);
            };
            let span = ByteRange::new(start, inner.span.end);
            Spanned::new(
                TypeExpr::EffectAnnotated {
                    effect,
                    ty: Box::new(inner),
                },
                span,
            )
        }
        "QttDepFun" => {
            let start = cx.first_start(n)?;
            let mult = parse_mult_lit(
                cx,
                e.get(1)
                    .copied()
                    .map_or_else(|| malformed("QTT multiplicity"), Ok)?,
            )?;
            let name = tok_text(
                cx,
                e.get(2)
                    .copied()
                    .map_or_else(|| malformed("dependent parameter"), Ok)?,
                "Lower",
            )?;
            let Some(param) = type_expr(
                cx,
                e.get(4)
                    .copied()
                    .map_or_else(|| malformed("dependent parameter type"), Ok)?,
            )?
            else {
                return Ok(None);
            };
            let (effect, ret) = match &e[7..] {
                [row, ret] => (Some(effect_row(cx, row)?), *ret),
                [ret] => (None, *ret),
                _ => return malformed("QTT dependent function type"),
            };
            let Some(ret) = type_expr(cx, ret)? else {
                return Ok(None);
            };
            let span = ByteRange::new(start, ret.span.end);
            Spanned::new(
                TypeExpr::DepFun {
                    multiplicity: mult,
                    param_name: name,
                    param: Box::new(param),
                    effect,
                    ret: Box::new(ret),
                },
                span,
            )
        }
        "DepFun" => {
            let start = cx.first_start(n)?;
            let has_mult = e.get(1).is_some_and(|c| kind_is(c, "MultLit"));
            let mult = if has_mult {
                parse_mult_lit(cx, e[1])?
            } else {
                Multiplicity::Many
            };
            let off = usize::from(has_mult);
            let name = tok_text(
                cx,
                e.get(1 + off)
                    .copied()
                    .map_or_else(|| malformed("dependent parameter"), Ok)?,
                "Lower",
            )?;
            let Some(param) = type_expr(
                cx,
                e.get(3 + off)
                    .copied()
                    .map_or_else(|| malformed("dependent parameter type"), Ok)?,
            )?
            else {
                return Ok(None);
            };
            let (effect, ret) = match &e[6 + off..] {
                [row, ret] => (Some(effect_row(cx, row)?), *ret),
                [ret] => (None, *ret),
                _ => return malformed("dependent function type"),
            };
            let Some(ret) = type_expr(cx, ret)? else {
                return Ok(None);
            };
            let span = ByteRange::new(start, ret.span.end);
            Spanned::new(
                TypeExpr::DepFun {
                    multiplicity: mult,
                    param_name: name,
                    param: Box::new(param),
                    effect,
                    ret: Box::new(ret),
                },
                span,
            )
        }
        "FunType" => match e.as_slice() {
            [lhs] => return type_expr(cx, lhs),
            [lhs, op, rest @ ..] => {
                let Some(lhs) = type_expr(cx, lhs)? else {
                    return Ok(None);
                };
                if tok(op, "FatArrow") {
                    let [rhs] = rest else {
                        return malformed("constrained type");
                    };
                    let Some(constraints) = to_constraints(cx, lhs)? else {
                        return Ok(None);
                    };
                    let Some(rhs) = type_expr(cx, rhs)? else {
                        return Ok(None);
                    };
                    let start = constraints.first().map_or(rhs.span.start, |c| c.span.start);
                    let span = ByteRange::new(start, rhs.span.end);
                    Spanned::new(
                        TypeExpr::Constrained {
                            constraints,
                            ty: Box::new(rhs),
                        },
                        span,
                    )
                } else {
                    let multiplicity = if kind_is(op, "MultArrow") {
                        if let Some(m) = els(op).into_iter().find(|c| kind_is(c, "MultLit")) {
                            parse_mult_lit(cx, m)?
                        } else {
                            Multiplicity::Many
                        }
                    } else {
                        Multiplicity::Many
                    };
                    let (effect, rhs) = match rest {
                        [row, rhs] => (Some(effect_row(cx, row)?), *rhs),
                        [rhs] => (None, *rhs),
                        [] => return Ok(None),
                        _ => return malformed("function type"),
                    };
                    let Some(rhs) = type_expr(cx, rhs)? else {
                        return Ok(None);
                    };
                    let span = ByteRange::new(lhs.span.start, rhs.span.end);
                    Spanned::new(
                        TypeExpr::Fun {
                            multiplicity,
                            param: Box::new(lhs),
                            effect,
                            ret: Box::new(rhs),
                        },
                        span,
                    )
                }
            }
            [] => return malformed("empty function type"),
        },
        "TBin" | "TMul" => {
            let Some((first, rest)) = e.split_first() else {
                return malformed("type operator");
            };
            let Some(mut acc) = type_expr(cx, first)? else {
                return Ok(None);
            };
            for pair in rest.chunks(2) {
                let [op, rhs] = pair else {
                    return malformed("type operator operand");
                };
                let op = match op.kind.as_str() {
                    "Plus" => TypeArithOp::Add,
                    "Minus" => TypeArithOp::Sub,
                    "Star" => TypeArithOp::Mul,
                    other => return malformed(format!("type operator `{other}`")),
                };
                let Some(rhs) = type_expr(cx, rhs)? else {
                    return Ok(None);
                };
                let span = ByteRange::new(acc.span.start, rhs.span.end);
                acc = Spanned::new(
                    TypeExpr::Arith {
                        op,
                        lhs: Box::new(acc),
                        rhs: Box::new(rhs),
                    },
                    span,
                );
            }
            acc
        }
        "TApp" => match e.as_slice() {
            [m, inner] if tok(m, "Minus") => {
                let start = cx.range(m)?.start;
                let Some(inner) = type_expr(cx, inner)? else {
                    return Ok(None);
                };
                let span = ByteRange::new(start, inner.span.end);
                match inner.node {
                    TypeExpr::IntLit(v) => Spanned::new(TypeExpr::IntLit(v.negate()), span),
                    node => Spanned::new(
                        TypeExpr::Arith {
                            op: TypeArithOp::Sub,
                            lhs: Box::new(Spanned::new(TypeExpr::IntLit(BigInt::zero()), span)),
                            rhs: Box::new(Spanned::new(node, inner.span)),
                        },
                        span,
                    ),
                }
            }
            [l, inner] if tok(l, "KwLazy") => {
                let start = cx.range(l)?.start;
                let Some(inner) = type_expr(cx, inner)? else {
                    return Ok(None);
                };
                let span = ByteRange::new(start, inner.span.end);
                Spanned::new(TypeExpr::Lazy(Box::new(inner)), span)
            }
            [first, rest @ ..] => {
                let Some(mut acc) = type_expr(cx, first)? else {
                    return Ok(None);
                };
                for a in rest {
                    let Some(arg) = type_expr(cx, a)? else {
                        return Ok(None);
                    };
                    let span = ByteRange::new(acc.span.start, arg.span.end);
                    acc = Spanned::new(TypeExpr::App(Box::new(acc), Box::new(arg)), span);
                }
                acc
            }
            [] => return malformed("empty type application"),
        },
        // A row argument `(<E1, E2 | e>)` (Emet ADR 0077).
        "TRowArg" => {
            let Some(row) = find(&e, "EffectRow") else {
                return malformed("row argument");
            };
            Spanned::new(TypeExpr::RowArg(effect_row(cx, row)?), cx.whole(n)?)
        }
        "TParen" => {
            let items: Vec<&CstNode> = e.iter().copied().filter(|c| !is_token(c)).collect();
            let mut tys = Vec::with_capacity(items.len());
            for i in items {
                match type_expr(cx, i)? {
                    Some(t) => tys.push(t),
                    None => return Ok(None),
                }
            }
            if e.iter().any(|c| tok(c, "Comma")) {
                Spanned::new(TypeExpr::Tuple(tys), cx.whole(n)?)
            } else {
                match tys.into_iter().next() {
                    Some(t) => t,
                    None => return malformed("empty parenthesized type"),
                }
            }
        }
        "TRecord" => {
            let span = cx.whole(n)?;
            let mut fields = Vec::new();
            for f in e.iter().copied().filter(|c| kind_is(c, "RecTypeField")) {
                let fe = els(f);
                let [fname, _, fty] = fe.as_slice() else {
                    return malformed("record type field");
                };
                let Some(ty) = type_expr(cx, fty)? else {
                    return Ok(None);
                };
                fields.push((tok_text(cx, fname, "Lower")?, ty));
            }
            let tail = if let Some(pipe_pos) = e.iter().position(|c| tok(c, "Pipe")) {
                let Some(t) = e.get(pipe_pos + 1).copied() else {
                    return malformed("record row tail");
                };
                Some(Spanned::new(tok_text(cx, t, "Lower")?, cx.range(t)?))
            } else {
                None
            };
            Spanned::new(TypeExpr::Record { fields, tail }, span)
        }
        "Refinement" => {
            let span = cx.whole(n)?;
            let [_, var, _, base, _, pred, _] = e.as_slice() else {
                return malformed("refinement type");
            };
            let Some(base) = type_expr(cx, base)? else {
                return Ok(None);
            };
            Spanned::new(
                TypeExpr::Refined {
                    var: tok_text(cx, var, "Lower")?,
                    base: Box::new(base),
                    pred: Box::new(expr(cx, pred)?),
                },
                span,
            )
        }
        "TUnit" => Spanned::new(TypeExpr::Unit, cx.whole(n)?),
        "TNum" => {
            let t = first_el(n)?;
            let raw = tok_text(cx, t, "Num")?;
            if is_rat_lexeme(&raw) {
                return non_effect_literal(cx, n);
            }
            let v = int_literal(cx, t, &raw)?;
            Spanned::new(TypeExpr::IntLit(v), cx.range(t)?)
        }
        "TLit" => return non_effect_literal(cx, n),
        "TUpper" | "TLower" => {
            let span = cx.whole(n)?;
            let segs: Vec<String> = e
                .iter()
                .filter(|c| is_seg(c))
                .map(|c| seg_text(cx, c))
                .collect::<R<_>>()?;
            match (segs.as_slice(), k) {
                ([one], "TUpper") if one == "Unit" => Spanned::new(TypeExpr::Unit, span),
                ([one], "TUpper") => Spanned::new(TypeExpr::Con(one.clone()), span),
                ([one], _) => Spanned::new(TypeExpr::Var(one.clone()), span),
                _ => Spanned::new(TypeExpr::QualifiedCon(segs), span),
            }
        }
        other => return malformed(format!("unknown type `{other}`")),
    };
    Ok(Some(t))
}

/// A literal in a type outside an effect row element: kept, and reported (Emet ADR 0064).
fn non_effect_literal(cx: &mut Cx<'_>, n: &CstNode) -> R<Option<Spanned<TypeExpr>>> {
    let Some(lit) = effect_lit(cx, n)? else {
        return Ok(None);
    };
    cx.err(
        "E01009",
        lit.span,
        "a non-integer literal can appear only as the argument of an effect row element",
    );
    Ok(Some(lit))
}

/// A literal argument `"s"`, `'c'`, `1`, `1.5`, `-1` or `:s` of an effect row element.
fn effect_lit(cx: &mut Cx<'_>, n: &CstNode) -> R<Option<Spanned<TypeExpr>>> {
    let e = els(n);
    let (neg, t) = match e.as_slice() {
        [m, t] if tok(m, "Minus") => (true, *t),
        [t] => (false, *t),
        _ => return malformed("effect literal"),
    };
    let span = ByteRange::new(cx.first_start(n)?, cx.range(t)?.end);
    let node = match t.kind.as_str() {
        "StrLit" if !neg => TypeExpr::Lit(TypeLit::Str(string_value(cx, t)?)),
        "CharLit" if !neg => TypeExpr::Lit(TypeLit::Char(char_value(cx, t)?)),
        "SymQ" | "SymId" if !neg => TypeExpr::Lit(TypeLit::Symbol(symbol_value(cx, t)?)),
        "Num" => {
            let raw = cx.text(t)?.to_owned();
            if is_rat_lexeme(&raw) {
                match BigRat::from_literal(&raw) {
                    Ok(r) => TypeExpr::Lit(TypeLit::Rat(if neg { r.negate() } else { r })),
                    Err(err) => {
                        literal_error(cx, span, &format!("rational `{raw}`"), &err);
                        return Ok(None);
                    }
                }
            } else {
                let v = int_literal(cx, t, &raw)?;
                TypeExpr::IntLit(if neg { v.negate() } else { v })
            }
        }
        _ => return malformed("effect literal"),
    };
    Ok(Some(Spanned::new(node, span)))
}

/// An effect row element `E`, `E arg ...` or `E lit` (Emet ADR 0064). It takes at most
/// one literal argument other than integers.
fn effect_elem(cx: &mut Cx<'_>, n: &CstNode) -> R<Option<Spanned<TypeExpr>>> {
    let e = els(n);
    let Some((first, rest)) = e.split_first() else {
        return malformed("effect row element");
    };
    let Some(mut base) = type_expr(cx, first)? else {
        return Ok(None);
    };
    let mut lit_args = 0usize;
    let mut non_int_lit = false;
    for a in rest {
        let arg = match base_kind(&a.kind) {
            "EffLit" => effect_lit(cx, a)?,
            "EffParen" => effect_paren(cx, a)?,
            _ => type_expr(cx, a)?,
        };
        let Some(arg) = arg else { break };
        if crate::syntax::is_effect_literal_arg(&arg.node) {
            lit_args += 1;
            non_int_lit |= !matches!(arg.node, TypeExpr::IntLit(_));
        }
        let span = ByteRange::new(base.span.start, arg.span.end);
        base = Spanned::new(TypeExpr::App(Box::new(base), Box::new(arg)), span);
    }
    if lit_args >= 2 && non_int_lit {
        cx.err(
            "E01009",
            base.span,
            "an effect row element takes one literal argument; pass several values as a tuple",
        );
    }
    Ok(Some(base))
}

/// A parenthesized argument of an effect row element, which may be a tuple of literals.
fn effect_paren(cx: &mut Cx<'_>, n: &CstNode) -> R<Option<Spanned<TypeExpr>>> {
    let span = cx.whole(n)?;
    let e = els(n);
    let mut elems = Vec::new();
    for c in e.iter().filter(|c| kind_is(c, "EffParenElem")) {
        let inner = first_el(c)?;
        let elem = if kind_is(inner, "EffLit") {
            effect_lit(cx, inner)?
        } else {
            type_expr(cx, inner)?
        };
        let Some(elem) = elem else {
            return Ok(None);
        };
        elems.push(elem);
    }
    if !e.iter().any(|c| tok(c, "Comma")) {
        return Ok(elems.pop().map(|x| Spanned::new(x.node, span)));
    }
    let lits = elems
        .iter()
        .filter(|x| matches!(x.node, TypeExpr::Lit(_) | TypeExpr::IntLit(_)))
        .count();
    let has_str_like = elems.iter().any(|x| matches!(x.node, TypeExpr::Lit(_)));
    if has_str_like && lits != elems.len() {
        cx.err(
            "E01009",
            span,
            "a tuple argument of an effect row element must contain only literals",
        );
    }
    Ok(Some(Spanned::new(TypeExpr::Tuple(elems), span)))
}

fn effect_row(cx: &mut Cx<'_>, n: &CstNode) -> R<EffectRowExpr> {
    let mut row = EffectRowExpr::default();
    for c in els(n) {
        match base_kind(&c.kind) {
            "RowItem" => {
                let Some(item) = els(c).into_iter().next() else {
                    return malformed("empty row item");
                };
                match base_kind(&item.kind) {
                    "RowEffect" => {
                        let Some(t) = els(item).into_iter().next() else {
                            return malformed("empty row effect");
                        };
                        let t = if kind_is(t, "EffElem") {
                            effect_elem(cx, t)?
                        } else {
                            type_expr(cx, t)?
                        };
                        if let Some(t) = t {
                            row.effects.push(t);
                        }
                    }
                    "RowBadLower" => {
                        let name = first_el(item)?;
                        let text = cx.text(name)?.to_owned();
                        let span = cx.range(name)?;
                        cx.err(
                            "E01009",
                            span,
                            format!(
                                "effect names start with an uppercase letter; `{text}` cannot take a literal argument"
                            ),
                        );
                    }
                    "RowVar" => {
                        let t = first_el(item)?;
                        row.bare_vars
                            .push(Spanned::new(tok_text(cx, t, "Lower")?, cx.range(t)?));
                    }
                    other => return malformed(format!("row item `{other}`")),
                }
            }
            "RowTail" => {
                let t = els(c)
                    .into_iter()
                    .find(|t| tok(t, "Lower"))
                    .map_or_else(|| malformed("row tail"), Ok)?;
                row.tail = Some(Spanned::new(cx.text(t)?.to_owned(), cx.range(t)?));
            }
            "RowOpen" | "RowClose" => {}
            other => return malformed(format!("unexpected `{other}` in effect row")),
        }
    }
    Ok(row)
}

// --- patterns

fn pattern_raw(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<Pattern>> {
    let e = els(n);
    let span = cx.whole(n)?;
    let p = match base_kind(&n.kind) {
        "OrPat" => {
            let items: Vec<Spanned<Pattern>> = e
                .iter()
                .filter(|c| !is_token(c))
                .map(|c| pattern(cx, c))
                .collect::<R<_>>()?;
            if items.len() == 1 {
                return items
                    .into_iter()
                    .next()
                    .map_or_else(|| malformed("empty or-pattern"), Ok);
            }
            Pattern::Or(items)
        }
        "Pat" => match e.as_slice() {
            [p] => return pattern(cx, p),
            [h, _, t] => {
                let h = pattern(cx, h)?;
                let t = pattern(cx, t)?;
                let span = ByteRange::new(h.span.start, t.span.end);
                return Ok(Spanned::new(Pattern::Cons(Box::new(h), Box::new(t)), span));
            }
            _ => return malformed("pattern"),
        },
        "PatApp" | "PLazy" => match e.as_slice() {
            [p] => return pattern(cx, p),
            [l, p] if tok(l, "KwLazy") => {
                let start = cx.range(l)?.start;
                let p = pattern(cx, p)?;
                let span = ByteRange::new(start, p.span.end);
                return Ok(Spanned::new(Pattern::Lazy(Box::new(p)), span));
            }
            _ => return malformed("pattern application"),
        },
        "PatCon" | "PUpper" => {
            let name = tok_text(cx, e[0], "Upper")?;
            if let Some(r) = e.get(1).filter(|c| kind_is(c, "RecordPat")) {
                return record_pattern(cx, name, span, r);
            }
            let args = e[1..]
                .iter()
                .map(|a| pattern(cx, a))
                .collect::<R<Vec<_>>>()?;
            match (name.as_str(), args.is_empty()) {
                ("True", true) => Pattern::Bool(true),
                ("False", true) => Pattern::Bool(false),
                _ => Pattern::Con { name, args },
            }
        }
        "AnonRecordPat" => {
            let mut fields = Vec::new();
            for f in e.iter().copied().filter(|c| kind_is(c, "RecordPatField")) {
                let fe = els(f);
                let fname = tok_text(cx, fe[0], "Lower")?;
                let pat = match fe.get(2) {
                    Some(p) => pattern(cx, p)?,
                    None => Spanned::new(Pattern::Var(fname.clone()), cx.range(fe[0])?),
                };
                fields.push((fname, pat));
            }
            let rest = if let Some(pipe_pos) = e.iter().position(|c| tok(c, "Pipe")) {
                let Some(t) = e.get(pipe_pos + 1).copied() else {
                    return malformed("record pattern rest");
                };
                Some(tok_text(cx, t, "Lower")?)
            } else {
                None
            };
            Pattern::AnonRecord { fields, rest }
        }
        "PWild" => Pattern::Wildcard,
        "PVar" => Pattern::Var(tok_text(cx, first_el(n)?, "Lower")?),
        "PLit" => {
            let t = first_el(n)?;
            match t.kind.as_str() {
                "Unit" => Pattern::Unit,
                "Num" => {
                    let raw = cx.text(t)?.to_owned();
                    if is_rat_lexeme(&raw) {
                        Pattern::Rat(rat(cx, t, &raw)?)
                    } else {
                        Pattern::Nat(nat(cx, t, &raw)?)
                    }
                }
                "CharLit" => Pattern::Char(char_value(cx, t)?),
                "StrLit" => Pattern::String(string_value(cx, t)?),
                "SymQ" | "SymId" => Pattern::Symbol(symbol_value(cx, t)?),
                other => return malformed(format!("pattern literal `{other}`")),
            }
        }
        "PNeg" => {
            let t = e
                .get(1)
                .copied()
                .map_or_else(|| malformed("negative pattern"), Ok)?;
            let raw = tok_text(cx, t, "Num")?;
            if is_rat_lexeme(&raw) {
                Pattern::NegRat(rat(cx, t, &raw)?)
            } else {
                Pattern::NegNat(nat(cx, t, &raw)?)
            }
        }
        "PList" => Pattern::List(
            e.iter()
                .filter(|c| !is_token(c))
                .map(|c| pattern(cx, c))
                .collect::<R<_>>()?,
        ),
        "PParen" => {
            let items = e
                .iter()
                .filter(|c| !is_token(c))
                .map(|c| pattern(cx, c))
                .collect::<R<Vec<_>>>()?;
            if e.iter().any(|c| tok(c, "Comma")) {
                Pattern::Tuple(items)
            } else {
                return items
                    .into_iter()
                    .next()
                    .map_or_else(|| malformed("empty parenthesized pattern"), Ok);
            }
        }
        other => return malformed(format!("unknown pattern `{other}`")),
    };
    Ok(Spanned::new(p, span))
}

fn record_pattern(
    cx: &mut Cx<'_>,
    name: String,
    span: ByteRange,
    r: &CstNode,
) -> R<Spanned<Pattern>> {
    let re = els(r);
    if re.len() == 2 {
        cx.err(
            "E01011",
            span,
            format!("empty record pattern `{name} {{}}` is not allowed"),
        );
        return Ok(Spanned::new(
            Pattern::Record {
                name,
                fields: Vec::new(),
            },
            span,
        ));
    }
    let mut fields = Vec::new();
    for f in re.iter().filter(|c| kind_is(c, "RecordPatField")) {
        let fe = els(f);
        let fname = tok_text(cx, fe[0], "Lower")?;
        let pat = match fe.get(2) {
            Some(p) => pattern(cx, p)?,
            None => Spanned::new(Pattern::Var(fname.clone()), cx.range(fe[0])?),
        };
        fields.push((fname, pat));
    }
    Ok(Spanned::new(Pattern::Record { name, fields }, span))
}

// --- expressions

fn bin_op(kind: &str) -> Option<BinOp> {
    Some(match kind {
        "OrOr" => BinOp::Or,
        "AndAnd" => BinOp::And,
        "EqEq" => BinOp::Eq,
        "Neq" => BinOp::Ne,
        "Lt" => BinOp::Lt,
        "Le" => BinOp::Le,
        "Gt" => BinOp::Gt,
        "Ge" => BinOp::Ge,
        "Concat" => BinOp::Concat,
        "Colon" => BinOp::Cons,
        "Plus" => BinOp::Add,
        "Minus" => BinOp::Sub,
        "Star" => BinOp::Mul,
        "Slash" => BinOp::Div,
        "Percent" => BinOp::Mod,
        "Pow" => BinOp::Pow,
        _ => return None,
    })
}

fn binary(op: BinOp, lhs: Spanned<Expr>, rhs: Spanned<Expr>) -> Spanned<Expr> {
    let span = ByteRange::new(lhs.span.start, rhs.span.end);
    Spanned::new(
        Expr::BinOp {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        span,
    )
}

fn expr_raw(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<Expr>> {
    let e = els(n);
    let k = base_kind(&n.kind);
    match k {
        "Expr" => match e.as_slice() {
            [x] => expr(cx, x),
            [c, _, t, _, f] => {
                let c = expr(cx, c)?;
                let t = expr(cx, t)?;
                let f = expr(cx, f)?;
                let span = ByteRange::new(c.span.start, f.span.end);
                Ok(Spanned::new(
                    Expr::Ternary {
                        cond: Box::new(c),
                        then_br: Box::new(t),
                        else_br: Box::new(f),
                    },
                    span,
                ))
            }
            _ => malformed("conditional expression"),
        },
        "OrC" | "AndC" | "CmpC" | "CatC" | "OrT" | "AndT" | "CmpT" | "CatT" | "Add" | "Mul" => {
            let Some((first, rest)) = e.split_first() else {
                return malformed("operator expression");
            };
            let mut acc = expr(cx, first)?;
            for pair in rest.chunks(2) {
                let [op, rhs] = pair else {
                    return malformed("operand");
                };
                let Some(op) = bin_op(&op.kind) else {
                    return malformed(format!("operator `{}`", op.kind));
                };
                let rhs = expr(cx, rhs)?;
                acc = binary(op, acc, rhs);
            }
            Ok(acc)
        }
        "Unary" => match e.as_slice() {
            [m, x] if tok(m, "Minus") => {
                let start = cx.range(m)?.start;
                let x = expr(cx, x)?;
                let span = ByteRange::new(start, x.span.end);
                Ok(Spanned::new(Expr::Neg(Box::new(x)), span))
            }
            [x] => expr(cx, x),
            [x, _, y] => {
                let x = expr(cx, x)?;
                let y = expr(cx, y)?;
                Ok(binary(BinOp::Pow, x, y))
            }
            _ => malformed("unary expression"),
        },
        "App" => {
            let Some((first, rest)) = e.split_first() else {
                return malformed("application");
            };
            let mut acc = expr(cx, first)?;
            for a in rest {
                let arg = expr(cx, a)?;
                let span = ByteRange::new(acc.span.start, arg.span.end);
                acc = Spanned::new(Expr::App(Box::new(acc), Box::new(arg)), span);
            }
            Ok(acc)
        }
        "LazyE" => {
            let [l, x] = e.as_slice() else {
                return malformed("lazy expression");
            };
            let start = cx.range(l)?.start;
            let x = expr(cx, x)?;
            let span = ByteRange::new(start, x.span.end);
            Ok(Spanned::new(Expr::Lazy(Box::new(x)), span))
        }
        "Postfix" => {
            let Some((first, rest)) = e.split_first() else {
                return malformed("field access");
            };
            let mut acc = expr(cx, first)?;
            for s in rest {
                let se = els(s);
                let field_tok = se.get(1).copied().map_or_else(|| malformed("field"), Ok)?;
                let field = tok_text(cx, field_tok, "Lower")?;
                let span = ByteRange::new(acc.span.start, cx.range(field_tok)?.end);
                acc = Spanned::new(
                    Expr::FieldAccess {
                        target: Box::new(acc),
                        field,
                    },
                    span,
                );
            }
            Ok(acc)
        }
        "Paren" => {
            let items = e
                .iter()
                .filter(|c| !is_token(c))
                .map(|c| expr(cx, c))
                .collect::<R<Vec<_>>>()?;
            if e.iter().any(|c| tok(c, "Comma")) {
                Ok(Spanned::new(Expr::Tuple(items), cx.whole(n)?))
            } else {
                items
                    .into_iter()
                    .next()
                    .map_or_else(|| malformed("empty parentheses"), Ok)
            }
        }
        "ListE" => Ok(Spanned::new(
            Expr::List(
                e.iter()
                    .filter(|c| !is_token(c))
                    .map(|c| expr(cx, c))
                    .collect::<R<_>>()?,
            ),
            cx.whole(n)?,
        )),
        "AnonRecordE" => {
            let span = cx.whole(n)?;
            if let Some(pipe_pos) = e.iter().position(|c| tok(c, "Pipe")) {
                let base = expr(
                    cx,
                    e.get(pipe_pos - 1)
                        .copied()
                        .map_or_else(|| malformed("record update base"), Ok)?,
                )?;
                let mut ops = Vec::new();
                for op_node in e.iter().copied().filter(|c| kind_is(c, "RecordUpdateOp")) {
                    let oe = els(op_node);
                    let [fname, op_tok, val_node] = oe.as_slice() else {
                        return malformed("record update op");
                    };
                    ops.push(RecordUpdateOp {
                        field: tok_text(cx, fname, "Lower")?,
                        is_update: tok(op_tok, "ColonEq"),
                        value: expr(cx, val_node)?,
                    });
                }
                Ok(Spanned::new(
                    Expr::RecordUpdate {
                        base: Box::new(base),
                        ops,
                    },
                    span,
                ))
            } else {
                let mut fields = Vec::new();
                for f in e.iter().copied().filter(|c| kind_is(c, "RecordField")) {
                    let fe = els(f);
                    let [fname, _, v] = fe.as_slice() else {
                        return malformed("record field");
                    };
                    fields.push((tok_text(cx, fname, "Lower")?, expr(cx, v)?));
                }
                Ok(Spanned::new(Expr::AnonRecord { fields }, span))
            }
        }
        "RecordE" => {
            let span = cx.whole(n)?;
            let name = tok_text(cx, e[0], "Upper")?;
            let fields_nodes: Vec<&CstNode> = e
                .iter()
                .copied()
                .filter(|c| kind_is(c, "RecordField"))
                .collect();
            if fields_nodes.is_empty() {
                cx.err(
                    "E01011",
                    span,
                    format!("empty record construction `{name} {{}}` is not allowed"),
                );
            }
            let mut fields = Vec::new();
            for f in fields_nodes {
                let fe = els(f);
                let [fname, _, v] = fe.as_slice() else {
                    return malformed("record field");
                };
                fields.push((tok_text(cx, fname, "Lower")?, expr(cx, v)?));
            }
            Ok(Spanned::new(Expr::Record { name, fields }, span))
        }
        "QualE" => Ok(Spanned::new(
            Expr::Qualified(
                e.iter()
                    .filter(|c| is_seg(c))
                    .map(|c| seg_text(cx, c))
                    .collect::<R<_>>()?,
            ),
            cx.whole(n)?,
        )),
        "ConE" => Ok(Spanned::new(
            Expr::Con(tok_text(cx, first_el(n)?, "Upper")?),
            cx.whole(n)?,
        )),
        "VarE" => Ok(Spanned::new(
            Expr::Var(tok_text(cx, first_el(n)?, "Lower")?),
            cx.whole(n)?,
        )),
        "ResumeE" => Ok(Spanned::new(Expr::Resume, cx.whole(n)?)),
        "LitE" => {
            let t = first_el(n)?;
            let span = cx.range(t)?;
            let node = match t.kind.as_str() {
                "Unit" => Expr::Unit,
                "Num" => {
                    let raw = cx.text(t)?.to_owned();
                    if is_rat_lexeme(&raw) {
                        Expr::Rat(rat(cx, t, &raw)?)
                    } else {
                        Expr::Nat(nat(cx, t, &raw)?)
                    }
                }
                "CharLit" => Expr::Char(char_value(cx, t)?),
                "StrLit" => Expr::String(string_value(cx, t)?),
                "SymQ" | "SymId" => Expr::Symbol(symbol_value(cx, t)?),
                other => return malformed(format!("literal `{other}`")),
            };
            Ok(Spanned::new(node, span))
        }
        "Case" => {
            let span = cx.whole(n)?;
            let scrutinee = expr(
                cx,
                e.get(1)
                    .copied()
                    .map_or_else(|| malformed("case scrutinee"), Ok)?,
            )?;
            let Some(body) = find(&e, "CaseBody") else {
                return malformed("case without branches");
            };
            let mut branches = Vec::new();
            for b in els(body) {
                branches.push(case_branch(cx, b)?);
            }
            Ok(Spanned::new(
                Expr::Case {
                    scrutinee: Box::new(scrutinee),
                    branches,
                },
                span,
            ))
        }
        "Perform" => {
            let span = cx.whole(n)?;
            let (effect, op, args_from) = match e.as_slice() {
                [_, eff, d, op, ..] if tok(eff, "Upper") && tok(d, "Dot") => (
                    Some(cx.text(eff)?.to_owned()),
                    tok_text(cx, op, "Lower")?,
                    4,
                ),
                [_, op, ..] => (None, tok_text(cx, op, "Lower")?, 2),
                _ => return malformed("perform"),
            };
            let args = e[args_from..]
                .iter()
                .map(|a| expr(cx, a))
                .collect::<R<_>>()?;
            Ok(Spanned::new(Expr::Perform { effect, op, args }, span))
        }
        "Handle" => {
            let span = cx.whole(n)?;
            let body = expr(
                cx,
                e.get(1)
                    .copied()
                    .map_or_else(|| malformed("handled expression"), Ok)?,
            )?;
            let Some(hb) = find(&e, "HandleBody") else {
                return malformed("handle without clauses");
            };
            let mut return_clauses = Vec::new();
            let mut op_clauses = Vec::new();
            for c in els(hb) {
                let cspan = cx.whole(c)?;
                let ce = els(c);
                match base_kind(&c.kind) {
                    "ReturnClause" => {
                        let [_, pat, _, body] = ce.as_slice() else {
                            return malformed("return clause");
                        };
                        return_clauses.push(Spanned::new(
                            HandleReturnClause {
                                pat: pattern(cx, pat)?,
                                body: expr(cx, body)?,
                            },
                            cspan,
                        ));
                    }
                    "OpClause" => {
                        let (effect, op, rest) = match ce.as_slice() {
                            [eff, d, op, rest @ ..] if tok(eff, "Upper") && tok(d, "Dot") => (
                                Some(cx.text(eff)?.to_owned()),
                                tok_text(cx, op, "Lower")?,
                                rest,
                            ),
                            [op, rest @ ..] => (None, tok_text(cx, op, "Lower")?, rest),
                            [] => return malformed("operation clause"),
                        };
                        let Some((body, params_and_arrow)) = rest.split_last() else {
                            return malformed("operation clause body");
                        };
                        let params = params_and_arrow
                            .iter()
                            .filter(|p| !is_token(p))
                            .map(|p| pattern(cx, p))
                            .collect::<R<_>>()?;
                        op_clauses.push(Spanned::new(
                            HandleOpClause {
                                effect,
                                op,
                                params,
                                body: expr(cx, body)?,
                            },
                            cspan,
                        ));
                    }
                    other => return malformed(format!("handler clause `{other}`")),
                }
            }
            Ok(Spanned::new(
                Expr::Handle {
                    body: Box::new(body),
                    return_clauses,
                    op_clauses,
                },
                span,
            ))
        }
        "Assume" => {
            let [a, c, _, b] = e.as_slice() else {
                return malformed("assume");
            };
            let start = cx.range(a)?.start;
            let c = expr(cx, c)?;
            let b = expr(cx, b)?;
            let span = ByteRange::new(start, b.span.end);
            Ok(Spanned::new(
                Expr::Assume {
                    cond: Box::new(c),
                    body: Box::new(b),
                },
                span,
            ))
        }
        "Lambda" => {
            let span = cx.whole(n)?;
            let Some((body, rest)) = e.split_last() else {
                return malformed("lambda");
            };
            let params: Vec<Spanned<Pattern>> = rest
                .iter()
                .filter(|p| !is_token(p))
                .map(|p| pattern(cx, p))
                .collect::<R<_>>()?;
            if params.is_empty() {
                return malformed("lambda without parameters");
            }
            let body = expr(cx, body)?;
            Ok(Spanned::new(
                Expr::Lambda {
                    params,
                    body: Box::new(body),
                },
                span,
            ))
        }
        other => malformed(format!("unknown expression `{other}`")),
    }
}

fn case_branch_raw(cx: &mut Cx<'_>, n: &CstNode) -> R<Spanned<CaseBranch>> {
    let span = cx.whole(n)?;
    let e = els(n);
    let Some((pat, rest)) = e.split_first() else {
        return malformed("case branch");
    };
    let pat = pattern(cx, pat)?;
    let mut guards = Vec::new();
    let mut body = None;
    for c in rest {
        match base_kind(&c.kind) {
            "CaseArrow" => body = Some(eq_body(cx, c, "Arrow")?),
            "WithBody" => body = Some(with_body(cx, c)?),
            "CaseGuard" => guards.push(guard_branch(cx, c)?),
            "WhereClause" => {
                let wspan = cx.whole(c)?;
                let _ = where_clause(cx, c)?;
                cx.err(
                    "E01008",
                    wspan,
                    "`where` clause is not allowed inside a `case` branch",
                );
            }
            other => return malformed(format!("unexpected `{other}` in case branch")),
        }
    }
    let body = match body {
        Some(b) => b,
        None if !guards.is_empty() => EqBody::Guarded(guards),
        None => return malformed("case branch without a body"),
    };
    Ok(Spanned::new(CaseBranch { pat, body }, span))
}

// --- literals

fn is_rat_lexeme(raw: &str) -> bool {
    raw.contains('.') || raw.contains('e') || raw.contains('E')
}

fn nat(cx: &mut Cx<'_>, t: &CstNode, raw: &str) -> R<BigNat> {
    parse_nat_literal(raw).or_else(|err| {
        let span = cx.range(t)?;
        literal_error(cx, span, &format!("natural `{raw}`"), &err);
        malformed_silent()
    })
}

fn int_literal(cx: &mut Cx<'_>, t: &CstNode, raw: &str) -> R<BigInt> {
    nat(cx, t, raw).map(BigInt::from_nat)
}

fn rat(cx: &mut Cx<'_>, t: &CstNode, raw: &str) -> R<BigRat> {
    BigRat::from_literal(raw).or_else(|err| {
        let span = cx.range(t)?;
        literal_error(cx, span, &format!("rational `{raw}`"), &err);
        malformed_silent()
    })
}

/// Reports a literal that has no value. The text of a literal that is too large is left out.
fn literal_error(cx: &mut Cx<'_>, span: ByteRange, literal: &str, err: &NumericError) {
    if matches!(err, NumericError::LiteralTooLarge { .. }) {
        cx.err(err.code(), span, err.to_string());
    } else {
        cx.err("E01009", span, format!("invalid {literal}: {err}"));
    }
}

fn string_value(cx: &mut Cx<'_>, t: &CstNode) -> R<String> {
    let r = cx.range(t)?;
    let value = lex::quoted(cx, r.start);
    value.map_or_else(|| dropped_literal(cx, r.end), Ok)
}

fn char_value(cx: &mut Cx<'_>, t: &CstNode) -> R<char> {
    let r = cx.range(t)?;
    let value = lex::char_lit(cx, r.start);
    value.map_or_else(|| dropped_literal(cx, r.end), Ok)
}

/// The hand-written lexer dropped a literal it could not decode, so its parser
/// reported the token after the literal (or the end of the source) as unexpected.
fn dropped_literal<T>(cx: &mut Cx<'_>, end: usize) -> R<T> {
    let next = next_token_start(cx.source, end);
    cx.err("E01009", error_span(cx.source, next), "expected expression");
    malformed_silent()
}

/// The start of the first token at or after `pos`, skipping white space and comments.
fn next_token_start(source: &str, pos: usize) -> usize {
    let bytes = source.as_bytes();
    let mut i = pos;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            _ => break,
        }
    }
    i
}

fn symbol_value(cx: &mut Cx<'_>, t: &CstNode) -> R<String> {
    let r = cx.range(t)?;
    if t.kind == "SymQ" {
        let value = lex::quoted(cx, r.start + 1);
        value.map_or_else(|| dropped_literal(cx, r.end), Ok)
    } else {
        Ok(cx.source[r.start + 1..r.end].to_owned())
    }
}

#[cfg(test)]
pub(crate) mod record {
    //! Records of the hand-written parser and the corpus they cover (Emet ADR 0063).
    //!
    //! The records were written once by the hand-written parser in the first stage and
    //! are fixed fixtures now that the parser is gone (second stage).

    use std::path::{Path, PathBuf};

    use crate::diagnostic::DiagnosticBag;

    pub(crate) const FIXTURE_DIR: &str = "tests/fixtures/adr0063";

    fn root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for p in paths {
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "emet") {
                out.push(p);
            }
        }
    }

    /// One source of the comparison corpus: a display name and the text.
    pub(crate) struct Entry {
        pub(crate) name: String,
        pub(crate) source: String,
    }

    /// The corpus: the empty source, the standard library, `tests/**/*.emet` and the
    /// sources collected with `EMET_RECORD_PARSE_DIR`, deduplicated by content.
    pub(crate) fn corpus() -> Vec<Entry> {
        let root = root();
        let mut files = Vec::new();
        walk(&root.join("stdlib"), &mut files);
        let mut test_files = Vec::new();
        walk(&root.join("tests"), &mut test_files);
        files.extend(test_files);
        let mut seen = std::collections::BTreeSet::new();
        let mut out = vec![Entry {
            name: "<empty>".to_owned(),
            source: String::new(),
        }];
        seen.insert(super::source_hash(""));
        for f in files {
            let Ok(source) = std::fs::read_to_string(&f) else {
                continue;
            };
            if seen.insert(super::source_hash(&source)) {
                let name = f
                    .strip_prefix(&root)
                    .map_or_else(|_| f.display().to_string(), |p| p.display().to_string())
                    .replace('\\', "/");
                out.push(Entry { name, source });
            }
        }
        out
    }

    pub(crate) fn record_path(source: &str) -> PathBuf {
        root()
            .join(FIXTURE_DIR)
            .join("records")
            .join(format!("{:016x}.rec", super::source_hash(source)))
    }

    /// Renders the diagnostics of a bag as `CODE line:column start..end` lines.
    pub(crate) fn render_diagnostics(bag: &DiagnosticBag) -> String {
        bag.resolve()
            .iter()
            .map(|d| {
                let s = d.span();
                format!(
                    "diag: {} {}:{} {}..{}\n",
                    d.code(),
                    s.line,
                    s.column,
                    s.range.start,
                    s.range.end
                )
            })
            .collect()
    }

    /// Renders the result of `format_source` as `format: ok` and the text, or the codes of the errors.
    pub(crate) fn render_format(result: &Result<String, DiagnosticBag>) -> String {
        match result {
            Ok(text) => format!("format: ok\n{text}"),
            Err(bag) => {
                let codes: Vec<String> =
                    bag.resolve().iter().map(|d| d.code().to_string()).collect();
                format!("format: err {}\n", codes.join(" "))
            }
        }
    }

    /// A parsed record: the three parts of ADR 0063.
    pub(crate) struct Record {
        pub(crate) module: String,
        pub(crate) diagnostics: String,
        pub(crate) format: String,
    }

    pub(crate) fn render(record: &Record) -> String {
        format!(
            "module: {}\n{}{}",
            record.module, record.diagnostics, record.format
        )
    }

    pub(crate) fn parse(text: &str) -> Option<Record> {
        let rest = text.strip_prefix("module: ")?;
        let (module, rest) = rest.split_once('\n')?;
        let fmt_at = rest.find("format: ")?;
        Some(Record {
            module: module.to_owned(),
            diagnostics: rest[..fmt_at].to_owned(),
            format: rest[fmt_at..].to_owned(),
        })
    }
}

#[cfg(test)]
mod adr0063 {
    //! The invariants of Emet ADR 0063 that ADR 0068 keeps. The corpus comparison of
    //! ADR 0063 I1, I2 and I9 is replaced by the tests of `adr0068`.
    //!
    //! The tests that parse use `libpeghs` (`LIBPEGHS`), `peg-hs` (`PEG_HS`), or the backend
    //! that the process finds. The tests that compare the two backends need both.

    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use super::record::{self, Record};
    use crate::diagnostic::{ByteRange, DiagnosticBag};
    use crate::parser_backend::{self, Discovery, HostParser, ParserBackend};
    use crate::peg_json::{CstElementType, CstNode, PegHsConfig, PegParseOutput, PegPos, PegRange};

    fn libpeghs_path() -> Option<PathBuf> {
        std::env::var_os("LIBPEGHS")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
    }

    fn peg_hs_path() -> Option<PathBuf> {
        std::env::var_os("PEG_HS")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
    }

    pub(super) fn lib_backend() -> Option<ParserBackend> {
        static LOADED: OnceLock<Option<ParserBackend>> = OnceLock::new();
        LOADED
            .get_or_init(|| {
                let path = libpeghs_path()?;
                let grammar = parser_backend::load_libpeghs(Some(&path)).expect("load grammar");
                Some(ParserBackend::LibPegHs(Arc::new(grammar)))
            })
            .clone()
    }

    pub(super) fn cli_backend() -> Option<ParserBackend> {
        peg_hs_path().map(|bin| {
            ParserBackend::Cli(PegHsConfig {
                peg_hs_path: Some(bin),
                interpret: true,
                ..PegHsConfig::default()
            })
        })
    }

    pub(super) fn any_backend() -> Option<ParserBackend> {
        lib_backend()
            .or_else(cli_backend)
            .or_else(|| parser_backend::select_backend(&Discovery::default()).ok())
    }

    /// A backend, or a failure that says how to install one.
    pub(super) fn backend() -> ParserBackend {
        any_backend().expect(
            "no Emet parser: install peg-hs with scripts/setup-peg-hs.sh and set LIBPEGHS \
             or PEG_HS (Emet ADR 0063)",
        )
    }

    /// The record of the peg-hs path for one source, in the form of the hand-written one.
    pub(super) fn peg_record(
        backend: &ParserBackend,
        source: &str,
    ) -> (Record, Option<PegParseOutput>) {
        let mut bag = DiagnosticBag::new();
        let out = match backend.parse(source) {
            Ok(out) => out,
            Err(errors) => {
                return (
                    Record {
                        module: "None".to_owned(),
                        diagnostics: record::render_diagnostics(&errors),
                        format: record::render_format(&Err(errors)),
                    },
                    None,
                );
            }
        };
        let module = super::output_to_module("input.emet", source, &out, &mut bag)
            .filter(|_| !bag.has_errors(false));
        let format = peg_format(backend, source, &out);
        (
            Record {
                module: format!("{module:?}"),
                diagnostics: record::render_diagnostics(&bag),
                format: record::render_format(&format),
            },
            Some(out),
        )
    }

    /// `format_source` on the tokens of the syntax tree (Emet ADR 0063, I9).
    fn peg_format(
        backend: &ParserBackend,
        source: &str,
        out: &PegParseOutput,
    ) -> Result<String, DiagnosticBag> {
        let without_bom = source.strip_prefix('\u{FEFF}').unwrap_or(source);
        let normalized = without_bom.replace("\r\n", "\n").replace('\r', "\n");
        let reparsed;
        let out = if normalized == source {
            out
        } else {
            reparsed = backend.parse(&normalized)?;
            &reparsed
        };
        let mut bag = DiagnosticBag::new();
        let module = super::output_to_module("input.emet", &normalized, out, &mut bag);
        if module.is_none() || bag.has_errors(false) {
            return Err(bag);
        }
        crate::fmt::format_source_with_cst("input.emet", &normalized, &out.cst)
    }

    #[test]
    fn adr0063_i3_grammar_loads_in_interpreter() {
        if let Some(path) = libpeghs_path() {
            let grammar = parser_backend::load_libpeghs(Some(&path)).expect("libpeghs loads");
            assert!(grammar.warnings().is_empty(), "{:?}", grammar.warnings());
        } else {
            eprintln!("adr0063: no LIBPEGHS; libpeghs load not checked");
        }
        if let Some(bin) = peg_hs_path() {
            let grammar = parser_backend::grammar_file().expect("grammar file");
            let input =
                std::env::temp_dir().join(format!("adr0063-i3-{}.emet", std::process::id()));
            std::fs::write(&input, "f = 1\n").expect("write input");
            let out = std::process::Command::new(bin)
                .args(["parse", "--interpret", "--format", "cbor"])
                .arg(&grammar)
                .arg(&input)
                .output()
                .expect("run peg-hs");
            let _ = std::fs::remove_file(&input);
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                out.stderr.is_empty(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        } else {
            eprintln!("adr0063: no PEG_HS; peg-hs load not checked");
        }
    }

    #[test]
    fn adr0063_i4_libpeghs_and_cli_agree() {
        let (Some(lib), Some(cli)) = (lib_backend(), cli_backend()) else {
            eprintln!("adr0063: needs both LIBPEGHS and PEG_HS; not compared");
            return;
        };
        let corpus = record::corpus();
        let sample = corpus
            .iter()
            .filter(|e| e.name.starts_with("stdlib/"))
            .take(5)
            .chain(
                corpus
                    .iter()
                    .filter(|e| {
                        std::fs::read_to_string(record::record_path(&e.source))
                            .is_ok_and(|t| t.contains("\ndiag: "))
                    })
                    .take(10),
            );
        for entry in sample {
            let (a, _) = peg_record(&lib, &entry.source);
            let (b, _) = peg_record(&cli, &entry.source);
            assert_eq!(record::render(&a), record::render(&b), "{}", entry.name);
        }
    }

    #[test]
    fn adr0063_i5_no_backend() {
        let err = parser_backend::select_backend(&Discovery::none()).expect_err("no backend");
        assert!(
            err.resolve()
                .iter()
                .any(|d| d.code().to_string() == "E01014")
        );
        let stdlib = crate::stdlib::parse_stdlib_modules_with(|file, src, bag| {
            let backend = parser_backend::select_backend(&Discovery::none())?;
            let out = backend.parse(src)?;
            Ok(super::output_to_module(file, src, &out, bag))
        });
        let err = stdlib.expect_err("no backend for the standard library");
        assert!(
            err.resolve()
                .iter()
                .any(|d| d.code().to_string() == "E01014")
        );
    }

    /// ADR 0026 I3 on the parse path of ADR 0063: a libpeghs that is set explicitly and
    /// fails to load reports `E01014` instead of falling back to the external CLI. Only a
    /// libpeghs that is not set and not found falls back.
    #[test]
    fn adr0026_i3_explicit_libpeghs_failure_does_not_fall_back_to_cli() {
        // Any existing file stands for the CLI: it is only selected, never run.
        let cli = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let missing = std::env::temp_dir().join("adr0026-i3-no-such-libpeghs.so");
        let explicit = Discovery {
            libpeghs: Some(Some(missing)),
            peg_hs: Some(Some(cli.clone())),
        };
        let err = parser_backend::select_backend(&explicit)
            .expect_err("an explicit libpeghs that fails does not fall back");
        assert!(
            err.resolve()
                .iter()
                .any(|d| d.code().to_string() == "E01014"),
            "{:?}",
            err.resolve()
        );
        let unset = Discovery {
            libpeghs: Some(None),
            peg_hs: Some(Some(cli)),
        };
        assert!(matches!(
            parser_backend::select_backend(&unset),
            Ok(ParserBackend::Cli(_))
        ));
        let os = |s: &str| Some(std::ffi::OsString::from(s));
        assert!(parser_backend::libpeghs_env_is_explicit(
            os("/x/libpeghs.so"),
            None
        ));
        assert!(parser_backend::libpeghs_env_is_explicit(None, os("/x")));
        assert!(!parser_backend::libpeghs_env_is_explicit(os(""), os("")));
        assert!(!parser_backend::libpeghs_env_is_explicit(None, None));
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

    #[test]
    fn adr0063_i6_malformed_cst() {
        let source = "f = 1\n";
        let unknown = node(CstElementType::Rule, "Nonsense", 0, 5, vec![], None);
        let out_of_range = node(
            CstElementType::Rule,
            "Module",
            0,
            99,
            vec![node(
                CstElementType::Token,
                "Lower",
                50,
                99,
                vec![],
                Some("f"),
            )],
            None,
        );
        let missing_child = node(
            CstElementType::Rule,
            "Module",
            0,
            5,
            vec![node(CstElementType::Rule, "TopDecl", 0, 5, vec![], None)],
            None,
        );
        for cst in [unknown, out_of_range, missing_child] {
            let mut bag = DiagnosticBag::new();
            let module = super::cst_to_module("input.emet", source, &cst, &[], &mut bag);
            assert!(module.is_none(), "{cst:?}");
            assert!(
                bag.resolve()
                    .iter()
                    .any(|d| d.code().to_string() == "E01014"),
                "{cst:?}"
            );
        }
    }

    struct CallbackState {
        cbor: Vec<u8>,
        status: i32,
        null: bool,
        frees: AtomicUsize,
    }

    unsafe extern "C" fn test_parse(
        user: *mut c_void,
        _source: *const u8,
        _len: usize,
        out: *mut *mut u8,
        out_len: *mut usize,
    ) -> i32 {
        let state = unsafe { &*user.cast::<CallbackState>() };
        if state.null {
            unsafe {
                *out = std::ptr::null_mut();
                *out_len = 0;
            }
        } else {
            let mut copy = state.cbor.clone().into_boxed_slice();
            unsafe {
                *out_len = copy.len();
                *out = copy.as_mut_ptr();
            }
            std::mem::forget(copy);
        }
        state.status
    }

    unsafe extern "C" fn test_free(user: *mut c_void, ptr: *mut u8, len: usize) {
        let state = unsafe { &*user.cast::<CallbackState>() };
        state.frees.fetch_add(1, Ordering::SeqCst);
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
    }

    /// The CBOR of `f = 1` with a recovered `E01009` error, as a host would return it.
    fn cbor_with_error() -> Vec<u8> {
        use crate::json::JsonValue as J;
        let num = |n: usize| J::Number(n.to_string());
        let text = |s: &str| J::String(s.to_owned());
        let p = |o: usize| {
            J::Object(vec![
                ("offset".to_owned(), num(o)),
                ("line".to_owned(), num(1)),
                ("column".to_owned(), num(o + 1)),
            ])
        };
        let range = |s: usize, e: usize| {
            J::Object(vec![("start".to_owned(), p(s)), ("end".to_owned(), p(e))])
        };
        let cst = J::Object(vec![
            ("type".to_owned(), text("rule")),
            ("kind".to_owned(), text("Module")),
            ("range".to_owned(), range(0, 5)),
            ("children".to_owned(), J::Array(vec![])),
        ]);
        let error = J::Object(vec![
            ("range".to_owned(), range(2, 3)),
            ("label".to_owned(), text("e01009")),
            ("message".to_owned(), text("host syntax error")),
            ("expected".to_owned(), J::Array(vec![])),
            ("rendered".to_owned(), text("1:3: host syntax error")),
        ]);
        crate::cbor::encode_cbor(&J::Object(vec![
            ("cst".to_owned(), cst),
            ("ast".to_owned(), J::Null),
            ("errors".to_owned(), J::Array(vec![error])),
        ]))
        .expect("encode CBOR")
    }

    #[test]
    fn adr0063_i7_callback_errors_reach_caller() {
        let state = Box::new(CallbackState {
            cbor: cbor_with_error(),
            status: 1,
            null: false,
            frees: AtomicUsize::new(0),
        });
        let user = std::ptr::from_ref(state.as_ref())
            .cast_mut()
            .cast::<c_void>();
        let backend = ParserBackend::Callback(HostParser::new(test_parse, test_free, user));
        let mut bag = DiagnosticBag::new();
        let _ = super::parse_module_with_backend("input.emet", "f = 1", &backend, &mut bag);
        let diags = bag.resolve();
        assert!(
            diags
                .iter()
                .any(|d| d.code().to_string() == "E01009" && d.span().range == ByteRange::new(2, 3)),
            "{diags:?}"
        );
        assert_eq!(state.frees.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn adr0063_i8_callback_buffer_freed_once() {
        for (status, null, frees) in [
            (0, false, 1),
            (1, false, 1),
            (7, false, 1),
            (0, true, 0),
            (7, true, 0),
        ] {
            let state = CallbackState {
                cbor: cbor_with_error(),
                status,
                null,
                frees: AtomicUsize::new(0),
            };
            let user = std::ptr::from_ref(&state).cast_mut().cast::<c_void>();
            let host = HostParser::new(test_parse, test_free, user);
            let _ = host.parse("f = 1");
            assert_eq!(
                state.frees.load(Ordering::SeqCst),
                frees,
                "status {status}, null {null}"
            );
        }
    }
}

#[cfg(test)]
mod adr0068 {
    //! The invariants of Emet ADR 0068. The corpus tests compare the peg-hs path with the
    //! records of the hand-written parser in `tests/fixtures/adr0063/records`; the nesting
    //! limit tests compare it with `tests/fixtures/adr0068/nesting.rec`.
    //!
    //! The tests that parse need `libpeghs` (`LIBPEGHS`), `peg-hs` (`PEG_HS`), or a backend
    //! that the process finds, and fail without one (second stage of ADR 0063).

    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    use super::adr0063::{backend, peg_record};
    use super::record::{self, Record};
    use crate::cbor::{parse_cbor, parse_unbounded_cbor, parse_unbounded_cbor_reader};
    use crate::diagnostic::DiagnosticBag;
    use crate::json::JsonValue;
    use crate::peg_json::{CstElementType, CstNode};

    /// Sources on which the hand-written parser is defective: it drops input without a
    /// diagnostic. The peg-hs path reports `E01009` on them, and they are not compared
    /// with their records (I3).
    const HAND_PARSER_DEFECTS: &[(&str, &str)] = &[(
        "tests/fixtures/adr0063/sources/6aea4a46fefebfb1.emet",
        "`broken syntax ((((` only: the hand-written parser drops the declaration \
         without a diagnostic",
    )];

    const NESTING_MESSAGE: &str = "syntax nesting depth exceeds maximum of 256";

    fn is_defect(name: &str) -> bool {
        HAND_PARSER_DEFECTS.iter().any(|(n, _)| *n == name)
    }

    /// The tokens of a syntax tree concatenated in order, without recursion.
    fn token_text(root: &CstNode) -> String {
        let mut out = String::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            if n.node_type == CstElementType::Token {
                out.push_str(n.text.as_deref().unwrap_or(""));
            } else {
                stack.extend(n.children.iter().rev());
            }
        }
        out
    }

    /// The code and start offset of each `diag:` line of a record.
    fn diags(rendered: &str) -> Vec<(String, usize)> {
        rendered
            .lines()
            .filter_map(|l| {
                let mut words = l.strip_prefix("diag: ")?.split(' ');
                let code = words.next()?.to_owned();
                let range = words.nth(1)?;
                let start = range.split_once("..")?.0.parse().ok()?;
                Some((code, start))
            })
            .collect()
    }

    struct Outcome {
        name: String,
        want: Record,
        got: Record,
        lossless: bool,
    }

    impl Outcome {
        fn error_free(&self) -> bool {
            diags(&self.want.diagnostics).is_empty()
        }

        fn i1(&self) -> bool {
            !self.error_free()
                || is_defect(&self.name)
                || (self.got.module == self.want.module
                    && self.got.diagnostics == self.want.diagnostics
                    && self.got.format == self.want.format)
        }

        fn i2(&self) -> bool {
            if self.error_free() {
                return true;
            }
            let want = diags(&self.want.diagnostics);
            let got = diags(&self.got.diagnostics);
            let codes =
                |d: &[(String, usize)]| d.iter().map(|(c, _)| c.clone()).collect::<BTreeSet<_>>();
            let first = |d: &[(String, usize)]| d.iter().map(|(_, s)| *s).min();
            !got.is_empty() && codes(&got) == codes(&want) && first(&got) <= first(&want)
        }

        fn i3(&self) -> bool {
            !is_defect(&self.name)
                || diags(&self.got.diagnostics)
                    .iter()
                    .any(|(c, _)| c == "E01009")
        }
    }

    fn outcomes() -> Option<&'static Vec<Outcome>> {
        static OUTCOMES: OnceLock<Option<Vec<Outcome>>> = OnceLock::new();
        OUTCOMES
            .get_or_init(|| {
                let backend = backend();
                let report = std::env::var_os("EMET_ADR0068_REPORT").map(PathBuf::from);
                if let Some(dir) = &report {
                    std::fs::create_dir_all(dir).expect("create report dir");
                }
                let results = record::corpus()
                    .into_iter()
                    .map(|entry| {
                        let rec_path = record::record_path(&entry.source);
                        let (got, out) = peg_record(&backend, &entry.source);
                        if (!rec_path.exists()
                            && std::env::var_os("EMET_ADR0068_UPDATE_MISSING").is_some())
                            || std::env::var_os("EMET_ADR0068_UPDATE_RECORDS").is_some()
                        {
                            if let Some(parent) = rec_path.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            std::fs::write(&rec_path, record::render(&got))
                                .expect("write missing record");
                        }
                        let text = std::fs::read_to_string(&rec_path)
                            .expect("record exists for every corpus entry");
                        let want = record::parse(&text).expect("record parses");
                        let lossless = out
                            .as_ref()
                            .is_some_and(|o| token_text(&o.cst) == entry.source);
                        let outcome = Outcome {
                            name: entry.name,
                            want,
                            got,
                            lossless,
                        };
                        if let Some(dir) = &report
                            && !(outcome.i1() && outcome.i2() && outcome.i3() && lossless)
                        {
                            let _ = std::fs::write(
                                dir.join(format!("{:016x}.txt", super::source_hash(&entry.source))),
                                format!(
                                    "name: {}\ni1={} i2={} i3={} i4={}\n--- want\n{}\n--- got\n{}\n",
                                    outcome.name,
                                    outcome.i1(),
                                    outcome.i2(),
                                    outcome.i3(),
                                    lossless,
                                    record::render(&outcome.want),
                                    record::render(&outcome.got),
                                ),
                            );
                        }
                        outcome
                    })
                    .collect();
                Some(results)
            })
            .as_ref()
    }

    fn check(what: &str, ok: impl Fn(&Outcome) -> bool) {
        let outcomes = outcomes().expect("corpus outcomes");
        let bad: Vec<&str> = outcomes
            .iter()
            .filter(|o| !ok(o))
            .map(|o| o.name.as_str())
            .collect();
        eprintln!(
            "adr0068: {what}: {} of {} corpus sources pass",
            outcomes.len() - bad.len(),
            outcomes.len()
        );
        assert!(
            bad.is_empty(),
            "{what}: {} of {} corpus sources differ, e.g. {:?}",
            bad.len(),
            outcomes.len(),
            &bad[..bad.len().min(15)]
        );
    }

    #[test]
    fn adr0068_i1_error_free_sources_match_records() {
        check("error-free sources", Outcome::i1);
    }

    #[test]
    fn adr0068_i2_first_diagnostic_not_after_records() {
        check("sources with errors", Outcome::i2);
    }

    #[test]
    fn adr0068_i3_listed_hand_parser_defects_report_e01009() {
        let corpus = record::corpus();
        for (name, reason) in HAND_PARSER_DEFECTS {
            assert!(
                corpus.iter().any(|e| e.name == *name),
                "listed defect {name} ({reason}) is in the corpus"
            );
        }
        check("listed hand-written parser defects", |o| {
            o.i3() && (!is_defect(&o.name) || o.error_free())
        });
    }

    #[test]
    fn adr0068_i4_tokens_concatenate_to_source() {
        check("lossless tokens", |o| o.lossless);
    }

    /// The sources of the nesting limit tests: a name and the source with `n` syntax levels.
    fn nesting_cases() -> Vec<(String, usize, String)> {
        fn wrap(open: &str, inner: &str, close: &str, n: usize) -> String {
            format!("{}{inner}{}", open.repeat(n), close.repeat(n))
        }
        fn chain(item: &str, sep: &str, n: usize) -> String {
            vec![item; n + 1].join(sep)
        }
        type Gen = fn(usize) -> String;
        let gens: [(&str, Gen); 9] = [
            ("paren", |n| format!("x = {}\n", wrap("(", "1", ")", n))),
            ("list", |n| format!("x = {}\n", wrap("[", "1", "]", n))),
            ("or-chain", |n| format!("x = {}\n", chain("a", " || ", n))),
            ("type-paren", |n| {
                format!("f :: {}\n", wrap("(", "Int", ")", n))
            }),
            ("type-arrow", |n| {
                format!("f :: {}\n", chain("Int", " -> ", n))
            }),
            ("pattern-paren", |n| {
                format!("f {} = 1\n", wrap("(", "x", ")", n))
            }),
            ("pattern-cons", |n| {
                format!("f ({}) = 1\n", chain("a", " : ", n - 1))
            }),
            ("kind-paren", |n| {
                format!("data T (a :: {}) = T\n", wrap("(", "*", ")", n))
            }),
            ("kind-arrow", |n| {
                format!("data T (a :: {}) = T\n", chain("*", " -> ", n))
            }),
        ];
        gens.iter()
            .flat_map(|(name, g)| [1, 256, 257].map(|n| ((*name).to_owned(), n, g(n))))
            .collect()
    }

    /// The nesting limit diagnostics of a bag as `line:column start..end`, or `-`.
    fn render_nesting(bag: &DiagnosticBag) -> String {
        let found: Vec<String> = bag
            .resolve()
            .iter()
            .filter(|d| d.message() == NESTING_MESSAGE)
            .map(|d| {
                let s = d.span();
                format!("{}:{} {}..{}", s.line, s.column, s.range.start, s.range.end)
            })
            .collect();
        if found.is_empty() {
            "-".to_owned()
        } else {
            found.join(", ")
        }
    }

    fn nesting_record_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adr0068/nesting.rec")
    }

    #[test]
    fn adr0068_i5_nesting_limit_counts_syntax_levels() {
        let records = std::fs::read_to_string(nesting_record_path()).expect("nesting records");
        let backend = backend();
        let cases = nesting_cases();
        assert_eq!(records.lines().count(), cases.len(), "one record per case");
        let bad: Vec<String> = cases
            .iter()
            .zip(records.lines())
            .filter_map(|((name, n, source), want)| {
                let mut bag = DiagnosticBag::new();
                match backend.parse(source) {
                    Ok(out) => {
                        let _ = super::output_to_module("input.emet", source, &out, &mut bag);
                    }
                    Err(errors) => bag.extend_bag(errors),
                }
                let got = format!("{name} {n}: {}", render_nesting(&bag));
                // The premise of I5: 1 and 256 levels pass, 257 levels report once.
                let premise = if *n == 257 {
                    want.split(": ")
                        .nth(1)
                        .is_some_and(|d| d != "-" && !d.contains(','))
                } else {
                    want.ends_with(": -")
                };
                (got != want || !premise).then(|| format!("want `{want}`, got `{got}`"))
            })
            .collect();
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn adr0068_i6_traversal_fits_small_stack() {
        let backend = backend();
        let cases: Vec<(String, usize, String)> = nesting_cases()
            .into_iter()
            .filter(|(_, n, _)| *n >= 256)
            .collect();
        std::thread::Builder::new()
            .name("adr0068-i6".to_owned())
            .stack_size(2 << 20)
            .spawn(move || {
                for (name, n, source) in &cases {
                    let out = backend
                        .parse(source)
                        .unwrap_or_else(|e| panic!("{name} {n}: decode failed: {:?}", e.resolve()));
                    let mut bag = DiagnosticBag::new();
                    let module = super::output_to_module("input.emet", source, &out, &mut bag);
                    assert_eq!(
                        module.is_some(),
                        *n == 256,
                        "{name} {n}: {:?}",
                        bag.resolve()
                    );
                    let _ = crate::fmt::format_source_with_cst("input.emet", source, &out.cst);
                    drop(module);
                    drop(out);
                }
            })
            .expect("spawn the 2 MiB thread")
            .join()
            .expect("decoding, conversion and formatting fit in 2 MiB");
    }

    /// A CBOR item nested `depth` levels deep (the outermost item is level 1), alternating
    /// maps and arrays, with scalars of every accepted form at the bottom.
    fn nested_cbor(depth: usize) -> Vec<u8> {
        let leaf = JsonValue::Array(vec![
            JsonValue::Number("0".to_owned()),
            JsonValue::Number("18446744073709551615".to_owned()),
            JsonValue::Number("-9223372036854775808".to_owned()),
            JsonValue::String("text \u{3042}".to_owned()),
            JsonValue::Bool(true),
            JsonValue::Bool(false),
            JsonValue::Null,
        ]);
        let value = (1..depth).fold(leaf, |inner, level| {
            if level % 2 == 0 {
                JsonValue::Array(vec![JsonValue::Null, inner])
            } else {
                JsonValue::Object(vec![
                    ("k".to_owned(), inner),
                    ("n".to_owned(), JsonValue::Number(level.to_string())),
                    ("e".to_owned(), JsonValue::Object(vec![])),
                ])
            }
        });
        let bytes = crate::cbor::encode_cbor_with_depth(&value, usize::MAX).expect("encode");
        crate::cbor::drop_json_iteratively(value);
        bytes
    }

    #[test]
    fn adr0068_i7_decoders_agree_within_depth_256() {
        let mut deep = nested_cbor(256);
        let mut too_deep = vec![0x81];
        too_deep.append(&mut deep.clone());
        assert!(
            parse_cbor(&deep).is_ok() && parse_cbor(&too_deep).is_err(),
            "depth 256"
        );
        let mut inputs: Vec<Vec<u8>> = vec![vec![0x00], vec![0x80], nested_cbor(1)];
        inputs.push(std::mem::take(&mut deep));
        // Rejected forms: the same `CborError` from both decoders.
        inputs.extend(
            [
                &[0x18, 0x01][..],
                &[0x9f, 0xff],
                &[0xf9, 0x00, 0x00],
                &[0x40],
                &[0xc0, 0x00],
                &[0xa1, 0x01, 0x02],
                &[0x62, 0xff, 0xfe],
                &[0x82, 0x01],
                &[0x01, 0x02],
                &[0x3b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
                &[0xf7],
                &[0x9a, 0xff, 0xff, 0xff, 0xff],
                &[0xa1, 0x61, 0x61],
                &[],
            ]
            .map(<[u8]>::to_vec),
        );
        for bytes in &inputs {
            let bounded = parse_cbor(bytes);
            assert_eq!(parse_unbounded_cbor(bytes), bounded, "{bytes:02x?}");
            let mut reader = std::io::BufReader::with_capacity(1, &bytes[..]);
            let streamed = parse_unbounded_cbor_reader(&mut reader);
            let mut reader = std::io::BufReader::with_capacity(1, &bytes[..]);
            assert_eq!(
                streamed,
                crate::cbor::parse_cbor_reader(&mut reader),
                "{bytes:02x?}"
            );
        }
    }

    #[test]
    fn adr0068_i8_cbor_decoder_depth_unchanged() {
        let mut depth_257 = vec![0x81; 257];
        depth_257.push(0x00);
        let err = parse_cbor(&depth_257).expect_err("src/cbor.rs rejects depth 257");
        assert!(
            err.message.contains("nesting depth exceeds maximum of 256"),
            "{err}"
        );
        assert!(parse_unbounded_cbor(&depth_257).is_ok());
        let mut deep = vec![0x81; 100_000];
        deep.push(0x00);
        let value = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || parse_unbounded_cbor(&deep).map(crate::cbor::drop_json_iteratively))
            .expect("spawn")
            .join()
            .expect("no overflow");
        assert_eq!(value, Ok(()));
    }
}

#[cfg(test)]
mod adr0070 {
    //! The fuzz entry of the `cst_fmt` target (Emet ADR 0070 I5). The seeds are the CBOR
    //! that peg-hs wrote for recorded sources of `tests/fixtures/adr0063/sources`; each
    //! seed is named by the [`super::source_hash`] of its source.

    use std::path::PathBuf;

    use super::adr0063::backend;
    use crate::cbor::encode_cbor_with_depth;
    use crate::json::JsonValue;

    fn seed_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fuzz/seeds/cst_fmt")
    }

    fn seeds() -> Vec<(String, Vec<u8>)> {
        let mut seeds: Vec<(String, Vec<u8>)> = std::fs::read_dir(seed_dir())
            .expect("fuzz/seeds/cst_fmt")
            .map(|e| e.expect("seed entry").path())
            .map(|p| {
                let name = p
                    .file_stem()
                    .expect("seed name")
                    .to_string_lossy()
                    .into_owned();
                (name, std::fs::read(&p).expect("read seed"))
            })
            .collect();
        seeds.sort();
        seeds
    }

    fn obj(members: Vec<(&str, JsonValue)>) -> JsonValue {
        JsonValue::Object(
            members
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )
    }

    fn range(start: usize, end: usize) -> JsonValue {
        let pos = |offset: usize| {
            obj(vec![
                ("offset", JsonValue::Number(offset.to_string())),
                ("line", JsonValue::Number("1".to_owned())),
                ("column", JsonValue::Number((offset + 1).to_string())),
            ])
        };
        obj(vec![("start", pos(start)), ("end", pos(end))])
    }

    /// A peg-hs output whose syntax tree nests `depth` rule nodes around one token.
    fn nested_output(depth: usize) -> Vec<u8> {
        let token = obj(vec![
            ("type", JsonValue::String("token".to_owned())),
            ("kind", JsonValue::String("Num".to_owned())),
            ("label", JsonValue::Null),
            ("range", range(0, 1)),
            ("text", JsonValue::String("1".to_owned())),
        ]);
        let cst = (0..depth).fold(token, |inner, _| {
            obj(vec![
                ("type", JsonValue::String("rule".to_owned())),
                ("kind", JsonValue::String("Expr".to_owned())),
                ("label", JsonValue::Null),
                ("range", range(0, 1)),
                ("children", JsonValue::Array(vec![inner])),
            ])
        });
        let root = obj(vec![
            ("cst", cst),
            ("ast", JsonValue::Null),
            ("errors", JsonValue::Array(Vec::new())),
        ]);
        encode_cbor_with_depth(&root, usize::MAX).expect("encode nested output")
    }

    #[test]
    fn adr0070_i5_fuzz_cst_format_seeds() {
        let _ = backend();
        assert_eq!(super::fuzz_cst_format(&[]), None);

        let seeds = seeds();
        assert!(seeds.len() >= 3, "{} seeds", seeds.len());
        seeds.iter().for_each(|(name, bytes)| {
            let out = crate::peg_json::decode_peg_cbor(bytes).expect("seed decodes");
            let source = super::leaf_text(&out.cst);
            assert_eq!(format!("{:016x}", super::source_hash(&source)), *name);
            let formatted = super::fuzz_cst_format(bytes)
                .unwrap_or_else(|| panic!("seed {name} must reach the second formatting"));
            assert_eq!(
                crate::fmt::format_source("fuzz.emet", &formatted).ok(),
                Some(formatted.clone()),
                "seed {name}"
            );
        });

        let mut deep_array = vec![0x81; 257];
        deep_array.push(0x00);
        assert_eq!(super::fuzz_cst_format(&deep_array), None);
        let _ = super::fuzz_cst_format(&nested_output(257));
    }
}
