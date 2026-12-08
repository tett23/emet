//! Language Server Protocol (`emet lsp --stdio`) with `parsedPrefix`
//! syntax-error recovery (ADR 0006).

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

use crate::check::check_module;
use crate::diagnostic::{Diagnostic, DiagnosticBag, Severity, Span};
use crate::json::{JsonValue, parse_json, render_json};
use crate::lint::lint_source;
use crate::syntax::{Decl, Module, TypeExpr, parse_module};

pub const LSP_HELP: &str = "\
Start the Emet Language Server Protocol (JSON-RPC 2.0) server

Usage:
  emet lsp [OPTIONS]

Options:
      --stdio  Communicate over stdin/stdout using JSON-RPC 2.0 (default)
  -h, --help   Print help information
";

/// Result of `parsedPrefix` syntax-error recovery for an editing buffer.
#[derive(Debug, Clone)]
pub struct ParsedPrefix {
    pub prefix_source: String,
    pub module: Module,
    pub syntax_errors: DiagnosticBag,
}

/// Recovers the longest valid declaration prefix before a syntax error
/// by re-splitting at top-level non-indented declaration boundaries.
#[must_use]
pub fn recover_parsed_prefix(uri: &str, source: &str) -> ParsedPrefix {
    let mut full_bag = DiagnosticBag::new();
    if let Some(module) = parse_module(uri, source, &mut full_bag)
        && !full_bag.has_errors(false)
    {
        return ParsedPrefix {
            prefix_source: source.to_owned(),
            module,
            syntax_errors: full_bag,
        };
    }

    let boundaries = top_level_decl_boundaries(source);
    for &end_byte in boundaries.iter().rev() {
        if end_byte == 0 || end_byte >= source.len() {
            continue;
        }
        let candidate = &source[..end_byte];
        let mut try_bag = DiagnosticBag::new();
        if let Some(module) = parse_module(uri, candidate, &mut try_bag)
            && !try_bag.has_errors(false)
        {
            return ParsedPrefix {
                prefix_source: candidate.to_owned(),
                module,
                syntax_errors: full_bag,
            };
        }
    }

    ParsedPrefix {
        prefix_source: String::new(),
        module: Module::default(),
        syntax_errors: full_bag,
    }
}

fn top_level_decl_boundaries(source: &str) -> Vec<usize> {
    let mut boundaries = Vec::new();
    let mut offset = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;

    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let starts_col0 = trimmed
            .bytes()
            .next()
            .is_some_and(|b| b != b' ' && b != b'\t');
        let is_comment = trimmed.starts_with("--");
        if offset > 0 && starts_col0 && !is_comment && paren == 0 && bracket == 0 && brace == 0 {
            boundaries.push(offset);
        }
        for b in line.bytes() {
            match b {
                b'(' => paren += 1,
                b')' => paren = paren.saturating_sub(1),
                b'[' => bracket += 1,
                b']' => bracket = bracket.saturating_sub(1),
                b'{' => brace += 1,
                b'}' => brace = brace.saturating_sub(1),
                _ => {}
            }
        }
        offset += line.len();
    }
    boundaries
}

#[derive(Debug, Clone)]
struct DocumentState {
    text: String,
    prefix: ParsedPrefix,
    diagnostics: Vec<Diagnostic>,
}

/// Stateful JSON-RPC 2.0 LSP server for Emet.
#[derive(Debug, Default)]
pub struct LspServer {
    docs: BTreeMap<String, DocumentState>,
    shutdown_requested: bool,
    pub exited: bool,
    pub exit_code: i32,
}

impl LspServer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Handles a single decoded JSON-RPC message and returns outgoing JSON-RPC messages.
    pub fn handle_message(&mut self, msg: &JsonValue) -> Vec<JsonValue> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(JsonValue::as_str);
        let params = msg.get("params");

        let Some(method) = method else {
            return Vec::new();
        };

        match method {
            "initialize" => {
                let result = JsonValue::Object(vec![(
                    "capabilities".into(),
                    JsonValue::Object(vec![
                        ("textDocumentSync".into(), JsonValue::Number("1".into())),
                        ("hoverProvider".into(), JsonValue::Bool(true)),
                        ("definitionProvider".into(), JsonValue::Bool(true)),
                        ("documentSymbolProvider".into(), JsonValue::Bool(true)),
                        ("renameProvider".into(), JsonValue::Bool(true)),
                        ("codeActionProvider".into(), JsonValue::Bool(true)),
                    ]),
                )]);
                vec![json_response(id, result)]
            }
            "initialized" => Vec::new(),
            "shutdown" => {
                self.shutdown_requested = true;
                vec![json_response(id, JsonValue::Null)]
            }
            "exit" => {
                self.exited = true;
                self.exit_code = i32::from(!self.shutdown_requested);
                Vec::new()
            }
            "textDocument/didOpen" => {
                let Some(td) = params.and_then(|p| p.get("textDocument")) else {
                    return Vec::new();
                };
                let (Some(uri), Some(text)) = (
                    td.get("uri").and_then(JsonValue::as_str),
                    td.get("text").and_then(JsonValue::as_str),
                ) else {
                    return Vec::new();
                };
                vec![self.update_document(uri, text)]
            }
            "textDocument/didChange" => {
                let Some(uri) = params
                    .and_then(|p| p.get("textDocument"))
                    .and_then(|td| td.get("uri"))
                    .and_then(JsonValue::as_str)
                else {
                    return Vec::new();
                };
                let text = params
                    .and_then(|p| p.get("contentChanges"))
                    .and_then(JsonValue::as_array)
                    .and_then(|arr| arr.last())
                    .and_then(|c| c.get("text"))
                    .and_then(JsonValue::as_str);
                let Some(text) = text else {
                    return Vec::new();
                };
                vec![self.update_document(uri, text)]
            }
            "textDocument/didClose" => {
                if let Some(uri) = params
                    .and_then(|p| p.get("textDocument"))
                    .and_then(|td| td.get("uri"))
                    .and_then(JsonValue::as_str)
                {
                    self.docs.remove(uri);
                    return vec![publish_diagnostics_notif(uri, &[], "")];
                }
                Vec::new()
            }
            "textDocument/documentSymbol" => {
                let uri = params
                    .and_then(|p| p.get("textDocument"))
                    .and_then(|td| td.get("uri"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                let result = self
                    .docs
                    .get(uri)
                    .map_or_else(|| JsonValue::Array(Vec::new()), document_symbols_json);
                vec![json_response(id, result)]
            }
            "textDocument/hover" => {
                let result = self.handle_hover(params);
                vec![json_response(id, result)]
            }
            "textDocument/definition" => {
                let result = self.handle_definition(params);
                vec![json_response(id, result)]
            }
            "textDocument/rename" => {
                let result = self.handle_rename(params);
                vec![json_response(id, result)]
            }
            "textDocument/codeAction" => {
                let result = self.handle_code_action(params);
                vec![json_response(id, result)]
            }
            _ => {
                if let Some(req_id) = id {
                    vec![json_error(
                        req_id,
                        -32601,
                        format!("method not found: {method}"),
                    )]
                } else {
                    Vec::new()
                }
            }
        }
    }

    fn update_document(&mut self, uri: &str, text: &str) -> JsonValue {
        let prefix = recover_parsed_prefix(uri, text);
        let mut bag = prefix.syntax_errors.clone();

        if !prefix.prefix_source.is_empty() {
            if !prefix.syntax_errors.has_errors(false) {
                let lint_bag = lint_source(uri, text);
                bag.extend_bag(lint_bag);
            } else {
                check_module(uri, &prefix.prefix_source, &prefix.module, &mut bag);
            }
        }

        let diagnostics = bag.resolve();
        let notif = publish_diagnostics_notif(uri, &diagnostics, text);
        self.docs.insert(
            uri.to_owned(),
            DocumentState {
                text: text.to_owned(),
                prefix,
                diagnostics,
            },
        );
        notif
    }

    fn handle_hover(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some((uri, line, ch)) = extract_text_doc_pos(params) else {
            return JsonValue::Null;
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Null;
        };
        let Some((ident, _)) = word_at_position(&doc.text, line, ch) else {
            return JsonValue::Null;
        };

        let mut hover_lines = Vec::new();
        for decl in &doc.prefix.module.decls {
            match &decl.node {
                Decl::TypeSig { name, ty, .. } if name == &ident => {
                    hover_lines.push(format!("`{name} :: {}`", render_type_expr(&ty.node)));
                }
                Decl::Data { name, ctors, .. } if name == &ident => {
                    let ctor_names: Vec<&str> =
                        ctors.iter().map(|c| c.node.name.as_str()).collect();
                    hover_lines.push(format!("`data {name} = {}`", ctor_names.join(" | ")));
                }
                Decl::TypeAlias { name, ty, .. } if name == &ident => {
                    hover_lines.push(format!("`type {name} = {}`", render_type_expr(&ty.node)));
                }
                Decl::Class { name, .. } if name == &ident => {
                    hover_lines.push(format!("`class {name}`"));
                }
                Decl::Effect { name, .. } if name == &ident => {
                    hover_lines.push(format!("`effect {name}`"));
                }
                _ => {}
            }
        }

        if hover_lines.is_empty() {
            return JsonValue::Null;
        }
        JsonValue::Object(vec![(
            "contents".into(),
            JsonValue::Object(vec![
                ("kind".into(), JsonValue::String("markdown".into())),
                ("value".into(), JsonValue::String(hover_lines.join("\n\n"))),
            ]),
        )])
    }

    fn handle_definition(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some((uri, line, ch)) = extract_text_doc_pos(params) else {
            return JsonValue::Null;
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Null;
        };
        let Some((ident, _)) = word_at_position(&doc.text, line, ch) else {
            return JsonValue::Null;
        };

        for decl in &doc.prefix.module.decls {
            let matches = match &decl.node {
                Decl::TypeSig { name, .. }
                | Decl::Data { name, .. }
                | Decl::TypeAlias { name, .. }
                | Decl::Class { name, .. }
                | Decl::Effect { name, .. } => name == &ident,
                Decl::FunEq(eq) => eq.name == ident,
                _ => false,
            };
            if matches {
                return JsonValue::Object(vec![
                    ("uri".into(), JsonValue::String(uri.to_owned())),
                    (
                        "range".into(),
                        byte_range_to_lsp_range(&doc.text, decl.span.start, decl.span.end),
                    ),
                ]);
            }
        }
        JsonValue::Null
    }

    fn handle_rename(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some((uri, line, ch)) = extract_text_doc_pos(params) else {
            return JsonValue::Null;
        };
        let Some(new_name) = params
            .and_then(|p| p.get("newName"))
            .and_then(JsonValue::as_str)
        else {
            return JsonValue::Null;
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Null;
        };
        let Some((ident, _)) = word_at_position(&doc.text, line, ch) else {
            return JsonValue::Null;
        };

        let edits: Vec<JsonValue> = find_ident_occurrences(&doc.text, &ident)
            .into_iter()
            .map(|(start, end)| {
                JsonValue::Object(vec![
                    (
                        "range".into(),
                        byte_range_to_lsp_range(&doc.text, start, end),
                    ),
                    ("newText".into(), JsonValue::String(new_name.to_owned())),
                ])
            })
            .collect();

        JsonValue::Object(vec![(
            "changes".into(),
            JsonValue::Object(vec![(uri.to_owned(), JsonValue::Array(edits))]),
        )])
    }

    fn handle_code_action(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some(uri) = params
            .and_then(|p| p.get("textDocument"))
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
        else {
            return JsonValue::Array(Vec::new());
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Array(Vec::new());
        };

        let mut actions = Vec::new();
        for diag in &doc.diagnostics {
            if matches!(diag.code().as_str(), "E07101" | "E02109") {
                let edit = JsonValue::Object(vec![
                    (
                        "range".into(),
                        byte_range_to_lsp_range(
                            &doc.text,
                            diag.span().range.start,
                            diag.span().range.end,
                        ),
                    ),
                    ("newText".into(), JsonValue::String(String::new())),
                ]);
                actions.push(JsonValue::Object(vec![
                    (
                        "title".into(),
                        JsonValue::String(format!("Remove unused binding ({})", diag.code())),
                    ),
                    ("kind".into(), JsonValue::String("quickfix".into())),
                    (
                        "edit".into(),
                        JsonValue::Object(vec![(
                            "changes".into(),
                            JsonValue::Object(vec![(uri.to_owned(), JsonValue::Array(vec![edit]))]),
                        )]),
                    ),
                ]));
            }
        }
        JsonValue::Array(actions)
    }
}

fn document_symbols_json(doc: &DocumentState) -> JsonValue {
    let mut items = Vec::new();
    for decl in &doc.prefix.module.decls {
        let (name, kind) = match &decl.node {
            Decl::Data { name, .. } => (name.as_str(), 23), // Struct
            Decl::TypeAlias { name, .. } => (name.as_str(), 5), // Class/Type
            Decl::Class { name, .. } => (name.as_str(), 11), // Interface
            Decl::Effect { name, .. } => (name.as_str(), 11),
            Decl::FunEq(eq) => (eq.name.as_str(), 12), // Function
            Decl::TypeSig { .. }
            | Decl::Import { .. }
            | Decl::Instance { .. }
            | Decl::Default { .. } => {
                continue;
            }
        };
        let range = byte_range_to_lsp_range(&doc.text, decl.span.start, decl.span.end);
        items.push(JsonValue::Object(vec![
            ("name".into(), JsonValue::String(name.to_owned())),
            ("kind".into(), JsonValue::Number(kind.to_string())),
            ("range".into(), range.clone()),
            ("selectionRange".into(), range),
        ]));
    }
    JsonValue::Array(items)
}

fn publish_diagnostics_notif(uri: &str, diags: &[Diagnostic], text: &str) -> JsonValue {
    let items: Vec<JsonValue> = diags
        .iter()
        .map(|d| {
            let sev = match d.severity() {
                Severity::Error => 1,
                Severity::Warning => 2,
                Severity::Notice | Severity::Info => 3,
            };
            let range = if text.is_empty() {
                span_to_lsp_range(d.span())
            } else {
                byte_range_to_lsp_range(text, d.span().range.start, d.span().range.end)
            };
            JsonValue::Object(vec![
                ("range".into(), range),
                ("severity".into(), JsonValue::Number(sev.to_string())),
                (
                    "code".into(),
                    JsonValue::String(d.code().as_str().to_owned()),
                ),
                ("source".into(), JsonValue::String("emet".into())),
                ("message".into(), JsonValue::String(d.message().to_owned())),
            ])
        })
        .collect();

    JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        (
            "method".into(),
            JsonValue::String("textDocument/publishDiagnostics".into()),
        ),
        (
            "params".into(),
            JsonValue::Object(vec![
                ("uri".into(), JsonValue::String(uri.to_owned())),
                ("diagnostics".into(), JsonValue::Array(items)),
            ]),
        ),
    ])
}

fn span_to_lsp_range(span: &Span) -> JsonValue {
    let line = span.line.saturating_sub(1);
    let col = span.column.saturating_sub(1);
    JsonValue::Object(vec![
        (
            "start".into(),
            JsonValue::Object(vec![
                ("line".into(), JsonValue::Number(line.to_string())),
                ("character".into(), JsonValue::Number(col.to_string())),
            ]),
        ),
        (
            "end".into(),
            JsonValue::Object(vec![
                ("line".into(), JsonValue::Number(line.to_string())),
                ("character".into(), JsonValue::Number((col + 1).to_string())),
            ]),
        ),
    ])
}

fn byte_range_to_lsp_range(text: &str, start: usize, end: usize) -> JsonValue {
    let (sl, sc) = offset_to_line_col(text, start);
    let (el, ec) = offset_to_line_col(text, end.max(start));
    JsonValue::Object(vec![
        (
            "start".into(),
            JsonValue::Object(vec![
                ("line".into(), JsonValue::Number(sl.to_string())),
                ("character".into(), JsonValue::Number(sc.to_string())),
            ]),
        ),
        (
            "end".into(),
            JsonValue::Object(vec![
                ("line".into(), JsonValue::Number(el.to_string())),
                ("character".into(), JsonValue::Number(ec.to_string())),
            ]),
        ),
    ])
}

fn offset_to_line_col(text: &str, offset: usize) -> (usize, usize) {
    let clamped = offset.min(text.len());
    let prefix = &text[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count();
    let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
    let col = prefix[line_start..].chars().count();
    (line, col)
}

fn extract_text_doc_pos(params: Option<&JsonValue>) -> Option<(&str, usize, usize)> {
    let p = params?;
    let uri = p.get("textDocument")?.get("uri")?.as_str()?;
    let pos = p.get("position")?;
    let line = usize::try_from(pos.get("line")?.as_u64()?).ok()?;
    let ch = usize::try_from(pos.get("character")?.as_u64()?).ok()?;
    Some((uri, line, ch))
}

fn word_at_position(text: &str, line: usize, character: usize) -> Option<(String, (usize, usize))> {
    let mut offset = 0usize;
    for (idx, l) in text.split_inclusive('\n').enumerate() {
        if idx == line {
            let line_offset: usize = l.chars().take(character).map(char::len_utf8).sum();
            let pos = (offset + line_offset).min(text.len());
            return extract_word_around(text, pos);
        }
        offset += l.len();
    }
    None
}

fn extract_word_around(text: &str, pos: usize) -> Option<(String, (usize, usize))> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let idx = pos.min(bytes.len().saturating_sub(1));
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'\'';
    if !is_word(bytes[idx]) {
        return None;
    }
    let mut start = idx;
    while start > 0 && is_word(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = idx + 1;
    while end < bytes.len() && is_word(bytes[end]) {
        end += 1;
    }
    Some((text[start..end].to_owned(), (start, end)))
}

fn find_ident_occurrences(text: &str, target: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            let q = b;
            pos += 1;
            while pos < bytes.len() {
                if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                    pos += 2;
                    continue;
                }
                let c = bytes[pos];
                pos += 1;
                if c == q {
                    break;
                }
            }
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = pos;
            while pos < bytes.len()
                && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_' || bytes[pos] == b'\'')
            {
                pos += 1;
            }
            if &text[start..pos] == target {
                out.push((start, pos));
            }
            continue;
        }
        pos += 1;
    }
    out
}

fn render_type_expr(ty: &TypeExpr) -> String {
    match ty {
        TypeExpr::Unit => "Unit".to_owned(),
        TypeExpr::Con(c) => c.clone(),
        TypeExpr::QualifiedCon(segs) => segs.join("::"),
        TypeExpr::Var(v) => v.clone(),
        TypeExpr::App(f, a) => format!(
            "{} {}",
            render_type_expr(&f.node),
            render_type_expr(&a.node)
        ),
        TypeExpr::Tuple(ts) => {
            let parts: Vec<String> = ts.iter().map(|t| render_type_expr(&t.node)).collect();
            format!("({})", parts.join(", "))
        }
        TypeExpr::Fun { param, ret, .. } => {
            format!(
                "{} -> {}",
                render_type_expr(&param.node),
                render_type_expr(&ret.node)
            )
        }
        TypeExpr::DepFun {
            param_name,
            param,
            ret,
            ..
        } => {
            format!(
                "({param_name} :: {}) -> {}",
                render_type_expr(&param.node),
                render_type_expr(&ret.node)
            )
        }
        TypeExpr::Lazy(inner) => format!("lazy {}", render_type_expr(&inner.node)),
        _ => "_".to_owned(),
    }
}

fn json_response(id: Option<JsonValue>, result: JsonValue) -> JsonValue {
    JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), id.unwrap_or(JsonValue::Null)),
        ("result".into(), result),
    ])
}

fn json_error(id: JsonValue, code: i32, message: String) -> JsonValue {
    JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), id),
        (
            "error".into(),
            JsonValue::Object(vec![
                ("code".into(), JsonValue::Number(code.to_string())),
                ("message".into(), JsonValue::String(message)),
            ]),
        ),
    ])
}

/// Entry point for `emet lsp`.
pub fn run_lsp_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let stdin = io::stdin();
    run_lsp_with_io(args, stdin.lock(), stdout, stderr)
}

/// Testable LSP stdio loop with explicit input reader.
pub fn run_lsp_with_io<R: BufRead>(
    args: &[String],
    mut input: R,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                let _ = stdout.write_all(LSP_HELP.as_bytes());
                let _ = stdout.flush();
                return 0;
            }
            "--stdio" => {}
            opt if opt.starts_with('-') => {
                let _ = writeln!(stderr, "error: unknown option `{opt}` for `lsp`");
                return 2;
            }
            extra => {
                let _ = writeln!(stderr, "error: unexpected argument `{extra}` for `lsp`");
                return 2;
            }
        }
    }

    let mut server = LspServer::new();
    while !server.exited {
        let Some(payload) = read_lsp_frame(&mut input) else {
            break;
        };
        let Ok(msg) = parse_json(&payload) else {
            continue;
        };
        for resp in server.handle_message(&msg) {
            let encoded = render_json(&resp);
            let _ = write!(stdout, "Content-Length: {}\r\n\r\n{encoded}", encoded.len());
            let _ = stdout.flush();
        }
    }

    server.exit_code
}

fn read_lsp_frame<R: BufRead>(input: &mut R) -> Option<String> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = input.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            content_length = rest.trim().parse::<usize>().ok();
        }
    }
    let len = content_length?;
    let mut buf = vec![0u8; len];
    input.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}
