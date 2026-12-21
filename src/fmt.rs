//! Lossless, `SepNl`/`Nl`-aware code formatter (`emet fmt`, ADR 0006 I2, ADR 0019).
//!
//! Normalizes BOM and CRLF/CR line endings, removes trailing whitespace,
//! sorts effect-row elements deterministically, inserts structural newlines
//! around block braces and guards while keeping `{}` and records inline,
//! preserves `--` comments and intentional blank lines (collapsing
//! consecutive blank lines to 1), formats with 2-space indentation, and
//! self-verifies normalized non-trivia tokens and canonical AST invariance.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::diagnostic::{
    ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, OutputFormat, SourceMap, Span,
    format_diagnostics,
};
use crate::peg_json::{CstElementType, CstNode};
use crate::profiler::{
    FmtProfile, ProfileMode, ProfileTimer, measure_opt_us, parse_profile_flag, write_profile_stderr,
};
use crate::syntax::{
    CaseBranch, CtorKind, DataCtor, Decl, Delim, EffectRowExpr, EqBody, Expr, FunEq, GuardBranch,
    GuardCond, HandleOpClause, HandleReturnClause, KindExpr, LayoutTokRole, LosslessTokKind,
    LosslessToken, Module, NewlineClassifier, NewlineKind, Pattern, RecordField, Spanned,
    TypeConstraint, TypeExpr, TypeParam, WhereItem,
};

pub const FMT_HELP: &str = "\
Format Emet source files losslessly

Usage:
  emet fmt [OPTIONS] [<PATH>...]

Arguments:
  <PATH>...    Files, directories, or `-` for stdin (defaults to current directory)

Options:
      --check          Check whether files are already formatted without modifying them
      --profile        Print formatter phase profile table to stderr
      --profile-json   Print formatter phase profile as single-line JSON to stderr
  -h, --help           Print help information
";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FmtConfig {
    pub check: bool,
    pub profile: bool,
    pub profile_json: bool,
}

/// Formats an Emet source string losslessly.
///
/// Strips UTF-8 BOM, normalizes CRLF/CR to LF, verifies the normalized input
/// parses cleanly with [`crate::syntax::parse_module`], applies deterministic 2-space
/// `SepNl`/`Nl` formatting while preserving comments and single blank lines,
/// and verifies normalized token and canonical AST invariance before returning.
pub fn format_source(file: &str, source: &str) -> Result<String, DiagnosticBag> {
    format_source_profiled(file, source, None)
}

fn format_source_profiled(
    file: &str,
    source: &str,
    mut profile: Option<&mut FmtProfile>,
) -> Result<String, DiagnosticBag> {
    let normalized = normalize_source(source);
    let mut bag = DiagnosticBag::new();
    let parse_timer = profile.as_ref().map(|_| ProfileTimer::start());
    let parsed = parse_with_tokens(file, &normalized, &mut bag);
    if let (Some(t), Some(p)) = (parse_timer, profile.as_deref_mut()) {
        p.parse_us = p.parse_us.saturating_add(t.elapsed_us());
    }
    let Some((orig_module, tokens)) = parsed else {
        return Err(bag);
    };
    if normalized.trim().is_empty() {
        return Ok(String::new());
    }
    let fmt_timer = profile.as_ref().map(|_| ProfileTimer::start());
    let raw_tokens = from_lossless_tokens(tokens);
    let (formatted, sorted_orig_tokens) = format_token_stream_with_sorted(raw_tokens);
    if let (Some(t), Some(p)) = (fmt_timer, profile.as_deref_mut()) {
        p.format_us = p.format_us.saturating_add(t.elapsed_us());
    }
    if formatted != normalized {
        let verify_timer = profile.as_ref().map(|_| ProfileTimer::start());
        verify_formatted_output(file, &sorted_orig_tokens, &orig_module, &formatted)?;
        if let (Some(t), Some(p)) = (verify_timer, profile) {
            p.verify_us = p.verify_us.saturating_add(t.elapsed_us());
        }
    }
    Ok(formatted)
}

/// Formats an Emet source string using a decoded `peg-hs` [`CstNode`] when provided.
///
/// Rejects CSTs containing [`CstElementType::Error`] nodes, preserves comments
/// and non-ASCII/unknown leaf tokens from the CST, and enforces the same
/// post-format self-verification guard as [`format_source`].
pub fn format_source_with_cst(
    file: &str,
    source: &str,
    cst: &CstNode,
) -> Result<String, DiagnosticBag> {
    if cst_has_error(cst) {
        let mut bag = DiagnosticBag::new();
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01009"),
            Span::new(file, 1, 1, ByteRange::new(0, 0)),
            "cannot format CST containing syntax error nodes",
        ));
        return Err(bag);
    }

    let normalized = normalize_source(source);
    let mut bag = DiagnosticBag::new();
    let Some((orig_module, source_tokens)) = parse_with_tokens(file, &normalized, &mut bag) else {
        return Err(bag);
    };
    if normalized.trim().is_empty() {
        return Ok(String::new());
    }

    // A tree of another grammar, or one without code tokens (only comments or white
    // space), does not give the tokens of the source; the tokens of the source parsed
    // by this process are used instead.
    let raw_tokens = tokens_from_cst(cst)
        .filter(|given| given.iter().any(|t| !t.is_trivia()))
        .unwrap_or_else(|| from_lossless_tokens(source_tokens));
    format_and_verify(file, &normalized, &orig_module, raw_tokens)
}

fn format_and_verify(
    file: &str,
    normalized: &str,
    orig_module: &Module,
    raw_tokens: Vec<FmtTok>,
) -> Result<String, DiagnosticBag> {
    let (formatted, sorted_orig_tokens) = format_token_stream_with_sorted(raw_tokens);
    if formatted != normalized {
        verify_formatted_output(file, &sorted_orig_tokens, orig_module, &formatted)?;
    }
    Ok(formatted)
}

/// Whether the tree has an error node, found with an explicit stack (Emet ADR 0068).
fn cst_has_error(node: &CstNode) -> bool {
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if n.node_type == CstElementType::Error {
            return true;
        }
        stack.extend(n.children.iter());
    }
    false
}

/// The tokens of a tree of `grammar/Emet.hpeg`, or `None` for a tree of another grammar.
fn tokens_from_cst(cst: &CstNode) -> Option<Vec<FmtTok>> {
    crate::cst::grammar_lossless_tokens(cst).map(from_lossless_tokens)
}

/// Parses `source` with the backend of this process and returns the module and the
/// tokens of its syntax tree (Emet ADR 0063), or `None` with the diagnostics in `bag`.
fn parse_with_tokens(
    file: &str,
    source: &str,
    bag: &mut DiagnosticBag,
) -> Option<(Module, Vec<LosslessToken>)> {
    let out = match crate::parser_backend::parse_source(source) {
        Ok(out) => out,
        Err(errors) => {
            bag.extend_bag(errors);
            return None;
        }
    };
    let module = crate::cst::cst_to_module(file, source, &out.cst, &out.errors, bag)?;
    if bag.has_errors(false) {
        return None;
    }
    Some((module, crate::cst::lossless_tokens(&out.cst)))
}

fn normalize_source(source: &str) -> String {
    let without_bom = source.strip_prefix('\u{FEFF}').unwrap_or(source);
    let mut out = String::with_capacity(without_bom.len());
    let mut chars = without_bom.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FmtTokKind {
    Word(String),
    Number(String),
    Quoted(String),
    Symbol(String),
    Op(String),
    QualColonColon,
    TypeColonColon,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Dot,
    /// The `.` that ends the binders of `forall` (Emet ADR 0076).
    ForallDot,
    At,
    Other(String),
    Comment(String),
    Newline,
}

#[derive(Debug, Clone)]
struct FmtTok {
    kind: FmtTokKind,
    span: ByteRange,
}

impl FmtTok {
    fn layout_role(&self) -> LayoutTokRole {
        match &self.kind {
            FmtTokKind::Word(w) => LayoutTokRole::from_op_or_word(None, Some(w.as_str())),
            FmtTokKind::Op(op) => LayoutTokRole::from_op_or_word(Some(op.as_str()), None),
            FmtTokKind::QualColonColon | FmtTokKind::TypeColonColon => LayoutTokRole::ColonColon,
            FmtTokKind::LParen => LayoutTokRole::LParen,
            FmtTokKind::RParen => LayoutTokRole::RParen,
            FmtTokKind::LBracket => LayoutTokRole::LBracket,
            FmtTokKind::RBracket => LayoutTokRole::RBracket,
            FmtTokKind::LBrace => LayoutTokRole::LBrace,
            FmtTokKind::RBrace => LayoutTokRole::RBrace,
            FmtTokKind::Comma => LayoutTokRole::Comma,
            FmtTokKind::At => LayoutTokRole::At,
            _ => LayoutTokRole::Other,
        }
    }

    fn is_trivia(&self) -> bool {
        matches!(self.kind, FmtTokKind::Newline | FmtTokKind::Comment(_))
    }
}

fn from_lossless_tok(kind: LosslessTokKind, span: ByteRange) -> FmtTok {
    let mapped = match kind {
        LosslessTokKind::Newline => FmtTokKind::Newline,
        LosslessTokKind::Comment(c) => FmtTokKind::Comment(c),
        LosslessTokKind::Word(w) => FmtTokKind::Word(w),
        LosslessTokKind::Number(n) => FmtTokKind::Number(n),
        LosslessTokKind::Quoted(q) => FmtTokKind::Quoted(q),
        LosslessTokKind::Symbol(s) => FmtTokKind::Symbol(s),
        LosslessTokKind::Op(o) => FmtTokKind::Op(o),
        LosslessTokKind::LParen => FmtTokKind::LParen,
        LosslessTokKind::RParen => FmtTokKind::RParen,
        LosslessTokKind::LBracket => FmtTokKind::LBracket,
        LosslessTokKind::RBracket => FmtTokKind::RBracket,
        LosslessTokKind::LBrace => FmtTokKind::LBrace,
        LosslessTokKind::RBrace => FmtTokKind::RBrace,
        LosslessTokKind::Comma => FmtTokKind::Comma,
        LosslessTokKind::Semi => FmtTokKind::Semi,
        LosslessTokKind::Dot => FmtTokKind::Dot,
        LosslessTokKind::At => FmtTokKind::At,
        LosslessTokKind::Other(s) => FmtTokKind::Other(s),
    };
    FmtTok { kind: mapped, span }
}

fn from_lossless_tokens(tokens: Vec<LosslessToken>) -> Vec<FmtTok> {
    tokens
        .into_iter()
        .map(|t| from_lossless_tok(t.kind, t.span))
        .collect()
}

fn format_token_stream_with_sorted(mut raw_tokens: Vec<FmtTok>) -> (String, Vec<FmtTok>) {
    classify_colon_colon(&mut raw_tokens);
    classify_forall_dots(&mut raw_tokens);
    let sorted = sort_effect_rows(raw_tokens);
    let structured = insert_structural_newlines(&sorted);
    (layout_and_render(structured), sorted)
}

fn next_code_idx(tokens: &[FmtTok], start: usize) -> Option<usize> {
    (start..tokens.len()).find(|&i| !tokens[i].is_trivia())
}

fn is_lower_word(tok: &FmtTok) -> bool {
    matches!(
        &tok.kind,
        FmtTokKind::Word(w)
            if w.as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_lowercase() || *b == b'_')
    )
}

fn is_colon_colon_tok(tok: &FmtTok) -> bool {
    matches!(
        tok.kind,
        FmtTokKind::Op(ref o) if o == "::"
    ) || matches!(
        tok.kind,
        FmtTokKind::QualColonColon | FmtTokKind::TypeColonColon
    )
}

fn is_refinement_colon_at(tokens: &[FmtTok], lbrace_idx: usize) -> Option<usize> {
    let i1 = next_code_idx(tokens, lbrace_idx + 1)?;
    if !is_lower_word(&tokens[i1]) {
        return None;
    }
    let i2 = next_code_idx(tokens, i1 + 1)?;
    if !is_colon_colon_tok(&tokens[i2]) {
        return None;
    }
    let mut depth = 0usize;
    let mut j = i2 + 1;
    while j < tokens.len() {
        match &tokens[j].kind {
            FmtTokKind::LParen | FmtTokKind::LBracket | FmtTokKind::LBrace => depth += 1,
            FmtTokKind::RParen | FmtTokKind::RBracket => depth = depth.saturating_sub(1),
            FmtTokKind::RBrace => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            FmtTokKind::Op(o) if o == "=" && depth == 0 => return None,
            FmtTokKind::Op(o) if o == "|" && depth == 0 => return Some(i2),
            _ => {}
        }
        j += 1;
    }
    None
}

fn is_dep_fun_colon_at(tokens: &[FmtTok], lparen_idx: usize) -> Option<usize> {
    let i1 = next_code_idx(tokens, lparen_idx + 1)?;
    if !is_lower_word(&tokens[i1]) {
        return None;
    }
    let i2 = next_code_idx(tokens, i1 + 1)?;
    if !is_colon_colon_tok(&tokens[i2]) {
        return None;
    }
    let i3 = next_code_idx(tokens, i2 + 1)?;
    // Tight `std::List` has zero whitespace around `::` and represents a qualified path.
    if tokens[i1].span.end == tokens[i2].span.start && tokens[i2].span.end == tokens[i3].span.start
    {
        return None;
    }
    let mut depth = 1usize;
    let mut j = i2 + 1;
    while j < tokens.len() {
        match &tokens[j].kind {
            FmtTokKind::LParen => depth += 1,
            FmtTokKind::RParen => {
                depth -= 1;
                if depth == 0 {
                    let after = next_code_idx(tokens, j + 1)?;
                    if matches!(&tokens[after].kind, FmtTokKind::Op(o) if o == "->") {
                        return Some(i2);
                    }
                    return None;
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

/// Marks the `.` that ends the binders of each `forall` (Emet ADR 0076), the first `.`
/// after the keyword, and the `::` of the kind annotations of the binders.
fn classify_forall_dots(tokens: &mut [FmtTok]) {
    let mut in_binders = false;
    for tok in tokens.iter_mut() {
        match &tok.kind {
            FmtTokKind::Word(w) if w == "forall" => in_binders = true,
            FmtTokKind::Dot if in_binders => {
                tok.kind = FmtTokKind::ForallDot;
                in_binders = false;
            }
            FmtTokKind::Op(o) if in_binders && o == "::" => {
                tok.kind = FmtTokKind::TypeColonColon;
            }
            FmtTokKind::QualColonColon if in_binders => {
                tok.kind = FmtTokKind::TypeColonColon;
            }
            _ => {}
        }
    }
}

fn classify_colon_colon(tokens: &mut [FmtTok]) {
    let mut pre_type_cc = vec![false; tokens.len()];
    {
        let mut scan_classifier = NewlineClassifier::new();
        let mut in_data_scan = false;
        for idx in 0..tokens.len() {
            match &tokens[idx].kind {
                FmtTokKind::Newline => {
                    let next_role = next_code_idx(tokens, idx + 1).map(|i| tokens[i].layout_role());
                    if scan_classifier.step_newline(next_role) == NewlineKind::SepNl
                        && scan_classifier.is_stack_empty()
                    {
                        in_data_scan = false;
                    }
                }
                FmtTokKind::Comment(_) => {}
                _ => {
                    let role = tokens[idx].layout_role();
                    if let FmtTokKind::Word(w) = &tokens[idx].kind {
                        if w == "data" && scan_classifier.is_stack_empty() {
                            in_data_scan = true;
                        } else if w == "where" && scan_classifier.is_stack_empty() {
                            in_data_scan = false;
                        }
                    }
                    if matches!(tokens[idx].kind, FmtTokKind::LParen)
                        && let Some(cc_idx) = is_dep_fun_colon_at(tokens, idx)
                    {
                        pre_type_cc[cc_idx] = true;
                    }
                    let ev = scan_classifier.step_token(role);
                    if ev == Some(Delim::BraceRecord)
                        && !in_data_scan
                        && let Some(cc_idx) = is_refinement_colon_at(tokens, idx)
                    {
                        pre_type_cc[cc_idx] = true;
                    }
                }
            }
        }
    }

    let mut classifier = NewlineClassifier::new();
    let mut at_item_start = true;
    let mut item_ident_seen = false;
    let mut in_import = false;
    let mut in_data_decl = false;
    let mut after_pub_kw = false;
    let mut pub_paren_depth = 0usize;
    let mut record_is_data_stack: Vec<bool> = Vec::new();
    let mut at_record_field_start = false;

    for idx in 0..tokens.len() {
        let is_nl = tokens[idx].kind == FmtTokKind::Newline;
        if is_nl {
            let next_role = next_code_idx(tokens, idx + 1).map(|i| tokens[i].layout_role());
            if classifier.step_newline(next_role) == NewlineKind::SepNl
                || classifier.is_after_annotation()
            {
                at_item_start = true;
                item_ident_seen = false;
                in_import = false;
                after_pub_kw = false;
                if classifier.is_stack_empty() {
                    in_data_decl = false;
                }
            }
            continue;
        }
        if matches!(tokens[idx].kind, FmtTokKind::Comment(_)) {
            continue;
        }

        let role = tokens[idx].layout_role();
        let was_stack_empty = classifier.is_stack_empty();
        let in_data_record = record_is_data_stack.last().copied().unwrap_or(false);

        let mut new_kind = None;
        match &tokens[idx].kind {
            FmtTokKind::Op(op) if op == "::" => {
                if pub_paren_depth > 0 {
                    new_kind = Some(FmtTokKind::QualColonColon);
                } else {
                    let is_type_sig = pre_type_cc[idx]
                        || (!in_import
                            && ((at_item_start && item_ident_seen)
                                || (in_data_record && at_record_field_start && item_ident_seen)));
                    new_kind = Some(if is_type_sig {
                        FmtTokKind::TypeColonColon
                    } else {
                        FmtTokKind::QualColonColon
                    });
                    at_item_start = false;
                    at_record_field_start = false;
                    item_ident_seen = false;
                    after_pub_kw = false;
                }
            }
            FmtTokKind::LParen => {
                if after_pub_kw {
                    pub_paren_depth += 1;
                } else {
                    at_item_start = false;
                    at_record_field_start = false;
                    item_ident_seen = false;
                }
            }
            FmtTokKind::RParen => {
                if pub_paren_depth > 0 {
                    pub_paren_depth -= 1;
                    if pub_paren_depth == 0 {
                        after_pub_kw = false;
                    }
                } else {
                    at_item_start = false;
                    at_record_field_start = false;
                    item_ident_seen = false;
                }
            }
            FmtTokKind::LBrace => {
                after_pub_kw = false;
            }
            FmtTokKind::RBrace => {
                at_item_start = false;
                at_record_field_start = false;
                item_ident_seen = false;
                after_pub_kw = false;
            }
            FmtTokKind::Semi => {
                at_item_start = true;
                item_ident_seen = false;
                in_import = false;
                after_pub_kw = false;
            }
            FmtTokKind::Comma => {
                if in_data_record {
                    at_record_field_start = true;
                    item_ident_seen = false;
                    after_pub_kw = false;
                } else {
                    at_item_start = false;
                    item_ident_seen = false;
                }
            }
            FmtTokKind::Op(op) if (op == "=" || op == "|") && in_data_decl && was_stack_empty => {
                at_item_start = true;
                item_ident_seen = false;
                after_pub_kw = false;
            }
            FmtTokKind::Word(w) if pub_paren_depth == 0 => {
                if (at_item_start || at_record_field_start) && w == "pub" {
                    after_pub_kw = true;
                } else if (at_item_start || at_record_field_start) && w == "lazy" {
                    after_pub_kw = false;
                } else if at_item_start && w == "import" {
                    in_import = true;
                    at_item_start = false;
                    after_pub_kw = false;
                } else if at_item_start && w == "data" && was_stack_empty {
                    in_data_decl = true;
                    at_item_start = false;
                    after_pub_kw = false;
                } else if in_data_decl && w == "where" && was_stack_empty {
                    in_data_decl = false;
                    at_item_start = false;
                    after_pub_kw = false;
                } else if at_item_start || at_record_field_start {
                    if !item_ident_seen {
                        item_ident_seen = true;
                    } else {
                        at_item_start = false;
                        at_record_field_start = false;
                    }
                    after_pub_kw = false;
                } else {
                    at_item_start = false;
                    at_record_field_start = false;
                    after_pub_kw = false;
                }
            }
            _ if pub_paren_depth == 0 => {
                at_item_start = false;
                at_record_field_start = false;
                item_ident_seen = false;
                after_pub_kw = false;
            }
            _ => {}
        }

        if let Some(kind) = new_kind {
            tokens[idx].kind = kind;
        }

        match classifier.step_token(role) {
            Some(Delim::BraceBlock) => {
                at_item_start = true;
                item_ident_seen = false;
                in_import = false;
                after_pub_kw = false;
                if in_data_decl {
                    in_data_decl = false;
                }
            }
            Some(Delim::BraceRecord) if matches!(tokens[idx].kind, FmtTokKind::LBrace) => {
                let is_data_rec = in_data_decl && was_stack_empty;
                record_is_data_stack.push(is_data_rec);
                if is_data_rec {
                    at_record_field_start = true;
                    item_ident_seen = false;
                }
            }
            Some(Delim::BraceRecord) => {
                record_is_data_stack.pop();
            }
            _ => {}
        }
        if classifier.is_after_annotation() {
            at_item_start = true;
            at_record_field_start = false;
            item_ident_seen = false;
            after_pub_kw = false;
        }
    }
}

fn is_effect_opener_tok(kind: &FmtTokKind, in_type_ctx: bool) -> bool {
    match kind {
        FmtTokKind::TypeColonColon => true,
        FmtTokKind::Op(p) => matches!(p.as_str(), "->" | "=>" | "="),
        FmtTokKind::LParen | FmtTokKind::Comma if in_type_ctx => true,
        _ => false,
    }
}

fn sort_effect_rows(tokens: Vec<FmtTok>) -> Vec<FmtTok> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    let mut last_code: Option<FmtTokKind> = None;
    let mut classifier = NewlineClassifier::new();
    let mut in_type_ctx = false;

    while i < tokens.len() {
        match &tokens[i].kind {
            FmtTokKind::Newline => {
                let next_role = next_code_idx(&tokens, i + 1).map(|k| tokens[k].layout_role());
                if classifier.step_newline(next_role) == NewlineKind::SepNl {
                    in_type_ctx = false;
                }
                out.push(tokens[i].clone());
                i += 1;
                continue;
            }
            FmtTokKind::Comment(_) => {
                out.push(tokens[i].clone());
                i += 1;
                continue;
            }
            _ => {}
        }

        if let FmtTokKind::Op(op) = &tokens[i].kind
            && op == "<"
            && last_code
                .as_ref()
                .is_some_and(|k| is_effect_opener_tok(k, in_type_ctx))
        {
            let mut j = i + 1;
            let mut depth = 1usize;
            let mut has_nl_or_comment = false;
            while j < tokens.len() && depth > 0 {
                match &tokens[j].kind {
                    FmtTokKind::Op(o) if o == "<" => depth += 1,
                    FmtTokKind::Op(o) if o == ">" => depth -= 1,
                    FmtTokKind::Newline | FmtTokKind::Comment(_) => {
                        has_nl_or_comment = true;
                        break;
                    }
                    _ => {}
                }
                if depth > 0 {
                    j += 1;
                }
            }
            if depth == 0 && !has_nl_or_comment {
                let inner = &tokens[i + 1..j];
                let sorted = reorder_effect_inner(inner);
                classifier.step_token(tokens[i].layout_role());
                out.push(tokens[i].clone());
                for tok in sorted {
                    if !tok.is_trivia() {
                        classifier.step_token(tok.layout_role());
                    }
                    out.push(tok);
                }
                classifier.step_token(tokens[j].layout_role());
                out.push(tokens[j].clone());
                last_code = Some(FmtTokKind::Op(">".to_owned()));
                i = j + 1;
                continue;
            }
        }

        match &tokens[i].kind {
            FmtTokKind::TypeColonColon => in_type_ctx = true,
            FmtTokKind::Word(w) if w == "type" && classifier.is_stack_empty() => {
                in_type_ctx = true;
            }
            FmtTokKind::Semi => in_type_ctx = false,
            _ => {}
        }

        classifier.step_token(tokens[i].layout_role());
        last_code = Some(tokens[i].kind.clone());
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

fn reorder_effect_inner(inner: &[FmtTok]) -> Vec<FmtTok> {
    let mut nested = 0usize;
    let mut pipe_pos = None;
    for (idx, tok) in inner.iter().enumerate() {
        match &tok.kind {
            FmtTokKind::LParen | FmtTokKind::LBracket | FmtTokKind::LBrace => nested += 1,
            FmtTokKind::RParen | FmtTokKind::RBracket | FmtTokKind::RBrace => {
                nested = nested.saturating_sub(1);
            }
            FmtTokKind::Op(o) if o == "<" => nested += 1,
            FmtTokKind::Op(o) if o == ">" => nested = nested.saturating_sub(1),
            FmtTokKind::Op(o) if o == "|" && nested == 0 => {
                pipe_pos = Some(idx);
                break;
            }
            _ => {}
        }
    }

    let (head, tail) = match pipe_pos {
        Some(idx) => (&inner[..idx], Some(&inner[idx..])),
        None => (inner, None),
    };

    let mut items: Vec<Vec<FmtTok>> = Vec::new();
    let mut current = Vec::new();
    let mut item_nested = 0usize;
    for tok in head {
        match &tok.kind {
            FmtTokKind::LParen | FmtTokKind::LBracket | FmtTokKind::LBrace => item_nested += 1,
            FmtTokKind::RParen | FmtTokKind::RBracket | FmtTokKind::RBrace => {
                item_nested = item_nested.saturating_sub(1);
            }
            FmtTokKind::Op(o) if o == "<" => item_nested += 1,
            FmtTokKind::Op(o) if o == ">" => item_nested = item_nested.saturating_sub(1),
            FmtTokKind::Comma if item_nested == 0 => {
                if !current.is_empty() {
                    items.push(std::mem::take(&mut current));
                }
                continue;
            }
            _ => {}
        }
        current.push(tok.clone());
    }
    if !current.is_empty() {
        items.push(current);
    }

    items.sort_by_key(|item| {
        let kinds: Vec<FmtTokKind> = item.iter().map(|t| t.kind.clone()).collect();
        render_line_tokens_with_angle(&kinds, 1)
    });

    let mut rebuilt = Vec::new();
    for (idx, item) in items.into_iter().enumerate() {
        if idx > 0 {
            rebuilt.push(FmtTok {
                kind: FmtTokKind::Comma,
                span: ByteRange::new(0, 0),
            });
        }
        rebuilt.extend(item);
    }
    if let Some(tail_slice) = tail {
        rebuilt.extend(tail_slice.iter().cloned());
    }
    rebuilt
}

fn is_empty_block_ahead(tokens: &[FmtTok], lbrace_idx: usize) -> bool {
    let Some(next_idx) =
        (lbrace_idx + 1..tokens.len()).find(|&k| tokens[k].kind != FmtTokKind::Newline)
    else {
        return false;
    };
    matches!(tokens[next_idx].kind, FmtTokKind::RBrace)
}

fn insert_structural_newlines(tokens: &[FmtTok]) -> Vec<FmtTok> {
    let mut out: Vec<FmtTok> = Vec::with_capacity(tokens.len() + 16);
    let mut classifier = NewlineClassifier::new();
    let mut in_data_eq = false;
    let mut brace_block_empty_stack: Vec<bool> = Vec::new();
    let mut i = 0usize;

    while i < tokens.len() {
        let tok = &tokens[i];
        match &tok.kind {
            FmtTokKind::Newline => {
                if brace_block_empty_stack.last() == Some(&true) {
                    i += 1;
                    continue;
                }
                let next_role = next_code_idx(tokens, i + 1).map(|k| tokens[k].layout_role());
                if classifier.step_newline(next_role) == NewlineKind::SepNl
                    && classifier.is_stack_empty()
                {
                    in_data_eq = false;
                }
                out.push(tok.clone());
                i += 1;
            }
            FmtTokKind::Comment(_) => {
                out.push(tok.clone());
                i += 1;
            }
            _ => {
                let role = tok.layout_role();
                let was_stack_empty = classifier.is_stack_empty();
                let stack_top_before = classifier.stack_top();

                if let FmtTokKind::Word(w) = &tok.kind {
                    if w == "data" && was_stack_empty {
                        in_data_eq = true;
                    } else if w == "where" && was_stack_empty {
                        in_data_eq = false;
                    }
                }

                // Insert structural newline before guard `|` lines.
                if matches!(&tok.kind, FmtTokKind::Op(op) if op == "|")
                    && matches!(stack_top_before, None | Some(Delim::BraceBlock))
                    && !in_data_eq
                    && out
                        .last()
                        .is_some_and(|prev| prev.kind != FmtTokKind::Newline)
                {
                    out.push(FmtTok {
                        kind: FmtTokKind::Newline,
                        span: ByteRange::new(tok.span.start, tok.span.start),
                    });
                }

                let event = classifier.step_token(role);

                // Insert structural newline before non-empty block `}`.
                if matches!(tok.kind, FmtTokKind::RBrace) && event == Some(Delim::BraceBlock) {
                    let is_empty = brace_block_empty_stack.pop().unwrap_or(false);
                    if !is_empty
                        && out
                            .last()
                            .is_some_and(|prev| prev.kind != FmtTokKind::Newline)
                    {
                        out.push(FmtTok {
                            kind: FmtTokKind::Newline,
                            span: ByteRange::new(tok.span.start, tok.span.start),
                        });
                    }
                }

                out.push(tok.clone());

                // Insert structural newline after non-empty block `{`.
                if matches!(tok.kind, FmtTokKind::LBrace) && event == Some(Delim::BraceBlock) {
                    let is_empty = is_empty_block_ahead(tokens, i);
                    brace_block_empty_stack.push(is_empty);
                    if !is_empty
                        && !matches!(
                            tokens.get(i + 1).map(|t| &t.kind),
                            Some(FmtTokKind::Newline | FmtTokKind::Comment(_)) | None
                        )
                    {
                        out.push(FmtTok {
                            kind: FmtTokKind::Newline,
                            span: ByteRange::new(tok.span.end, tok.span.end),
                        });
                    }
                }

                // Insert structural newline after an inline annotation before the following annotation/decl.
                if classifier.is_after_annotation()
                    && !matches!(
                        tokens.get(i + 1).map(|t| &t.kind),
                        Some(FmtTokKind::Newline | FmtTokKind::Comment(_) | FmtTokKind::LParen)
                            | None
                    )
                    && !matches!(
                        tokens.get(i + 1).map(|t| &t.kind),
                        Some(FmtTokKind::Word(w)) if w == "()"
                    )
                {
                    out.push(FmtTok {
                        kind: FmtTokKind::Newline,
                        span: ByteRange::new(tok.span.end, tok.span.end),
                    });
                }

                i += 1;
            }
        }
    }

    out
}

fn line_has_case_of(cur_line: &[FmtTokKind]) -> bool {
    let has_case = cur_line
        .iter()
        .any(|t| matches!(t, FmtTokKind::Word(w) if w == "case"));
    let last_non_comment = cur_line
        .iter()
        .rev()
        .find(|t| !matches!(t, FmtTokKind::Comment(_)));
    has_case && matches!(last_non_comment, Some(FmtTokKind::Word(w)) if w == "of")
}

fn layout_and_render(tokens: Vec<FmtTok>) -> String {
    let mut lines: Vec<(usize, String)> = Vec::new();
    let mut cur_line: Vec<FmtTokKind> = Vec::new();
    let mut classifier = NewlineClassifier::new();
    let mut indent_stack: Vec<usize> = Vec::new();
    let mut case_indent_stack: Vec<(usize, usize)> = Vec::new();
    let mut cur_line_indent = 0usize;
    let mut pending_blank = false;

    for (idx, tok) in tokens.iter().enumerate() {
        match &tok.kind {
            FmtTokKind::Newline => {
                if cur_line.is_empty() {
                    if !lines.is_empty() {
                        pending_blank = true;
                    }
                    continue;
                }

                let line_starts_with_close = matches!(
                    cur_line.first(),
                    Some(FmtTokKind::RBrace | FmtTokKind::RParen | FmtTokKind::RBracket)
                );
                let line_indent = if line_starts_with_close {
                    indent_stack.last().copied().unwrap_or(cur_line_indent)
                } else {
                    cur_line_indent
                };

                for item in &cur_line {
                    match item {
                        FmtTokKind::LBrace | FmtTokKind::LParen | FmtTokKind::LBracket => {
                            indent_stack.push(line_indent);
                        }
                        FmtTokKind::RBrace | FmtTokKind::RParen | FmtTokKind::RBracket => {
                            indent_stack.pop();
                            while case_indent_stack
                                .last()
                                .is_some_and(|&(_, depth)| indent_stack.len() <= depth)
                            {
                                case_indent_stack.pop();
                            }
                        }
                        _ => {}
                    }
                }

                if line_has_case_of(&cur_line) {
                    case_indent_stack.push((line_indent, indent_stack.len()));
                }

                if pending_blank && !lines.is_empty() {
                    lines.push((0, String::new()));
                }
                pending_blank = false;

                lines.push((line_indent, render_line_tokens(&cur_line)));
                cur_line.clear();

                let next_role = next_code_idx(&tokens, idx + 1).map(|k| tokens[k].layout_role());
                let nl_kind = classifier.step_newline(next_role);

                if nl_kind == NewlineKind::SepNl
                    && indent_stack.is_empty()
                    && classifier.is_stack_empty()
                {
                    case_indent_stack.clear();
                }

                let base_indent = if let Some(&open_ind) = indent_stack.last() {
                    open_ind + 2
                } else if let Some(&(case_ind, _)) = case_indent_stack.last() {
                    case_ind + 2
                } else {
                    0
                };
                cur_line_indent =
                    if nl_kind == NewlineKind::SepNl || classifier.is_after_annotation() {
                        base_indent
                    } else {
                        base_indent + 2
                    };
            }
            FmtTokKind::Comment(c) => {
                cur_line.push(FmtTokKind::Comment(c.clone()));
            }
            other => {
                classifier.step_token(tok.layout_role());
                cur_line.push(other.clone());
            }
        }
    }

    if !cur_line.is_empty() {
        let line_starts_with_close = matches!(
            cur_line.first(),
            Some(FmtTokKind::RBrace | FmtTokKind::RParen | FmtTokKind::RBracket)
        );
        let line_indent = if line_starts_with_close {
            indent_stack.last().copied().unwrap_or(cur_line_indent)
        } else {
            cur_line_indent
        };
        if pending_blank && !lines.is_empty() {
            lines.push((0, String::new()));
        }
        lines.push((line_indent, render_line_tokens(&cur_line)));
    }

    while lines.last().is_some_and(|(_, s)| s.is_empty()) {
        lines.pop();
    }

    let mut out = String::new();
    for (indent, content) in lines {
        if content.is_empty() {
            out.push('\n');
        } else {
            for _ in 0..indent {
                out.push(' ');
            }
            out.push_str(content.trim_end());
            out.push('\n');
        }
    }
    out
}

fn render_line_tokens(tokens: &[FmtTokKind]) -> String {
    render_line_tokens_with_angle(tokens, 0)
}

fn render_line_tokens_with_angle(tokens: &[FmtTokKind], initial_angle_depth: usize) -> String {
    let mut out = String::new();
    let mut angle_depth = initial_angle_depth;
    let mut in_type_ctx = initial_angle_depth > 0
        || matches!(tokens.first(), Some(FmtTokKind::Word(w)) if w == "type");
    let mut unary_minus_pending = false;
    // One entry per open `{` on the line: whether it opens the name list of an
    // `import` (`import M::{a, b}`, Emet ADR 0140).
    let mut brace_is_import_list: Vec<bool> = Vec::new();
    let mut seen_import = false;

    for (idx, tok) in tokens.iter().enumerate() {
        let prev = idx.checked_sub(1).and_then(|p| tokens.get(p));
        let prev2 = idx.checked_sub(2).and_then(|p| tokens.get(p));
        let in_import_list = brace_is_import_list.last().copied().unwrap_or(false);

        if idx > 0
            && !unary_minus_pending
            && needs_space(prev, prev2, tok, angle_depth, in_import_list)
        {
            out.push(' ');
        }
        unary_minus_pending = false;
        match tok {
            FmtTokKind::Word(w) if w == "import" => seen_import = true,
            FmtTokKind::LBrace => brace_is_import_list
                .push(seen_import && matches!(prev, Some(FmtTokKind::QualColonColon))),
            FmtTokKind::RBrace => {
                brace_is_import_list.pop();
            }
            _ => {}
        }

        match tok {
            FmtTokKind::Word(w) | FmtTokKind::Other(w) => out.push_str(w),
            FmtTokKind::Number(n) => out.push_str(n),
            FmtTokKind::Quoted(q) => out.push_str(q),
            FmtTokKind::Symbol(s) => out.push_str(s),
            FmtTokKind::QualColonColon | FmtTokKind::TypeColonColon => {
                if matches!(tok, FmtTokKind::TypeColonColon) {
                    in_type_ctx = true;
                }
                out.push_str("::");
            }
            FmtTokKind::Op(op) => {
                if op == "-" && is_unary_minus(prev) {
                    unary_minus_pending = true;
                }
                if op == "<" && prev.is_some_and(|p| is_effect_opener_tok(p, in_type_ctx)) {
                    angle_depth += 1;
                } else if op == ">" && angle_depth > 0 {
                    angle_depth -= 1;
                }
                out.push_str(op);
            }
            FmtTokKind::LParen => out.push('('),
            FmtTokKind::RParen => out.push(')'),
            FmtTokKind::LBracket => out.push('['),
            FmtTokKind::RBracket => out.push(']'),
            FmtTokKind::LBrace => out.push('{'),
            FmtTokKind::RBrace => out.push('}'),
            FmtTokKind::Comma => out.push(','),
            FmtTokKind::Semi => out.push(';'),
            FmtTokKind::Dot | FmtTokKind::ForallDot => out.push('.'),
            FmtTokKind::At => out.push('@'),
            FmtTokKind::Comment(c) => out.push_str(c),
            FmtTokKind::Newline => {}
        }
    }
    out
}

fn is_unary_minus(prev: Option<&FmtTokKind>) -> bool {
    match prev {
        None => true,
        Some(
            FmtTokKind::LParen
            | FmtTokKind::LBracket
            | FmtTokKind::LBrace
            | FmtTokKind::Comma
            | FmtTokKind::Semi
            | FmtTokKind::TypeColonColon
            | FmtTokKind::Op(_),
        ) => true,
        Some(FmtTokKind::Word(w)) => matches!(
            w.as_str(),
            "case"
                | "of"
                | "where"
                | "handle"
                | "with"
                | "perform"
                | "assume"
                | "in"
                | "resume"
                | "otherwise"
        ),
        _ => false,
    }
}

fn needs_space(
    prev: Option<&FmtTokKind>,
    prev2: Option<&FmtTokKind>,
    cur: &FmtTokKind,
    angle_depth: usize,
    in_import_list: bool,
) -> bool {
    let Some(prev) = prev else {
        return false;
    };

    if matches!(cur, FmtTokKind::Comment(_)) {
        return true;
    }

    // `forall a. T`: no space before the `.` that ends the binders, one after it
    // (Emet ADR 0076).
    if matches!(cur, FmtTokKind::ForallDot) {
        return false;
    }
    if matches!(prev, FmtTokKind::ForallDot) {
        return true;
    }

    // No space around `.` or qualifier `::` (expressions, types, import, pub(in ...)).
    if matches!(cur, FmtTokKind::Dot | FmtTokKind::QualColonColon)
        || matches!(prev, FmtTokKind::Dot | FmtTokKind::QualColonColon)
    {
        return false;
    }

    // Angle effect rows: `<Console, File>` and `<|e>` and `<E1 | e>`
    if angle_depth > 0 {
        if matches!(prev, FmtTokKind::Op(o) if o == "<") {
            return false;
        }
        if matches!(cur, FmtTokKind::Op(o) if o == ">") {
            return false;
        }
        if matches!(prev, FmtTokKind::Op(o) if o == "|")
            && matches!(prev2, Some(FmtTokKind::Op(o)) if o == "<")
        {
            return false;
        }
    }

    // Annotation syntax `@ident(...)` stays tight around `@` and `(`.
    if matches!(prev, FmtTokKind::At) {
        return false;
    }
    if matches!(prev2, Some(FmtTokKind::At))
        && matches!(prev, FmtTokKind::Word(_))
        && (matches!(cur, FmtTokKind::LParen) || matches!(cur, FmtTokKind::Word(w) if w == "()"))
    {
        return false;
    }

    // Visibility modifier `pub(...)` stays tight (`pub(package)`, `pub(in a::b)`).
    if matches!(prev, FmtTokKind::Word(w) if w == "pub") && matches!(cur, FmtTokKind::LParen) {
        return false;
    }

    // A lambda's `\` stays tight to its first parameter: `\x y -> e` (Emet ADR 0079).
    if matches!(prev, FmtTokKind::Op(o) if o == "\\") {
        return false;
    }

    // Tight delimiters
    if matches!(prev, FmtTokKind::LParen | FmtTokKind::LBracket) {
        return false;
    }
    if matches!(
        cur,
        FmtTokKind::RParen | FmtTokKind::RBracket | FmtTokKind::Comma | FmtTokKind::Semi
    ) {
        return false;
    }

    // The name list of an `import` stays tight inside its braces:
    // `import M::{a, b}` (Emet ADR 0140).
    if in_import_list && (matches!(prev, FmtTokKind::LBrace) || matches!(cur, FmtTokKind::RBrace)) {
        return false;
    }

    // Record braces `{ x = 0 }` get spaces inside; empty `{}` stays tight.
    if matches!(prev, FmtTokKind::LBrace) && matches!(cur, FmtTokKind::RBrace) {
        return false;
    }

    true
}

fn verify_formatted_output(
    file: &str,
    orig_sorted_tokens: &[FmtTok],
    orig_module: &Module,
    formatted: &str,
) -> Result<(), DiagnosticBag> {
    let mut fmt_bag = DiagnosticBag::new();
    let Some((fmt_module, fmt_tokens)) = parse_with_tokens(file, formatted, &mut fmt_bag) else {
        fmt_bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01009"),
            Span::new(file, 1, 1, ByteRange::new(0, 0)),
            "internal formatter guard rejected formatted output that failed to parse",
        ));
        return Err(fmt_bag);
    };

    let orig_non_trivia = extract_normalized_non_trivia_tokens(orig_sorted_tokens);
    let fmt_non_trivia = normalized_non_trivia_tokens(fmt_tokens);
    if orig_non_trivia != fmt_non_trivia {
        let mut bag = DiagnosticBag::new();
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01009"),
            Span::new(file, 1, 1, ByteRange::new(0, 0)),
            "internal formatter guard detected non-trivia token mismatch after formatting",
        ));
        return Err(bag);
    }

    let canon_orig = canonicalize_module(orig_module);
    let canon_fmt = canonicalize_module(&fmt_module);
    if canon_orig != canon_fmt {
        let mut bag = DiagnosticBag::new();
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01009"),
            Span::new(file, 1, 1, ByteRange::new(0, 0)),
            "internal formatter guard detected AST mismatch after formatting",
        ));
        return Err(bag);
    }

    Ok(())
}

fn normalized_non_trivia_tokens(tokens: Vec<LosslessToken>) -> Vec<FmtTokKind> {
    let mut toks = from_lossless_tokens(tokens);
    classify_colon_colon(&mut toks);
    let sorted = sort_effect_rows(toks);
    extract_normalized_non_trivia_tokens(&sorted)
}

fn extract_normalized_non_trivia_tokens(sorted: &[FmtTok]) -> Vec<FmtTokKind> {
    sorted
        .iter()
        .filter(|t| !t.is_trivia())
        .flat_map(|t| match &t.kind {
            FmtTokKind::QualColonColon | FmtTokKind::TypeColonColon => {
                vec![FmtTokKind::Op("::".to_owned())]
            }
            FmtTokKind::ForallDot => vec![FmtTokKind::Dot],
            FmtTokKind::Word(w) if w == "()" => {
                vec![FmtTokKind::LParen, FmtTokKind::RParen]
            }
            other => vec![other.clone()],
        })
        .collect()
}

fn canonicalize_module(module: &Module) -> Module {
    Module {
        decls: module
            .decls
            .iter()
            .map(|d| Spanned::new(canonicalize_decl(&d.node), d.span))
            .collect(),
    }
}

fn canonicalize_decl(decl: &Decl) -> Decl {
    match decl {
        Decl::Import {
            annotations,
            vis,
            target,
            items,
            empty,
        } => Decl::Import {
            annotations: annotations.clone(),
            vis: vis.clone(),
            target: target.clone(),
            items: items.clone(),
            empty: *empty,
        },
        Decl::Data {
            annotations,
            vis,
            name,
            params,
            ctors,
            deriving,
            deriving_via,
            is_newtype,
        } => Decl::Data {
            annotations: annotations.clone(),
            vis: vis.clone(),
            name: name.clone(),
            params: params.iter().map(canonicalize_type_param).collect(),
            ctors: ctors
                .iter()
                .map(|c| Spanned::new(canonicalize_data_ctor(&c.node), c.span))
                .collect(),
            deriving: deriving.clone(),
            deriving_via: deriving_via.clone(),
            is_newtype: *is_newtype,
        },
        Decl::TypeAlias {
            annotations,
            vis,
            name,
            params,
            ty,
        } => Decl::TypeAlias {
            annotations: annotations.clone(),
            vis: vis.clone(),
            name: name.clone(),
            params: params.iter().map(canonicalize_type_param).collect(),
            ty: canonicalize_spanned_type(ty),
        },
        Decl::Class {
            annotations,
            vis,
            supers,
            name,
            params,
            methods,
            defaults,
        } => Decl::Class {
            annotations: annotations.clone(),
            vis: vis.clone(),
            supers: supers.iter().map(canonicalize_spanned_constraint).collect(),
            name: name.clone(),
            params: params.iter().map(canonicalize_type_param).collect(),
            methods: methods
                .iter()
                .map(|m| {
                    let mut mc = m.node.clone();
                    mc.ty = canonicalize_spanned_type(&m.node.ty);
                    Spanned::new(mc, m.span)
                })
                .collect(),
            defaults: defaults
                .iter()
                .map(|f| Spanned::new(canonicalize_fun_eq(&f.node), f.span))
                .collect(),
        },
        Decl::Effect {
            annotations,
            vis,
            name,
            params,
            ops,
        } => Decl::Effect {
            annotations: annotations.clone(),
            vis: vis.clone(),
            name: name.clone(),
            params: params.iter().map(canonicalize_type_param).collect(),
            ops: ops
                .iter()
                .map(|op| {
                    let mut oc = op.node.clone();
                    oc.ty = canonicalize_spanned_type(&op.node.ty);
                    Spanned::new(oc, op.span)
                })
                .collect(),
        },
        Decl::Instance {
            annotations,
            constraints,
            class_name,
            args,
            methods,
        } => Decl::Instance {
            annotations: annotations.clone(),
            constraints: constraints
                .iter()
                .map(canonicalize_spanned_constraint)
                .collect(),
            class_name: class_name.clone(),
            args: args.iter().map(canonicalize_spanned_type).collect(),
            methods: methods
                .iter()
                .map(|f| Spanned::new(canonicalize_fun_eq(&f.node), f.span))
                .collect(),
        },
        Decl::Default { annotations, types } => Decl::Default {
            annotations: annotations.clone(),
            types: types.iter().map(canonicalize_spanned_type).collect(),
        },
        Decl::TypeSig {
            annotations,
            vis,
            name,
            is_lazy,
            ty,
        } => Decl::TypeSig {
            annotations: annotations.clone(),
            vis: vis.clone(),
            name: name.clone(),
            is_lazy: *is_lazy,
            ty: canonicalize_spanned_type(ty),
        },
        Decl::FunEq(eq) => Decl::FunEq(canonicalize_fun_eq(eq)),
    }
}

fn canonicalize_type_param(p: &TypeParam) -> TypeParam {
    TypeParam {
        name: p.name.clone(),
        kind: p
            .kind
            .as_ref()
            .map(|k| Spanned::new(canonicalize_kind(&k.node), k.span)),
    }
}

fn canonicalize_kind(k: &KindExpr) -> KindExpr {
    k.clone()
}

fn canonicalize_data_ctor(ctor: &DataCtor) -> DataCtor {
    let kind = match &ctor.kind {
        CtorKind::Positional(ts) => {
            CtorKind::Positional(ts.iter().map(canonicalize_spanned_type).collect())
        }
        CtorKind::Record(fields) => CtorKind::Record(
            fields
                .iter()
                .map(|f| {
                    Spanned::new(
                        RecordField {
                            vis: f.node.vis.clone(),
                            name: f.node.name.clone(),
                            ty: canonicalize_spanned_type(&f.node.ty),
                        },
                        f.span,
                    )
                })
                .collect(),
        ),
        CtorKind::Gadt(t) => CtorKind::Gadt(canonicalize_spanned_type(t)),
    };
    DataCtor {
        name: ctor.name.clone(),
        kind,
    }
}

fn canonicalize_spanned_constraint(c: &Spanned<TypeConstraint>) -> Spanned<TypeConstraint> {
    Spanned::new(
        TypeConstraint {
            class_name: c.node.class_name.clone(),
            args: c.node.args.iter().map(canonicalize_spanned_type).collect(),
        },
        c.span,
    )
}

fn canonicalize_spanned_type(t: &Spanned<TypeExpr>) -> Spanned<TypeExpr> {
    Spanned::new(canonicalize_type(&t.node), t.span)
}

fn canonicalize_type(t: &TypeExpr) -> TypeExpr {
    match t {
        TypeExpr::Unit
        | TypeExpr::Con(_)
        | TypeExpr::QualifiedCon(_)
        | TypeExpr::Var(_)
        | TypeExpr::IntLit(_)
        | TypeExpr::Lit(_) => t.clone(),
        TypeExpr::App(a, b) => TypeExpr::App(
            Box::new(canonicalize_spanned_type(a)),
            Box::new(canonicalize_spanned_type(b)),
        ),
        TypeExpr::Tuple(xs) => TypeExpr::Tuple(xs.iter().map(canonicalize_spanned_type).collect()),
        TypeExpr::Fun {
            multiplicity,
            param,
            effect,
            ret,
        } => TypeExpr::Fun {
            multiplicity: *multiplicity,
            param: Box::new(canonicalize_spanned_type(param)),
            effect: effect.as_ref().map(canonicalize_effect_row),
            ret: Box::new(canonicalize_spanned_type(ret)),
        },
        TypeExpr::DepFun {
            multiplicity,
            param_name,
            param,
            effect,
            ret,
        } => TypeExpr::DepFun {
            multiplicity: *multiplicity,
            param_name: param_name.clone(),
            param: Box::new(canonicalize_spanned_type(param)),
            effect: effect.as_ref().map(canonicalize_effect_row),
            ret: Box::new(canonicalize_spanned_type(ret)),
        },
        TypeExpr::EffectAnnotated { effect, ty } => TypeExpr::EffectAnnotated {
            effect: canonicalize_effect_row(effect),
            ty: Box::new(canonicalize_spanned_type(ty)),
        },
        TypeExpr::Constrained { constraints, ty } => TypeExpr::Constrained {
            constraints: constraints
                .iter()
                .map(canonicalize_spanned_constraint)
                .collect(),
            ty: Box::new(canonicalize_spanned_type(ty)),
        },
        TypeExpr::Forall { binders, ty } => TypeExpr::Forall {
            binders: binders.clone(),
            ty: Box::new(canonicalize_spanned_type(ty)),
        },
        TypeExpr::RowArg(row) => TypeExpr::RowArg(canonicalize_effect_row(row)),
        TypeExpr::Record { fields, tail } => {
            let mut sorted: Vec<(String, Spanned<TypeExpr>)> = fields
                .iter()
                .map(|(k, v)| (k.clone(), canonicalize_spanned_type(v)))
                .collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            TypeExpr::Record {
                fields: sorted,
                tail: tail.clone(),
            }
        }
        TypeExpr::Refined { var, base, pred } => TypeExpr::Refined {
            var: var.clone(),
            base: Box::new(canonicalize_spanned_type(base)),
            pred: Box::new(canonicalize_spanned_expr(pred)),
        },
        TypeExpr::Arith { op, lhs, rhs } => TypeExpr::Arith {
            op: *op,
            lhs: Box::new(canonicalize_spanned_type(lhs)),
            rhs: Box::new(canonicalize_spanned_type(rhs)),
        },
        TypeExpr::Lazy(inner) => TypeExpr::Lazy(Box::new(canonicalize_spanned_type(inner))),
    }
}

fn canonicalize_effect_row(row: &EffectRowExpr) -> EffectRowExpr {
    let mut effects: Vec<Spanned<TypeExpr>> =
        row.effects.iter().map(canonicalize_spanned_type).collect();
    effects.sort_by_key(|e| type_expr_sort_key(&e.node));
    EffectRowExpr {
        effects,
        tail: row.tail.clone(),
        bare_vars: row.bare_vars.clone(),
    }
}

fn type_expr_sort_key(t: &TypeExpr) -> String {
    match t {
        TypeExpr::Unit => "()".to_owned(),
        TypeExpr::Con(s) | TypeExpr::Var(s) => s.clone(),
        TypeExpr::QualifiedCon(segs) => segs.join("::"),
        TypeExpr::App(a, b) => format!(
            "{} {}",
            type_expr_sort_key(&a.node),
            type_expr_sort_key(&b.node)
        ),
        TypeExpr::Tuple(xs) => format!(
            "({})",
            xs.iter()
                .map(|x| type_expr_sort_key(&x.node))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        TypeExpr::IntLit(n) => n.to_string(),
        TypeExpr::Lit(l) => l.to_string(),
        TypeExpr::Lazy(inner) => format!("lazy {}", type_expr_sort_key(&inner.node)),
        TypeExpr::Fun { param, ret, .. } => format!(
            "({} -> {})",
            type_expr_sort_key(&param.node),
            type_expr_sort_key(&ret.node)
        ),
        TypeExpr::DepFun {
            param_name,
            param,
            ret,
            ..
        } => format!(
            "(({param_name} :: {}) -> {})",
            type_expr_sort_key(&param.node),
            type_expr_sort_key(&ret.node)
        ),
        TypeExpr::EffectAnnotated { ty, .. } => type_expr_sort_key(&ty.node),
        // Emet ADR 0077.
        TypeExpr::RowArg(row) => format!(
            "(<{}>)",
            row.effects
                .iter()
                .map(|e| type_expr_sort_key(&e.node))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        TypeExpr::Constrained { ty, .. } => type_expr_sort_key(&ty.node),
        TypeExpr::Forall { binders, ty } => format!(
            "(forall {}. {})",
            binders
                .iter()
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            type_expr_sort_key(&ty.node)
        ),
        TypeExpr::Refined { var, base, .. } => {
            format!("{{{var} :: {}}}", type_expr_sort_key(&base.node))
        }
        TypeExpr::Arith { lhs, rhs, .. } => format!(
            "({} op {})",
            type_expr_sort_key(&lhs.node),
            type_expr_sort_key(&rhs.node)
        ),
        TypeExpr::Record { fields, tail } => format!(
            "{{{}}}",
            fields
                .iter()
                .map(|(k, v)| format!("{k}::{}", type_expr_sort_key(&v.node)))
                .chain(tail.iter().map(|t| format!("|{}", t.node)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

fn canonicalize_fun_eq(eq: &FunEq) -> FunEq {
    FunEq {
        annotations: eq.annotations.clone(),
        name: eq.name.clone(),
        is_lazy: eq.is_lazy,
        params: eq.params.iter().map(canonicalize_spanned_pat).collect(),
        body: canonicalize_eq_body(&eq.body),
        where_clauses: eq
            .where_clauses
            .iter()
            .map(|wc| {
                Spanned::new(
                    wc.node
                        .iter()
                        .map(|w| Spanned::new(canonicalize_where_item(&w.node), w.span))
                        .collect(),
                    wc.span,
                )
            })
            .collect(),
    }
}

fn canonicalize_where_item(item: &WhereItem) -> WhereItem {
    match item {
        WhereItem::Sig { name, is_lazy, ty } => WhereItem::Sig {
            name: name.clone(),
            is_lazy: *is_lazy,
            ty: canonicalize_spanned_type(ty),
        },
        WhereItem::Eq(eq) => WhereItem::Eq(canonicalize_fun_eq(eq)),
    }
}

fn canonicalize_eq_body(body: &EqBody) -> EqBody {
    match body {
        EqBody::Simple(e) => EqBody::Simple(canonicalize_spanned_expr(e)),
        EqBody::With {
            scrutinee,
            branches,
        } => EqBody::With {
            scrutinee: Box::new(canonicalize_spanned_expr(scrutinee)),
            branches: branches
                .iter()
                .map(|b| {
                    Spanned::new(
                        CaseBranch {
                            pat: b.node.pat.clone(),
                            body: canonicalize_eq_body(&b.node.body),
                        },
                        b.span,
                    )
                })
                .collect(),
        },
        EqBody::Guarded(branches) => EqBody::Guarded(
            branches
                .iter()
                .map(|b| {
                    Spanned::new(
                        GuardBranch {
                            cond: Spanned::new(
                                match &b.node.cond.node {
                                    GuardCond::Otherwise => GuardCond::Otherwise,
                                    GuardCond::Expr(e) => {
                                        GuardCond::Expr(canonicalize_spanned_expr(e))
                                    }
                                },
                                b.node.cond.span,
                            ),
                            body: canonicalize_spanned_expr(&b.node.body),
                        },
                        b.span,
                    )
                })
                .collect(),
        ),
    }
}

fn canonicalize_spanned_pat(pat: &Spanned<Pattern>) -> Spanned<Pattern> {
    Spanned::new(canonicalize_pat(&pat.node), pat.span)
}

fn canonicalize_pat(pat: &Pattern) -> Pattern {
    match pat {
        Pattern::Lazy(inner) => Pattern::Lazy(Box::new(canonicalize_spanned_pat(inner))),
        Pattern::Tuple(xs) => Pattern::Tuple(xs.iter().map(canonicalize_spanned_pat).collect()),
        Pattern::List(xs) => Pattern::List(xs.iter().map(canonicalize_spanned_pat).collect()),
        Pattern::Cons(h, t) => Pattern::Cons(
            Box::new(canonicalize_spanned_pat(h)),
            Box::new(canonicalize_spanned_pat(t)),
        ),
        Pattern::Con { name, args } => Pattern::Con {
            name: name.clone(),
            args: args.iter().map(canonicalize_spanned_pat).collect(),
        },
        Pattern::Record { name, fields } => Pattern::Record {
            name: name.clone(),
            fields: fields
                .iter()
                .map(|(k, p)| (k.clone(), canonicalize_spanned_pat(p)))
                .collect(),
        },
        _ => pat.clone(),
    }
}

fn canonicalize_spanned_expr(expr: &Spanned<Expr>) -> Spanned<Expr> {
    Spanned::new(canonicalize_expr(&expr.node), expr.span)
}

fn canonicalize_expr(expr: &Expr) -> Expr {
    match expr {
        Expr::Tuple(xs) => Expr::Tuple(xs.iter().map(canonicalize_spanned_expr).collect()),
        Expr::List(xs) => Expr::List(xs.iter().map(canonicalize_spanned_expr).collect()),
        Expr::Record { name, fields } => Expr::Record {
            name: name.clone(),
            fields: fields
                .iter()
                .map(|(k, e)| (k.clone(), canonicalize_spanned_expr(e)))
                .collect(),
        },
        Expr::FieldAccess { target, field } => Expr::FieldAccess {
            target: Box::new(canonicalize_spanned_expr(target)),
            field: field.clone(),
        },
        Expr::Neg(e) => Expr::Neg(Box::new(canonicalize_spanned_expr(e))),
        Expr::Lazy(e) => Expr::Lazy(Box::new(canonicalize_spanned_expr(e))),
        Expr::App(f, a) => Expr::App(
            Box::new(canonicalize_spanned_expr(f)),
            Box::new(canonicalize_spanned_expr(a)),
        ),
        Expr::BinOp { op, lhs, rhs } => Expr::BinOp {
            op: *op,
            lhs: Box::new(canonicalize_spanned_expr(lhs)),
            rhs: Box::new(canonicalize_spanned_expr(rhs)),
        },
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => Expr::Ternary {
            cond: Box::new(canonicalize_spanned_expr(cond)),
            then_br: Box::new(canonicalize_spanned_expr(then_br)),
            else_br: Box::new(canonicalize_spanned_expr(else_br)),
        },
        Expr::Case {
            scrutinee,
            branches,
        } => Expr::Case {
            scrutinee: Box::new(canonicalize_spanned_expr(scrutinee)),
            branches: branches
                .iter()
                .map(|b| {
                    Spanned::new(
                        CaseBranch {
                            pat: canonicalize_spanned_pat(&b.node.pat),
                            body: canonicalize_eq_body(&b.node.body),
                        },
                        b.span,
                    )
                })
                .collect(),
        },
        Expr::Assume { cond, body } => Expr::Assume {
            cond: Box::new(canonicalize_spanned_expr(cond)),
            body: Box::new(canonicalize_spanned_expr(body)),
        },
        Expr::Lambda { params, body } => Expr::Lambda {
            params: params.iter().map(canonicalize_spanned_pat).collect(),
            body: Box::new(canonicalize_spanned_expr(body)),
        },
        Expr::Perform { effect, op, args } => Expr::Perform {
            effect: effect.clone(),
            op: op.clone(),
            args: args.iter().map(canonicalize_spanned_expr).collect(),
        },
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => Expr::Handle {
            body: Box::new(canonicalize_spanned_expr(body)),
            return_clauses: return_clauses
                .iter()
                .map(|rc| {
                    Spanned::new(
                        HandleReturnClause {
                            pat: canonicalize_spanned_pat(&rc.node.pat),
                            body: canonicalize_spanned_expr(&rc.node.body),
                        },
                        rc.span,
                    )
                })
                .collect(),
            op_clauses: op_clauses
                .iter()
                .map(|oc| {
                    Spanned::new(
                        HandleOpClause {
                            effect: oc.node.effect.clone(),
                            op: oc.node.op.clone(),
                            params: oc
                                .node
                                .params
                                .iter()
                                .map(canonicalize_spanned_pat)
                                .collect(),
                            body: canonicalize_spanned_expr(&oc.node.body),
                        },
                        oc.span,
                    )
                })
                .collect(),
        },
        _ => expr.clone(),
    }
}

/// Entry point for `emet fmt`.
pub fn run_fmt_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let stdin = io::stdin();
    run_fmt_cli_with_stdin(args, stdin.lock(), stdout, stderr)
}

/// Testable entry point for `emet fmt` with explicit stdin reader.
pub fn run_fmt_cli_with_stdin<R: Read>(
    args: &[String],
    mut stdin: R,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let mut cfg = FmtConfig::default();
    let mut paths: Vec<String> = Vec::new();
    let mut idx = 0usize;
    let mut after_double_dash = false;

    while idx < args.len() {
        let arg = args[idx].as_str();
        if !after_double_dash {
            match arg {
                "--" => {
                    after_double_dash = true;
                    idx += 1;
                    continue;
                }
                "-h" | "--help" => {
                    let _ = stdout.write_all(FMT_HELP.as_bytes());
                    let _ = stdout.flush();
                    return 0;
                }
                "--check" => {
                    cfg.check = true;
                    idx += 1;
                    continue;
                }
                opt if parse_profile_flag(opt, &mut cfg.profile, &mut cfg.profile_json) => {
                    idx += 1;
                    continue;
                }
                opt if opt != "-" && opt.starts_with('-') => {
                    let _ = writeln!(stderr, "error: unknown option `{opt}` for `fmt`");
                    return 2;
                }
                _ => {}
            }
        }
        paths.push(arg.to_owned());
        idx += 1;
    }

    let profile_mode = ProfileMode::from_flags(cfg.profile, cfg.profile_json);
    let total_timer = profile_mode.is_enabled().then(ProfileTimer::start);
    let mut fmt_prof = profile_mode.is_enabled().then(|| FmtProfile {
        check_mode: cfg.check,
        ..FmtProfile::default()
    });

    if paths.len() == 1 && paths[0] == "-" {
        let mut buf = String::new();
        let read_res = measure_opt_us(fmt_prof.as_mut().map(|p| &mut p.read_us), || {
            stdin.read_to_string(&mut buf)
        });
        if let Err(err) = read_res {
            let _ = writeln!(stderr, "error: failed to read stdin: {err}");
            return 1;
        }
        if let Some(p) = fmt_prof.as_mut() {
            p.stdin_mode = true;
            p.files_count = 1;
        }
        let code = match format_source_profiled("<stdin>", &buf, fmt_prof.as_mut()) {
            Ok(formatted) => {
                if formatted != buf
                    && let Some(p) = fmt_prof.as_mut()
                {
                    p.changed_count = 1;
                }
                if cfg.check {
                    if formatted == buf {
                        0
                    } else {
                        let _ = writeln!(stderr, "would reformat <stdin>");
                        1
                    }
                } else {
                    let write_timer = fmt_prof.as_ref().map(|_| ProfileTimer::start());
                    let _ = stdout.write_all(formatted.as_bytes());
                    let _ = stdout.flush();
                    if let (Some(t), Some(p)) = (write_timer, fmt_prof.as_mut()) {
                        p.write_us = p.write_us.saturating_add(t.elapsed_us());
                    }
                    0
                }
            }
            Err(bag) => {
                let sm = SourceMap::new().with("<stdin>", &buf);
                let rendered = format_diagnostics(&bag, &sm, OutputFormat::Human, false);
                let _ = stderr.write_all(rendered.as_bytes());
                1
            }
        };
        if let (Some(t), Some(mut p)) = (total_timer, fmt_prof) {
            p.total_us = t.elapsed_us();
            write_profile_stderr(profile_mode, &p, stderr);
        }
        return code;
    }

    let disc_timer = fmt_prof.as_ref().map(|_| ProfileTimer::start());
    let targets = if paths.is_empty() {
        match discover_emet_files(Path::new(".")) {
            Ok(list) => list,
            Err(msg) => {
                let _ = writeln!(stderr, "error: {msg}");
                return 1;
            }
        }
    } else {
        let mut collected = Vec::new();
        for p in &paths {
            let pb = PathBuf::from(p);
            if !pb.exists() {
                let _ = writeln!(stderr, "error: file `{p}` does not exist");
                return 1;
            }
            if pb.is_dir() {
                match discover_emet_files(&pb) {
                    Ok(mut sub) => collected.append(&mut sub),
                    Err(msg) => {
                        let _ = writeln!(stderr, "error: {msg}");
                        return 1;
                    }
                }
            } else {
                collected.push(pb);
            }
        }
        collected.sort();
        collected.dedup();
        collected
    };
    if let (Some(t), Some(p)) = (disc_timer, fmt_prof.as_mut()) {
        p.discovery_us = t.elapsed_us();
        p.files_count = targets.len();
    }

    let mut any_unformatted = false;
    let mut any_error = false;

    for path in targets {
        let label = crate::vfs::display_path_slashes(&path);
        let raw = match measure_opt_us(fmt_prof.as_mut().map(|p| &mut p.read_us), || {
            fs::read_to_string(&path)
        }) {
            Ok(s) => s,
            Err(err) => {
                let _ = writeln!(stderr, "error: failed to read `{label}`: {err}");
                any_error = true;
                continue;
            }
        };
        match format_source_profiled(&label, &raw, fmt_prof.as_mut()) {
            Ok(formatted) => {
                if formatted != raw {
                    if let Some(p) = fmt_prof.as_mut() {
                        p.changed_count += 1;
                    }
                    if cfg.check {
                        let _ = writeln!(stderr, "would reformat {label}");
                        any_unformatted = true;
                    } else {
                        let wr_res =
                            measure_opt_us(fmt_prof.as_mut().map(|p| &mut p.write_us), || {
                                fs::write(&path, formatted.as_bytes())
                            });
                        if let Err(err) = wr_res {
                            let _ = writeln!(stderr, "error: failed to write `{label}`: {err}");
                            any_error = true;
                        }
                    }
                }
            }
            Err(bag) => {
                let sm = SourceMap::new().with(&label, &raw);
                let rendered = format_diagnostics(&bag, &sm, OutputFormat::Human, false);
                let _ = stderr.write_all(rendered.as_bytes());
                any_error = true;
            }
        }
    }

    if let (Some(t), Some(mut p)) = (total_timer, fmt_prof) {
        p.total_us = t.elapsed_us();
        write_profile_stderr(profile_mode, &p, stderr);
    }

    if any_error || any_unformatted { 1 } else { 0 }
}

pub(crate) fn discover_emet_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    collect_emet_files(root, &mut out)?;
    out.sort();
    Ok(out)
}

fn collect_emet_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to read directory `{}`: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("directory entry error: {e}"))?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_dir() {
            if matches!(name_str.as_ref(), ".git" | "target" | ".githooks") {
                continue;
            }
            collect_emet_files(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("emet") {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod adr0140_tests {
    use super::format_source;

    fn fmt(src: &str) -> String {
        format_source("adr0140.emet", src).expect("formats")
    }

    fn import_line(src: &str) -> String {
        fmt(src)
            .lines()
            .find(|l| l.starts_with("import"))
            .expect("import line")
            .to_owned()
    }

    /// ADR 0140 I1, I3: import の名前の一覧の波括弧を詰める
    #[test]
    fn adr0140_i1_i3_import_name_list_braces_are_tight() {
        let cases = [
            ("import std::String::{trim}\n", "import std::String::{trim}"),
            (
                "import std::String::{ trim }\n",
                "import std::String::{trim}",
            ),
            (
                "import std::String::{trim,append}\n",
                "import std::String::{trim, append}",
            ),
            (
                "import std::String::{  trim ,  append  }\n",
                "import std::String::{trim, append}",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(import_line(input), expected, "input: {input:?}");
            let once = fmt(input);
            assert_eq!(fmt(&once), once, "idempotent: {input:?}");
        }
    }

    /// ADR 0140 I2: レコードと空の波括弧の整形は変わらない
    #[test]
    fn adr0140_i2_record_and_empty_braces_unchanged() {
        assert_eq!(fmt("p = {x = 1}\n"), "p = { x = 1 }\n");
        assert_eq!(fmt("p = {}\n"), "p = {}\n");
        let mixed = "import std::String::{trim}\n\np = {x = 1}\n";
        assert_eq!(fmt(mixed), "import std::String::{trim}\n\np = { x = 1 }\n");
    }

    /// ADR 0140 I3: 改行した名前の一覧の整形が冪等である
    #[test]
    fn adr0140_i3_multiline_import_name_list_is_idempotent() {
        let input = "import std::String::{\n  trim,\n  append\n}\n";
        let once = fmt(input);
        assert_eq!(fmt(&once), once);
        assert!(!once.contains("{ "), "{once:?}");
        assert!(!once.contains(" }"), "{once:?}");
    }
}
