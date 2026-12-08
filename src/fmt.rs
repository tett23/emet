//! Lossless, `SepNl`/`Nl`-aware code formatter (`emet fmt`, ADR 0006 I2).
//!
//! Normalizes BOM and CRLF/CR line endings, removes trailing whitespace,
//! sorts effect-row elements deterministically, preserves `--` comments and
//! intentional blank lines (collapsing consecutive blank lines to 1), and
//! formats with 2-space indentation.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::diagnostic::{DiagnosticBag, OutputFormat, SourceMap, format_diagnostics};
use crate::syntax::parse_module;

pub const FMT_HELP: &str = "\
Format Emet source files losslessly

Usage:
  emet fmt [OPTIONS] [<PATH>...]

Arguments:
  <PATH>...    Files, directories, or `-` for stdin (defaults to current directory)

Options:
      --check  Check whether files are already formatted without modifying them
  -h, --help   Print help information
";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FmtConfig {
    pub check: bool,
}

/// Formats an Emet source string losslessly.
///
/// Strips UTF-8 BOM, normalizes CRLF/CR to LF, verifies the normalized input
/// parses cleanly with [`parse_module`], and applies deterministic 2-space
/// `SepNl`/`Nl` formatting while preserving comments and single blank lines.
pub fn format_source(file: &str, source: &str) -> Result<String, DiagnosticBag> {
    let normalized = normalize_source(source);
    let mut bag = DiagnosticBag::new();
    let Some(_module) = parse_module(file, &normalized, &mut bag) else {
        return Err(bag);
    };
    if normalized.trim().is_empty() {
        return Ok(String::new());
    }
    Ok(format_normalized(&normalized))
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
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Dot,
    Comment(String),
    Newline,
}

#[derive(Debug, Clone)]
struct FmtTok {
    kind: FmtTokKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delim {
    Paren,
    Bracket,
    BraceRecord,
    BraceBlock,
    AngleType,
}

fn scan_fmt_tokens(src: &str) -> Vec<FmtTok> {
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    let mut tokens = Vec::new();

    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b' ' || b == b'\t' {
            pos += 1;
            continue;
        }
        if b == b'\n' {
            tokens.push(FmtTok {
                kind: FmtTokKind::Newline,
            });
            pos += 1;
            continue;
        }
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            let start = pos;
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            let text = src[start..pos].trim_end().to_owned();
            tokens.push(FmtTok {
                kind: FmtTokKind::Comment(text),
            });
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = pos;
            pos += 1;
            while pos < bytes.len() {
                if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                    pos += 2;
                    continue;
                }
                let c = bytes[pos];
                pos += 1;
                if c == quote {
                    break;
                }
            }
            tokens.push(FmtTok {
                kind: FmtTokKind::Quoted(src[start..pos].to_owned()),
            });
            continue;
        }
        if b == b':' {
            // Symbol literal `:ident` or `:"..."`, or `::`, or `:`
            let prev_allows_sym = tokens.last().is_none_or(|t| {
                matches!(
                    &t.kind,
                    FmtTokKind::Newline
                        | FmtTokKind::LParen
                        | FmtTokKind::LBracket
                        | FmtTokKind::LBrace
                        | FmtTokKind::Comma
                        | FmtTokKind::Op(_)
                )
            });
            if prev_allows_sym {
                if bytes.get(pos + 1) == Some(&b'"') {
                    let start = pos;
                    pos += 2;
                    while pos < bytes.len() {
                        if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                            pos += 2;
                            continue;
                        }
                        let c = bytes[pos];
                        pos += 1;
                        if c == b'"' {
                            break;
                        }
                    }
                    tokens.push(FmtTok {
                        kind: FmtTokKind::Symbol(src[start..pos].to_owned()),
                    });
                    continue;
                }
                if bytes
                    .get(pos + 1)
                    .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
                {
                    let start = pos;
                    pos += 1;
                    while pos < bytes.len()
                        && (bytes[pos].is_ascii_alphanumeric()
                            || bytes[pos] == b'_'
                            || bytes[pos] == b'\'')
                    {
                        pos += 1;
                    }
                    tokens.push(FmtTok {
                        kind: FmtTokKind::Symbol(src[start..pos].to_owned()),
                    });
                    continue;
                }
            }
        }
        if b.is_ascii_digit() {
            let start = pos;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            if bytes.get(pos) == Some(&b'.') && bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) {
                pos += 1;
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
            }
            if bytes.get(pos) == Some(&b'e') {
                pos += 1;
                if matches!(bytes.get(pos), Some(b'+' | b'-')) {
                    pos += 1;
                }
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
            }
            tokens.push(FmtTok {
                kind: FmtTokKind::Number(src[start..pos].to_owned()),
            });
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = pos;
            while pos < bytes.len()
                && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_' || bytes[pos] == b'\'')
            {
                pos += 1;
            }
            tokens.push(FmtTok {
                kind: FmtTokKind::Word(src[start..pos].to_owned()),
            });
            continue;
        }

        if b == b'(' && bytes.get(pos + 1) == Some(&b')') {
            tokens.push(FmtTok {
                kind: FmtTokKind::Word("()".to_owned()),
            });
            pos += 2;
            continue;
        }

        if let Some(op) = match (b, bytes.get(pos + 1).copied()) {
            (b':', Some(b':')) => Some("::"),
            (b'-', Some(b'>')) => Some("->"),
            (b'=', Some(b'>')) => Some("=>"),
            (b'*', Some(b'*')) => Some("**"),
            (b'+', Some(b'+')) => Some("++"),
            (b'=', Some(b'=')) => Some("=="),
            (b'/', Some(b'=')) => Some("/="),
            (b'<', Some(b'=')) => Some("<="),
            (b'>', Some(b'=')) => Some(">="),
            (b'&', Some(b'&')) => Some("&&"),
            (b'|', Some(b'|')) => Some("||"),
            _ => None,
        } {
            tokens.push(FmtTok {
                kind: FmtTokKind::Op(op.to_owned()),
            });
            pos += 2;
            continue;
        }

        let single = match b {
            b'(' => Some(FmtTokKind::LParen),
            b')' => Some(FmtTokKind::RParen),
            b'[' => Some(FmtTokKind::LBracket),
            b']' => Some(FmtTokKind::RBracket),
            b'{' => Some(FmtTokKind::LBrace),
            b'}' => Some(FmtTokKind::RBrace),
            b',' => Some(FmtTokKind::Comma),
            b';' => Some(FmtTokKind::Semi),
            b'.' => Some(FmtTokKind::Dot),
            b'+' | b'-' | b'*' | b'/' | b'%' | b':' | b'<' | b'>' | b'=' | b'|' | b'?' => {
                Some(FmtTokKind::Op((b as char).to_string()))
            }
            _ => None,
        };
        if let Some(kind) = single {
            tokens.push(FmtTok { kind });
            pos += 1;
            continue;
        }

        let ch = src[pos..].chars().next().unwrap_or(' ');
        pos += ch.len_utf8();
    }

    tokens
}

fn is_post_cont(kind: &FmtTokKind) -> bool {
    matches!(
        kind,
        FmtTokKind::Op(op) if matches!(
            op.as_str(),
            "**" | "*" | "/" | "%" | "+" | "-" | "++" | ":" | "==" | "/=" | "<" | "<=" | ">" | ">=" | "&&" | "||" | "=" | "->" | "=>" | "::" | "?"
        )
    ) || matches!(kind, FmtTokKind::Comma)
}

fn is_pre_cont(kind: &FmtTokKind) -> bool {
    matches!(
        kind,
        FmtTokKind::Op(op) if matches!(
            op.as_str(),
            "|" | "**" | "*" | "/" | "%" | "+" | "++" | ":" | "==" | "/=" | "<" | "<=" | ">" | ">=" | "&&" | "||" | "?" | "->" | "=>"
        )
    ) || matches!(kind, FmtTokKind::Word(w) if w == "where")
}

fn format_normalized(src: &str) -> String {
    let raw_tokens = scan_fmt_tokens(src);
    let tokens = sort_effect_rows(raw_tokens);

    // Split into lines while tracking SepNl vs Nl and block indentation.
    let mut lines: Vec<(usize, String)> = Vec::new();
    let mut cur_line: Vec<FmtTokKind> = Vec::new();
    let mut delim_stack: Vec<Delim> = Vec::new();
    let mut indent_stack: Vec<usize> = Vec::new();
    let mut last_code_tok: Option<FmtTokKind> = None;
    let mut pending_block_header = false;
    let mut case_indent_stack: Vec<usize> = Vec::new();
    let mut cur_line_indent = 0usize;
    let mut pending_blank = false;

    for (idx, tok) in tokens.iter().enumerate() {
        match &tok.kind {
            FmtTokKind::Newline => {
                let is_empty_line = cur_line.is_empty();
                if is_empty_line {
                    if !lines.is_empty() {
                        pending_blank = true;
                    }
                    continue;
                }

                // Determine indentation of the line we just finished.
                let line_starts_with_close = matches!(
                    cur_line.first(),
                    Some(FmtTokKind::RBrace | FmtTokKind::RParen | FmtTokKind::RBracket)
                );
                let line_indent = if line_starts_with_close {
                    indent_stack.last().copied().unwrap_or(cur_line_indent)
                } else {
                    cur_line_indent
                };

                // Adjust indent_stack for braces/parens opened or closed on this line.
                let mut line_opened_blocks = 0usize;
                for item in &cur_line {
                    match item {
                        FmtTokKind::LBrace | FmtTokKind::LParen | FmtTokKind::LBracket => {
                            indent_stack.push(line_indent);
                            line_opened_blocks += 1;
                        }
                        FmtTokKind::RBrace | FmtTokKind::RParen | FmtTokKind::RBracket => {
                            if line_opened_blocks > 0 {
                                indent_stack.pop();
                                line_opened_blocks -= 1;
                            } else {
                                indent_stack.pop();
                            }
                        }
                        _ => {}
                    }
                }
                let _ = line_opened_blocks;

                if cur_line
                    .iter()
                    .any(|t| matches!(t, FmtTokKind::Word(w) if w == "case"))
                    && cur_line
                        .last()
                        .is_some_and(|t| matches!(t, FmtTokKind::Word(w) if w == "of"))
                {
                    case_indent_stack.push(line_indent);
                }

                if pending_blank && !lines.is_empty() {
                    lines.push((0, String::new()));
                }
                pending_blank = false;

                let rendered = render_line_tokens(&cur_line);
                lines.push((line_indent, rendered));
                cur_line.clear();

                // Compute whether this newline is SepNl or Nl for the upcoming line.
                let suppressed = matches!(
                    delim_stack.last(),
                    Some(Delim::Paren | Delim::Bracket | Delim::BraceRecord | Delim::AngleType)
                );
                let next_code = tokens[idx + 1..]
                    .iter()
                    .find(|t| !matches!(t.kind, FmtTokKind::Newline | FmtTokKind::Comment(_)))
                    .map(|t| &t.kind);

                let is_nl = suppressed
                    || last_code_tok.as_ref().is_some_and(is_post_cont)
                    || next_code.is_some_and(is_pre_cont);

                if !is_nl {
                    pending_block_header = false;
                }
                let next_is_sep_nl = !is_nl;

                // Determine upcoming line indent based on enclosing block + SepNl/Nl.
                let base_indent = if let Some(&open_ind) = indent_stack.last() {
                    open_ind + 2
                } else if let Some(&case_ind) = case_indent_stack.last() {
                    case_ind + 2
                } else {
                    0
                };
                cur_line_indent = if next_is_sep_nl {
                    base_indent
                } else {
                    base_indent + 2
                };

                // If next line starts with a non-indented top-level signature/decl after case_of, pop case_indent_stack.
                if base_indent > 0
                    && indent_stack.is_empty()
                    && !case_indent_stack.is_empty()
                    && tokens[idx + 1..]
                        .iter()
                        .skip_while(|t| matches!(t.kind, FmtTokKind::Newline))
                        .nth(1)
                        .is_some_and(|t| matches!(&t.kind, FmtTokKind::Op(op) if op == "::"))
                {
                    case_indent_stack.clear();
                    cur_line_indent = 0;
                }
            }
            FmtTokKind::Comment(c) => {
                cur_line.push(FmtTokKind::Comment(c.clone()));
            }
            other => {
                match other {
                    FmtTokKind::Word(w)
                        if matches!(w.as_str(), "class" | "instance" | "effect")
                            && delim_stack.is_empty() =>
                    {
                        pending_block_header = true;
                    }
                    FmtTokKind::LParen => delim_stack.push(Delim::Paren),
                    FmtTokKind::RParen => {
                        if delim_stack.last() == Some(&Delim::Paren) {
                            delim_stack.pop();
                        }
                    }
                    FmtTokKind::LBracket => delim_stack.push(Delim::Bracket),
                    FmtTokKind::RBracket => {
                        if delim_stack.last() == Some(&Delim::Bracket) {
                            delim_stack.pop();
                        }
                    }
                    FmtTokKind::LBrace => {
                        let is_block = pending_block_header
                            || matches!(
                                &last_code_tok,
                                Some(FmtTokKind::Word(w)) if matches!(w.as_str(), "where" | "of" | "with")
                            );
                        pending_block_header = false;
                        delim_stack.push(if is_block {
                            Delim::BraceBlock
                        } else {
                            Delim::BraceRecord
                        });
                    }
                    FmtTokKind::RBrace => {
                        if matches!(
                            delim_stack.last(),
                            Some(Delim::BraceBlock | Delim::BraceRecord)
                        ) {
                            delim_stack.pop();
                        }
                    }
                    FmtTokKind::Op(op) if op == "<" => {
                        if matches!(
                            &last_code_tok,
                            Some(FmtTokKind::Op(p)) if matches!(p.as_str(), "->" | "::" | "=>")
                        ) {
                            delim_stack.push(Delim::AngleType);
                        }
                    }
                    FmtTokKind::Op(op)
                        if op == ">" && delim_stack.last() == Some(&Delim::AngleType) =>
                    {
                        delim_stack.pop();
                    }
                    _ => {}
                }
                last_code_tok = Some(other.clone());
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

fn sort_effect_rows(tokens: Vec<FmtTok>) -> Vec<FmtTok> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    let mut last_code: Option<FmtTokKind> = None;

    while i < tokens.len() {
        if let FmtTokKind::Op(op) = &tokens[i].kind
            && op == "<"
            && matches!(
                &last_code,
                Some(FmtTokKind::Op(p)) if matches!(p.as_str(), "->" | "::" | "=>")
            )
        {
            // Collect until matching `>` on the same effect row (no newlines/comments inside simple rows).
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
                out.push(tokens[i].clone());
                out.extend(sorted);
                out.push(tokens[j].clone());
                last_code = Some(FmtTokKind::Op(">".to_owned()));
                i = j + 1;
                continue;
            }
        }
        if !matches!(tokens[i].kind, FmtTokKind::Newline | FmtTokKind::Comment(_)) {
            last_code = Some(tokens[i].kind.clone());
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

fn reorder_effect_inner(inner: &[FmtTok]) -> Vec<FmtTok> {
    // Split on top-level `|`, then split concrete effects on `,`.
    let pipe_pos = inner
        .iter()
        .position(|t| matches!(&t.kind, FmtTokKind::Op(o) if o == "|"));
    let (head, tail) = match pipe_pos {
        Some(idx) => (&inner[..idx], Some(&inner[idx..])),
        None => (inner, None),
    };

    let mut items: Vec<Vec<FmtTok>> = Vec::new();
    let mut current = Vec::new();
    let mut nested = 0usize;
    for tok in head {
        match &tok.kind {
            FmtTokKind::LParen | FmtTokKind::LBracket => nested += 1,
            FmtTokKind::RParen | FmtTokKind::RBracket => nested = nested.saturating_sub(1),
            FmtTokKind::Comma if nested == 0 => {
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
        render_line_tokens(&kinds)
    });

    let mut rebuilt = Vec::new();
    for (idx, item) in items.into_iter().enumerate() {
        if idx > 0 {
            rebuilt.push(FmtTok {
                kind: FmtTokKind::Comma,
            });
        }
        rebuilt.extend(item);
    }
    if let Some(tail_slice) = tail {
        rebuilt.extend(tail_slice.iter().cloned());
    }
    rebuilt
}

fn render_line_tokens(tokens: &[FmtTokKind]) -> String {
    let mut out = String::new();
    let mut in_import_line = matches!(tokens.first(), Some(FmtTokKind::Word(w)) if w == "import");
    let mut angle_depth = 0usize;
    let mut unary_minus_pending = false;

    for (idx, tok) in tokens.iter().enumerate() {
        let prev = idx.checked_sub(1).and_then(|p| tokens.get(p));
        let prev2 = idx.checked_sub(2).and_then(|p| tokens.get(p));
        let next = tokens.get(idx + 1);

        if idx > 0
            && !unary_minus_pending
            && needs_space(prev, prev2, tok, next, in_import_line, angle_depth)
        {
            out.push(' ');
        }
        unary_minus_pending = false;

        match tok {
            FmtTokKind::Word(w) => {
                if idx == 0 && w == "import" {
                    in_import_line = true;
                }
                out.push_str(w);
            }
            FmtTokKind::Number(n) => out.push_str(n),
            FmtTokKind::Quoted(q) => out.push_str(q),
            FmtTokKind::Symbol(s) => out.push_str(s),
            FmtTokKind::Op(op) => {
                if op == "-" && is_unary_minus(prev) {
                    unary_minus_pending = true;
                }
                if op == "<"
                    && matches!(
                        prev,
                        Some(FmtTokKind::Op(p)) if matches!(p.as_str(), "->" | "::" | "=>")
                    )
                {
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
            FmtTokKind::Dot => out.push('.'),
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
    _next: Option<&FmtTokKind>,
    in_import_line: bool,
    angle_depth: usize,
) -> bool {
    let Some(prev) = prev else {
        return false;
    };

    if matches!(cur, FmtTokKind::Comment(_)) {
        return true;
    }

    // No space around `.` or module `::`
    if matches!(cur, FmtTokKind::Dot) || matches!(prev, FmtTokKind::Dot) {
        return false;
    }
    if in_import_line
        && (matches!(cur, FmtTokKind::Op(o) if o == "::")
            || matches!(prev, FmtTokKind::Op(o) if o == "::"))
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

    // Record braces `{ x = 0 }` get spaces inside; empty `{}` stays tight.
    if matches!(prev, FmtTokKind::LBrace) && matches!(cur, FmtTokKind::RBrace) {
        return false;
    }

    true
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

    if paths.len() == 1 && paths[0] == "-" {
        let mut buf = String::new();
        if let Err(err) = stdin.read_to_string(&mut buf) {
            let _ = writeln!(stderr, "error: failed to read stdin: {err}");
            return 1;
        }
        return match format_source("<stdin>", &buf) {
            Ok(formatted) => {
                if cfg.check {
                    if formatted == buf {
                        0
                    } else {
                        let _ = writeln!(stderr, "would reformat <stdin>");
                        1
                    }
                } else {
                    let _ = stdout.write_all(formatted.as_bytes());
                    let _ = stdout.flush();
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
    }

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

    let mut any_unformatted = false;
    let mut any_error = false;

    for path in targets {
        let label = path.to_string_lossy().into_owned();
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) => {
                let _ = writeln!(stderr, "error: failed to read `{label}`: {err}");
                any_error = true;
                continue;
            }
        };
        match format_source(&label, &raw) {
            Ok(formatted) => {
                if formatted != raw {
                    if cfg.check {
                        let _ = writeln!(stderr, "would reformat {label}");
                        any_unformatted = true;
                    } else if let Err(err) = fs::write(&path, formatted.as_bytes()) {
                        let _ = writeln!(stderr, "error: failed to write `{label}`: {err}");
                        any_error = true;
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
