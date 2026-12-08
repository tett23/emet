//! `-- >>>` and `:{` / `:}` doctest extraction from source and `peg-hs` CST
//! together with rich location, source-excerpt, and structured-diff formatting (ADR 0008 A2).

use std::fmt::Write as _;

use crate::diagnostic::ByteRange;
use crate::peg_json::{CstElementType, CstNode, PegPos, PegRange};

/// A single extracted interactive doctest block (`-- >>> ...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctestCase {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub range: ByteRange,
    pub input_expr: String,
    pub expected_lines: Vec<String>,
    pub is_multiline: bool,
}

#[derive(Debug, Clone)]
struct CommentLine {
    line: usize,
    column: usize,
    start_offset: usize,
    end_offset: usize,
    body: String,
}

/// Builds a `peg-hs`-compatible [`CstNode`] containing `--` comment tokens with
/// 1-based line/column positions and UTF-8 byte offsets.
#[must_use]
pub fn source_to_cst(source: &str) -> CstNode {
    let comments = scan_comment_lines(source);
    let children: Vec<CstNode> = comments
        .into_iter()
        .map(|c| {
            let text = format!("--{}", c.body);
            let char_len = text.chars().count();
            CstNode {
                node_type: CstElementType::Token,
                kind: "Comment".to_owned(),
                label: None,
                range: PegRange {
                    start: PegPos {
                        offset: c.start_offset,
                        line: c.line,
                        column: c.column,
                    },
                    end: PegPos {
                        offset: c.end_offset,
                        line: c.line,
                        column: c.column + char_len,
                    },
                },
                children: Vec::new(),
                text: Some(text),
            }
        })
        .collect();

    let (end_line, end_col) = end_line_col(source);
    CstNode {
        node_type: CstElementType::Rule,
        kind: "Module".to_owned(),
        label: None,
        range: PegRange {
            start: PegPos {
                offset: 0,
                line: 1,
                column: 1,
            },
            end: PegPos {
                offset: source.len(),
                line: end_line,
                column: end_col,
            },
        },
        children,
        text: None,
    }
}

fn end_line_col(source: &str) -> (usize, usize) {
    let mut line = 1usize;
    let mut col = 1usize;
    for ch in source.chars() {
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// Extracts `-- >>>` and `:{` / `:}` doctests directly from Emet source text,
/// preserving exact 1-based line numbers and byte ranges while ignoring `--` inside literals.
#[must_use]
pub fn extract_doctests_from_source(file: &str, source: &str) -> Vec<DoctestCase> {
    let comments = scan_comment_lines(source);
    extract_from_comment_lines(file, &comments)
}

/// Extracts `-- >>>` and `:{` / `:}` doctests from a decoded `peg-hs` CST [`CstNode`].
#[must_use]
pub fn extract_doctests_from_cst(file: &str, source: &str, cst: &CstNode) -> Vec<DoctestCase> {
    let mut comments = Vec::new();
    collect_cst_comments(cst, &mut comments);
    if comments.is_empty() {
        return extract_doctests_from_source(file, source);
    }
    comments.sort_by_key(|c| (c.line, c.column, c.start_offset));
    extract_from_comment_lines(file, &comments)
}

fn collect_cst_comments(node: &CstNode, out: &mut Vec<CommentLine>) {
    if node.node_type == CstElementType::Token
        && let Some(txt) = &node.text
        && let Some(stripped) = txt.strip_prefix("--")
    {
        out.push(CommentLine {
            line: node.range.start.line,
            column: node.range.start.column,
            start_offset: node.range.start.offset,
            end_offset: node.range.end.offset,
            body: stripped.to_owned(),
        });
    }
    for child in &node.children {
        collect_cst_comments(child, out);
    }
}

fn scan_comment_lines(source: &str) -> Vec<CommentLine> {
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let mut in_string = false;
    let mut in_char = false;
    let mut escaped = false;
    let mut comments = Vec::new();

    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'\n' {
            in_string = false;
            in_char = false;
            escaped = false;
            pos += 1;
            line += 1;
            col = 1;
            continue;
        }
        if escaped {
            escaped = false;
            pos += 1;
            col += 1;
            continue;
        }
        if in_string {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            let ch_len = source[pos..].chars().next().map_or(1, char::len_utf8);
            pos += ch_len;
            col += 1;
            continue;
        }
        if in_char {
            if b == b'\\' {
                escaped = true;
            } else if b == b'\'' {
                in_char = false;
            }
            let ch_len = source[pos..].chars().next().map_or(1, char::len_utf8);
            pos += ch_len;
            col += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            pos += 1;
            col += 1;
            continue;
        }
        if b == b'\'' {
            // Note: identifier primes like `foldl'` are single quotes too, so only enter char
            // literal mode when not immediately preceded by an identifier character.
            let prev_ident =
                pos > 0 && (bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_');
            if !prev_ident {
                in_char = true;
            }
            pos += 1;
            col += 1;
            continue;
        }
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            let start = pos;
            let start_col = col;
            pos += 2;
            let body_start = pos;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            let body = source[body_start..pos].trim_end_matches('\r').to_owned();
            comments.push(CommentLine {
                line,
                column: start_col,
                start_offset: start,
                end_offset: pos,
                body,
            });
            continue;
        }
        let ch_len = source[pos..].chars().next().map_or(1, char::len_utf8);
        pos += ch_len;
        col += 1;
    }

    comments
}

fn extract_from_comment_lines(file: &str, comments: &[CommentLine]) -> Vec<DoctestCase> {
    let mut cases = Vec::new();
    let mut idx = 0usize;

    while idx < comments.len() {
        let cur = &comments[idx];
        let trimmed = cur.body.trim_start();
        if let Some(after_prompt) = trimmed.strip_prefix(">>>") {
            let prompt_line = cur.line;
            let prompt_col = cur.column;
            let start_offset = cur.start_offset;
            let mut end_offset = cur.end_offset;
            let after_trimmed = after_prompt.trim();

            let mut is_multiline = false;
            let mut input_lines = Vec::new();
            let mut scan = idx + 1;
            let mut prev_line = cur.line;

            if after_trimmed == ":{" {
                is_multiline = true;
                while scan < comments.len() && comments[scan].line == prev_line + 1 {
                    prev_line = comments[scan].line;
                    end_offset = comments[scan].end_offset;
                    let line_txt = comments[scan]
                        .body
                        .strip_prefix(' ')
                        .unwrap_or(&comments[scan].body);
                    if line_txt.trim() == ":}" {
                        scan += 1;
                        break;
                    }
                    input_lines.push(line_txt.to_owned());
                    scan += 1;
                }
            } else if after_trimmed.is_empty()
                && scan < comments.len()
                && comments[scan].line == prev_line + 1
                && comments[scan].body.trim() == ":{"
            {
                is_multiline = true;
                prev_line = comments[scan].line;
                scan += 1;
                while scan < comments.len() && comments[scan].line == prev_line + 1 {
                    prev_line = comments[scan].line;
                    end_offset = comments[scan].end_offset;
                    let line_txt = comments[scan]
                        .body
                        .strip_prefix(' ')
                        .unwrap_or(&comments[scan].body);
                    if line_txt.trim() == ":}" {
                        scan += 1;
                        break;
                    }
                    input_lines.push(line_txt.to_owned());
                    scan += 1;
                }
            } else {
                input_lines.push(after_trimmed.to_owned());
                while scan < comments.len() && comments[scan].line == prev_line + 1 {
                    let cont = comments[scan].body.trim_start();
                    if let Some(rest) = cont.strip_prefix("...") {
                        is_multiline = true;
                        prev_line = comments[scan].line;
                        end_offset = comments[scan].end_offset;
                        input_lines.push(rest.trim_start().to_owned());
                        scan += 1;
                    } else {
                        break;
                    }
                }
            }

            let mut expected_lines = Vec::new();
            while scan < comments.len() && comments[scan].line == prev_line + 1 {
                let next_trimmed = comments[scan].body.trim_start();
                if next_trimmed.starts_with(">>>") || next_trimmed.is_empty() {
                    break;
                }
                prev_line = comments[scan].line;
                end_offset = comments[scan].end_offset;
                let normalized = if next_trimmed == "<BLANKLINE>" {
                    String::new()
                } else {
                    comments[scan]
                        .body
                        .strip_prefix(' ')
                        .unwrap_or(&comments[scan].body)
                        .to_owned()
                };
                expected_lines.push(normalized);
                scan += 1;
            }

            cases.push(DoctestCase {
                file: file.to_owned(),
                line: prompt_line,
                column: prompt_col,
                range: ByteRange::new(start_offset, end_offset),
                input_expr: input_lines.join("\n"),
                expected_lines,
                is_multiline,
            });
            idx = scan;
        } else {
            idx += 1;
        }
    }

    cases
}

/// Formats a rich, user-friendly doctest failure report including file path,
/// comment line number, surrounding source context, input expression, expected
/// output, actual output, and structured line-by-line diff (ADR 0008 A2).
#[must_use]
pub fn format_doctest_failure(
    case: &DoctestCase,
    source: &str,
    actual_output: &str,
    use_color: bool,
) -> String {
    let expected = case.expected_lines.join("\n");
    let mut out = String::new();
    if use_color {
        let _ = writeln!(
            out,
            "\x1b[1;31merror[E08004]\x1b[0m: \x1b[1mdoctest mismatch\x1b[0m"
        );
    } else {
        let _ = writeln!(out, "error[E08004]: doctest mismatch");
    }
    let _ = writeln!(out, "  --> {}:{}:{}", case.file, case.line, case.column);

    let lines: Vec<&str> = source.split('\n').collect();
    let start_line = case.line.saturating_sub(2).max(1);
    let end_line = (case.line + case.expected_lines.len() + 4).min(lines.len());
    let width = end_line.to_string().len().max(2);
    let pad = " ".repeat(width);
    let _ = writeln!(out, "{pad} |");
    for ln in start_line..=end_line {
        if let Some(raw) = lines.get(ln - 1) {
            let marker = if ln == case.line { ">" } else { " " };
            let _ = writeln!(out, "{marker}{ln:>width$} | {}", raw.trim_end_matches('\r'));
        }
    }
    let _ = writeln!(out, "{pad} |");
    let _ = writeln!(out, "{pad} = input:");
    for inp_line in case.input_expr.lines() {
        let _ = writeln!(out, "{pad}     >>> {inp_line}");
    }
    let _ = writeln!(out, "{pad} = expected: {expected}");
    let _ = writeln!(out, "{pad} = actual:   {actual_output}");
    let _ = writeln!(out, "{pad} = diff:");
    out.push_str(&format_structured_diff(&expected, actual_output, use_color));
    out
}

/// Renders a clear line-by-line structured diff between `expected` and `actual`.
#[must_use]
pub fn format_structured_diff(expected: &str, actual: &str, use_color: bool) -> String {
    let exp_lines: Vec<&str> = if expected.is_empty() {
        vec![""]
    } else {
        expected.split('\n').collect()
    };
    let act_lines: Vec<&str> = if actual.is_empty() {
        vec![""]
    } else {
        actual.split('\n').collect()
    };
    let max_len = exp_lines.len().max(act_lines.len());
    let mut out = String::new();
    for i in 0..max_len {
        match (exp_lines.get(i), act_lines.get(i)) {
            (Some(e), Some(a)) if e == a => {
                let _ = writeln!(out, "     {e}");
            }
            (Some(e), Some(a)) => {
                if use_color {
                    let _ = writeln!(out, "   \x1b[31m- {e}\x1b[0m");
                    let _ = writeln!(out, "   \x1b[32m+ {a}\x1b[0m");
                } else {
                    let _ = writeln!(out, "   - {e}");
                    let _ = writeln!(out, "   + {a}");
                }
            }
            (Some(e), None) => {
                if use_color {
                    let _ = writeln!(out, "   \x1b[31m- {e}\x1b[0m");
                } else {
                    let _ = writeln!(out, "   - {e}");
                }
            }
            (None, Some(a)) => {
                if use_color {
                    let _ = writeln!(out, "   \x1b[32m+ {a}\x1b[0m");
                } else {
                    let _ = writeln!(out, "   + {a}");
                }
            }
            (None, None) => {}
        }
    }
    out
}
