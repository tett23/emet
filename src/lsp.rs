//! Language Server Protocol (`emet lsp --stdio`) with UTF-16 position encoding,
//! workspace overlay resolution, `parsedPrefix` recovery, and full IDE handlers
//! (ADR 0006, ADR 0021).

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, Severity, Span};
use crate::effects::{BUILTIN_HOST_OPS, BUILTIN_TEST_OPS, BuiltinHostOp};
use crate::embed::HostModuleSpec;
use crate::fmt::format_source;
use crate::json::{JsonValue, parse_json, render_json};
use crate::lint::{
    WorkspaceLintAnalysis, doctest_inputs, doctest_uses, emit_scope_lints,
    lint_project_with_provider_overlay_host_options_profiled, parse_doctest_decls,
};
use crate::manifest::find_manifest_root_with_provider;
use crate::module::{
    ModuleId, PackageOrigin, ProjectResolution, normalize_overlay_path_with_provider,
};
use crate::profiler::{
    LspProfile, ProfileMode, ProfileTimer, TypeCheckProfile, measure_opt_us, parse_profile_flag,
    write_profile_stderr,
};
use crate::reparse::{ElementTable, full_parse, reparse};
use crate::scope::{
    BinderId, BinderKind, ExportedModuleSymbols, Namespace, ScopeIndex, ScopeTarget, TopLevelKey,
    TopLevelKind, host_module_exports, resolve_module_scope_with_deps_rel_and_host,
};
use crate::stdlib::{
    all_module_names, lookup_qualified_segs, module_exports, normalize_module_name, prelude_exports,
};
use crate::syntax::{
    Annotation, AnnotationArg, AnnotationValue, CORE_KEYWORDS, CtorKind, DISALLOWED_KEYWORDS, Decl,
    EqBody, Expr, FunEq, GuardCond, ImportTarget, LosslessTokKind, LosslessToken, Module, Pattern,
    Spanned, TypeExpr, WhereItem,
};
use crate::typesys::{
    Scheme, Ty, TypeCheckArtifacts, check_module_with_host_and_allowed_profiled,
    format_scheme_for_hover, format_ty_for_hover, std_constructor_type,
};
use crate::vfs::{
    MemorySourceProvider, OsSourceProvider, SourceProvider, has_windows_drive_prefix,
    normalize_windows_path_str,
};

pub const LSP_HELP: &str = "\
Start the Emet Language Server Protocol (JSON-RPC 2.0) server

Usage:
  emet lsp [OPTIONS]

Options:
      --stdio          Communicate over stdin/stdout using JSON-RPC 2.0 (default)
      --profile        Print cumulative LSP session profile table to stderr on exit
      --profile-json   Print cumulative LSP session profile as single-line JSON to stderr on exit
  -h, --help           Print help information
";

/// Maximum accepted LSP JSON-RPC payload frame size (16 MiB).
pub const MAX_LSP_FRAME_BYTES: usize = 16 * 1024 * 1024;

const SEMANTIC_TOKEN_TYPES: &[&str] = &[
    "comment",
    "keyword",
    "function",
    "parameter",
    "variable",
    "type",
    "typeParameter",
    "enumMember",
    "namespace",
    "property",
    "string",
    "number",
    "operator",
    "macro",
];

const SEMANTIC_TOKEN_MODIFIERS: &[&str] = &["declaration", "definition", "readonly"];

const TOK_COMMENT: u32 = 0;
const TOK_KEYWORD: u32 = 1;
const TOK_FUNCTION: u32 = 2;
const TOK_PARAMETER: u32 = 3;
const TOK_VARIABLE: u32 = 4;
const TOK_TYPE: u32 = 5;
const TOK_TYPE_PARAM: u32 = 6;
const TOK_ENUM_MEMBER: u32 = 7;
const TOK_NAMESPACE: u32 = 8;
const TOK_PROPERTY: u32 = 9;
const TOK_STRING: u32 = 10;
const TOK_NUMBER: u32 = 11;
const TOK_OPERATOR: u32 = 12;
const TOK_MACRO: u32 = 13;

const MOD_DECLARATION: u32 = 1;

// ============================================================================
// UTF-16 Position Codec (LSP positionEncoding: "utf-16")
// ============================================================================

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Converts a UTF-8 byte offset in `text` to a zero-based LSP `(line, character)`
/// position counting UTF-16 code units (`char::len_utf16`), handling `\n`, `\r\n`,
/// and astral surrogate pairs.
#[must_use]
pub fn utf8_offset_to_lsp_pos(text: &str, offset: usize) -> (usize, usize) {
    let clamped = floor_char_boundary(text, offset);
    let prefix = &text[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count();
    let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
    let mut line_slice = &prefix[line_start..];
    if line_slice.ends_with('\r') && text.as_bytes().get(clamped) == Some(&b'\n') {
        line_slice = &line_slice[..line_slice.len() - 1];
    }
    let col: usize = line_slice.chars().map(char::len_utf16).sum();
    (line, col)
}

/// Converts a zero-based LSP `(line, character)` UTF-16 position to a clamped UTF-8
/// byte offset on a scalar boundary, handling `\n`, `\r\n`, and surrogate pairs.
#[must_use]
pub fn lsp_pos_to_utf8_offset(text: &str, line: usize, character: usize) -> usize {
    let mut line_idx = 0usize;
    let mut offset = 0usize;

    for raw_line in text.split_inclusive('\n') {
        let content = raw_line
            .strip_suffix('\n')
            .map_or(raw_line, |s| s.strip_suffix('\r').unwrap_or(s));
        if line_idx == line {
            return offset + utf16_col_to_utf8_in_line(content, character);
        }
        line_idx += 1;
        offset += raw_line.len();
    }

    if line_idx == line {
        return text.len();
    }
    text.len()
}

fn utf16_col_to_utf8_in_line(line_content: &str, character: usize) -> usize {
    let mut u16_col = 0usize;
    let mut byte_col = 0usize;
    for ch in line_content.chars() {
        let len16 = ch.len_utf16();
        if u16_col + len16 > character {
            break;
        }
        u16_col += len16;
        byte_col += ch.len_utf8();
        if u16_col == character {
            break;
        }
    }
    byte_col
}

#[derive(Debug, Clone)]
struct Utf16LineEntry {
    start_byte: usize,
    content_end_byte: usize,
    non_ascii: Option<Vec<(usize, usize)>>,
}

/// Precomputed per-line UTF-8 / UTF-16 offset index for `O(log L)` position
/// conversion while preserving [`utf8_offset_to_lsp_pos`] and
/// [`lsp_pos_to_utf8_offset`] semantics identically (ADR 0030).
#[derive(Debug, Clone)]
pub struct Utf16LineIndex {
    text_len: usize,
    lines: Vec<Utf16LineEntry>,
}

impl Utf16LineIndex {
    /// Builds a line index in a single pass over `text`.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut lines = Vec::new();
        let mut start = 0usize;
        for raw_line in text.split_inclusive('\n') {
            let raw_end = start + raw_line.len();
            let content = raw_line
                .strip_suffix('\n')
                .map_or(raw_line, |s| s.strip_suffix('\r').unwrap_or(s));
            let content_end_byte = start + content.len();
            let non_ascii = if content.is_ascii() {
                None
            } else {
                let mut pairs = Vec::with_capacity(content.len() / 2 + 1);
                let mut b = 0usize;
                let mut u16 = 0usize;
                pairs.push((0usize, 0usize));
                for ch in content.chars() {
                    b += ch.len_utf8();
                    u16 += ch.len_utf16();
                    pairs.push((b, u16));
                }
                Some(pairs)
            };
            lines.push(Utf16LineEntry {
                start_byte: start,
                content_end_byte,
                non_ascii,
            });
            start = raw_end;
        }
        if bytes.is_empty() || bytes.ends_with(b"\n") {
            lines.push(Utf16LineEntry {
                start_byte: bytes.len(),
                content_end_byte: bytes.len(),
                non_ascii: None,
            });
        }
        Self {
            text_len: bytes.len(),
            lines,
        }
    }

    /// Converts a UTF-8 byte offset in `text` to a zero-based LSP `(line, character)`
    /// UTF-16 position.
    #[must_use]
    pub fn utf8_to_lsp_pos(&self, text: &str, offset: usize) -> (usize, usize) {
        let clamped = floor_char_boundary(text, offset);
        let line = self
            .lines
            .partition_point(|entry| entry.start_byte <= clamped)
            .saturating_sub(1);
        let entry = &self.lines[line];
        let eff = clamped.min(entry.content_end_byte);
        let rel = eff - entry.start_byte;
        let col = match &entry.non_ascii {
            None => rel,
            Some(pairs) => {
                let idx = pairs.partition_point(|&(b, _)| b <= rel).saturating_sub(1);
                pairs[idx].1
            }
        };
        (line, col)
    }

    /// Converts a zero-based LSP `(line, character)` UTF-16 position to a clamped
    /// UTF-8 byte offset on a scalar boundary.
    #[must_use]
    pub fn lsp_pos_to_utf8_offset(&self, line: usize, character: usize) -> usize {
        let Some(entry) = self.lines.get(line) else {
            return self.text_len;
        };
        let rel = match &entry.non_ascii {
            None => character.min(entry.content_end_byte - entry.start_byte),
            Some(pairs) => {
                let idx = pairs
                    .partition_point(|&(_, c)| c <= character)
                    .saturating_sub(1);
                pairs[idx].0
            }
        };
        entry.start_byte + rel
    }
}

// ============================================================================
// `parsedPrefix` Recovery
// ============================================================================

/// Result of `parsedPrefix` syntax-error recovery for an editing buffer.
#[derive(Debug, Clone)]
pub struct ParsedPrefix {
    /// The text of the declarations before the first syntax error (the whole text
    /// when there is none). Type checking reads this text and `module`.
    pub prefix_source: String,
    /// The declarations before the first syntax error.
    pub module: Module,
    /// Every top-level declaration without a syntax error, with spans in the whole text
    /// (Emet ADR 0075). Symbols, semantic tokens, name resolution and completion read it.
    pub recovered: Module,
    pub syntax_errors: DiagnosticBag,
}

/// Recovers the declarations before the first syntax error of a whole parse of `source`.
#[must_use]
pub fn recover_parsed_prefix(uri: &str, source: &str) -> ParsedPrefix {
    parse_document(uri, source, None).0
}

/// The environment variable that makes the language server compare each reused parse
/// with a parse of the whole document (Emet ADR 0072).
pub const REPARSE_CHECK_ENV: &str = "EMET_LSP_REPARSE_CHECK";

fn empty_prefix(syntax_errors: DiagnosticBag) -> ParsedPrefix {
    ParsedPrefix {
        prefix_source: String::new(),
        module: Module::default(),
        recovered: Module::default(),
        syntax_errors,
    }
}

/// Parses `source` for the language server, reusing the parse of the previous version
/// when there is one (Emet ADR 0072), and recovers the declarations before the first
/// syntax error. Returns the table to keep for the next version.
fn parse_document(
    uri: &str,
    source: &str,
    previous: Option<ElementTable>,
) -> (ParsedPrefix, Option<ElementTable>) {
    if source.starts_with('\u{FEFF}') || source.contains('\r') {
        let mut bag = DiagnosticBag::new();
        let _ = crate::syntax::validate_source_bytes(uri, source.as_bytes(), &mut bag);
        return (empty_prefix(bag), None);
    }
    let backend =
        match crate::parser_backend::select_backend(&crate::parser_backend::Discovery::default()) {
            Ok(backend) => backend,
            Err(bag) => return (empty_prefix(bag), None),
        };
    let parse = |text: &str| backend.parse(text);
    let parsed = match previous {
        Some(prev) => reparse(prev, source, &parse).map(|r| (r.table, true)),
        None => full_parse(source, &parse).map(|table| (table, false)),
    };
    let mut table = match parsed {
        Ok((table, false)) => table,
        Ok((table, true)) => check_reparse(uri, table, &parse),
        Err(bag) => return (empty_prefix(bag), None),
    };
    (parsed_prefix(uri, &mut table), Some(table))
}

/// With `EMET_LSP_REPARSE_CHECK=1`, compares a reused parse with a parse of the whole
/// document, writes both summaries to the standard error when they differ, and keeps the
/// whole parse (Emet ADR 0072).
fn check_reparse(
    uri: &str,
    table: ElementTable,
    parse: &crate::reparse::Parse<'_>,
) -> ElementTable {
    if std::env::var_os(REPARSE_CHECK_ENV).is_none_or(|v| v != "1") {
        return table;
    }
    match full_parse(table.text(), parse) {
        Ok(full) if !full.same_parse(&table) => {
            eprintln!(
                "{REPARSE_CHECK_ENV}: the reused parse of {uri} differs from a whole parse\n\
                 --- reused ---\n{}--- whole ---\n{}",
                table.summary(),
                full.summary()
            );
            full
        }
        _ => table,
    }
}

/// The diagnostics of the whole tree of `table` and the module to type-check: the whole
/// module, or, when the document has errors, the module of the elements before the
/// element of the first error, built without parsing (Emet ADR 0072). The declarations
/// without a syntax error of the whole tree go to `recovered` (Emet ADR 0075).
pub fn parsed_prefix(uri: &str, table: &mut ElementTable) -> ParsedPrefix {
    let errors = table.errors();
    let mut bag = DiagnosticBag::new();
    let (module, recovered) = if errors.is_empty() {
        let module = crate::cst::cst_to_module(uri, table.text(), table.cst(), &errors, &mut bag);
        let recovered = module.clone().unwrap_or_default();
        (module, recovered)
    } else {
        // `cst_to_module` gives no module for a tree with syntax errors, and pushes the
        // diagnostics that `cst_to_recovered_module` pushes.
        let recovered =
            crate::cst::cst_to_recovered_module(uri, table.text(), table.cst(), &errors, &mut bag);
        (None, recovered)
    };
    crate::cst::remember_tokens(table.text(), table.cst());
    let resolved = bag.resolve();
    let first_error = resolved
        .iter()
        .filter(|d| d.severity() == Severity::Error)
        .map(|d| d.span().range.start)
        .chain(errors.iter().map(|e| e.range.start.offset))
        .min();
    match (module, first_error) {
        (Some(module), None) => ParsedPrefix {
            prefix_source: table.text().to_owned(),
            module,
            recovered,
            syntax_errors: bag,
        },
        (_, first_error) => first_error
            .and_then(|offset| table.element_at(offset))
            .and_then(|index| {
                table.with_prefix(index, |prefix, root| {
                    let mut prefix_bag = DiagnosticBag::new();
                    crate::cst::cst_to_module(uri, prefix, root, &[], &mut prefix_bag)
                        .filter(|_| !prefix_bag.has_errors(false))
                        .map(|module| {
                            crate::cst::remember_tokens(prefix, root);
                            (prefix.to_owned(), module)
                        })
                })
            })
            .map_or_else(
                || ParsedPrefix {
                    recovered: recovered.clone(),
                    ..empty_prefix(bag.clone())
                },
                |(prefix_source, module)| ParsedPrefix {
                    prefix_source,
                    module,
                    recovered: recovered.clone(),
                    syntax_errors: bag.clone(),
                },
            ),
    }
}

// ============================================================================
// Server State & Workspace Overlay
// ============================================================================

#[derive(Debug, Clone)]
struct DocumentState {
    uri: String,
    version: i64,
    text: String,
    line_index: Utf16LineIndex,
    tokens: OnceCell<Vec<LosslessToken>>,
    prefix: ParsedPrefix,
    /// The parse of this version by top-level element, reused for the next (Emet ADR 0072).
    elements: Option<ElementTable>,
    scope: ScopeIndex,
    diagnostics: Vec<Diagnostic>,
    manifest_root: Option<PathBuf>,
    module_id: Option<ModuleId>,
    last_checked_text: Option<String>,
    last_checked_artifacts: Option<TypeCheckArtifacts>,
    last_checked_scope: Option<ScopeIndex>,
    /// The doctest inputs and their parsed declarations, reused while the inputs
    /// stay the same (Emet ADR 0139).
    doctest_decls: Option<(Vec<String>, Vec<Spanned<Decl>>)>,
    cached_semantic_tokens: OnceCell<Vec<u32>>,
}

impl DocumentState {
    fn has_fresh_snapshot(&self) -> bool {
        self.last_checked_text.as_deref() == Some(self.text.as_str())
    }

    fn tokens(&self) -> &[LosslessToken] {
        self.tokens
            .get_or_init(|| crate::cst::source_tokens(&self.text).as_ref().clone())
    }

    fn set_scope(&mut self, scope: ScopeIndex) {
        self.scope = scope;
        self.cached_semantic_tokens = OnceCell::new();
    }
}

struct WorkspaceSnapshot {
    manifest_root: PathBuf,
    resolution: ProjectResolution,
    parsed: BTreeMap<ModuleId, (String, String, Module)>,
    artifacts: BTreeMap<ModuleId, TypeCheckArtifacts>,
    scopes: BTreeMap<ModuleId, ScopeIndex>,
    exports: BTreeMap<ModuleId, ExportedModuleSymbols>,
}

/// Stateful JSON-RPC 2.0 LSP server for Emet.
pub struct LspServer {
    docs: BTreeMap<String, DocumentState>,
    workspaces: BTreeMap<PathBuf, WorkspaceSnapshot>,
    manifest_cache: BTreeMap<PathBuf, Option<PathBuf>>,
    provider: Arc<dyn SourceProvider>,
    uri_scheme: &'static str,
    shutdown_requested: bool,
    pub exited: bool,
    pub exit_code: i32,
    enable_profiling: bool,
    profile: Option<LspProfile>,
    host_modules: Vec<HostModuleSpec>,
    closure_only: bool,
    allowed_effects: Option<BTreeSet<String>>,
}

impl Default for LspServer {
    fn default() -> Self {
        Self {
            docs: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            manifest_cache: BTreeMap::new(),
            provider: Arc::new(OsSourceProvider::new()),
            uri_scheme: "file://",
            shutdown_requested: false,
            exited: false,
            exit_code: 0,
            enable_profiling: false,
            profile: None,
            host_modules: Vec::new(),
            closure_only: false,
            allowed_effects: None,
        }
    }
}

impl std::fmt::Debug for LspServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspServer")
            .field("doc_count", &self.docs.len())
            .field("workspace_count", &self.workspaces.len())
            .field("shutdown_requested", &self.shutdown_requested)
            .field("exited", &self.exited)
            .field("exit_code", &self.exit_code)
            .field("enable_profiling", &self.enable_profiling)
            .finish()
    }
}

impl LspServer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enables or disables cumulative LSP request and phase profiling (`ADR 0039`).
    pub fn set_profiling(&mut self, enabled: bool) {
        self.enable_profiling = enabled;
        if enabled {
            if self.profile.is_none() {
                self.profile = Some(LspProfile::default());
            }
        } else {
            self.profile = None;
        }
    }

    /// Returns the accumulated [`LspProfile`] when profiling is enabled.
    #[must_use]
    pub fn profile_report(&self) -> Option<&LspProfile> {
        self.profile.as_ref()
    }

    /// Resets accumulated [`LspProfile`] counters while preserving the enabled state.
    pub fn reset_profile(&mut self) {
        if self.enable_profiling {
            self.profile = Some(LspProfile::default());
        } else {
            self.profile = None;
        }
    }

    #[must_use]
    pub(crate) fn with_memory_provider(mem: MemorySourceProvider) -> Self {
        Self {
            docs: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            manifest_cache: BTreeMap::new(),
            provider: Arc::new(mem),
            uri_scheme: "mem:///",
            shutdown_requested: false,
            exited: false,
            exit_code: 0,
            enable_profiling: false,
            profile: None,
            host_modules: Vec::new(),
            closure_only: false,
            allowed_effects: None,
        }
    }

    pub(crate) fn set_host_options(
        &mut self,
        host_modules: &[HostModuleSpec],
        closure_only: bool,
        allowed_effects: Option<&BTreeSet<String>>,
    ) {
        self.host_modules = host_modules.to_vec();
        self.closure_only = closure_only;
        self.allowed_effects = allowed_effects.cloned();
    }

    fn resolve_manifest_root_cached(&mut self, uri: &str) -> Option<PathBuf> {
        let p = uri_to_path(uri)?;
        let search_dir = p.parent().unwrap_or(&p).to_path_buf();
        if let Some(cached) = self.manifest_cache.get(&search_dir) {
            return cached.clone();
        }
        let found = find_manifest_root_with_provider(&search_dir, self.provider.as_ref())
            .ok()
            .map(|r| normalize_overlay_path_with_provider(&r, self.provider.as_ref()));
        self.manifest_cache.insert(search_dir, found.clone());
        found
    }

    pub(crate) fn open_memory_files(&mut self, files: &BTreeMap<String, String>) {
        let mut roots_to_refresh = BTreeSet::new();
        let mut standalone_uris = Vec::new();
        for (rel_path, text) in files {
            if !rel_path.ends_with(".emet") {
                continue;
            }
            let uri = path_to_uri_with_scheme(rel_path, self.uri_scheme);
            let line_index = Utf16LineIndex::new(text);
            let (prefix, elements) = parse_document(&uri, text, None);
            let manifest_root = self.resolve_manifest_root_cached(&uri);
            let empty_scope = ScopeIndex::empty(ModuleId::root(PackageOrigin::Current));
            self.docs.insert(
                uri.clone(),
                DocumentState {
                    uri: uri.clone(),
                    version: 1,
                    text: text.clone(),
                    line_index,
                    tokens: OnceCell::new(),
                    prefix,
                    elements,
                    scope: empty_scope,
                    diagnostics: Vec::new(),
                    manifest_root: manifest_root.clone(),
                    module_id: None,
                    last_checked_text: None,
                    last_checked_artifacts: None,
                    last_checked_scope: None,
                    doctest_decls: None,
                    cached_semantic_tokens: OnceCell::new(),
                },
            );
            if let Some(root) = manifest_root {
                roots_to_refresh.insert(root);
            } else {
                standalone_uris.push(uri);
            }
        }
        for root in roots_to_refresh {
            let _ = self.refresh_workspace(&root, None);
        }
        for uri in standalone_uris {
            let _ = self.refresh_standalone(&uri);
        }
    }

    fn text_doc_pos_params(uri: &str, line: usize, character: usize) -> JsonValue {
        JsonValue::Object(vec![
            (
                "textDocument".into(),
                JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))]),
            ),
            (
                "position".into(),
                JsonValue::Object(vec![
                    ("line".into(), JsonValue::Number(line.to_string())),
                    ("character".into(), JsonValue::Number(character.to_string())),
                ]),
            ),
        ])
    }

    pub(crate) fn query_semantic_tokens(&self, uri: &str) -> JsonValue {
        let p = JsonValue::Object(vec![(
            "textDocument".into(),
            JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))]),
        )]);
        self.handle_semantic_tokens_full(Some(&p))
    }

    pub(crate) fn query_document_symbols(&self, uri: &str) -> JsonValue {
        let p = JsonValue::Object(vec![(
            "textDocument".into(),
            JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))]),
        )]);
        self.handle_document_symbol(Some(&p))
    }

    pub(crate) fn query_hover(&self, uri: &str, line: usize, character: usize) -> JsonValue {
        let p = Self::text_doc_pos_params(uri, line, character);
        self.handle_hover(Some(&p))
    }

    pub(crate) fn query_definition(&self, uri: &str, line: usize, character: usize) -> JsonValue {
        let p = Self::text_doc_pos_params(uri, line, character);
        self.handle_definition(Some(&p))
    }

    pub(crate) fn query_type_definition(
        &self,
        uri: &str,
        line: usize,
        character: usize,
    ) -> JsonValue {
        let p = Self::text_doc_pos_params(uri, line, character);
        self.handle_type_definition(Some(&p))
    }

    pub(crate) fn query_references(
        &self,
        uri: &str,
        line: usize,
        character: usize,
        include_declaration: bool,
    ) -> JsonValue {
        let p = JsonValue::Object(vec![
            (
                "textDocument".into(),
                JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))]),
            ),
            (
                "position".into(),
                JsonValue::Object(vec![
                    ("line".into(), JsonValue::Number(line.to_string())),
                    ("character".into(), JsonValue::Number(character.to_string())),
                ]),
            ),
            (
                "context".into(),
                JsonValue::Object(vec![(
                    "includeDeclaration".into(),
                    JsonValue::Bool(include_declaration),
                )]),
            ),
        ]);
        self.handle_references(Some(&p))
    }

    pub(crate) fn query_completions(&self, uri: &str, line: usize, character: usize) -> JsonValue {
        let p = Self::text_doc_pos_params(uri, line, character);
        self.handle_completion(Some(&p))
    }

    pub(crate) fn query_rename(
        &self,
        uri: &str,
        line: usize,
        character: usize,
        new_name: &str,
    ) -> Result<JsonValue, (i32, String)> {
        let p = JsonValue::Object(vec![
            (
                "textDocument".into(),
                JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))]),
            ),
            (
                "position".into(),
                JsonValue::Object(vec![
                    ("line".into(), JsonValue::Number(line.to_string())),
                    ("character".into(), JsonValue::Number(character.to_string())),
                ]),
            ),
            ("newName".into(), JsonValue::String(new_name.to_owned())),
        ]);
        self.handle_rename(Some(&p))
    }

    pub(crate) fn query_code_actions(
        &self,
        uri: &str,
        start_line: usize,
        start_char: usize,
        end_line: usize,
        end_char: usize,
    ) -> JsonValue {
        let p = Self::text_doc_range_params(uri, start_line, start_char, end_line, end_char);
        self.handle_code_action(Some(&p))
    }

    pub(crate) fn query_inlay_hints(
        &self,
        uri: &str,
        start_line: usize,
        start_char: usize,
        end_line: usize,
        end_char: usize,
    ) -> JsonValue {
        let p = Self::text_doc_range_params(uri, start_line, start_char, end_line, end_char);
        self.handle_inlay_hint(Some(&p))
    }

    fn text_doc_range_params(
        uri: &str,
        start_line: usize,
        start_char: usize,
        end_line: usize,
        end_char: usize,
    ) -> JsonValue {
        JsonValue::Object(vec![
            (
                "textDocument".into(),
                JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))]),
            ),
            (
                "range".into(),
                lsp_range_json(start_line, start_char, end_line, end_char),
            ),
        ])
    }

    /// Handles a single decoded JSON-RPC message and returns outgoing JSON-RPC messages.
    pub fn handle_message(&mut self, msg: &JsonValue) -> Vec<JsonValue> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(JsonValue::as_str);
        let params = msg.get("params");

        let Some(method) = method else {
            return Vec::new();
        };

        let msg_timer = self.enable_profiling.then(ProfileTimer::start);

        let outgoing = match method {
            "initialize" => vec![json_response(id, initialize_result())],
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
            "textDocument/didOpen" => self.handle_did_open(params),
            "textDocument/didChange" => self.handle_did_change(params),
            "textDocument/didSave" => self.handle_did_save(params),
            "textDocument/didClose" => self.handle_did_close(params),
            "textDocument/documentSymbol" => {
                let result = self.handle_document_symbol(params);
                vec![json_response(id, result)]
            }
            "textDocument/semanticTokens/full" => {
                let q_timer = self.enable_profiling.then(ProfileTimer::start);
                let result = self.handle_semantic_tokens_full(params);
                if let (Some(qt), Some(prof)) = (q_timer, self.profile.as_mut()) {
                    prof.semantic_tokens_us =
                        prof.semantic_tokens_us.saturating_add(qt.elapsed_us());
                }
                vec![json_response(id, result)]
            }
            "textDocument/formatting" => {
                let result = self.handle_formatting(params);
                vec![json_response(id, result)]
            }
            "textDocument/completion" => {
                let q_timer = self.enable_profiling.then(ProfileTimer::start);
                let result = self.handle_completion(params);
                if let (Some(qt), Some(prof)) = (q_timer, self.profile.as_mut()) {
                    prof.completion_us = prof.completion_us.saturating_add(qt.elapsed_us());
                }
                vec![json_response(id, result)]
            }
            "textDocument/hover" => {
                let q_timer = self.enable_profiling.then(ProfileTimer::start);
                let result = self.handle_hover(params);
                if let (Some(qt), Some(prof)) = (q_timer, self.profile.as_mut()) {
                    prof.hover_us = prof.hover_us.saturating_add(qt.elapsed_us());
                }
                vec![json_response(id, result)]
            }
            "textDocument/definition" => {
                let result = self.handle_definition(params);
                vec![json_response(id, result)]
            }
            "textDocument/typeDefinition" => {
                let result = self.handle_type_definition(params);
                vec![json_response(id, result)]
            }
            "textDocument/references" => {
                let result = self.handle_references(params);
                vec![json_response(id, result)]
            }
            "textDocument/prepareRename" => {
                let result = self.handle_prepare_rename(params);
                vec![json_response(id, result)]
            }
            "textDocument/rename" => match self.handle_rename(params) {
                Ok(val) => vec![json_response(id, val)],
                Err((code, msg_text)) => {
                    vec![json_error(id.unwrap_or(JsonValue::Null), code, msg_text)]
                }
            },
            "textDocument/codeAction" => {
                let result = self.handle_code_action(params);
                vec![json_response(id, result)]
            }
            "textDocument/inlayHint" => {
                let result = self.handle_inlay_hint(params);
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
        };

        if let Some(t) = msg_timer {
            let elapsed = t.elapsed_us();
            let prof = self.profile.get_or_insert_with(LspProfile::default);
            prof.total_requests = prof.total_requests.saturating_add(1);
            let entry = prof.methods.entry(method.to_owned()).or_default();
            entry.count = entry.count.saturating_add(1);
            entry.total_us = entry.total_us.saturating_add(elapsed);
            entry.max_us = entry.max_us.max(elapsed);
        }

        outgoing
    }

    fn handle_did_open(&mut self, params: Option<&JsonValue>) -> Vec<JsonValue> {
        let Some(td) = params.and_then(|p| p.get("textDocument")) else {
            return Vec::new();
        };
        let (Some(uri), Some(text)) = (
            td.get("uri").and_then(JsonValue::as_str),
            td.get("text").and_then(JsonValue::as_str),
        ) else {
            return Vec::new();
        };
        let version = td.get("version").and_then(JsonValue::as_i64).unwrap_or(0);
        self.update_document(uri, text, version)
    }

    fn handle_did_change(&mut self, params: Option<&JsonValue>) -> Vec<JsonValue> {
        let Some(td) = params.and_then(|p| p.get("textDocument")) else {
            return Vec::new();
        };
        let Some(uri) = td.get("uri").and_then(JsonValue::as_str) else {
            return Vec::new();
        };
        let Some(changes) = params
            .and_then(|p| p.get("contentChanges"))
            .and_then(JsonValue::as_array)
        else {
            return Vec::new();
        };
        let Some(new_text) = (if let Some(doc) = self.docs.get(uri) {
            apply_content_changes_indexed(&doc.text, &doc.line_index, changes)
        } else {
            apply_content_changes("", changes)
        }) else {
            return Vec::new();
        };
        let prev_version = self.docs.get(uri).map_or(0, |d| d.version);
        let version = td
            .get("version")
            .and_then(JsonValue::as_i64)
            .unwrap_or(prev_version + 1);
        self.update_document(uri, &new_text, version)
    }

    fn handle_did_save(&mut self, params: Option<&JsonValue>) -> Vec<JsonValue> {
        let Some(uri) = params
            .and_then(|p| p.get("textDocument"))
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
        else {
            return Vec::new();
        };
        if let Some(p) = uri_to_path(uri) {
            let search_dir = p.parent().unwrap_or(&p).to_path_buf();
            self.manifest_cache.remove(&search_dir);
        }
        if let Some(text) = params
            .and_then(|p| p.get("text"))
            .and_then(JsonValue::as_str)
        {
            let version = self.docs.get(uri).map_or(0, |d| d.version);
            return self.update_document(uri, text, version);
        }
        if let Some(doc) = self.docs.get(uri).cloned() {
            return self.update_document(uri, &doc.text, doc.version);
        }
        Vec::new()
    }

    fn handle_did_close(&mut self, params: Option<&JsonValue>) -> Vec<JsonValue> {
        let Some(uri) = params
            .and_then(|p| p.get("textDocument"))
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
        else {
            return Vec::new();
        };
        let removed = self.docs.remove(uri);
        let mut notifs = vec![publish_diagnostics_notif(uri, &[], "")];
        if let Some(doc) = removed
            && let Some(root) = doc.manifest_root
        {
            notifs.extend(self.refresh_workspace(&root, None));
        }
        notifs
    }

    fn update_document(&mut self, uri: &str, text: &str, version: i64) -> Vec<JsonValue> {
        let manifest_root = self.resolve_manifest_root_cached(uri);
        if let Some(prev) = self.docs.get_mut(uri)
            && prev.text == text
            && prev.manifest_root == manifest_root
        {
            prev.version = version;
            if let Some(root) = manifest_root {
                return self.refresh_workspace(&root, Some(uri));
            }
            let notif = publish_diagnostics_notif_indexed(
                uri,
                &prev.diagnostics,
                &prev.text,
                &prev.line_index,
            );
            return vec![notif];
        }

        let mut utf16_us = 0u64;
        let mut prefix_us = 0u64;
        let line_index = measure_opt_us(self.enable_profiling.then_some(&mut utf16_us), || {
            Utf16LineIndex::new(text)
        });
        let previous = self.docs.get_mut(uri).and_then(|d| d.elements.take());
        let (prefix, elements) =
            measure_opt_us(self.enable_profiling.then_some(&mut prefix_us), || {
                parse_document(uri, text, previous)
            });
        if let Some(prof) = self.profile.as_mut() {
            prof.utf16_index_us = prof.utf16_index_us.saturating_add(utf16_us);
            prof.recover_prefix_us = prof.recover_prefix_us.saturating_add(prefix_us);
        }

        let prev_doc = self.docs.get(uri);
        let last_checked_text = prev_doc.and_then(|d| d.last_checked_text.clone());
        let last_checked_artifacts = prev_doc.and_then(|d| d.last_checked_artifacts.clone());
        let last_checked_scope = prev_doc.and_then(|d| d.last_checked_scope.clone());
        let doctest_decls = prev_doc.and_then(|d| d.doctest_decls.clone());

        let empty_scope = ScopeIndex::empty(ModuleId::root(PackageOrigin::Current));

        self.docs.insert(
            uri.to_owned(),
            DocumentState {
                uri: uri.to_owned(),
                version,
                text: text.to_owned(),
                line_index,
                tokens: OnceCell::new(),
                prefix,
                elements,
                scope: empty_scope,
                diagnostics: Vec::new(),
                manifest_root: manifest_root.clone(),
                module_id: None,
                last_checked_text,
                last_checked_artifacts,
                last_checked_scope,
                doctest_decls,
                cached_semantic_tokens: OnceCell::new(),
            },
        );

        if let Some(root) = manifest_root {
            return self.refresh_workspace(&root, Some(uri));
        }

        self.refresh_standalone(uri)
    }

    fn refresh_standalone(&mut self, uri: &str) -> Vec<JsonValue> {
        let enable_prof = self.enable_profiling;
        let mut tc_prof = enable_prof.then(TypeCheckProfile::default);
        let mut scope_us = 0u64;
        let mut diag_us = 0u64;

        let host_names: BTreeSet<String> = self
            .host_modules
            .iter()
            .map(|h| h.module_name.clone())
            .collect();
        let host_exports = host_module_exports(&self.host_modules);
        let empty_deps = BTreeSet::new();
        let empty_rel = BTreeMap::new();
        let mut host_ext = BTreeMap::new();
        for (host_id, exp) in &host_exports {
            host_ext.insert(host_id.clone(), exp.clone());
        }

        let Some(doc) = self.docs.get_mut(uri) else {
            return Vec::new();
        };
        let mut bag = doc.prefix.syntax_errors.clone();
        if !doc.prefix.prefix_source.is_empty() {
            if !doc.prefix.syntax_errors.has_errors(false) {
                crate::module::check_duplicate_and_conflicting_imports_in_module(
                    uri,
                    &doc.text,
                    &doc.prefix.module,
                    &mut bag,
                );
                let mod_id = ModuleId::root(PackageOrigin::Current);
                let artifacts = check_module_with_host_and_allowed_profiled(
                    uri,
                    &doc.text,
                    &doc.prefix.module,
                    Some(&mod_id),
                    &self.host_modules,
                    self.allowed_effects.as_ref(),
                    &mut bag,
                    tc_prof.as_mut(),
                );
                let scope = measure_opt_us(enable_prof.then_some(&mut scope_us), || {
                    resolve_module_scope_with_deps_rel_and_host(
                        &mod_id,
                        Some(&doc.text),
                        &doc.prefix.module,
                        &host_ext,
                        &empty_deps,
                        &empty_rel,
                        &host_names,
                    )
                });
                let inputs = doctest_inputs(uri, &doc.text);
                let decls = match doc.doctest_decls.take() {
                    Some((cached, decls)) if cached == inputs => decls,
                    _ => parse_doctest_decls(&inputs),
                };
                let doctest = doctest_uses(&doc.prefix.module, &decls, |m| {
                    resolve_module_scope_with_deps_rel_and_host(
                        &mod_id,
                        Some(&doc.text),
                        m,
                        &host_ext,
                        &empty_deps,
                        &empty_rel,
                        &host_names,
                    )
                });
                doc.doctest_decls = Some((inputs, decls));
                emit_scope_lints(
                    uri,
                    &doc.text,
                    &doc.prefix.module,
                    &scope,
                    None,
                    &doctest,
                    &mut bag,
                );
                doc.set_scope(scope.clone());
                doc.module_id = Some(mod_id);
                doc.last_checked_text = Some(doc.text.clone());
                doc.last_checked_artifacts = Some(artifacts);
                doc.last_checked_scope = Some(scope);
            } else {
                let _ = check_module_with_host_and_allowed_profiled(
                    uri,
                    &doc.prefix.prefix_source,
                    &doc.prefix.module,
                    None,
                    &self.host_modules,
                    self.allowed_effects.as_ref(),
                    &mut bag,
                    tc_prof.as_mut(),
                );
            }
        }
        if doc.prefix.syntax_errors.has_errors(false) {
            // Names resolve against every declaration without a syntax error, while
            // type checking stays on the declarations before the first (Emet ADR 0075).
            let mod_id = ModuleId::root(PackageOrigin::Current);
            let scope = measure_opt_us(enable_prof.then_some(&mut scope_us), || {
                resolve_module_scope_with_deps_rel_and_host(
                    &mod_id,
                    Some(&doc.text),
                    &doc.prefix.recovered,
                    &host_ext,
                    &empty_deps,
                    &empty_rel,
                    &host_names,
                )
            });
            doc.set_scope(scope);
            doc.module_id = Some(mod_id);
        }
        let diagnostics = bag.resolve();
        let notif = measure_opt_us(enable_prof.then_some(&mut diag_us), || {
            publish_diagnostics_notif_indexed(uri, &diagnostics, &doc.text, &doc.line_index)
        });
        doc.diagnostics = diagnostics;
        if let Some(prof) = self.profile.as_mut() {
            if let Some(tc) = tc_prof {
                prof.typecheck.merge_from(&tc);
            }
            prof.scope_resolve_us = prof.scope_resolve_us.saturating_add(scope_us);
            prof.diagnostics_format_us = prof.diagnostics_format_us.saturating_add(diag_us);
        }
        vec![notif]
    }

    fn refresh_workspace(&mut self, root: &Path, primary_uri: Option<&str>) -> Vec<JsonValue> {
        let enable_prof = self.enable_profiling;
        let ws_timer = enable_prof.then(ProfileTimer::start);
        let mut tc_prof = enable_prof.then(TypeCheckProfile::default);
        let mut scope_us = 0u64;
        let mut diag_us = 0u64;

        let mut overlay: BTreeMap<PathBuf, String> = BTreeMap::new();
        let mut path_to_open_uri: BTreeMap<PathBuf, String> = BTreeMap::new();
        for (open_uri, doc) in &self.docs {
            if doc.manifest_root.as_deref() == Some(root)
                && let Some(p) = uri_to_path(open_uri)
            {
                let norm = normalize_overlay_path_with_provider(&p, self.provider.as_ref());
                path_to_open_uri.insert(norm.clone(), open_uri.clone());
                let overlay_src = if doc.prefix.syntax_errors.has_errors(false)
                    && !doc.prefix.prefix_source.is_empty()
                {
                    doc.prefix.prefix_source.clone()
                } else {
                    doc.text.clone()
                };
                overlay.insert(norm, overlay_src);
            }
        }

        let host_names: BTreeSet<String> = self
            .host_modules
            .iter()
            .map(|h| h.module_name.clone())
            .collect();
        let host_exports = host_module_exports(&self.host_modules);
        let analysis: WorkspaceLintAnalysis =
            lint_project_with_provider_overlay_host_options_profiled(
                root,
                &overlay,
                self.provider.as_ref(),
                &self.host_modules,
                self.closure_only,
                self.allowed_effects.as_ref(),
                tc_prof.as_mut(),
                enable_prof.then_some(&mut scope_us),
                None,
            );
        let all_diags = analysis.bag.resolve();

        let mut mod_by_uri: BTreeMap<String, ModuleId> = BTreeMap::new();
        let mut label_by_uri: BTreeMap<String, String> = BTreeMap::new();
        for (mod_id, path) in &analysis.resolution.module_paths {
            let norm = normalize_overlay_path_with_provider(path, self.provider.as_ref());
            if let Some(open_uri) = path_to_open_uri.get(&norm)
                && let Some(label) = analysis.resolution.module_files.get(mod_id)
            {
                mod_by_uri.insert(open_uri.clone(), mod_id.clone());
                label_by_uri.insert(open_uri.clone(), label.clone());
            }
        }

        let declared_deps: BTreeSet<String> = analysis
            .resolution
            .manifest
            .dependencies
            .keys()
            .cloned()
            .collect();

        let mut open_uris: Vec<String> = path_to_open_uri.values().cloned().collect();
        open_uris.sort();
        if let Some(p) = primary_uri
            && let Some(pos) = open_uris.iter().position(|u| u == p)
        {
            open_uris.remove(pos);
            open_uris.insert(0, p.to_owned());
        }

        let mut notifs = Vec::new();
        for open_uri in open_uris {
            let mod_id = mod_by_uri
                .get(&open_uri)
                .cloned()
                .unwrap_or_else(|| ModuleId::root(PackageOrigin::Current));
            let label = label_by_uri.get(&open_uri).cloned();

            let Some(doc) = self.docs.get_mut(&open_uri) else {
                continue;
            };
            doc.module_id = Some(mod_id.clone());

            let has_syntax_err = doc.prefix.syntax_errors.has_errors(false);
            if has_syntax_err {
                let mut bag = doc.prefix.syntax_errors.clone();
                let mut ext = BTreeMap::new();
                for (host_id, exp) in &host_exports {
                    ext.insert(host_id.clone(), exp.clone());
                }
                for (dep_id, (_, _, dep_mod)) in &analysis.parsed {
                    if dep_id != &mod_id {
                        ext.insert(
                            dep_id.clone(),
                            ExportedModuleSymbols::from_module_for_caller(
                                dep_id,
                                &mod_id,
                                dep_mod,
                                &declared_deps,
                            ),
                        );
                    }
                }
                if !doc.prefix.prefix_source.is_empty() {
                    let _ = check_module_with_host_and_allowed_profiled(
                        &open_uri,
                        &doc.prefix.prefix_source,
                        &doc.prefix.module,
                        Some(&mod_id),
                        &self.host_modules,
                        self.allowed_effects.as_ref(),
                        &mut bag,
                        tc_prof.as_mut(),
                    );
                }
                let empty_rel = BTreeMap::new();
                let resolved_scope = measure_opt_us(enable_prof.then_some(&mut scope_us), || {
                    resolve_module_scope_with_deps_rel_and_host(
                        &mod_id,
                        Some(&doc.text),
                        &doc.prefix.recovered,
                        &ext,
                        &declared_deps,
                        &empty_rel,
                        &host_names,
                    )
                });
                doc.set_scope(resolved_scope);
                let diags = bag.resolve();
                let notif = measure_opt_us(enable_prof.then_some(&mut diag_us), || {
                    publish_diagnostics_notif_indexed(&open_uri, &diags, &doc.text, &doc.line_index)
                });
                notifs.push(notif);
                doc.diagnostics = diags;
            } else {
                if let Some(ws_scope) = analysis.scopes.get(&mod_id) {
                    doc.set_scope(ws_scope.clone());
                    doc.last_checked_text = Some(doc.text.clone());
                    doc.last_checked_artifacts = analysis.artifacts.get(&mod_id).cloned();
                    doc.last_checked_scope = Some(ws_scope.clone());
                } else {
                    let mut host_ext = BTreeMap::new();
                    for (host_id, exp) in &host_exports {
                        host_ext.insert(host_id.clone(), exp.clone());
                    }
                    let empty_deps = BTreeSet::new();
                    let empty_rel = BTreeMap::new();
                    let resolved_scope =
                        measure_opt_us(enable_prof.then_some(&mut scope_us), || {
                            resolve_module_scope_with_deps_rel_and_host(
                                &mod_id,
                                Some(&doc.prefix.prefix_source),
                                &doc.prefix.module,
                                &host_ext,
                                &empty_deps,
                                &empty_rel,
                                &host_names,
                            )
                        });
                    doc.set_scope(resolved_scope);
                }
                let file_diags: Vec<Diagnostic> = all_diags
                    .iter()
                    .filter(|d| label.as_deref() == Some(d.span().file.as_str()))
                    .cloned()
                    .collect();
                let notif = measure_opt_us(enable_prof.then_some(&mut diag_us), || {
                    publish_diagnostics_notif_indexed(
                        &open_uri,
                        &file_diags,
                        &doc.text,
                        &doc.line_index,
                    )
                });
                notifs.push(notif);
                doc.diagnostics = file_diags;
            }
        }

        self.workspaces.insert(
            root.to_path_buf(),
            WorkspaceSnapshot {
                manifest_root: root.to_path_buf(),
                resolution: analysis.resolution,
                parsed: analysis.parsed,
                artifacts: analysis.artifacts,
                scopes: analysis.scopes,
                exports: analysis.exports,
            },
        );

        if let Some(prof) = self.profile.as_mut() {
            if let Some(wt) = ws_timer {
                prof.workspace_analysis_us =
                    prof.workspace_analysis_us.saturating_add(wt.elapsed_us());
            }
            if let Some(tc) = tc_prof {
                prof.typecheck.merge_from(&tc);
            }
            prof.scope_resolve_us = prof.scope_resolve_us.saturating_add(scope_us);
            prof.diagnostics_format_us = prof.diagnostics_format_us.saturating_add(diag_us);
        }

        notifs
    }

    fn workspace_for_doc(&self, doc: &DocumentState) -> Option<&WorkspaceSnapshot> {
        doc.manifest_root
            .as_ref()
            .and_then(|r| self.workspaces.get(r))
    }
}

fn initialize_result() -> JsonValue {
    JsonValue::Object(vec![(
        "capabilities".into(),
        JsonValue::Object(vec![
            (
                "positionEncoding".into(),
                JsonValue::String("utf-16".into()),
            ),
            (
                "textDocumentSync".into(),
                JsonValue::Object(vec![
                    ("openClose".into(), JsonValue::Bool(true)),
                    ("change".into(), JsonValue::Number("2".into())),
                    ("save".into(), JsonValue::Bool(true)),
                ]),
            ),
            ("hoverProvider".into(), JsonValue::Bool(true)),
            ("definitionProvider".into(), JsonValue::Bool(true)),
            ("typeDefinitionProvider".into(), JsonValue::Bool(true)),
            ("referencesProvider".into(), JsonValue::Bool(true)),
            ("documentSymbolProvider".into(), JsonValue::Bool(true)),
            (
                "semanticTokensProvider".into(),
                JsonValue::Object(vec![
                    (
                        "legend".into(),
                        JsonValue::Object(vec![
                            (
                                "tokenTypes".into(),
                                JsonValue::Array(
                                    SEMANTIC_TOKEN_TYPES
                                        .iter()
                                        .map(|s| JsonValue::String((*s).to_owned()))
                                        .collect(),
                                ),
                            ),
                            (
                                "tokenModifiers".into(),
                                JsonValue::Array(
                                    SEMANTIC_TOKEN_MODIFIERS
                                        .iter()
                                        .map(|s| JsonValue::String((*s).to_owned()))
                                        .collect(),
                                ),
                            ),
                        ]),
                    ),
                    ("full".into(), JsonValue::Bool(true)),
                ]),
            ),
            ("documentFormattingProvider".into(), JsonValue::Bool(true)),
            (
                "completionProvider".into(),
                JsonValue::Object(vec![(
                    "triggerCharacters".into(),
                    JsonValue::Array(vec![
                        JsonValue::String(":".into()),
                        JsonValue::String(".".into()),
                    ]),
                )]),
            ),
            (
                "renameProvider".into(),
                JsonValue::Object(vec![("prepareProvider".into(), JsonValue::Bool(true))]),
            ),
            (
                "codeActionProvider".into(),
                JsonValue::Object(vec![(
                    "codeActionKinds".into(),
                    JsonValue::Array(vec![JsonValue::String("quickfix".into())]),
                )]),
            ),
            ("inlayHintProvider".into(), JsonValue::Bool(true)),
        ]),
    )])
}

fn apply_content_changes(initial: &str, changes: &[JsonValue]) -> Option<String> {
    let mut text = initial.to_owned();
    for change in changes {
        let new_text = change.get("text").and_then(JsonValue::as_str)?;
        if let Some(range) = change.get("range") {
            let start = range.get("start")?;
            let end = range.get("end")?;
            let sl = usize::try_from(start.get("line")?.as_u64()?).ok()?;
            let sc = usize::try_from(start.get("character")?.as_u64()?).ok()?;
            let el = usize::try_from(end.get("line")?.as_u64()?).ok()?;
            let ec = usize::try_from(end.get("character")?.as_u64()?).ok()?;
            let start_byte = lsp_pos_to_utf8_offset(&text, sl, sc);
            let end_byte = lsp_pos_to_utf8_offset(&text, el, ec).max(start_byte);
            text.replace_range(start_byte..end_byte, new_text);
        } else {
            text = new_text.to_owned();
        }
    }
    Some(text)
}

fn apply_content_changes_indexed(
    initial: &str,
    initial_index: &Utf16LineIndex,
    changes: &[JsonValue],
) -> Option<String> {
    if changes.len() != 1 {
        return apply_content_changes(initial, changes);
    }
    let change = &changes[0];
    let new_text = change.get("text").and_then(JsonValue::as_str)?;
    if let Some(range) = change.get("range") {
        let start = range.get("start")?;
        let end = range.get("end")?;
        let sl = usize::try_from(start.get("line")?.as_u64()?).ok()?;
        let sc = usize::try_from(start.get("character")?.as_u64()?).ok()?;
        let el = usize::try_from(end.get("line")?.as_u64()?).ok()?;
        let ec = usize::try_from(end.get("character")?.as_u64()?).ok()?;
        let start_byte = initial_index.lsp_pos_to_utf8_offset(sl, sc);
        let end_byte = initial_index.lsp_pos_to_utf8_offset(el, ec).max(start_byte);
        let mut text =
            String::with_capacity(initial.len() - (end_byte - start_byte) + new_text.len());
        text.push_str(&initial[..start_byte]);
        text.push_str(new_text);
        text.push_str(&initial[end_byte..]);
        Some(text)
    } else {
        Some(new_text.to_owned())
    }
}

// ============================================================================
// Semantic Tokens (`textDocument/semanticTokens/full`)
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct RawSemToken {
    start: usize,
    end: usize,
    kind: u32,
    mods: u32,
}

impl LspServer {
    fn handle_semantic_tokens_full(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some(uri) = params
            .and_then(|p| p.get("textDocument"))
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
        else {
            return JsonValue::Object(vec![("data".into(), JsonValue::Array(Vec::new()))]);
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Object(vec![("data".into(), JsonValue::Array(Vec::new()))]);
        };

        let data = doc.cached_semantic_tokens.get_or_init(|| {
            if doc.text.is_empty() {
                return Vec::new();
            }
            let target_src = doc.text.as_str();
            let raw_tokens = collect_semantic_tokens_cached(
                target_src,
                doc.tokens(),
                &doc.prefix.recovered,
                &doc.scope,
            );
            encode_semantic_tokens_utf16_indexed(target_src, &raw_tokens, &doc.line_index)
        });
        JsonValue::Object(vec![(
            "data".into(),
            JsonValue::Array(
                data.iter()
                    .map(|&n| JsonValue::Number(u32_to_decimal_string(n)))
                    .collect(),
            ),
        )])
    }
}

fn u32_to_decimal_string(mut n: u32) -> String {
    if n < 10 {
        let mut s = String::with_capacity(1);
        s.push((b'0' + n as u8) as char);
        return s;
    }
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    // SAFETY: `buf[i..]` contains only ASCII digits `b'0'..=b'9'`.
    String::from_utf8(buf[i..].to_vec()).unwrap_or_else(|_| n.to_string())
}

fn collect_semantic_tokens_cached(
    src: &str,
    lex_toks: &[LosslessToken],
    module: &Module,
    scope: &ScopeIndex,
) -> Vec<RawSemToken> {
    if src.is_empty() {
        return Vec::new();
    }
    let mut decl_kinds: Vec<(ByteRange, u32)> =
        Vec::with_capacity(module.decls.len() + scope.binders.len());
    collect_decl_ident_spans_cached(src, lex_toks, module, &mut decl_kinds);
    for b in &scope.binders {
        if b.kind == BinderKind::WhereBinding {
            let id_span = find_ident_span_in_tokens(lex_toks, b.span, &b.name)
                .unwrap_or_else(|| find_ident_span_in(src, b.span, &b.name));
            decl_kinds.push((id_span, TOK_VARIABLE));
        } else if b.kind != BinderKind::TypeParam && b.kind != BinderKind::RefinementVar {
            let kind = if b.kind == BinderKind::FunParam {
                TOK_PARAMETER
            } else {
                TOK_VARIABLE
            };
            decl_kinds.push((b.span, kind));
        }
    }
    decl_kinds.sort_by_key(|(sp, _)| (sp.start, sp.end));
    decl_kinds.dedup_by(|a, b| a.0 == b.0);
    let mut decl_cursor = 0usize;

    let sorted_refs = scope.sorted_ref_indices();
    let mut ref_cursor = 0usize;
    let mut active_refs: Vec<usize> = Vec::new();
    let mut out = Vec::with_capacity(lex_toks.len());
    for (idx, tok) in lex_toks.iter().enumerate() {
        let tok_start = tok.span.start;
        while ref_cursor < sorted_refs.len() {
            let r_idx = sorted_refs[ref_cursor];
            let r = &scope.refs[r_idx];
            if r.span.start <= tok_start {
                if r.span.end > tok_start {
                    active_refs.push(r_idx);
                }
                ref_cursor += 1;
            } else {
                break;
            }
        }
        active_refs.retain(|&r_idx| scope.refs[r_idx].span.end > tok_start);

        match &tok.kind {
            LosslessTokKind::Comment(_) => {
                out.push(RawSemToken {
                    start: tok.span.start,
                    end: tok.span.end,
                    kind: TOK_COMMENT,
                    mods: 0,
                });
            }
            LosslessTokKind::Number(_) => {
                out.push(RawSemToken {
                    start: tok.span.start,
                    end: tok.span.end,
                    kind: TOK_NUMBER,
                    mods: 0,
                });
            }
            LosslessTokKind::Quoted(_) | LosslessTokKind::Symbol(_) => {
                out.push(RawSemToken {
                    start: tok.span.start,
                    end: tok.span.end,
                    kind: TOK_STRING,
                    mods: 0,
                });
            }
            LosslessTokKind::Op(_) | LosslessTokKind::At => {
                out.push(RawSemToken {
                    start: tok.span.start,
                    end: tok.span.end,
                    kind: TOK_OPERATOR,
                    mods: 0,
                });
            }
            LosslessTokKind::Word(w) => {
                if w == "()" {
                    continue;
                }
                if idx > 0
                    && matches!(lex_toks[idx - 1].kind, LosslessTokKind::At)
                    && lex_toks[idx - 1].span.end == tok.span.start
                {
                    out.push(RawSemToken {
                        start: tok.span.start,
                        end: tok.span.end,
                        kind: TOK_MACRO,
                        mods: 0,
                    });
                    continue;
                }
                if CORE_KEYWORDS.contains(&w.as_str()) || DISALLOWED_KEYWORDS.contains(&w.as_str())
                {
                    out.push(RawSemToken {
                        start: tok.span.start,
                        end: tok.span.end,
                        kind: TOK_KEYWORD,
                        mods: 0,
                    });
                    continue;
                }
                while decl_cursor < decl_kinds.len()
                    && (decl_kinds[decl_cursor].0.start < tok.span.start
                        || (decl_kinds[decl_cursor].0.start == tok.span.start
                            && decl_kinds[decl_cursor].0.end < tok.span.end))
                {
                    decl_cursor += 1;
                }
                if let Some(&(sp, decl_ty)) = decl_kinds.get(decl_cursor)
                    && sp == tok.span
                {
                    out.push(RawSemToken {
                        start: tok.span.start,
                        end: tok.span.end,
                        kind: decl_ty,
                        mods: MOD_DECLARATION,
                    });
                    continue;
                }
                let next_is_cc = lex_toks
                    .get(idx + 1)
                    .is_some_and(|t| matches!(&t.kind, LosslessTokKind::Op(o) if o == "::"));
                let prev_is_dot = idx > 0 && matches!(lex_toks[idx - 1].kind, LosslessTokKind::Dot);
                let next_is_dot = lex_toks
                    .get(idx + 1)
                    .is_some_and(|t| matches!(t.kind, LosslessTokKind::Dot));

                let best_ref = active_refs
                    .iter()
                    .copied()
                    .min_by_key(|&r_idx| {
                        let r = &scope.refs[r_idx];
                        (r.span.end.saturating_sub(r.span.start), r_idx)
                    })
                    .map(|r_idx| &scope.refs[r_idx]);

                let tok_type = if next_is_cc {
                    if is_type_sig_colon_at(lex_toks, idx) {
                        TOK_FUNCTION
                    } else {
                        TOK_NAMESPACE
                    }
                } else if let Some(r) = best_ref {
                    classify_ref_token(r, w, prev_is_dot, next_is_dot, scope)
                } else if prev_is_dot {
                    if w.starts_with(|c: char| c.is_ascii_uppercase()) {
                        TOK_TYPE
                    } else {
                        TOK_PROPERTY
                    }
                } else if w.starts_with(|c: char| c.is_ascii_uppercase()) {
                    TOK_TYPE
                } else {
                    TOK_VARIABLE
                };
                out.push(RawSemToken {
                    start: tok.span.start,
                    end: tok.span.end,
                    kind: tok_type,
                    mods: 0,
                });
            }
            _ => {}
        }
    }
    out
}

fn is_type_sig_colon_at(toks: &[LosslessToken], word_idx: usize) -> bool {
    let after_inline_annotation = word_idx >= 2
        && matches!(toks[word_idx - 2].kind, LosslessTokKind::At)
        && matches!(toks[word_idx - 1].kind, LosslessTokKind::Word(_));
    let at_line_start = word_idx == 0
        || matches!(
            toks[word_idx - 1].kind,
            LosslessTokKind::Newline | LosslessTokKind::LBrace | LosslessTokKind::Semi
        )
        || matches!(&toks[word_idx - 1].kind, LosslessTokKind::Word(w) if w == "pub" || w == "lazy")
        || matches!(toks[word_idx - 1].kind, LosslessTokKind::RParen)
        || after_inline_annotation;
    let tight_left =
        word_idx + 1 < toks.len() && toks[word_idx].span.end == toks[word_idx + 1].span.start;
    at_line_start && !tight_left
}

fn classify_ref_token(
    r: &crate::scope::ScopeRef,
    word: &str,
    prev_is_dot: bool,
    next_is_dot: bool,
    scope: &ScopeIndex,
) -> u32 {
    if next_is_dot && word.starts_with(|c: char| c.is_ascii_uppercase()) {
        return match r.namespace {
            Namespace::EffectOp => TOK_MACRO,
            _ => TOK_NAMESPACE,
        };
    }
    if prev_is_dot && r.namespace == Namespace::Field {
        return TOK_PROPERTY;
    }
    match &r.target {
        ScopeTarget::Local(id) => match scope.binder(*id).map(|b| b.kind) {
            Some(BinderKind::FunParam) => TOK_PARAMETER,
            Some(BinderKind::RefinementVar) if scope.is_dep_effect_arg(r.span) => TOK_PARAMETER,
            Some(BinderKind::TypeParam) => TOK_TYPE_PARAM,
            _ => TOK_VARIABLE,
        },
        _ => match r.namespace {
            Namespace::Constructor => TOK_ENUM_MEMBER,
            Namespace::Type | Namespace::Class => TOK_TYPE,
            Namespace::Field => TOK_PROPERTY,
            Namespace::Effect | Namespace::EffectOp => TOK_MACRO,
            Namespace::Module => TOK_NAMESPACE,
            Namespace::Value => TOK_FUNCTION,
        },
    }
}

fn collect_decl_ident_spans_cached(
    src: &str,
    lex_toks: &[LosslessToken],
    module: &Module,
    out: &mut Vec<(ByteRange, u32)>,
) {
    let find_ident = |container: ByteRange, ident: &str| {
        find_ident_span_in_tokens(lex_toks, container, ident)
            .unwrap_or_else(|| find_ident_span_in(src, container, ident))
    };
    for decl in &module.decls {
        match &decl.node {
            Decl::Import { .. } => {
                let start_idx = lex_toks.partition_point(|t| t.span.start < decl.span.start);
                let mut skip = PrefixSkipState::default();
                for tok in &lex_toks[start_idx..] {
                    if tok.span.start >= decl.span.end {
                        break;
                    }
                    if skip.step(&tok.kind) {
                        continue;
                    }
                    if let LosslessTokKind::Word(w) = &tok.kind
                        && w != "import"
                        && w != "pub"
                        && w != "package"
                        && w != "super"
                        && w != "self"
                    {
                        out.push((tok.span, TOK_NAMESPACE));
                    }
                }
            }
            Decl::Data { name, ctors, .. } => {
                out.push((find_ident(decl.span, name), TOK_TYPE));
                for ctor in ctors {
                    out.push((find_ident(ctor.span, &ctor.node.name), TOK_ENUM_MEMBER));
                    if let CtorKind::Record(fields) = &ctor.node.kind {
                        for f in fields {
                            out.push((find_ident(f.span, &f.node.name), TOK_PROPERTY));
                        }
                    }
                }
            }
            Decl::TypeAlias { name, .. } => {
                out.push((find_ident(decl.span, name), TOK_TYPE));
            }
            Decl::Class {
                name,
                methods,
                defaults,
                ..
            } => {
                out.push((find_ident(decl.span, name), TOK_TYPE));
                for m in methods {
                    out.push((find_ident(m.span, &m.node.name), TOK_FUNCTION));
                }
                for d in defaults {
                    out.push((find_ident(d.span, &d.node.name), TOK_FUNCTION));
                }
            }
            Decl::Effect { name, ops, .. } => {
                out.push((find_ident(decl.span, name), TOK_MACRO));
                for op in ops {
                    out.push((find_ident(op.span, &op.node.name), TOK_MACRO));
                }
            }
            Decl::Instance { methods, .. } => {
                for m in methods {
                    out.push((find_ident(m.span, &m.node.name), TOK_FUNCTION));
                }
            }
            Decl::TypeSig { name, .. } => {
                out.push((find_ident(decl.span, name), TOK_FUNCTION));
            }
            Decl::FunEq(eq) => {
                out.push((find_ident(decl.span, &eq.name), TOK_FUNCTION));
                for wc in &eq.where_clauses {
                    for item in &wc.node {
                        match &item.node {
                            WhereItem::Sig { name, .. } => {
                                out.push((find_ident(item.span, name), TOK_FUNCTION));
                            }
                            WhereItem::Eq(weq) => {
                                let kind = if weq.params.is_empty() {
                                    TOK_VARIABLE
                                } else {
                                    TOK_FUNCTION
                                };
                                out.push((find_ident(item.span, &weq.name), kind));
                            }
                        }
                    }
                }
            }
            Decl::Default { .. } => {}
        }
    }
}

fn encode_semantic_tokens_utf16_indexed(
    src: &str,
    tokens: &[RawSemToken],
    line_index: &Utf16LineIndex,
) -> Vec<u32> {
    let mut per_line: Vec<(usize, usize, usize, u32, u32)> = Vec::with_capacity(tokens.len());
    let mut is_sorted = true;
    let mut last_pos = (0usize, 0usize);
    for tok in tokens {
        let s = tok.start.min(src.len());
        let e = tok.end.clamp(s, src.len());
        if s >= e {
            continue;
        }
        let slice = &src[s..e];
        if !slice.contains('\n') {
            let trimmed = slice.trim_end_matches('\r');
            let u16_len = if trimmed.is_ascii() {
                trimmed.len()
            } else {
                trimmed.chars().map(char::len_utf16).sum()
            };
            if u16_len > 0 {
                let (line, col) = line_index.utf8_to_lsp_pos(src, s);
                if (line, col) < last_pos {
                    is_sorted = false;
                }
                last_pos = (line, col);
                per_line.push((line, col, u16_len, tok.kind, tok.mods));
            }
        } else {
            let mut cursor = s;
            for part in slice.split_inclusive('\n') {
                let trimmed = part.trim_end_matches(['\r', '\n']);
                let u16_len = if trimmed.is_ascii() {
                    trimmed.len()
                } else {
                    trimmed.chars().map(char::len_utf16).sum()
                };
                if u16_len > 0 {
                    let (line, col) = line_index.utf8_to_lsp_pos(src, cursor);
                    if (line, col) < last_pos {
                        is_sorted = false;
                    }
                    last_pos = (line, col);
                    per_line.push((line, col, u16_len, tok.kind, tok.mods));
                }
                cursor += part.len();
            }
        }
    }
    if !is_sorted {
        per_line.sort_by_key(|t| (t.0, t.1));
    }

    let mut data = Vec::with_capacity(per_line.len() * 5);
    let mut prev_line = 0usize;
    let mut prev_col = 0usize;
    for (line, col, len, kind, mods) in per_line {
        let delta_line = line - prev_line;
        let delta_start = if delta_line == 0 { col - prev_col } else { col };
        data.push(u32::try_from(delta_line).unwrap_or(0));
        data.push(u32::try_from(delta_start).unwrap_or(0));
        data.push(u32::try_from(len).unwrap_or(0));
        data.push(kind);
        data.push(mods);
        prev_line = line;
        prev_col = col;
    }
    data
}

// ============================================================================
// Hierarchical Document Symbols (`textDocument/documentSymbol`)
// ============================================================================

impl LspServer {
    fn handle_document_symbol(&self, params: Option<&JsonValue>) -> JsonValue {
        let uri = params
            .and_then(|p| p.get("textDocument"))
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        self.docs
            .get(uri)
            .map_or_else(|| JsonValue::Array(Vec::new()), document_symbols_json)
    }
}

fn document_symbols_json(doc: &DocumentState) -> JsonValue {
    let text = &doc.text;
    let decls = &doc.prefix.recovered.decls;
    let mut sig_by_fn: BTreeMap<&str, (&TypeExpr, ByteRange, &[Annotation])> = BTreeMap::new();
    let mut fn_has_eq: BTreeSet<&str> = BTreeSet::new();
    for d in decls {
        match &d.node {
            Decl::TypeSig {
                annotations,
                name,
                ty,
                ..
            } => {
                sig_by_fn.entry(name.as_str()).or_insert((
                    &ty.node,
                    d.span,
                    annotations.as_slice(),
                ));
            }
            Decl::FunEq(eq) => {
                fn_has_eq.insert(eq.name.as_str());
            }
            _ => {}
        }
    }

    let mut items = Vec::new();
    let mut emitted_fns: BTreeSet<String> = BTreeSet::new();
    let mut idx = 0usize;
    while idx < decls.len() {
        let decl = &decls[idx];
        match &decl.node {
            Decl::Import {
                annotations,
                target,
                empty,
                ..
            } => {
                let name = match target {
                    ImportTarget::ModulePath(segs) => segs.join("::"),
                    ImportTarget::RelativePath(p) => p.clone(),
                };
                let sel = find_import_target_span(text, decl.span);
                items.push(make_doc_symbol(
                    text,
                    &name,
                    empty.then(|| "()".to_owned()),
                    2, // Module
                    decl.span,
                    sel,
                    Vec::new(),
                    annotations,
                ));
                idx += 1;
            }
            Decl::Data {
                annotations,
                name,
                ctors,
                ..
            } => {
                let is_single_record =
                    ctors.len() == 1 && matches!(ctors[0].node.kind, CtorKind::Record(_));
                let kind = if is_single_record { 23 } else { 10 }; // Struct vs Enum
                let mut children = Vec::new();
                if is_single_record {
                    if let CtorKind::Record(fields) = &ctors[0].node.kind {
                        for f in fields {
                            let fsel = find_ident_span_in(text, f.span, &f.node.name);
                            children.push(make_doc_symbol(
                                text,
                                &f.node.name,
                                Some(render_type_expr(&f.node.ty.node)),
                                8, // Field
                                f.span,
                                fsel,
                                Vec::new(),
                                &[],
                            ));
                        }
                    }
                } else {
                    for c in ctors {
                        let csel = find_ident_span_in(text, c.span, &c.node.name);
                        let c_children = match &c.node.kind {
                            CtorKind::Record(fields) => fields
                                .iter()
                                .map(|f| {
                                    let fsel = find_ident_span_in(text, f.span, &f.node.name);
                                    make_doc_symbol(
                                        text,
                                        &f.node.name,
                                        Some(render_type_expr(&f.node.ty.node)),
                                        8, // Field
                                        f.span,
                                        fsel,
                                        Vec::new(),
                                        &[],
                                    )
                                })
                                .collect(),
                            _ => Vec::new(),
                        };
                        children.push(make_doc_symbol(
                            text,
                            &c.node.name,
                            None,
                            22, // EnumMember
                            c.span,
                            csel,
                            c_children,
                            &[],
                        ));
                    }
                }
                let sel = find_ident_span_in(text, decl.span, name);
                items.push(make_doc_symbol(
                    text,
                    name,
                    None,
                    kind,
                    decl.span,
                    sel,
                    children,
                    annotations,
                ));
                idx += 1;
            }
            Decl::TypeAlias {
                annotations,
                name,
                ty,
                ..
            } => {
                let sel = find_ident_span_in(text, decl.span, name);
                items.push(make_doc_symbol(
                    text,
                    name,
                    Some(render_type_expr(&ty.node)),
                    5, // Class
                    decl.span,
                    sel,
                    Vec::new(),
                    annotations,
                ));
                idx += 1;
            }
            Decl::Class {
                annotations,
                name,
                methods,
                defaults,
                ..
            } => {
                let mut children = Vec::new();
                for m in methods {
                    let msel = find_ident_span_in(text, m.span, &m.node.name);
                    children.push(make_doc_symbol(
                        text,
                        &m.node.name,
                        Some(render_type_expr(&m.node.ty.node)),
                        6, // Method
                        m.span,
                        msel,
                        Vec::new(),
                        &[],
                    ));
                }
                for d in defaults {
                    if methods.iter().all(|m| m.node.name != d.node.name) {
                        let dsel = find_ident_span_in(text, d.span, &d.node.name);
                        children.push(make_doc_symbol(
                            text,
                            &d.node.name,
                            None,
                            6,
                            d.span,
                            dsel,
                            Vec::new(),
                            &[],
                        ));
                    }
                }
                let sel = find_ident_span_in(text, decl.span, name);
                items.push(make_doc_symbol(
                    text,
                    name,
                    None,
                    11, // Interface
                    decl.span,
                    sel,
                    children,
                    annotations,
                ));
                idx += 1;
            }
            Decl::Effect {
                annotations,
                name,
                ops,
                ..
            } => {
                let children = ops
                    .iter()
                    .map(|op| {
                        let osel = find_ident_span_in(text, op.span, &op.node.name);
                        make_doc_symbol(
                            text,
                            &op.node.name,
                            Some(render_type_expr(&op.node.ty.node)),
                            6, // Method
                            op.span,
                            osel,
                            Vec::new(),
                            &[],
                        )
                    })
                    .collect();
                let sel = find_ident_span_in(text, decl.span, name);
                items.push(make_doc_symbol(
                    text,
                    name,
                    None,
                    11, // Interface
                    decl.span,
                    sel,
                    children,
                    annotations,
                ));
                idx += 1;
            }
            Decl::Instance {
                annotations,
                class_name,
                args,
                methods,
                ..
            } => {
                let arg_str: Vec<String> = args.iter().map(|a| render_type_expr(&a.node)).collect();
                let label = if arg_str.is_empty() {
                    format!("instance {class_name}")
                } else {
                    format!("instance {class_name} {}", arg_str.join(" "))
                };
                let children = methods
                    .iter()
                    .map(|m| {
                        let msel = find_ident_span_in(text, m.span, &m.node.name);
                        make_doc_symbol(text, &m.node.name, None, 6, m.span, msel, Vec::new(), &[])
                    })
                    .collect();
                let sel = find_ident_span_in(text, decl.span, class_name);
                items.push(make_doc_symbol(
                    text,
                    &label,
                    None,
                    5, // Class
                    decl.span,
                    sel,
                    children,
                    annotations,
                ));
                idx += 1;
            }
            Decl::TypeSig {
                annotations,
                name,
                ty,
                ..
            } => {
                if !fn_has_eq.contains(name.as_str()) {
                    let sel = find_ident_span_in(text, decl.span, name);
                    items.push(make_doc_symbol(
                        text,
                        name,
                        Some(render_type_expr(&ty.node)),
                        12, // Function
                        decl.span,
                        sel,
                        Vec::new(),
                        annotations,
                    ));
                }
                idx += 1;
            }
            Decl::FunEq(first_eq) => {
                let fn_name = first_eq.name.clone();
                if !emitted_fns.insert(fn_name.clone()) {
                    idx += 1;
                    continue;
                }
                let mut start_byte = decl.span.start;
                let mut end_byte = decl.span.end;
                let mut sel_span = find_ident_span_in(text, decl.span, &fn_name);
                let mut detail = None;
                let mut combined_anns = Vec::new();

                if let Some((sig_ty, sig_span, sig_anns)) = sig_by_fn.get(fn_name.as_str()) {
                    start_byte = start_byte.min(sig_span.start);
                    end_byte = end_byte.max(sig_span.end);
                    sel_span = find_ident_span_in(text, *sig_span, &fn_name);
                    detail = Some(render_type_expr(sig_ty));
                    combined_anns.extend_from_slice(sig_anns);
                } else if doc.has_fresh_snapshot()
                    && let Some(art) = &doc.last_checked_artifacts
                    && let Some(sc) = art.top_level_schemes.get(&fn_name)
                {
                    detail = Some(format_scheme_for_hover(sc));
                }

                let mut where_children = Vec::new();
                for d in decls {
                    if let Decl::FunEq(eq) = &d.node
                        && eq.name == fn_name
                    {
                        start_byte = start_byte.min(d.span.start);
                        end_byte = end_byte.max(d.span.end);
                        combined_anns.extend_from_slice(&eq.annotations);
                        collect_where_symbols(text, eq, &mut where_children);
                    }
                }

                items.push(make_doc_symbol(
                    text,
                    &fn_name,
                    detail,
                    12, // Function
                    ByteRange::new(start_byte, end_byte),
                    sel_span,
                    where_children,
                    &combined_anns,
                ));
                idx += 1;
            }
            Decl::Default { .. } => {
                idx += 1;
            }
        }
    }
    JsonValue::Array(items)
}

fn collect_where_symbols(text: &str, eq: &FunEq, out: &mut Vec<JsonValue>) {
    let mut where_sigs: BTreeMap<&str, (&TypeExpr, ByteRange)> = BTreeMap::new();
    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    for wc in &eq.where_clauses {
        for item in &wc.node {
            if let WhereItem::Sig { name, ty, .. } = &item.node {
                where_sigs
                    .entry(name.as_str())
                    .or_insert((&ty.node, item.span));
            }
        }
    }
    for wc in &eq.where_clauses {
        for item in &wc.node {
            if let WhereItem::Eq(weq) = &item.node {
                if !seen_names.insert(weq.name.clone()) {
                    continue;
                }
                let kind = if weq.params.is_empty() { 13 } else { 12 }; // Variable vs Function
                let (detail, full_start, sel_span) =
                    if let Some((ty, sig_span)) = where_sigs.get(weq.name.as_str()) {
                        (
                            Some(render_type_expr(ty)),
                            sig_span.start.min(item.span.start),
                            find_ident_span_in(text, *sig_span, &weq.name),
                        )
                    } else {
                        (
                            None,
                            item.span.start,
                            find_ident_span_in(text, item.span, &weq.name),
                        )
                    };
                out.push(make_doc_symbol(
                    text,
                    &weq.name,
                    detail,
                    kind,
                    ByteRange::new(full_start, item.span.end),
                    sel_span,
                    Vec::new(),
                    &[],
                ));
            }
        }
    }
}

pub(crate) fn annotation_value_to_json(val: &AnnotationValue) -> JsonValue {
    match val {
        AnnotationValue::Unit => JsonValue::Null,
        AnnotationValue::Bool(b) => JsonValue::Bool(*b),
        AnnotationValue::String(s) => JsonValue::String(s.clone()),
        AnnotationValue::Int(i) => {
            let s = i.to_string();
            if s.parse::<u64>().is_ok() {
                JsonValue::Number(s)
            } else {
                JsonValue::Object(vec![("$int".into(), JsonValue::String(s))])
            }
        }
        AnnotationValue::Rat(r) => {
            JsonValue::Object(vec![("$rat".into(), JsonValue::String(r.to_string()))])
        }
        AnnotationValue::Char(c) => {
            JsonValue::Object(vec![("$char".into(), JsonValue::String(c.to_string()))])
        }
        AnnotationValue::Symbol(s) => {
            JsonValue::Object(vec![("$symbol".into(), JsonValue::String(s.clone()))])
        }
        AnnotationValue::Ident(s) => {
            JsonValue::Object(vec![("$ident".into(), JsonValue::String(s.clone()))])
        }
        AnnotationValue::List(xs) => {
            JsonValue::Array(xs.iter().map(annotation_value_to_json).collect())
        }
        AnnotationValue::Tuple(xs) => JsonValue::Object(vec![(
            "$tuple".into(),
            JsonValue::Array(xs.iter().map(annotation_value_to_json).collect()),
        )]),
    }
}

pub(crate) fn annotation_to_json(name: &str, args: &[AnnotationArg]) -> JsonValue {
    JsonValue::Object(vec![
        ("name".into(), JsonValue::String(name.to_owned())),
        (
            "args".into(),
            JsonValue::Array(
                args.iter()
                    .map(|a| {
                        JsonValue::Object(vec![
                            (
                                "key".into(),
                                a.key
                                    .as_ref()
                                    .map_or(JsonValue::Null, |k| JsonValue::String(k.clone())),
                            ),
                            ("key_quoted".into(), JsonValue::Bool(a.key_quoted)),
                            ("value".into(), annotation_value_to_json(&a.value)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

#[allow(clippy::too_many_arguments)]
fn make_doc_symbol(
    text: &str,
    name: &str,
    detail: Option<String>,
    kind: u64,
    range: ByteRange,
    selection_range: ByteRange,
    children: Vec<JsonValue>,
    annotations: &[Annotation],
) -> JsonValue {
    let clamped_sel = ByteRange::new(
        selection_range.start.clamp(range.start, range.end),
        selection_range.end.clamp(range.start, range.end),
    );
    let mut fields = vec![
        ("name".into(), JsonValue::String(name.to_owned())),
        ("kind".into(), JsonValue::Number(kind.to_string())),
        (
            "range".into(),
            byte_range_to_lsp_range(text, range.start, range.end),
        ),
        (
            "selectionRange".into(),
            byte_range_to_lsp_range(text, clamped_sel.start, clamped_sel.end),
        ),
        (
            "annotations".into(),
            JsonValue::Array(
                annotations
                    .iter()
                    .map(|a| annotation_to_json(&a.name, &a.args))
                    .collect(),
            ),
        ),
    ];
    if let Some(d) = detail {
        fields.push(("detail".into(), JsonValue::String(d)));
    }
    if !children.is_empty() {
        fields.push(("children".into(), JsonValue::Array(children)));
    }
    JsonValue::Object(fields)
}

fn find_import_target_span(source: &str, span: ByteRange) -> ByteRange {
    let toks = crate::cst::tokens_in(source, span);
    let mut skip = PrefixSkipState::default();
    let mut first_start = None;
    let mut last_end = None;
    for tok in toks {
        if skip.step(&tok.kind) {
            continue;
        }
        match &tok.kind {
            LosslessTokKind::Word(w) if w == "pub" || w == "import" => {}
            LosslessTokKind::LParen | LosslessTokKind::RParen => {}
            LosslessTokKind::Word(_) | LosslessTokKind::Quoted(_) => {
                if first_start.is_none() {
                    first_start = Some(span.start + tok.span.start);
                }
                last_end = Some(span.start + tok.span.end);
            }
            _ => {}
        }
    }
    match (first_start, last_end) {
        (Some(s), Some(e)) => ByteRange::new(s, e),
        _ => span,
    }
}

// ============================================================================
// Formatting (`textDocument/formatting`)
// ============================================================================

impl LspServer {
    fn handle_formatting(&self, params: Option<&JsonValue>) -> JsonValue {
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

        let Ok(formatted) = format_source(uri, &doc.text) else {
            return JsonValue::Array(Vec::new());
        };
        if formatted == doc.text {
            return JsonValue::Array(Vec::new());
        }

        JsonValue::Array(vec![JsonValue::Object(vec![
            (
                "range".into(),
                byte_range_to_lsp_range(&doc.text, 0, doc.text.len()),
            ),
            ("newText".into(), JsonValue::String(formatted)),
        ])])
    }
}

// ============================================================================
// Completion (`textDocument/completion`)
// ============================================================================

impl LspServer {
    fn handle_completion(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some((uri, line, ch)) = extract_text_doc_pos(params) else {
            return JsonValue::Object(vec![
                ("isIncomplete".into(), JsonValue::Bool(false)),
                ("items".into(), JsonValue::Array(Vec::new())),
            ]);
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Object(vec![
                ("isIncomplete".into(), JsonValue::Bool(false)),
                ("items".into(), JsonValue::Array(Vec::new())),
            ]);
        };

        let cursor_byte = doc.line_index.lsp_pos_to_utf8_offset(line, ch);
        let ws = self.workspace_for_doc(doc);
        let items = compute_completions(doc, ws, cursor_byte);
        JsonValue::Object(vec![
            ("isIncomplete".into(), JsonValue::Bool(false)),
            ("items".into(), JsonValue::Array(items)),
        ])
    }
}

fn compute_completions(
    doc: &DocumentState,
    ws: Option<&WorkspaceSnapshot>,
    cursor_byte: usize,
) -> Vec<JsonValue> {
    let clamped = floor_char_boundary(&doc.text, cursor_byte);
    let line_start = doc.text[..clamped].rfind('\n').map_or(0, |i| i + 1);
    let line_prefix = &doc.text[line_start..clamped];

    let mut items = Vec::new();
    let mut seen: BTreeSet<(String, u64)> = BTreeSet::new();
    let mut push_item = |label: String, kind: u64, detail: Option<String>| {
        if label.is_empty() || !seen.insert((label.clone(), kind)) {
            return;
        }
        let mut fields = vec![
            ("label".into(), JsonValue::String(label)),
            ("kind".into(), JsonValue::Number(kind.to_string())),
        ];
        if let Some(d) = detail {
            fields.push(("detail".into(), JsonValue::String(d)));
        }
        items.push(JsonValue::Object(fields));
    };

    // 1. `import ...` context
    let trimmed_line = line_prefix.trim_start();
    if let Some(after_import) = trimmed_line.strip_prefix("import")
        && (after_import.is_empty() || after_import.starts_with(char::is_whitespace))
    {
        let mod_prefix = after_import.trim_start();
        if let Some(partial) = mod_prefix.strip_prefix("std::") {
            for std_mod in all_module_names() {
                let colon_name = std_mod.replace('.', "::");
                if colon_name.starts_with(partial) {
                    push_item(colon_name, 9, Some(format!("std::{std_mod}")));
                }
            }
            return items;
        }
        if let Some(partial) = mod_prefix.strip_prefix("package::") {
            if let Some(snap) = ws {
                for mod_id in snap.parsed.keys() {
                    if mod_id.package == PackageOrigin::Current && !mod_id.segments.is_empty() {
                        let seg_path = mod_id.segments.join("::");
                        if seg_path.starts_with(partial) {
                            push_item(seg_path, 9, Some(mod_id.to_string()));
                        }
                    }
                }
            }
            return items;
        }
        if "std::".starts_with(mod_prefix) {
            push_item("std::".to_owned(), 9, Some("Standard library".to_owned()));
        }
        if "package::".starts_with(mod_prefix) {
            push_item(
                "package::".to_owned(),
                9,
                Some("Current package".to_owned()),
            );
        }
        return items;
    }

    // 2. Qualified `Mod::partial` completion
    if let Some((mod_qual, partial)) = split_qualified_completion_prefix(line_prefix) {
        let segs: Vec<String> = mod_qual.split("::").map(str::to_owned).collect();
        add_std_module_completions(doc, &segs, partial, &mut push_item);
        for imp in &doc.scope.imports {
            if imp.is_empty {
                continue;
            }
            let mod_matches = imp.display_name().eq_ignore_ascii_case(mod_qual)
                || matches!(&imp.target, ImportTarget::ModulePath(s) if s.join("::") == mod_qual || s.last().is_some_and(|l| l.eq_ignore_ascii_case(mod_qual)));
            if mod_matches && let Some(ref target_id) = imp.resolved_module {
                if target_id.package == PackageOrigin::Std {
                    add_std_module_completions(doc, &target_id.segments, partial, &mut push_item);
                } else if let Some(snap) = ws
                    && let Some(exp) = snap.exports.get(target_id)
                {
                    add_exported_completions(exp, partial, &mut push_item);
                }
            }
        }
        return items;
    }

    // 3. Dot completion: `Effect.partial` or `expr.field_partial`
    if let Some((lhs_word, partial)) = split_dot_completion_prefix(line_prefix) {
        if lhs_word.starts_with(|c: char| c.is_ascii_uppercase()) {
            let before_dot = &line_prefix[..line_prefix.len() - partial.len() - 1];
            let module = before_dot
                .rsplit(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':')))
                .next()
                .unwrap_or(lhs_word);
            let module = normalize_module_name(module.strip_prefix("std::").unwrap_or(module));
            let mut effect_ops = BTreeSet::new();
            for spec in BUILTIN_HOST_OPS.iter().chain(BUILTIN_TEST_OPS.iter()) {
                if spec.effect == lhs_word && spec.op.starts_with(partial) {
                    effect_ops.insert(spec.op);
                    push_item(spec.op.to_owned(), 2, Some(format_builtin_op_sig(spec)));
                }
            }
            if !names_user_import(doc, module) {
                // `File.readText` is an operation and a function: offer the name once.
                add_std_value_completions(doc, module, partial, &mut |label, kind, detail| {
                    if !effect_ops.contains(label.as_str()) {
                        push_item(label, kind, detail);
                    }
                });
            }
            for decl in &doc.prefix.recovered.decls {
                if let Decl::Effect { name, ops, .. } = &decl.node
                    && name == lhs_word
                {
                    for op in ops {
                        if op.node.name.starts_with(partial) {
                            push_item(
                                op.node.name.clone(),
                                2,
                                Some(render_type_expr(&op.node.ty.node)),
                            );
                        }
                    }
                }
            }
        } else {
            for tl in &doc.scope.top_levels {
                if tl.kind == TopLevelKind::Field && tl.name.starts_with(partial) {
                    push_item(tl.name.clone(), 5, None);
                }
            }
            if let Some(snap) = ws {
                for imp in &doc.scope.imports {
                    if imp.is_empty {
                        continue;
                    }
                    if let Some(ref tid) = imp.resolved_module
                        && let Some(exp) = snap.exports.get(tid)
                    {
                        for f in &exp.fields {
                            if f.starts_with(partial) {
                                push_item(f.clone(), 5, None);
                            }
                        }
                    }
                }
            }
        }
        return items;
    }

    // 4. General completion over the declarations without a syntax error (Emet ADR 0075)
    let partial = trailing_ident_prefix(line_prefix);
    let (active_module, active_scope) = (&doc.prefix.recovered, &doc.scope);

    // Local binders & `where` bindings whose function/scope covers cursor
    for decl in &active_module.decls {
        if let Decl::FunEq(eq) = &decl.node
            && decl.span.start <= clamped
            && clamped <= decl.span.end.saturating_add(line_prefix.len())
        {
            for p in &eq.params {
                collect_pattern_var_names(&p.node, &mut |v| {
                    if v.starts_with(partial) {
                        push_item(v.to_owned(), 6, Some("parameter".to_owned()));
                    }
                });
            }
            for wc in &eq.where_clauses {
                for item in &wc.node {
                    if let WhereItem::Eq(weq) = &item.node
                        && weq.name.starts_with(partial)
                    {
                        let kind = if weq.params.is_empty() { 6 } else { 3 };
                        push_item(weq.name.clone(), kind, Some("where".to_owned()));
                    }
                }
            }
        }
    }
    for b in &active_scope.binders {
        if b.span.start <= clamped && b.name.starts_with(partial) {
            let kind = match b.kind {
                BinderKind::WhereBinding
                | BinderKind::FunParam
                | BinderKind::CasePattern
                | BinderKind::HandleReturnPattern
                | BinderKind::HandleOpPattern
                | BinderKind::LambdaParam => 6,
                _ => continue,
            };
            push_item(b.name.clone(), kind, None);
        }
    }

    // Current file declarations
    for tl in &active_scope.top_levels {
        if !tl.name.starts_with(partial) {
            continue;
        }
        let kind = match tl.kind {
            TopLevelKind::Function | TopLevelKind::ClassMethod => 3,
            TopLevelKind::Data | TopLevelKind::TypeAlias => 7,
            TopLevelKind::Constructor => 20,
            TopLevelKind::Field => 5,
            TopLevelKind::Class => 8,
            TopLevelKind::Effect => 23,
            TopLevelKind::EffectOp => 2,
        };
        let detail = doc
            .last_checked_artifacts
            .as_ref()
            .filter(|_| doc.has_fresh_snapshot())
            .and_then(|a| a.top_level_schemes.get(&tl.name))
            .map(format_scheme_for_hover);
        push_item(tl.name.clone(), kind, detail);
    }

    // Imported modules (unqualified exports + module alias names)
    for imp in &doc.scope.imports {
        if imp.is_empty {
            continue;
        }
        let alias = imp.display_name();
        if alias.starts_with(partial) {
            push_item(alias, 9, Some("module".to_owned()));
        }
        if let Some(ref tid) = imp.resolved_module {
            if tid.package == PackageOrigin::Std
                && let Some(std_exp) = ExportedModuleSymbols::from_std_module(&tid.segments)
            {
                add_exported_completions(&std_exp, partial, &mut push_item);
            } else if let Some(snap) = ws
                && let Some(exp) = snap.exports.get(tid)
            {
                add_exported_completions(exp, partial, &mut push_item);
            }
        }
    }

    // Prelude, std:: module names, built-in types/ctors/classes/effects, and keywords
    for sig in prelude_exports() {
        if sig.name.starts_with(partial) {
            push_item(sig.name.to_owned(), 3, Some(sig.signature.to_owned()));
        }
    }
    for std_mod in all_module_names() {
        let full = format!("std::{}", std_mod.replace('.', "::"));
        if full.starts_with(partial) {
            push_item(full, 9, Some("std module".to_owned()));
        }
    }
    for t in [
        "Int", "Nat", "Rat", "Float", "Double", "Bool", "Unit", "Char", "String", "Symbol", "List",
        "Maybe", "Ordering", "Either",
    ] {
        if t.starts_with(partial) {
            push_item(t.to_owned(), 7, None);
        }
    }
    for c in [
        "True", "False", "Nothing", "Just", "Left", "Right", "LT", "EQ", "GT",
    ] {
        if c.starts_with(partial) {
            push_item(c.to_owned(), 20, None);
        }
    }
    for eff in [
        "File", "Dir", "Path", "Env", "Exit", "Timeout", "Process", "Time", "Net", "Console",
        "Clock",
    ] {
        if eff.starts_with(partial) {
            push_item(eff.to_owned(), 23, Some("effect".to_owned()));
        }
    }
    for kw in CORE_KEYWORDS {
        if kw.starts_with(partial) {
            push_item((*kw).to_owned(), 14, Some("keyword".to_owned()));
        }
    }

    items
}

/// Whether a module that is not of the standard library is imported under the name `qualifier`.
fn names_user_import(doc: &DocumentState, qualifier: &str) -> bool {
    doc.scope.imports.iter().any(|imp| {
        !imp.is_empty
            && imp.display_name().eq_ignore_ascii_case(qualifier)
            && imp
                .resolved_module
                .as_ref()
                .is_none_or(|m| m.package != PackageOrigin::Std)
    })
}

/// Offers the public names of the standard module `segs`, which may start with `std`.
fn add_std_module_completions(
    doc: &DocumentState,
    segs: &[String],
    partial: &str,
    push_item: &mut impl FnMut(String, u64, Option<String>),
) {
    let Some(mut exports) = ExportedModuleSymbols::from_std_module(segs) else {
        return;
    };
    let joined = segs
        .strip_prefix(&["std".to_owned()])
        .unwrap_or(segs)
        .join(".");
    add_std_value_completions(doc, normalize_module_name(&joined), partial, push_item);
    exports.values.clear();
    exports.constructors.clear();
    add_exported_completions(&exports, partial, push_item);
}

/// Offers, with their types, the functions of the standard module `module` and those of its
/// constructors that the document can use. The functions need no import.
fn add_std_value_completions(
    doc: &DocumentState,
    module: &str,
    partial: &str,
    push_item: &mut impl FnMut(String, u64, Option<String>),
) {
    let segs: Vec<String> = module.split('.').map(str::to_owned).collect();
    let Some(exports) = ExportedModuleSymbols::from_std_module(&segs) else {
        return;
    };
    for sig in module_exports(module) {
        if sig.name.starts_with(partial) {
            push_item(sig.name.to_owned(), 3, Some(sig.signature.to_owned()));
        }
    }
    let is_imported = doc.scope.imports.iter().any(|imp| {
        !imp.is_empty
            && imp.resolved_module.as_ref().is_some_and(|m| {
                m.package == PackageOrigin::Std
                    && normalize_module_name(&m.segments.join(".")) == module
            })
    });
    for ctor in exports
        .constructors
        .iter()
        .filter(|c| c.starts_with(partial))
    {
        if let Some(ty) = std_constructor_type(module, ctor, is_imported) {
            push_item(ctor.clone(), 20, Some(format_ty_for_hover(&ty)));
        }
    }
}

fn add_exported_completions(
    exp: &ExportedModuleSymbols,
    partial: &str,
    push_item: &mut impl FnMut(String, u64, Option<String>),
) {
    for v in &exp.values {
        if v.starts_with(partial) {
            push_item(v.clone(), 3, None);
        }
    }
    for c in &exp.constructors {
        if c.starts_with(partial) {
            push_item(c.clone(), 20, None);
        }
    }
    for t in &exp.types {
        if t.starts_with(partial) {
            push_item(t.clone(), 7, None);
        }
    }
    for cls in &exp.classes {
        if cls.starts_with(partial) {
            push_item(cls.clone(), 8, None);
        }
    }
    for eff in &exp.effects {
        if eff.starts_with(partial) {
            push_item(eff.clone(), 23, None);
        }
    }
    for op in &exp.effect_ops {
        if op.starts_with(partial) {
            push_item(op.clone(), 2, None);
        }
    }
    for f in &exp.fields {
        if f.starts_with(partial) {
            push_item(f.clone(), 5, None);
        }
    }
}

fn trailing_ident_prefix(line_prefix: &str) -> &str {
    let bytes = line_prefix.as_bytes();
    let mut start = bytes.len();
    while start > 0 && is_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    &line_prefix[start..]
}

fn split_qualified_completion_prefix(line_prefix: &str) -> Option<(&str, &str)> {
    let partial = trailing_ident_prefix(line_prefix);
    let before_partial = &line_prefix[..line_prefix.len() - partial.len()];
    let before_cc = before_partial.strip_suffix("::")?;
    let mut start = before_cc.len();
    let bytes = before_cc.as_bytes();
    while start > 0 {
        let b = bytes[start - 1];
        if is_ident_byte(b) || b == b':' {
            start -= 1;
        } else {
            break;
        }
    }
    let qual = before_cc[start..].trim_matches(':');
    if qual.is_empty() {
        None
    } else {
        Some((qual, partial))
    }
}

fn split_dot_completion_prefix(line_prefix: &str) -> Option<(&str, &str)> {
    let partial = trailing_ident_prefix(line_prefix);
    let before_partial = &line_prefix[..line_prefix.len() - partial.len()];
    let before_dot = before_partial.strip_suffix('.')?;
    let lhs = trailing_ident_prefix(before_dot);
    if lhs.is_empty() {
        None
    } else {
        Some((lhs, partial))
    }
}

fn collect_pattern_var_names(pat: &Pattern, f: &mut impl FnMut(&str)) {
    match pat {
        Pattern::Var(name) => f(name),
        Pattern::Lazy(inner) => collect_pattern_var_names(&inner.node, f),
        Pattern::Tuple(xs) | Pattern::List(xs) => {
            for x in xs {
                collect_pattern_var_names(&x.node, f);
            }
        }
        Pattern::Cons(h, t) => {
            collect_pattern_var_names(&h.node, f);
            collect_pattern_var_names(&t.node, f);
        }
        Pattern::Con { args, .. } => {
            for a in args {
                collect_pattern_var_names(&a.node, f);
            }
        }
        Pattern::Record { fields, .. } => {
            for (_, fp) in fields {
                collect_pattern_var_names(&fp.node, f);
            }
        }
        _ => {}
    }
}

// ============================================================================
// Unified Symbol Resolution + Hover / Definition / TypeDefinition / References
// ============================================================================

#[derive(Debug, Clone)]
enum ResolvedTarget {
    Local {
        binder_id: BinderId,
        name: String,
        def_span: ByteRange,
        owner_decl: Option<TopLevelKey>,
        kind: BinderKind,
        namespace: Namespace,
    },
    TopLevel {
        module_id: ModuleId,
        namespace: Namespace,
        name: String,
        is_user_package: bool,
    },
    Builtin {
        namespace: Namespace,
        name: String,
    },
    ImportTarget {
        target_module: Option<ModuleId>,
        is_empty: bool,
    },
    NonRenameable,
}

impl LspServer {
    fn handle_hover(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some((uri, line, ch)) = extract_text_doc_pos(params) else {
            return JsonValue::Null;
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Null;
        };
        let offset = doc.line_index.lsp_pos_to_utf8_offset(line, ch);
        let ws = self.workspace_for_doc(doc);
        let Some((tok_span, resolved)) = resolve_symbol_at(doc, ws, offset) else {
            return JsonValue::Null;
        };

        let mut hover_lines = Vec::new();
        match resolved {
            ResolvedTarget::Local {
                name,
                def_span,
                kind,
                ..
            } => {
                // Local type hover ONLY when buffer matches last_checked_text (tett23/golem ADR 0170).
                if doc.has_fresh_snapshot()
                    && let Some(art) = &doc.last_checked_artifacts
                {
                    if let Some((_, ty)) = art.local_types.get(&def_span) {
                        hover_lines.push(format!("`{name} :: {}`", format_ty_for_hover(ty)));
                    } else if kind == BinderKind::WhereBinding
                        && let Some((_, ty)) = art.local_types.values().find(|(n, _)| n == &name)
                    {
                        hover_lines.push(format!("`{name} :: {}`", format_ty_for_hover(ty)));
                    }
                }
            }
            ResolvedTarget::TopLevel {
                module_id,
                namespace,
                name,
                ..
            } => {
                if module_id.package == PackageOrigin::Std {
                    collect_std_hover(&module_id, &name, &mut hover_lines);
                } else if module_id.package == PackageOrigin::Host {
                    collect_host_hover(&self.host_modules, &module_id, &name, &mut hover_lines);
                } else if Some(&module_id) == doc.module_id.as_ref()
                    || (doc.module_id.is_none()
                        && module_id == ModuleId::root(PackageOrigin::Current))
                {
                    collect_module_decl_hover(
                        &doc.prefix.recovered,
                        if doc.has_fresh_snapshot() {
                            doc.last_checked_artifacts.as_ref()
                        } else {
                            None
                        },
                        namespace,
                        &name,
                        &mut hover_lines,
                    );
                } else if let Some(snap) = ws
                    && let Some((_, _, target_mod)) = snap.parsed.get(&module_id)
                {
                    collect_module_decl_hover(
                        target_mod,
                        snap.artifacts.get(&module_id),
                        namespace,
                        &name,
                        &mut hover_lines,
                    );
                }
            }
            ResolvedTarget::Builtin { name, .. } => {
                collect_builtin_hover(&name, &mut hover_lines);
            }
            ResolvedTarget::ImportTarget {
                target_module: Some(mod_id),
                is_empty,
            } => {
                if is_empty {
                    hover_lines.push(format!("`import {mod_id} ()`"));
                } else {
                    hover_lines.push(format!("`import {mod_id}`"));
                }
            }
            _ => {}
        }

        if hover_lines.is_empty() {
            return JsonValue::Null;
        }
        JsonValue::Object(vec![
            (
                "contents".into(),
                JsonValue::Object(vec![
                    ("kind".into(), JsonValue::String("markdown".into())),
                    ("value".into(), JsonValue::String(hover_lines.join("\n\n"))),
                ]),
            ),
            (
                "range".into(),
                byte_range_to_lsp_range_indexed(
                    &doc.text,
                    &doc.line_index,
                    tok_span.start,
                    tok_span.end,
                ),
            ),
        ])
    }

    fn handle_definition(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some((uri, line, ch)) = extract_text_doc_pos(params) else {
            return JsonValue::Null;
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Null;
        };
        let offset = doc.line_index.lsp_pos_to_utf8_offset(line, ch);
        let ws = self.workspace_for_doc(doc);
        let Some((_, resolved)) = resolve_symbol_at(doc, ws, offset) else {
            return JsonValue::Null;
        };

        match resolved {
            ResolvedTarget::Local {
                def_span,
                name,
                kind,
                ..
            } => {
                let exact = if kind == BinderKind::WhereBinding {
                    find_ident_span_in(&doc.text, def_span, &name)
                } else {
                    def_span
                };
                make_location(uri, &doc.text, exact)
            }
            ResolvedTarget::TopLevel {
                module_id,
                namespace,
                name,
                ..
            } => {
                if let Some((target_uri, target_text, target_mod)) =
                    self.resolve_module_text_and_ast(doc, ws, &module_id)
                {
                    let spans =
                        find_top_level_decl_spans(target_text, target_mod, namespace, &name);
                    if let Some(first) = spans.first() {
                        return make_location(&target_uri, target_text, *first);
                    }
                }
                JsonValue::Null
            }
            ResolvedTarget::ImportTarget {
                target_module: Some(mod_id),
                ..
            } => {
                if let Some((target_uri, target_text, _)) =
                    self.resolve_module_text_and_ast(doc, ws, &mod_id)
                {
                    return make_location(&target_uri, target_text, ByteRange::new(0, 0));
                }
                JsonValue::Null
            }
            _ => JsonValue::Null,
        }
    }

    fn handle_type_definition(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some((uri, line, ch)) = extract_text_doc_pos(params) else {
            return JsonValue::Null;
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Null;
        };
        // Enforce tett23/golem ADR 0170 freshness check before using type artifacts.
        if !doc.has_fresh_snapshot() {
            return JsonValue::Null;
        }
        let Some(art) = &doc.last_checked_artifacts else {
            return JsonValue::Null;
        };

        let offset = doc.line_index.lsp_pos_to_utf8_offset(line, ch);
        let ws = self.workspace_for_doc(doc);
        let Some((_, resolved)) = resolve_symbol_at(doc, ws, offset) else {
            return JsonValue::Null;
        };

        let mut type_names = Vec::new();
        let mut owner_mod: Option<ModuleId> = None;
        match resolved {
            ResolvedTarget::Local { def_span, name, .. } => {
                if let Some((_, ty)) = art.local_types.get(&def_span) {
                    collect_ty_con_names(ty, &mut type_names);
                } else if let Some((_, ty)) = art.local_types.values().find(|(n, _)| n == &name) {
                    collect_ty_con_names(ty, &mut type_names);
                }
            }
            ResolvedTarget::TopLevel {
                module_id,
                namespace,
                name,
                ..
            } => {
                if matches!(
                    namespace,
                    Namespace::Type | Namespace::Class | Namespace::Effect
                ) {
                    type_names.push(name);
                } else {
                    // Prefer declared AST type names so type aliases (e.g. `type Price = Nat`)
                    // are preserved instead of being lost to scheme expansion.
                    if let Some((_, _, target_mod)) =
                        self.resolve_module_text_and_ast(doc, ws, &module_id)
                    {
                        collect_decl_type_names(target_mod, namespace, &name, &mut type_names);
                    }
                    if type_names.is_empty()
                        && let Some(sc) = self.resolve_module_scheme(doc, ws, &module_id, &name)
                    {
                        collect_ty_con_names(&sc.ty, &mut type_names);
                    }
                }
                owner_mod = Some(module_id);
            }
            _ => {}
        }

        let mut locs = Vec::new();
        let mut seen = BTreeSet::new();
        for tname in type_names {
            if let Some(loc) = self.find_type_decl_location(doc, ws, owner_mod.as_ref(), &tname)
                && seen.insert(render_json(&loc))
            {
                locs.push(loc);
            }
        }

        match locs.len() {
            0 => JsonValue::Null,
            1 => locs.into_iter().next().unwrap_or(JsonValue::Null),
            _ => JsonValue::Array(locs),
        }
    }

    fn handle_references(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some((uri, line, ch)) = extract_text_doc_pos(params) else {
            return JsonValue::Array(Vec::new());
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Array(Vec::new());
        };
        let include_declaration = params
            .and_then(|p| p.get("context"))
            .and_then(|c| c.get("includeDeclaration"))
            .and_then(JsonValue::as_bool)
            .unwrap_or(true);

        let offset = doc.line_index.lsp_pos_to_utf8_offset(line, ch);
        let ws = self.workspace_for_doc(doc);
        let Some((_, resolved)) = resolve_symbol_at(doc, ws, offset) else {
            return JsonValue::Array(Vec::new());
        };

        let mut locations = Vec::new();
        let mut seen: BTreeSet<(String, usize, usize)> = BTreeSet::new();
        let mut push_loc = |target_uri: &str, text: &str, span: ByteRange| {
            if seen.insert((target_uri.to_owned(), span.start, span.end)) {
                locations.push(make_location(target_uri, text, span));
            }
        };

        match resolved {
            ResolvedTarget::Local {
                binder_id,
                def_span,
                name,
                kind,
                ..
            } => {
                if include_declaration {
                    let decl_span = if kind == BinderKind::WhereBinding {
                        find_ident_span_in(&doc.text, def_span, &name)
                    } else {
                        def_span
                    };
                    push_loc(uri, &doc.text, decl_span);
                }
                for r in doc.scope.refs_to_binder(binder_id) {
                    push_loc(uri, &doc.text, r.span);
                }
            }
            ResolvedTarget::TopLevel {
                module_id,
                namespace,
                name,
                ..
            } => {
                let target_is_local = doc.module_id.as_ref() == Some(&module_id)
                    || (doc.module_id.is_none()
                        && module_id == ModuleId::root(PackageOrigin::Current));
                if let Some(snap) = ws {
                    for (mid, (label, mod_src, mod_ast)) in &snap.parsed {
                        let Some(mod_uri) = self.uri_for_workspace_module(snap, mid, label) else {
                            continue;
                        };
                        let mod_text = self
                            .docs
                            .get(&mod_uri)
                            .map_or(mod_src.as_str(), |d| d.text.as_str());
                        if include_declaration && mid == &module_id {
                            for sp in find_top_level_decl_spans(mod_text, mod_ast, namespace, &name)
                            {
                                push_loc(&mod_uri, mod_text, sp);
                            }
                        }
                        if let Some(mod_scope) = snap.scopes.get(mid) {
                            collect_matching_top_refs(
                                &mod_uri,
                                mod_text,
                                mod_ast,
                                mod_scope,
                                &module_id,
                                namespace,
                                &name,
                                &mut push_loc,
                            );
                        }
                    }
                } else if target_is_local {
                    if include_declaration {
                        for sp in find_top_level_decl_spans(
                            &doc.text,
                            &doc.prefix.recovered,
                            namespace,
                            &name,
                        ) {
                            push_loc(uri, &doc.text, sp);
                        }
                    }
                    collect_matching_top_refs(
                        uri,
                        &doc.text,
                        &doc.prefix.recovered,
                        &doc.scope,
                        &module_id,
                        namespace,
                        &name,
                        &mut push_loc,
                    );
                }
            }
            ResolvedTarget::Builtin { namespace, name } => {
                collect_matching_builtin_refs(
                    uri,
                    &doc.text,
                    &doc.scope,
                    namespace,
                    &name,
                    &mut push_loc,
                );
            }
            _ => {}
        }

        JsonValue::Array(locations)
    }

    fn resolve_module_text_and_ast<'a>(
        &'a self,
        current_doc: &'a DocumentState,
        ws: Option<&'a WorkspaceSnapshot>,
        target_mod: &ModuleId,
    ) -> Option<(String, &'a str, &'a Module)> {
        if current_doc.module_id.as_ref() == Some(target_mod)
            || (current_doc.module_id.is_none()
                && *target_mod == ModuleId::root(PackageOrigin::Current))
        {
            return Some((
                current_doc.uri.clone(),
                current_doc.text.as_str(),
                &current_doc.prefix.recovered,
            ));
        }
        let snap = ws?;
        let (label, src, ast) = snap.parsed.get(target_mod)?;
        let target_uri = self.uri_for_workspace_module(snap, target_mod, label)?;
        if let Some(open_doc) = self.docs.get(&target_uri) {
            return Some((
                target_uri,
                open_doc.text.as_str(),
                &open_doc.prefix.recovered,
            ));
        }
        Some((target_uri, src.as_str(), ast))
    }

    fn resolve_module_scheme<'a>(
        &'a self,
        current_doc: &'a DocumentState,
        ws: Option<&'a WorkspaceSnapshot>,
        target_mod: &ModuleId,
        name: &str,
    ) -> Option<&'a Scheme> {
        if current_doc.module_id.as_ref() == Some(target_mod)
            || (current_doc.module_id.is_none()
                && *target_mod == ModuleId::root(PackageOrigin::Current))
        {
            return current_doc
                .last_checked_artifacts
                .as_ref()
                .and_then(|a| a.top_level_schemes.get(name));
        }
        ws?.artifacts
            .get(target_mod)
            .and_then(|a| a.top_level_schemes.get(name))
    }

    fn find_type_decl_location(
        &self,
        current_doc: &DocumentState,
        ws: Option<&WorkspaceSnapshot>,
        owner_mod: Option<&ModuleId>,
        type_name: &str,
    ) -> Option<JsonValue> {
        let find_in_module = |mod_id: &ModuleId, snap: &WorkspaceSnapshot| {
            let (target_uri, target_text, target_mod) =
                self.resolve_module_text_and_ast(current_doc, Some(snap), mod_id)?;
            for ns in [Namespace::Type, Namespace::Class, Namespace::Effect] {
                let spans = find_top_level_decl_spans(target_text, target_mod, ns, type_name);
                if let Some(sp) = spans.first() {
                    return Some(make_location(&target_uri, target_text, *sp));
                }
            }
            None
        };
        for ns in [Namespace::Type, Namespace::Class, Namespace::Effect] {
            let spans = find_top_level_decl_spans(
                &current_doc.text,
                &current_doc.prefix.recovered,
                ns,
                type_name,
            );
            if let Some(sp) = spans.first() {
                return Some(make_location(&current_doc.uri, &current_doc.text, *sp));
            }
        }
        if let Some(snap) = ws {
            if let Some(owner_id) = owner_mod {
                if let Some(loc) = find_in_module(owner_id, snap) {
                    return Some(loc);
                }
                if let Some(imports) = snap.resolution.module_imports.get(owner_id) {
                    for imp in imports {
                        if let Some(ref tid) = imp.resolved_module
                            && let Some(loc) = find_in_module(tid, snap)
                        {
                            return Some(loc);
                        }
                    }
                }
            }
            for imp in &current_doc.scope.imports {
                if let Some(ref tid) = imp.resolved_module
                    && let Some(loc) = find_in_module(tid, snap)
                {
                    return Some(loc);
                }
            }
        }
        None
    }

    fn uri_for_workspace_module(
        &self,
        snap: &WorkspaceSnapshot,
        mod_id: &ModuleId,
        label: &str,
    ) -> Option<String> {
        if let Some(path) = snap.resolution.module_paths.get(mod_id) {
            return Some(self.path_to_uri(path));
        }
        Some(self.path_to_uri(&self.provider.join(&snap.manifest_root, Path::new(label))))
    }

    fn path_to_uri(&self, path: &Path) -> String {
        let norm = normalize_overlay_path_with_provider(path, self.provider.as_ref());
        path_to_uri_with_scheme(&norm.to_string_lossy(), self.uri_scheme)
    }
}

fn resolve_symbol_at(
    doc: &DocumentState,
    ws: Option<&WorkspaceSnapshot>,
    offset: usize,
) -> Option<(ByteRange, ResolvedTarget)> {
    let cur_mod_id = doc
        .module_id
        .clone()
        .unwrap_or_else(|| ModuleId::root(PackageOrigin::Current));

    let doc_tokens = doc.tokens();
    let tok = token_at_offset_cached(doc_tokens, &doc.text, offset)?;
    match &tok.kind {
        LosslessTokKind::Number(_)
        | LosslessTokKind::Quoted(_)
        | LosslessTokKind::Symbol(_)
        | LosslessTokKind::Comment(_)
        | LosslessTokKind::Op(_) => {
            return Some((tok.span, ResolvedTarget::NonRenameable));
        }
        LosslessTokKind::Word(w) => {
            if CORE_KEYWORDS.contains(&w.as_str()) || DISALLOWED_KEYWORDS.contains(&w.as_str()) {
                return Some((tok.span, ResolvedTarget::NonRenameable));
            }
        }
        _ => return None,
    }

    let ident = match &tok.kind {
        LosslessTokKind::Word(w) => w.as_str(),
        _ => return None,
    };

    // 1. Check import declarations
    for imp in &doc.scope.imports {
        if imp.span.start <= offset && offset < imp.span.end {
            return Some((
                tok.span,
                ResolvedTarget::ImportTarget {
                    target_module: imp.resolved_module.clone(),
                    is_empty: imp.is_empty,
                },
            ));
        }
    }

    // 2. Check exact local binder definitions (`FunParam`, `CasePattern`, `WhereBinding`, etc.)
    for b in doc.scope.binders_containing(offset) {
        if b.kind == BinderKind::TypeParam || b.kind == BinderKind::RefinementVar {
            continue;
        }
        let id_span = if b.kind == BinderKind::WhereBinding {
            find_ident_span_in_tokens(doc_tokens, b.span, &b.name)
                .unwrap_or_else(|| find_ident_span_in(&doc.text, b.span, &b.name))
        } else {
            b.span
        };
        if id_span.start <= offset && offset < id_span.end && b.name == ident {
            let owner_decl = find_enclosing_top_level(&doc.prefix.recovered, id_span);
            return Some((
                id_span,
                ResolvedTarget::Local {
                    binder_id: b.id,
                    name: b.name.clone(),
                    def_span: b.span,
                    owner_decl,
                    kind: b.kind,
                    namespace: b.namespace,
                },
            ));
        }
    }

    // 3. Check exact top-level declaration identifier positions (TypeSig, FunEq, Data, etc.)
    if let Some(ns) = find_exact_top_level_decl_at_cached(
        &doc.text,
        doc_tokens,
        &doc.prefix.recovered,
        tok.span,
        ident,
    ) {
        return Some((
            tok.span,
            ResolvedTarget::TopLevel {
                module_id: cur_mod_id,
                namespace: ns,
                name: ident.to_owned(),
                is_user_package: true,
            },
        ));
    }

    // 4. Check record field labels inside Record expressions/patterns
    if let Some(field_target) = find_record_field_at(
        &doc.text,
        &doc.prefix.recovered,
        &doc.scope,
        tok.span,
        ident,
        &cur_mod_id,
        ws,
    ) {
        return Some((tok.span, field_target));
    }

    // 5. Check resolved references in ScopeIndex
    if let Some(r) = doc.scope.ref_at_offset(offset) {
        match &r.target {
            ScopeTarget::Local(bid) => {
                if let Some(b) = doc.scope.binder(*bid) {
                    let owner_decl = r
                        .owner_decl
                        .clone()
                        .or_else(|| find_enclosing_top_level(&doc.prefix.recovered, b.span));
                    return Some((
                        tok.span,
                        ResolvedTarget::Local {
                            binder_id: *bid,
                            name: b.name.clone(),
                            def_span: b.span,
                            owner_decl,
                            kind: b.kind,
                            namespace: b.namespace,
                        },
                    ));
                }
            }
            ScopeTarget::TopLevel(mod_id, ns, sym_name) => {
                if sym_name == ident || r.name.ends_with(ident) {
                    return Some((
                        tok.span,
                        ResolvedTarget::TopLevel {
                            module_id: mod_id.clone(),
                            namespace: *ns,
                            name: sym_name.clone(),
                            is_user_package: mod_id.package == PackageOrigin::Current,
                        },
                    ));
                }
                // Cursor on module qualifier segment (e.g. `types` in `types::helper`)
                if let Some(imp_idx) = r.import_index
                    && let Some(imp) = doc.scope.imports.get(imp_idx)
                {
                    return Some((
                        tok.span,
                        ResolvedTarget::ImportTarget {
                            target_module: imp.resolved_module.clone(),
                            is_empty: imp.is_empty,
                        },
                    ));
                }
            }
            ScopeTarget::Builtin(ns, sym_name) => {
                if sym_name == ident || sym_name.ends_with(ident) {
                    return Some((
                        tok.span,
                        ResolvedTarget::Builtin {
                            namespace: *ns,
                            name: sym_name.clone(),
                        },
                    ));
                }
            }
            ScopeTarget::Imported(_) => {
                return Some((
                    tok.span,
                    ResolvedTarget::ImportTarget {
                        target_module: None,
                        is_empty: false,
                    },
                ));
            }
            // The scope has the functions of the modules that are not imported, and not their
            // constructors, such as `Maybe.Just`.
            ScopeTarget::Unresolved(_, name)
                if name.ends_with(ident) && std_constructor_hover(name).is_some() =>
            {
                return Some((
                    tok.span,
                    ResolvedTarget::Builtin {
                        namespace: Namespace::Constructor,
                        name: name.clone(),
                    },
                ));
            }
            ScopeTarget::Unresolved(ns, name) => {
                return Some((
                    tok.span,
                    ResolvedTarget::TopLevel {
                        module_id: cur_mod_id,
                        namespace: *ns,
                        name: name.clone(),
                        is_user_package: true,
                    },
                ));
            }
        }
    }

    // 6. Fallback: check `doc.scope.top_levels` by name
    if let Some(tl) = doc.scope.top_levels.iter().find(|t| t.name == ident) {
        return Some((
            tok.span,
            ResolvedTarget::TopLevel {
                module_id: cur_mod_id,
                namespace: tl.namespace,
                name: tl.name.clone(),
                is_user_package: true,
            },
        ));
    }

    // 7. Fallback: check built-in prelude / types / constructors / effects
    if is_any_builtin_ident(ident) {
        return Some((
            tok.span,
            ResolvedTarget::Builtin {
                namespace: Namespace::Value,
                name: ident.to_owned(),
            },
        ));
    }

    None
}

fn find_exact_top_level_decl_at_cached(
    src: &str,
    tokens: &[LosslessToken],
    module: &Module,
    tok_span: ByteRange,
    ident: &str,
) -> Option<Namespace> {
    let find_ident = |container: ByteRange, name: &str| {
        find_ident_span_in_tokens(tokens, container, name)
            .unwrap_or_else(|| find_ident_span_in(src, container, name))
    };
    let hi = module
        .decls
        .partition_point(|d| d.span.start <= tok_span.start);
    for decl in module.decls[..hi].iter().rev() {
        if decl.span.end < tok_span.end {
            break;
        }
        match &decl.node {
            Decl::Data { name, ctors, .. } => {
                if name == ident && find_ident(decl.span, name) == tok_span {
                    return Some(Namespace::Type);
                }
                for c in ctors {
                    if c.node.name == ident && find_ident(c.span, &c.node.name) == tok_span {
                        return Some(Namespace::Constructor);
                    }
                    if let CtorKind::Record(fields) = &c.node.kind {
                        for f in fields {
                            if f.node.name == ident && find_ident(f.span, &f.node.name) == tok_span
                            {
                                return Some(Namespace::Field);
                            }
                        }
                    }
                }
            }
            Decl::TypeAlias { name, .. }
                if name == ident && find_ident(decl.span, name) == tok_span =>
            {
                return Some(Namespace::Type);
            }
            Decl::Class { name, methods, .. } => {
                if name == ident && find_ident(decl.span, name) == tok_span {
                    return Some(Namespace::Class);
                }
                for m in methods {
                    if m.node.name == ident && find_ident(m.span, &m.node.name) == tok_span {
                        return Some(Namespace::Value);
                    }
                }
            }
            Decl::Effect { name, ops, .. } => {
                if name == ident && find_ident(decl.span, name) == tok_span {
                    return Some(Namespace::Effect);
                }
                for op in ops {
                    if op.node.name == ident && find_ident(op.span, &op.node.name) == tok_span {
                        return Some(Namespace::EffectOp);
                    }
                }
            }
            Decl::TypeSig { name, .. }
                if name == ident && find_ident(decl.span, name) == tok_span =>
            {
                return Some(Namespace::Value);
            }
            Decl::FunEq(eq) if eq.name == ident && find_ident(decl.span, &eq.name) == tok_span => {
                return Some(Namespace::Value);
            }
            _ => {}
        }
    }
    None
}

fn find_record_field_at(
    src: &str,
    module: &Module,
    scope: &ScopeIndex,
    tok_span: ByteRange,
    ident: &str,
    cur_mod: &ModuleId,
    ws: Option<&WorkspaceSnapshot>,
) -> Option<ResolvedTarget> {
    let mut found_ctor: Option<String> = None;
    let hi = module
        .decls
        .partition_point(|d| d.span.start <= tok_span.start);
    for decl in module.decls[..hi].iter().rev() {
        if decl.span.end < tok_span.end {
            break;
        }
        if let Decl::FunEq(eq) = &decl.node {
            find_record_field_in_eq(eq, src, tok_span, ident, &mut found_ctor);
        }
    }
    let ctor_name = found_ctor?;
    // Determine which module defines this constructor/field
    if scope
        .top_levels
        .iter()
        .any(|t| t.kind == TopLevelKind::Field && t.name == ident)
    {
        return Some(ResolvedTarget::TopLevel {
            module_id: cur_mod.clone(),
            namespace: Namespace::Field,
            name: ident.to_owned(),
            is_user_package: true,
        });
    }
    if let Some(snap) = ws {
        for imp in &scope.imports {
            if imp.is_empty {
                continue;
            }
            if let Some(ref tid) = imp.resolved_module
                && let Some(exp) = snap.exports.get(tid)
                && exp.constructors.contains(&ctor_name)
                && exp.fields.contains(ident)
            {
                return Some(ResolvedTarget::TopLevel {
                    module_id: tid.clone(),
                    namespace: Namespace::Field,
                    name: ident.to_owned(),
                    is_user_package: tid.package == PackageOrigin::Current,
                });
            }
        }
    }
    None
}

fn find_record_field_in_eq(
    eq: &FunEq,
    src: &str,
    tok_span: ByteRange,
    ident: &str,
    out_ctor: &mut Option<String>,
) {
    for p in &eq.params {
        find_record_field_in_pat(&p.node, p.span, src, tok_span, ident, out_ctor);
    }
    match &eq.body {
        EqBody::Simple(e) => {
            find_record_field_in_expr(&e.node, e.span, src, tok_span, ident, out_ctor)
        }
        EqBody::With {
            scrutinee,
            branches,
        } => {
            find_record_field_in_expr(
                &scrutinee.node,
                scrutinee.span,
                src,
                tok_span,
                ident,
                out_ctor,
            );
            for b in branches {
                find_record_field_in_pat(
                    &b.node.pat.node,
                    b.node.pat.span,
                    src,
                    tok_span,
                    ident,
                    out_ctor,
                );
                if let EqBody::Simple(e) = &b.node.body {
                    find_record_field_in_expr(&e.node, e.span, src, tok_span, ident, out_ctor);
                }
            }
        }
        EqBody::Guarded(brs) => {
            for b in brs {
                if let GuardCond::Expr(c) = &b.node.cond.node {
                    find_record_field_in_expr(&c.node, c.span, src, tok_span, ident, out_ctor);
                }
                find_record_field_in_expr(
                    &b.node.body.node,
                    b.node.body.span,
                    src,
                    tok_span,
                    ident,
                    out_ctor,
                );
            }
        }
    }
    for wc in &eq.where_clauses {
        for item in &wc.node {
            if let WhereItem::Eq(weq) = &item.node {
                find_record_field_in_eq(weq, src, tok_span, ident, out_ctor);
            }
        }
    }
}

fn find_record_field_in_pat(
    pat: &Pattern,
    span: ByteRange,
    src: &str,
    tok_span: ByteRange,
    ident: &str,
    out_ctor: &mut Option<String>,
) {
    match pat {
        Pattern::Record { name, fields } => {
            for (fname, fpat) in fields {
                if fname == ident {
                    let label_span = find_record_label_span(src, span, fpat.span, fname);
                    if label_span == Some(tok_span) {
                        *out_ctor = Some(name.clone());
                        return;
                    }
                }
                find_record_field_in_pat(&fpat.node, fpat.span, src, tok_span, ident, out_ctor);
            }
        }
        Pattern::Lazy(inner) => {
            find_record_field_in_pat(&inner.node, inner.span, src, tok_span, ident, out_ctor);
        }
        Pattern::Tuple(xs) | Pattern::List(xs) => {
            for x in xs {
                find_record_field_in_pat(&x.node, x.span, src, tok_span, ident, out_ctor);
            }
        }
        Pattern::Cons(h, t) => {
            find_record_field_in_pat(&h.node, h.span, src, tok_span, ident, out_ctor);
            find_record_field_in_pat(&t.node, t.span, src, tok_span, ident, out_ctor);
        }
        Pattern::Con { args, .. } => {
            for a in args {
                find_record_field_in_pat(&a.node, a.span, src, tok_span, ident, out_ctor);
            }
        }
        _ => {}
    }
}

fn find_record_field_in_expr(
    expr: &Expr,
    span: ByteRange,
    src: &str,
    tok_span: ByteRange,
    ident: &str,
    out_ctor: &mut Option<String>,
) {
    match expr {
        Expr::Record { name, fields } => {
            for (fname, fval) in fields {
                if fname == ident {
                    let label_span = find_record_label_span(src, span, fval.span, fname);
                    if label_span == Some(tok_span) {
                        *out_ctor = Some(name.clone());
                        return;
                    }
                }
                find_record_field_in_expr(&fval.node, fval.span, src, tok_span, ident, out_ctor);
            }
        }
        Expr::Tuple(xs) | Expr::List(xs) => {
            for x in xs {
                find_record_field_in_expr(&x.node, x.span, src, tok_span, ident, out_ctor);
            }
        }
        Expr::FieldAccess { target, .. } | Expr::Neg(target) | Expr::Lazy(target) => {
            find_record_field_in_expr(&target.node, target.span, src, tok_span, ident, out_ctor);
        }
        Expr::App(f, a) => {
            find_record_field_in_expr(&f.node, f.span, src, tok_span, ident, out_ctor);
            find_record_field_in_expr(&a.node, a.span, src, tok_span, ident, out_ctor);
        }
        Expr::BinOp { lhs, rhs, .. } => {
            find_record_field_in_expr(&lhs.node, lhs.span, src, tok_span, ident, out_ctor);
            find_record_field_in_expr(&rhs.node, rhs.span, src, tok_span, ident, out_ctor);
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            find_record_field_in_expr(&cond.node, cond.span, src, tok_span, ident, out_ctor);
            find_record_field_in_expr(&then_br.node, then_br.span, src, tok_span, ident, out_ctor);
            find_record_field_in_expr(&else_br.node, else_br.span, src, tok_span, ident, out_ctor);
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            find_record_field_in_expr(
                &scrutinee.node,
                scrutinee.span,
                src,
                tok_span,
                ident,
                out_ctor,
            );
            for b in branches {
                find_record_field_in_pat(
                    &b.node.pat.node,
                    b.node.pat.span,
                    src,
                    tok_span,
                    ident,
                    out_ctor,
                );
                match &b.node.body {
                    EqBody::Simple(e) => {
                        find_record_field_in_expr(&e.node, e.span, src, tok_span, ident, out_ctor);
                    }
                    EqBody::With {
                        scrutinee,
                        branches,
                    } => {
                        find_record_field_in_expr(
                            &scrutinee.node,
                            scrutinee.span,
                            src,
                            tok_span,
                            ident,
                            out_ctor,
                        );
                        for wb in branches {
                            find_record_field_in_pat(
                                &wb.node.pat.node,
                                wb.node.pat.span,
                                src,
                                tok_span,
                                ident,
                                out_ctor,
                            );
                            if let EqBody::Simple(e) = &wb.node.body {
                                find_record_field_in_expr(
                                    &e.node, e.span, src, tok_span, ident, out_ctor,
                                );
                            }
                        }
                    }
                    EqBody::Guarded(gs) => {
                        for g in gs {
                            if let GuardCond::Expr(c) = &g.node.cond.node {
                                find_record_field_in_expr(
                                    &c.node, c.span, src, tok_span, ident, out_ctor,
                                );
                            }
                            find_record_field_in_expr(
                                &g.node.body.node,
                                g.node.body.span,
                                src,
                                tok_span,
                                ident,
                                out_ctor,
                            );
                        }
                    }
                }
            }
        }
        Expr::Assume { cond, body } => {
            find_record_field_in_expr(&cond.node, cond.span, src, tok_span, ident, out_ctor);
            find_record_field_in_expr(&body.node, body.span, src, tok_span, ident, out_ctor);
        }
        Expr::Lambda { params, body } => {
            for p in params {
                find_record_field_in_pat(&p.node, p.span, src, tok_span, ident, out_ctor);
            }
            find_record_field_in_expr(&body.node, body.span, src, tok_span, ident, out_ctor);
        }
        Expr::Perform { args, .. } => {
            for a in args {
                find_record_field_in_expr(&a.node, a.span, src, tok_span, ident, out_ctor);
            }
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            find_record_field_in_expr(&body.node, body.span, src, tok_span, ident, out_ctor);
            for rc in return_clauses {
                find_record_field_in_expr(
                    &rc.node.body.node,
                    rc.node.body.span,
                    src,
                    tok_span,
                    ident,
                    out_ctor,
                );
            }
            for oc in op_clauses {
                find_record_field_in_expr(
                    &oc.node.body.node,
                    oc.node.body.span,
                    src,
                    tok_span,
                    ident,
                    out_ctor,
                );
            }
        }
        _ => {}
    }
}

fn find_record_label_span(
    src: &str,
    container: ByteRange,
    val_span: ByteRange,
    fname: &str,
) -> Option<ByteRange> {
    let search_start = container.start.min(val_span.start);
    let search_end = val_span.end.min(src.len());
    src.get(search_start..search_end)?;
    let toks = crate::cst::tokens_in(src, ByteRange::new(search_start, search_end));
    // Walk backwards from `val_span.start` for the matching `Word(fname)` before `=` (or punned).
    for tok in toks.iter().rev() {
        let abs_start = search_start + tok.span.start;
        let abs_end = search_start + tok.span.end;
        if abs_start > val_span.start {
            continue;
        }
        if let LosslessTokKind::Word(w) = &tok.kind
            && w == fname
        {
            return Some(ByteRange::new(abs_start, abs_end));
        }
    }
    None
}

fn find_enclosing_top_level(module: &Module, span: ByteRange) -> Option<TopLevelKey> {
    let hi = module.decls.partition_point(|d| d.span.start <= span.start);
    for decl in module.decls[..hi].iter().rev() {
        if decl.span.end < span.end {
            break;
        }
        if decl.span.start <= span.start && span.end <= decl.span.end {
            match &decl.node {
                Decl::FunEq(eq) => return Some(TopLevelKey::Function(eq.name.clone())),
                Decl::TypeSig { name, .. } => return Some(TopLevelKey::Function(name.clone())),
                Decl::Data { name, .. } => return Some(TopLevelKey::Data(name.clone())),
                Decl::TypeAlias { name, .. } => return Some(TopLevelKey::TypeAlias(name.clone())),
                Decl::Class { name, .. } => return Some(TopLevelKey::Class(name.clone())),
                Decl::Effect { name, .. } => return Some(TopLevelKey::Effect(name.clone())),
                _ => {}
            }
        }
    }
    None
}

fn collect_module_decl_hover(
    module: &Module,
    artifacts: Option<&TypeCheckArtifacts>,
    ns: Namespace,
    name: &str,
    hover_lines: &mut Vec<String>,
) {
    let mut found_explicit_sig = false;
    for decl in &module.decls {
        match &decl.node {
            Decl::TypeSig {
                name: dname, ty, ..
            } if dname == name && ns == Namespace::Value => {
                hover_lines.push(format!("`{dname} :: {}`", render_type_expr(&ty.node)));
                found_explicit_sig = true;
            }
            Decl::Data {
                name: dname,
                params,
                ctors,
                ..
            } => {
                if dname == name && ns == Namespace::Type {
                    let pstr: String = params.iter().map(|p| format!(" {}", p.name)).collect();
                    let ctor_names: Vec<&str> =
                        ctors.iter().map(|c| c.node.name.as_str()).collect();
                    hover_lines.push(format!("`data {dname}{pstr} = {}`", ctor_names.join(" | ")));
                }
                for c in ctors {
                    if c.node.name == name && ns == Namespace::Constructor {
                        hover_lines.push(format!("`{} :: {dname}`", c.node.name));
                    }
                    if let CtorKind::Record(fields) = &c.node.kind {
                        for f in fields {
                            if f.node.name == name && ns == Namespace::Field {
                                hover_lines.push(format!(
                                    "`{} :: {}` (field of `{}`)",
                                    f.node.name,
                                    render_type_expr(&f.node.ty.node),
                                    c.node.name
                                ));
                            }
                        }
                    }
                }
            }
            Decl::TypeAlias {
                name: dname,
                params,
                ty,
                ..
            } if dname == name && ns == Namespace::Type => {
                let pstr: String = params.iter().map(|p| format!(" {}", p.name)).collect();
                hover_lines.push(format!(
                    "`type {dname}{pstr} = {}`",
                    render_type_expr(&ty.node)
                ));
            }
            Decl::Class {
                name: dname,
                methods,
                ..
            } => {
                if dname == name && ns == Namespace::Class {
                    hover_lines.push(format!("`class {dname}`"));
                }
                for m in methods {
                    if m.node.name == name && ns == Namespace::Value {
                        hover_lines.push(format!(
                            "`{} :: {}` (method of `{dname}`)",
                            m.node.name,
                            render_type_expr(&m.node.ty.node)
                        ));
                    }
                }
            }
            Decl::Effect {
                name: dname, ops, ..
            } => {
                if dname == name && ns == Namespace::Effect {
                    hover_lines.push(format!("`effect {dname}`"));
                }
                for op in ops {
                    if op.node.name == name && ns == Namespace::EffectOp {
                        hover_lines.push(format!(
                            "`{dname}.{} :: {}`",
                            op.node.name,
                            render_type_expr(&op.node.ty.node)
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    if !found_explicit_sig
        && ns == Namespace::Value
        && let Some(art) = artifacts
        && let Some(sc) = art.top_level_schemes.get(name)
    {
        hover_lines.push(format!("`{name} :: {}`", format_scheme_for_hover(sc)));
    }
}

fn collect_host_hover(
    host_modules: &[HostModuleSpec],
    mod_id: &ModuleId,
    name: &str,
    hover_lines: &mut Vec<String>,
) {
    let mod_name = mod_id.segments.join("::");
    let Some(spec) = host_modules.iter().find(|h| h.module_name == mod_name) else {
        return;
    };
    if let Some(func) = spec.functions.iter().find(|f| f.name == name) {
        hover_lines.push(format!("`{mod_name}::{} :: {}`", func.name, func.signature));
        return;
    }
    if let Some(opaque) = spec.opaque_types.iter().find(|t| t.name == name) {
        let params = if opaque.type_params.is_empty() {
            String::new()
        } else {
            format!(" {}", opaque.type_params.join(" "))
        };
        hover_lines.push(format!("`data {}{params}` (host opaque)", opaque.name));
        return;
    }
    for eff in &spec.effects {
        if eff.name == name {
            hover_lines.push(format!("`effect {}` (host)", eff.name));
            return;
        }
        if let Some(op) = eff.ops.iter().find(|o| o.op == name) {
            let sig = if op.args.is_empty() {
                op.ret.clone()
            } else {
                format!("{} -> {}", op.args.join(" -> "), op.ret)
            };
            hover_lines.push(format!("`{}.{} :: {sig}`", eff.name, op.op));
            return;
        }
    }
}

fn collect_std_hover(mod_id: &ModuleId, name: &str, hover_lines: &mut Vec<String>) {
    let mod_joined = mod_id.segments.join(".");
    let norm = normalize_module_name(&mod_joined);
    for sig in module_exports(norm) {
        if sig.name == name {
            hover_lines.push(format!("`{} :: {}`", sig.canonical, sig.signature));
            return;
        }
    }
    for spec in BUILTIN_HOST_OPS.iter().chain(BUILTIN_TEST_OPS.iter()) {
        if spec.effect == norm && spec.op == name {
            hover_lines.push(format!(
                "`{}.{} :: {}`",
                spec.effect,
                spec.op,
                format_builtin_op_sig(spec)
            ));
            return;
        }
    }
    if ExportedModuleSymbols::from_std_module(&mod_id.segments)
        .is_some_and(|exports| exports.constructors.contains(name))
        && let Some(ty) = std_constructor_type(norm, name, true)
    {
        hover_lines.push(format!("`{norm}.{name} :: {}`", format_ty_for_hover(&ty)));
        return;
    }
    let segs: Vec<String> = mod_id
        .segments
        .iter()
        .cloned()
        .chain(std::iter::once(name.to_owned()))
        .collect();
    if let Some(sig) = lookup_qualified_segs(&segs) {
        hover_lines.push(format!("`{} :: {}`", sig.canonical, sig.signature));
    } else if hover_lines.is_empty() {
        hover_lines.push(format!("`{mod_id}::{name}`"));
    }
}

/// The hover of a qualified constructor, such as `Maybe.Just`, that needs no import.
fn std_constructor_hover(qualified: &str) -> Option<String> {
    let segs: Vec<String> = qualified.split('.').map(str::to_owned).collect();
    let (name, module) = segs.split_last()?;
    let exports = ExportedModuleSymbols::from_std_module(module)?;
    if !exports.constructors.contains(name) {
        return None;
    }
    let joined = module
        .strip_prefix(&["std".to_owned()])
        .unwrap_or(module)
        .join(".");
    let norm = normalize_module_name(&joined);
    let ty = std_constructor_type(norm, name, false)?;
    Some(format!("`{norm}.{name} :: {}`", format_ty_for_hover(&ty)))
}

fn collect_builtin_hover(name: &str, hover_lines: &mut Vec<String>) {
    for sig in prelude_exports() {
        if sig.name == name {
            hover_lines.push(format!("`{} :: {}`", sig.name, sig.signature));
            return;
        }
    }
    for spec in BUILTIN_HOST_OPS.iter().chain(BUILTIN_TEST_OPS.iter()) {
        if spec.op == name || format!("{}.{}", spec.effect, spec.op) == name {
            hover_lines.push(format!(
                "`{}.{} :: {}`",
                spec.effect,
                spec.op,
                format_builtin_op_sig(spec)
            ));
            return;
        }
        if spec.effect == name {
            hover_lines.push(format!("`effect {}`", spec.effect));
            return;
        }
    }
    let segs: Vec<String> = name.split('.').map(str::to_owned).collect();
    if let Some(sig) = lookup_qualified_segs(&segs) {
        hover_lines.push(format!("`{} :: {}`", sig.canonical, sig.signature));
        return;
    }
    if let Some(line) = std_constructor_hover(name) {
        hover_lines.push(line);
        return;
    }
    if matches!(
        name,
        "Nat"
            | "Int"
            | "Rat"
            | "Float"
            | "Double"
            | "Bool"
            | "Unit"
            | "Char"
            | "String"
            | "Symbol"
            | "List"
            | "Maybe"
            | "Ordering"
            | "Either"
            | "Map"
            | "Set"
            | "IntMap"
            | "IntSet"
            | "Seq"
            | "ViewL"
            | "ViewR"
            | "Tree"
            | "Forest"
            | "Graph"
            | "Array"
            | "DenseArray"
            | "STRef"
            | "STArray"
            | "MutRef"
            | "MutArray"
            | "Vec"
            | "Fin"
            | "Proxy"
            | "EqType"
    ) {
        hover_lines.push(format!("`data {name}` (built-in)"));
    } else if matches!(
        name,
        "Eq" | "Ord"
            | "Ix"
            | "Show"
            | "Read"
            | "Enum"
            | "Bounded"
            | "Num"
            | "Semigroup"
            | "Monoid"
            | "Functor"
            | "Applicative"
            | "Monad"
            | "Foldable"
            | "Traversable"
    ) || crate::stdlib::TYPECLASSOPEDIA_CLASS_NAMES.contains(&name)
    {
        hover_lines.push(format!("`class {name}` (built-in)"));
    } else if matches!(
        name,
        "True"
            | "False"
            | "Nothing"
            | "Just"
            | "Left"
            | "Right"
            | "LT"
            | "EQ"
            | "GT"
            | "EmptyL"
            | "ConsL"
            | "EmptyR"
            | "SnocR"
            | "Node"
            | "Nil"
            | "Cons"
            | "FZ"
            | "FS"
            | "Proxy"
            | "Refl"
    ) {
        hover_lines.push(format!("constructor `{name}` (built-in)"));
    }
}

fn format_builtin_op_sig(spec: &BuiltinHostOp) -> String {
    if spec.args.is_empty() {
        format!("<{}> {}", spec.effect, spec.ret)
    } else {
        format!(
            "{} -> <{}> {}",
            spec.args.join(" -> "),
            spec.effect,
            spec.ret
        )
    }
}

fn find_top_level_decl_spans(
    src: &str,
    module: &Module,
    ns: Namespace,
    name: &str,
) -> Vec<ByteRange> {
    let mut out = Vec::new();
    for decl in &module.decls {
        match &decl.node {
            Decl::TypeSig { name: dname, .. } if ns == Namespace::Value && dname == name => {
                out.push(find_ident_span_in(src, decl.span, dname));
            }
            Decl::FunEq(eq) if ns == Namespace::Value && eq.name == name => {
                out.push(find_ident_span_in(src, decl.span, &eq.name));
            }
            Decl::Data {
                name: dname, ctors, ..
            } => {
                if ns == Namespace::Type && dname == name {
                    out.push(find_ident_span_in(src, decl.span, dname));
                }
                for c in ctors {
                    if ns == Namespace::Constructor && c.node.name == name {
                        out.push(find_ident_span_in(src, c.span, &c.node.name));
                    }
                    if ns == Namespace::Field
                        && let CtorKind::Record(fields) = &c.node.kind
                    {
                        for f in fields {
                            if f.node.name == name {
                                out.push(find_ident_span_in(src, f.span, &f.node.name));
                            }
                        }
                    }
                }
            }
            Decl::TypeAlias { name: dname, .. } if ns == Namespace::Type && dname == name => {
                out.push(find_ident_span_in(src, decl.span, dname));
            }
            Decl::Class {
                name: dname,
                methods,
                ..
            } => {
                if ns == Namespace::Class && dname == name {
                    out.push(find_ident_span_in(src, decl.span, dname));
                }
                if ns == Namespace::Value {
                    for m in methods {
                        if m.node.name == name {
                            out.push(find_ident_span_in(src, m.span, &m.node.name));
                        }
                    }
                }
            }
            Decl::Effect {
                name: dname, ops, ..
            } => {
                if ns == Namespace::Effect && dname == name {
                    out.push(find_ident_span_in(src, decl.span, dname));
                }
                if ns == Namespace::EffectOp {
                    for op in ops {
                        if op.node.name == name {
                            out.push(find_ident_span_in(src, op.span, &op.node.name));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn collect_matching_top_refs(
    uri: &str,
    text: &str,
    module: &Module,
    scope: &ScopeIndex,
    target_mod: &ModuleId,
    ns: Namespace,
    name: &str,
    push_loc: &mut impl FnMut(&str, &str, ByteRange),
) {
    for r in &scope.refs {
        if let ScopeTarget::TopLevel(ref r_mod, r_ns, ref r_name) = r.target
            && r_mod == target_mod
            && r_ns == ns
            && r_name == name
        {
            let exact = exact_ident_span_for_ref(text, r.span, name);
            push_loc(uri, text, exact);
        }
    }
    // Also collect explicit record field label occurrences (`Ctor { field = ... }`) when `ns == Field`.
    if ns == Namespace::Field {
        for decl in &module.decls {
            if let Decl::FunEq(eq) = &decl.node {
                collect_record_field_label_spans_in_eq(eq, text, name, &mut |sp| {
                    push_loc(uri, text, sp);
                });
            }
        }
    }
}

fn collect_record_field_label_spans_in_eq(
    eq: &FunEq,
    src: &str,
    fname: &str,
    out: &mut impl FnMut(ByteRange),
) {
    for p in &eq.params {
        collect_record_field_label_spans_in_pat(&p.node, p.span, src, fname, out);
    }
    match &eq.body {
        EqBody::Simple(e) => {
            collect_record_field_label_spans_in_expr(&e.node, e.span, src, fname, out);
        }
        EqBody::With {
            scrutinee,
            branches,
        } => {
            collect_record_field_label_spans_in_expr(
                &scrutinee.node,
                scrutinee.span,
                src,
                fname,
                out,
            );
            for b in branches {
                collect_record_field_label_spans_in_pat(
                    &b.node.pat.node,
                    b.node.pat.span,
                    src,
                    fname,
                    out,
                );
                if let EqBody::Simple(e) = &b.node.body {
                    collect_record_field_label_spans_in_expr(&e.node, e.span, src, fname, out);
                }
            }
        }
        EqBody::Guarded(brs) => {
            for b in brs {
                if let GuardCond::Expr(c) = &b.node.cond.node {
                    collect_record_field_label_spans_in_expr(&c.node, c.span, src, fname, out);
                }
                collect_record_field_label_spans_in_expr(
                    &b.node.body.node,
                    b.node.body.span,
                    src,
                    fname,
                    out,
                );
            }
        }
    }
    for wc in &eq.where_clauses {
        for item in &wc.node {
            if let WhereItem::Eq(weq) = &item.node {
                collect_record_field_label_spans_in_eq(weq, src, fname, out);
            }
        }
    }
}

fn collect_record_field_label_spans_in_pat(
    pat: &Pattern,
    span: ByteRange,
    src: &str,
    fname: &str,
    out: &mut impl FnMut(ByteRange),
) {
    match pat {
        Pattern::Record { fields, .. } => {
            for (f, fp) in fields {
                if f == fname
                    && let Some(sp) = find_record_label_span(src, span, fp.span, f)
                {
                    out(sp);
                }
                collect_record_field_label_spans_in_pat(&fp.node, fp.span, src, fname, out);
            }
        }
        Pattern::Lazy(inner) => {
            collect_record_field_label_spans_in_pat(&inner.node, inner.span, src, fname, out);
        }
        Pattern::Tuple(xs) | Pattern::List(xs) => {
            for x in xs {
                collect_record_field_label_spans_in_pat(&x.node, x.span, src, fname, out);
            }
        }
        Pattern::Cons(h, t) => {
            collect_record_field_label_spans_in_pat(&h.node, h.span, src, fname, out);
            collect_record_field_label_spans_in_pat(&t.node, t.span, src, fname, out);
        }
        Pattern::Con { args, .. } => {
            for a in args {
                collect_record_field_label_spans_in_pat(&a.node, a.span, src, fname, out);
            }
        }
        _ => {}
    }
}

fn collect_record_field_label_spans_in_expr(
    expr: &Expr,
    span: ByteRange,
    src: &str,
    fname: &str,
    out: &mut impl FnMut(ByteRange),
) {
    match expr {
        Expr::Record { fields, .. } => {
            for (f, fv) in fields {
                if f == fname
                    && let Some(sp) = find_record_label_span(src, span, fv.span, f)
                {
                    out(sp);
                }
                collect_record_field_label_spans_in_expr(&fv.node, fv.span, src, fname, out);
            }
        }
        Expr::Tuple(xs) | Expr::List(xs) => {
            for x in xs {
                collect_record_field_label_spans_in_expr(&x.node, x.span, src, fname, out);
            }
        }
        Expr::FieldAccess { target, .. } | Expr::Neg(target) | Expr::Lazy(target) => {
            collect_record_field_label_spans_in_expr(&target.node, target.span, src, fname, out);
        }
        Expr::App(f, a) => {
            collect_record_field_label_spans_in_expr(&f.node, f.span, src, fname, out);
            collect_record_field_label_spans_in_expr(&a.node, a.span, src, fname, out);
        }
        Expr::BinOp { lhs, rhs, .. } => {
            collect_record_field_label_spans_in_expr(&lhs.node, lhs.span, src, fname, out);
            collect_record_field_label_spans_in_expr(&rhs.node, rhs.span, src, fname, out);
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            collect_record_field_label_spans_in_expr(&cond.node, cond.span, src, fname, out);
            collect_record_field_label_spans_in_expr(&then_br.node, then_br.span, src, fname, out);
            collect_record_field_label_spans_in_expr(&else_br.node, else_br.span, src, fname, out);
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            collect_record_field_label_spans_in_expr(
                &scrutinee.node,
                scrutinee.span,
                src,
                fname,
                out,
            );
            for b in branches {
                collect_record_field_label_spans_in_pat(
                    &b.node.pat.node,
                    b.node.pat.span,
                    src,
                    fname,
                    out,
                );
                match &b.node.body {
                    EqBody::Simple(e) => {
                        collect_record_field_label_spans_in_expr(&e.node, e.span, src, fname, out);
                    }
                    EqBody::With {
                        scrutinee,
                        branches,
                    } => {
                        collect_record_field_label_spans_in_expr(
                            &scrutinee.node,
                            scrutinee.span,
                            src,
                            fname,
                            out,
                        );
                        for wb in branches {
                            collect_record_field_label_spans_in_pat(
                                &wb.node.pat.node,
                                wb.node.pat.span,
                                src,
                                fname,
                                out,
                            );
                            if let EqBody::Simple(e) = &wb.node.body {
                                collect_record_field_label_spans_in_expr(
                                    &e.node, e.span, src, fname, out,
                                );
                            }
                        }
                    }
                    EqBody::Guarded(gs) => {
                        for g in gs {
                            if let GuardCond::Expr(c) = &g.node.cond.node {
                                collect_record_field_label_spans_in_expr(
                                    &c.node, c.span, src, fname, out,
                                );
                            }
                            collect_record_field_label_spans_in_expr(
                                &g.node.body.node,
                                g.node.body.span,
                                src,
                                fname,
                                out,
                            );
                        }
                    }
                }
            }
        }
        Expr::Assume { cond, body } => {
            collect_record_field_label_spans_in_expr(&cond.node, cond.span, src, fname, out);
            collect_record_field_label_spans_in_expr(&body.node, body.span, src, fname, out);
        }
        Expr::Lambda { params, body } => {
            for p in params {
                collect_record_field_label_spans_in_pat(&p.node, p.span, src, fname, out);
            }
            collect_record_field_label_spans_in_expr(&body.node, body.span, src, fname, out);
        }
        Expr::Perform { args, .. } => {
            for a in args {
                collect_record_field_label_spans_in_expr(&a.node, a.span, src, fname, out);
            }
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            collect_record_field_label_spans_in_expr(&body.node, body.span, src, fname, out);
            for rc in return_clauses {
                collect_record_field_label_spans_in_expr(
                    &rc.node.body.node,
                    rc.node.body.span,
                    src,
                    fname,
                    out,
                );
            }
            for oc in op_clauses {
                collect_record_field_label_spans_in_expr(
                    &oc.node.body.node,
                    oc.node.body.span,
                    src,
                    fname,
                    out,
                );
            }
        }
        _ => {}
    }
}

fn collect_matching_builtin_refs(
    uri: &str,
    text: &str,
    scope: &ScopeIndex,
    ns: Namespace,
    name: &str,
    push_loc: &mut impl FnMut(&str, &str, ByteRange),
) {
    for r in &scope.refs {
        if let ScopeTarget::Builtin(r_ns, ref r_name) = r.target
            && r_ns == ns
            && (r_name == name || r_name.ends_with(&format!(".{name}")))
        {
            push_loc(uri, text, exact_ident_span_for_ref(text, r.span, name));
        }
    }
}

fn exact_ident_span_for_ref(text: &str, span: ByteRange, ident: &str) -> ByteRange {
    let slice = text.get(span.start..span.end).unwrap_or("");
    if slice == ident {
        return span;
    }
    let toks = crate::cst::tokens_in(text, span);
    for tok in toks {
        if let LosslessTokKind::Word(w) = tok.kind
            && w == ident
        {
            return ByteRange::new(span.start + tok.span.start, span.start + tok.span.end);
        }
    }
    span
}

fn collect_ty_con_names(ty: &Ty, out: &mut Vec<String>) {
    match ty {
        Ty::Con(c) => out.push(c.clone()),
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) => collect_ty_con_names(a, out),
        Ty::Tuple(xs) => {
            for x in xs {
                collect_ty_con_names(x, out);
            }
        }
        Ty::Fun {
            param, effect, ret, ..
        } => {
            collect_ty_con_names(param, out);
            for e in &effect.effects {
                collect_ty_con_names(e, out);
            }
            collect_ty_con_names(ret, out);
        }
        Ty::Eff(eff, inner) => {
            for e in &eff.effects {
                collect_ty_con_names(e, out);
            }
            collect_ty_con_names(inner, out);
        }
        Ty::App(f, a) => {
            collect_ty_con_names(f, out);
            collect_ty_con_names(a, out);
        }
        Ty::Refined { base, .. } => collect_ty_con_names(base, out),
        _ => {}
    }
}

fn collect_decl_type_names(module: &Module, ns: Namespace, name: &str, out: &mut Vec<String>) {
    for decl in &module.decls {
        match &decl.node {
            Decl::TypeSig {
                name: dname, ty, ..
            } if ns == Namespace::Value && dname == name => {
                collect_type_expr_con_names(&ty.node, out);
            }
            Decl::Data {
                name: dname, ctors, ..
            } => {
                if ns == Namespace::Constructor && ctors.iter().any(|c| c.node.name == name) {
                    out.push(dname.clone());
                }
                for c in ctors {
                    if let CtorKind::Record(fields) = &c.node.kind
                        && ns == Namespace::Field
                    {
                        for f in fields {
                            if f.node.name == name {
                                collect_type_expr_con_names(&f.node.ty.node, out);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_type_expr_con_names(ty: &TypeExpr, out: &mut Vec<String>) {
    match ty {
        TypeExpr::Con(c) => out.push(c.clone()),
        TypeExpr::QualifiedCon(segs) => {
            if let Some(last) = segs.last() {
                out.push(last.clone());
            }
        }
        TypeExpr::App(f, a) => {
            collect_type_expr_con_names(&f.node, out);
            collect_type_expr_con_names(&a.node, out);
        }
        TypeExpr::Tuple(xs) => {
            for x in xs {
                collect_type_expr_con_names(&x.node, out);
            }
        }
        TypeExpr::Fun {
            param, effect, ret, ..
        }
        | TypeExpr::DepFun {
            param, effect, ret, ..
        } => {
            collect_type_expr_con_names(&param.node, out);
            if let Some(row) = effect {
                for e in &row.effects {
                    collect_type_expr_con_names(&e.node, out);
                }
            }
            collect_type_expr_con_names(&ret.node, out);
        }
        TypeExpr::EffectAnnotated { effect, ty } => {
            for e in &effect.effects {
                collect_type_expr_con_names(&e.node, out);
            }
            collect_type_expr_con_names(&ty.node, out);
        }
        TypeExpr::Constrained { ty, .. }
        | TypeExpr::Refined { base: ty, .. }
        | TypeExpr::Lazy(ty) => collect_type_expr_con_names(&ty.node, out),
        _ => {}
    }
}

// ============================================================================
// PrepareRename & Scope-Aware Rename (`textDocument/prepareRename`, `rename`)
// ============================================================================

impl LspServer {
    fn handle_prepare_rename(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some((uri, line, ch)) = extract_text_doc_pos(params) else {
            return JsonValue::Null;
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Null;
        };
        let offset = doc.line_index.lsp_pos_to_utf8_offset(line, ch);
        let ws = self.workspace_for_doc(doc);
        let Some((span, resolved)) = resolve_symbol_at(doc, ws, offset) else {
            return JsonValue::Null;
        };

        let placeholder = match &resolved {
            ResolvedTarget::Local { name, .. } => name.clone(),
            ResolvedTarget::TopLevel {
                is_user_package: true,
                name,
                ..
            } => name.clone(),
            ResolvedTarget::Builtin { .. }
            | ResolvedTarget::ImportTarget { .. }
            | ResolvedTarget::NonRenameable
            | ResolvedTarget::TopLevel {
                is_user_package: false,
                ..
            } => return JsonValue::Null,
        };

        JsonValue::Object(vec![
            (
                "range".into(),
                byte_range_to_lsp_range_indexed(&doc.text, &doc.line_index, span.start, span.end),
            ),
            ("placeholder".into(), JsonValue::String(placeholder)),
        ])
    }

    fn handle_rename(&self, params: Option<&JsonValue>) -> Result<JsonValue, (i32, String)> {
        let Some((uri, line, ch)) = extract_text_doc_pos(params) else {
            return Err((-32602, "missing textDocument or position".to_owned()));
        };
        let Some(new_name) = params
            .and_then(|p| p.get("newName"))
            .and_then(JsonValue::as_str)
        else {
            return Err((-32602, "missing newName parameter".to_owned()));
        };
        let Some(doc) = self.docs.get(uri) else {
            return Err((-32602, "document is not open".to_owned()));
        };
        let offset = doc.line_index.lsp_pos_to_utf8_offset(line, ch);
        let ws = self.workspace_for_doc(doc);
        let Some((_, resolved)) = resolve_symbol_at(doc, ws, offset) else {
            return Err((-32602, "no renameable symbol at position".to_owned()));
        };

        let target_ns = match &resolved {
            ResolvedTarget::Local { namespace, .. } => *namespace,
            ResolvedTarget::TopLevel {
                is_user_package: true,
                namespace,
                ..
            } => *namespace,
            _ => {
                return Err((
                    -32602,
                    "cannot rename built-in, keyword, literal, or external symbol".to_owned(),
                ));
            }
        };

        validate_new_ident(new_name, target_ns)?;

        let mut edits_by_uri: BTreeMap<String, Vec<ByteRange>> = BTreeMap::new();
        match resolved {
            ResolvedTarget::Local {
                binder_id,
                name: old_name,
                def_span,
                owner_decl,
                kind,
                ..
            } => {
                if new_name != old_name {
                    check_local_rename_collision(
                        doc,
                        binder_id,
                        &old_name,
                        new_name,
                        owner_decl.as_ref(),
                    )?;
                }
                let decl_span = if kind == BinderKind::WhereBinding {
                    find_ident_span_in(&doc.text, def_span, &old_name)
                } else {
                    def_span
                };
                let list = edits_by_uri.entry(uri.to_owned()).or_default();
                list.push(decl_span);
                for r in doc.scope.refs_to_binder(binder_id) {
                    list.push(r.span);
                }
            }
            ResolvedTarget::TopLevel {
                module_id,
                namespace,
                name: old_name,
                ..
            } => {
                if let Some(snap) = ws {
                    if new_name != old_name {
                        check_workspace_top_level_collision(
                            snap, &module_id, namespace, &old_name, new_name, &self.docs,
                        )?;
                    }
                    for (mid, (label, mod_src, mod_ast)) in &snap.parsed {
                        let Some(mod_uri) = self.uri_for_workspace_module(snap, mid, label) else {
                            continue;
                        };
                        let mod_text = self
                            .docs
                            .get(&mod_uri)
                            .map_or(mod_src.as_str(), |d| d.text.as_str());
                        let mut spans = Vec::new();
                        if mid == &module_id {
                            spans.extend(find_top_level_decl_spans(
                                mod_text, mod_ast, namespace, &old_name,
                            ));
                        }
                        if let Some(mod_scope) = snap.scopes.get(mid) {
                            collect_matching_top_refs(
                                &mod_uri,
                                mod_text,
                                mod_ast,
                                mod_scope,
                                &module_id,
                                namespace,
                                &old_name,
                                &mut |_, _, sp| spans.push(sp),
                            );
                            collect_named_import_item_spans(
                                mod_text, mod_scope, &module_id, &old_name, &mut spans,
                            );
                        }
                        if !spans.is_empty() {
                            edits_by_uri.entry(mod_uri).or_default().extend(spans);
                        }
                    }
                } else {
                    if new_name != old_name {
                        check_standalone_top_level_collision(doc, namespace, &old_name, new_name)?;
                    }
                    let list = edits_by_uri.entry(uri.to_owned()).or_default();
                    list.extend(find_top_level_decl_spans(
                        &doc.text,
                        &doc.prefix.recovered,
                        namespace,
                        &old_name,
                    ));
                    collect_matching_top_refs(
                        uri,
                        &doc.text,
                        &doc.prefix.recovered,
                        &doc.scope,
                        &module_id,
                        namespace,
                        &old_name,
                        &mut |_, _, sp| list.push(sp),
                    );
                }
            }
            _ => {}
        }

        let mut changes_obj = Vec::new();
        for (target_uri, mut spans) in edits_by_uri {
            let target_text = self.lookup_text_for_uri(&target_uri, ws).unwrap_or("");
            spans.sort_by_key(|s| (s.start, s.end));
            spans.dedup();
            let text_edits: Vec<JsonValue> = spans
                .into_iter()
                .map(|sp| {
                    JsonValue::Object(vec![
                        (
                            "range".into(),
                            byte_range_to_lsp_range(target_text, sp.start, sp.end),
                        ),
                        ("newText".into(), JsonValue::String(new_name.to_owned())),
                    ])
                })
                .collect();
            changes_obj.push((target_uri, JsonValue::Array(text_edits)));
        }

        Ok(JsonValue::Object(vec![(
            "changes".into(),
            JsonValue::Object(changes_obj),
        )]))
    }

    fn lookup_text_for_uri<'a>(
        &'a self,
        uri: &str,
        ws: Option<&'a WorkspaceSnapshot>,
    ) -> Option<&'a str> {
        if let Some(doc) = self.docs.get(uri) {
            return Some(doc.text.as_str());
        }
        let snap = ws?;
        let target_path = uri_to_path(uri)
            .map(|p| normalize_overlay_path_with_provider(&p, self.provider.as_ref()))?;
        for (mid, path) in &snap.resolution.module_paths {
            if normalize_overlay_path_with_provider(path, self.provider.as_ref()) == target_path
                && let Some((_, src, _)) = snap.parsed.get(mid)
            {
                return Some(src.as_str());
            }
        }
        None
    }
}

fn validate_new_ident(new_name: &str, ns: Namespace) -> Result<(), (i32, String)> {
    if new_name.is_empty() || new_name == "_" {
        return Err((-32602, format!("invalid identifier `{new_name}`")));
    }
    if CORE_KEYWORDS.contains(&new_name) || DISALLOWED_KEYWORDS.contains(&new_name) {
        return Err((-32602, format!("`{new_name}` is a reserved keyword")));
    }
    let bytes = new_name.as_bytes();
    if !is_ident_byte(bytes[0]) || bytes[0].is_ascii_digit() || bytes[0] == b'\'' {
        return Err((-32602, format!("invalid identifier `{new_name}`")));
    }
    if !bytes.iter().all(|&b| is_ident_byte(b)) {
        return Err((-32602, format!("invalid identifier `{new_name}`")));
    }
    let needs_upper = matches!(
        ns,
        Namespace::Type | Namespace::Constructor | Namespace::Class | Namespace::Effect
    );
    if needs_upper && !bytes[0].is_ascii_uppercase() {
        return Err((
            -32602,
            format!("type/constructor/class/effect name `{new_name}` must start with uppercase"),
        ));
    }
    if !needs_upper && bytes[0].is_ascii_uppercase() {
        return Err((
            -32602,
            format!("value/field/operation name `{new_name}` must start with lowercase or `_`"),
        ));
    }
    Ok(())
}

fn check_local_rename_collision(
    doc: &DocumentState,
    binder_id: BinderId,
    old_name: &str,
    new_name: &str,
    owner_decl: Option<&TopLevelKey>,
) -> Result<(), (i32, String)> {
    let target_binder = doc
        .scope
        .binder(binder_id)
        .ok_or_else(|| (-32602, "binder not found".to_owned()))?;
    let target_refs = doc.scope.refs_to_binder(binder_id);

    // 1. Collision with another binder in the same function/owner scope (duplicate or shadowing).
    for other in &doc.scope.binders {
        if other.id == binder_id || other.name != new_name {
            continue;
        }
        let other_owner = find_enclosing_top_level(&doc.prefix.recovered, other.span);
        if owner_decl.is_some() && other_owner.as_ref() != owner_decl {
            continue;
        }
        if other.scope_depth == target_binder.scope_depth {
            return Err((
                -32602,
                format!("identifier `{new_name}` already bound in the same scope (E02108)"),
            ));
        }
        // Inner binder named `new_name` shadowing one of our references
        if other.scope_depth > target_binder.scope_depth
            && target_refs
                .iter()
                .any(|r| other.span.start <= r.span.start && r.span.end <= other.span.end)
        {
            return Err((
                -32602,
                format!(
                    "renaming `{old_name}` to `{new_name}` would be shadowed by inner `{new_name}`"
                ),
            ));
        }
        // Outer binder named `new_name` referenced inside our scope (would capture)
        if other.scope_depth < target_binder.scope_depth
            && doc.scope.refs_to_binder(other.id).iter().any(|r| {
                let in_where_or_fn = owner_decl.is_some()
                    && find_enclosing_top_level(&doc.prefix.recovered, r.span).as_ref()
                        == owner_decl;
                in_where_or_fn && r.span.start >= target_binder.span.start
            })
        {
            return Err((
                -32602,
                format!("renaming `{old_name}` to `{new_name}` would capture outer `{new_name}`"),
            ));
        }
    }

    // 2. Collision with top-level/imported/builtin symbol referenced inside the same owner declaration.
    for r in &doc.scope.refs {
        if owner_decl.is_some() && r.owner_decl.as_ref() != owner_decl {
            continue;
        }
        if r.name == new_name && !matches!(r.target, ScopeTarget::Local(_)) {
            return Err((
                -32602,
                format!("renaming `{old_name}` to `{new_name}` would shadow `{new_name}` in scope"),
            ));
        }
    }

    Ok(())
}

fn check_standalone_top_level_collision(
    doc: &DocumentState,
    ns: Namespace,
    old_name: &str,
    new_name: &str,
) -> Result<(), (i32, String)> {
    if doc
        .scope
        .top_levels
        .iter()
        .any(|t| t.namespace == ns && t.name == new_name)
    {
        return Err((
            -32602,
            format!("duplicate top-level declaration `{new_name}` (E02104)"),
        ));
    }
    if is_any_builtin_ident(new_name) {
        return Err((
            -32602,
            format!("`{new_name}` collides with built-in symbol"),
        ));
    }
    if doc.scope.binders.iter().any(|b| b.name == new_name)
        && doc.scope.refs.iter().any(|r| {
            matches!(&r.target, ScopeTarget::TopLevel(_, rns, rn) if *rns == ns && rn == old_name)
        })
    {
        return Err((
            -32602,
            format!("renaming `{old_name}` to `{new_name}` collides with local binder `{new_name}`"),
        ));
    }
    Ok(())
}

fn check_workspace_top_level_collision(
    snap: &WorkspaceSnapshot,
    owner_mod: &ModuleId,
    ns: Namespace,
    old_name: &str,
    new_name: &str,
    open_docs: &BTreeMap<String, DocumentState>,
) -> Result<(), (i32, String)> {
    if is_any_builtin_ident(new_name) {
        return Err((
            -32602,
            format!("`{new_name}` collides with built-in symbol"),
        ));
    }
    if let Some(owner_scope) = snap.scopes.get(owner_mod)
        && owner_scope
            .top_levels
            .iter()
            .any(|t| t.namespace == ns && t.name == new_name)
    {
        return Err((
            -32602,
            format!("duplicate top-level declaration `{new_name}` in `{owner_mod}` (E02104)"),
        ));
    }
    for (mid, mod_scope) in &snap.scopes {
        let uses_old = mod_scope.refs.iter().any(|r| {
            matches!(&r.target, ScopeTarget::TopLevel(rm, rns, rn) if rm == owner_mod && *rns == ns && rn == old_name)
        });
        if !uses_old {
            continue;
        }
        if mod_scope
            .top_levels
            .iter()
            .any(|t| t.namespace == ns && t.name == new_name)
        {
            return Err((
                -32602,
                format!("`{new_name}` collides with existing declaration in `{mid}` (E02104)"),
            ));
        }
        if mod_scope.binders.iter().any(|b| b.name == new_name) {
            return Err((
                -32602,
                format!(
                    "renaming `{old_name}` to `{new_name}` collides with local `{new_name}` in `{mid}`"
                ),
            ));
        }
    }
    let _ = open_docs;
    Ok(())
}

fn collect_named_import_item_spans(
    src: &str,
    scope: &ScopeIndex,
    target_mod: &ModuleId,
    sym_name: &str,
    out: &mut Vec<ByteRange>,
) {
    for imp in &scope.imports {
        if imp.is_empty || imp.resolved_module.as_ref() != Some(target_mod) {
            continue;
        }
        let snippet = src.get(imp.span.start..imp.span.end).unwrap_or("");
        if snippet.contains("::{") {
            for tok in crate::cst::tokens_in(src, imp.span) {
                if let LosslessTokKind::Word(w) = tok.kind
                    && w == sym_name
                {
                    out.push(ByteRange::new(
                        imp.span.start + tok.span.start,
                        imp.span.start + tok.span.end,
                    ));
                }
            }
        }
    }
}

// ============================================================================
// Code Actions (`textDocument/codeAction`)
// ============================================================================

impl LspServer {
    /// Returns inlay type hints of local binders in the requested range, both ends
    /// included, only when the buffer is the type-checked text (Emet ADR 0080).
    fn handle_inlay_hint(&self, params: Option<&JsonValue>) -> JsonValue {
        let hints = extract_text_doc_range(params)
            .and_then(|(uri, start, end)| {
                let doc = self.docs.get(uri)?;
                if doc.prefix.syntax_errors.has_errors(false) || !doc.has_fresh_snapshot() {
                    return None;
                }
                let art = doc.last_checked_artifacts.as_ref()?;
                let hints =
                    crate::inlay::inlay_hint_sites(&doc.prefix.module, &doc.text, &art.local_types)
                        .into_iter()
                        .filter_map(|site| {
                            let pos = doc.line_index.utf8_to_lsp_pos(&doc.text, site.offset);
                            (start <= pos && pos <= end).then(|| inlay_hint_json(pos, site))
                        })
                        .collect();
                Some(hints)
            })
            .unwrap_or_default();
        JsonValue::Array(hints)
    }

    fn handle_code_action(&self, params: Option<&JsonValue>) -> JsonValue {
        let Some(p) = params else {
            return JsonValue::Array(Vec::new());
        };
        let Some(uri) = p
            .get("textDocument")
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
        else {
            return JsonValue::Array(Vec::new());
        };
        let Some(doc) = self.docs.get(uri) else {
            return JsonValue::Array(Vec::new());
        };

        // Respect `context.only` when provided.
        if let Some(only) = p
            .get("context")
            .and_then(|c| c.get("only"))
            .and_then(JsonValue::as_array)
        {
            let allows_quickfix = only.iter().any(|k| {
                k.as_str()
                    .is_some_and(|s| s == "quickfix" || s.starts_with("quickfix."))
            });
            if !allows_quickfix {
                return JsonValue::Array(Vec::new());
            }
        }

        let req_range = extract_lsp_byte_range(&doc.text, p.get("range"));
        let mut actions = Vec::new();
        let mut seen_edits: BTreeSet<(usize, usize, String)> = BTreeSet::new();

        // 1. Live re-verified `E07101` (unused import) & `E02109` (unused where binding) removal.
        for diag in &doc.diagnostics {
            if !matches!(diag.code().as_str(), "E07101" | "E02109") {
                continue;
            }
            if let Some(rr) = req_range
                && !ranges_overlap(rr, diag.span().range)
            {
                continue;
            }
            let del_range = safe_line_deletion_range(&doc.text, diag.span().range);
            if seen_edits.insert((del_range.start, del_range.end, String::new())) {
                let edit = make_text_edit(&doc.text, del_range, String::new());
                let title = if diag.code().as_str() == "E07101" {
                    format!("Remove unused import ({})", diag.code())
                } else {
                    format!("Remove unused binding ({})", diag.code())
                };
                actions.push(make_quickfix_action(&title, uri, vec![edit]));
            }
        }

        // 2. Live `E07102` (unused parameter / pattern variable) `_<name>` quickfix
        //    triggered either by diagnostic overlap or direct cursor/range selection.
        for binder in doc.scope.unused_local_binders() {
            if let Some(rr) = req_range
                && !ranges_overlap(rr, binder.span)
            {
                continue;
            }
            let prefixed = format!("_{}", binder.name);
            if has_pattern_prefixed_collision(&doc.prefix.recovered, &doc.scope, binder, &prefixed)
            {
                continue;
            }
            let new_text = if is_punned_record_field_pat(
                &doc.text,
                &doc.prefix.recovered,
                binder.span,
                &binder.name,
            ) {
                format!("{} = {prefixed}", binder.name)
            } else {
                prefixed.clone()
            };
            if seen_edits.insert((binder.span.start, binder.span.end, new_text.clone())) {
                let edit = make_text_edit(&doc.text, binder.span, new_text);
                actions.push(make_quickfix_action(
                    &format!("Prefix unused `{}` with `_` (E07102)", binder.name),
                    uri,
                    vec![edit],
                ));
            }
        }

        JsonValue::Array(actions)
    }
}

fn extract_lsp_byte_range(text: &str, range_opt: Option<&JsonValue>) -> Option<ByteRange> {
    let r = range_opt?;
    let start = r.get("start")?;
    let end = r.get("end")?;
    let sl = usize::try_from(start.get("line")?.as_u64()?).ok()?;
    let sc = usize::try_from(start.get("character")?.as_u64()?).ok()?;
    let el = usize::try_from(end.get("line")?.as_u64()?).ok()?;
    let ec = usize::try_from(end.get("character")?.as_u64()?).ok()?;
    let s_byte = lsp_pos_to_utf8_offset(text, sl, sc);
    let e_byte = lsp_pos_to_utf8_offset(text, el, ec).max(s_byte);
    Some(ByteRange::new(s_byte, e_byte))
}

const fn ranges_overlap(a: ByteRange, b: ByteRange) -> bool {
    a.start <= b.end && b.start <= a.end
}

fn safe_line_deletion_range(text: &str, span: ByteRange) -> ByteRange {
    let start = span.start.min(text.len());
    let end = span.end.clamp(start, text.len());
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end_no_nl = text[end..].find('\n').map_or(text.len(), |i| end + i);
    let after_on_line = text[end..line_end_no_nl].trim_end_matches('\r');
    let before_on_line = &text[line_start..start];

    if before_on_line.trim().is_empty() && after_on_line.trim().is_empty() {
        let with_nl = if text.as_bytes().get(line_end_no_nl) == Some(&b'\n') {
            line_end_no_nl + 1
        } else {
            line_end_no_nl
        };
        ByteRange::new(line_start, with_nl)
    } else {
        span
    }
}

fn has_pattern_prefixed_collision(
    module: &Module,
    scope: &ScopeIndex,
    binder: &crate::scope::BinderInfo,
    prefixed: &str,
) -> bool {
    // Check if another binder in the same pattern / parameter group or same-depth scope has `prefixed`.
    if scope.binders.iter().any(|other| {
        other.id != binder.id
            && other.name == prefixed
            && other.scope_depth == binder.scope_depth
            && find_enclosing_top_level(module, other.span)
                == find_enclosing_top_level(module, binder.span)
    }) {
        return true;
    }

    // Also inspect the enclosing pattern / parameter list directly in AST.
    for decl in &module.decls {
        if let Decl::FunEq(eq) = &decl.node
            && decl.span.start <= binder.span.start
            && binder.span.end <= decl.span.end
        {
            if eq
                .params
                .iter()
                .any(|p| pattern_contains_span(&p.node, p.span, binder.span))
            {
                let mut names = Vec::new();
                for p in &eq.params {
                    collect_pattern_var_names(&p.node, &mut |n| names.push(n.to_owned()));
                }
                return names.iter().any(|n| n == prefixed);
            }
            if has_case_or_handle_pattern_collision(eq, binder.span, prefixed) {
                return true;
            }
        }
    }
    false
}

fn has_case_or_handle_pattern_collision(eq: &FunEq, target: ByteRange, prefixed: &str) -> bool {
    let mut found = false;
    match &eq.body {
        EqBody::Simple(e) => check_pat_collision_in_expr(&e.node, target, prefixed, &mut found),
        EqBody::With {
            scrutinee,
            branches,
        } => {
            check_pat_collision_in_expr(&scrutinee.node, target, prefixed, &mut found);
            for b in branches {
                if let EqBody::Simple(e) = &b.node.body {
                    check_pat_collision_in_expr(&e.node, target, prefixed, &mut found);
                }
            }
        }
        EqBody::Guarded(brs) => {
            for b in brs {
                check_pat_collision_in_expr(&b.node.body.node, target, prefixed, &mut found);
            }
        }
    }
    for wc in &eq.where_clauses {
        for item in &wc.node {
            if let WhereItem::Eq(weq) = &item.node
                && has_case_or_handle_pattern_collision(weq, target, prefixed)
            {
                return true;
            }
        }
    }
    found
}

fn check_pat_collision_in_expr(expr: &Expr, target: ByteRange, prefixed: &str, found: &mut bool) {
    if *found {
        return;
    }
    match expr {
        Expr::Case {
            scrutinee,
            branches,
        } => {
            check_pat_collision_in_expr(&scrutinee.node, target, prefixed, found);
            for b in branches {
                if pattern_contains_span(&b.node.pat.node, b.node.pat.span, target) {
                    let mut names = Vec::new();
                    collect_pattern_var_names(&b.node.pat.node, &mut |n| names.push(n.to_owned()));
                    if names.iter().any(|n| n == prefixed) {
                        *found = true;
                        return;
                    }
                }
                match &b.node.body {
                    EqBody::Simple(e) => {
                        check_pat_collision_in_expr(&e.node, target, prefixed, found)
                    }
                    EqBody::With {
                        scrutinee,
                        branches,
                    } => {
                        check_pat_collision_in_expr(&scrutinee.node, target, prefixed, found);
                        for wb in branches {
                            if let EqBody::Simple(e) = &wb.node.body {
                                check_pat_collision_in_expr(&e.node, target, prefixed, found);
                            }
                        }
                    }
                    EqBody::Guarded(gs) => {
                        for g in gs {
                            check_pat_collision_in_expr(&g.node.body.node, target, prefixed, found);
                        }
                    }
                }
            }
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            check_pat_collision_in_expr(&body.node, target, prefixed, found);
            for rc in return_clauses {
                if pattern_contains_span(&rc.node.pat.node, rc.node.pat.span, target) {
                    let mut names = Vec::new();
                    collect_pattern_var_names(&rc.node.pat.node, &mut |n| names.push(n.to_owned()));
                    if names.iter().any(|n| n == prefixed) {
                        *found = true;
                        return;
                    }
                }
                check_pat_collision_in_expr(&rc.node.body.node, target, prefixed, found);
            }
            for oc in op_clauses {
                if oc
                    .node
                    .params
                    .iter()
                    .any(|p| pattern_contains_span(&p.node, p.span, target))
                {
                    let mut names = Vec::new();
                    for p in &oc.node.params {
                        collect_pattern_var_names(&p.node, &mut |n| names.push(n.to_owned()));
                    }
                    if names.iter().any(|n| n == prefixed) {
                        *found = true;
                        return;
                    }
                }
                check_pat_collision_in_expr(&oc.node.body.node, target, prefixed, found);
            }
        }
        Expr::App(f, a) => {
            check_pat_collision_in_expr(&f.node, target, prefixed, found);
            check_pat_collision_in_expr(&a.node, target, prefixed, found);
        }
        Expr::BinOp { lhs, rhs, .. } => {
            check_pat_collision_in_expr(&lhs.node, target, prefixed, found);
            check_pat_collision_in_expr(&rhs.node, target, prefixed, found);
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            check_pat_collision_in_expr(&cond.node, target, prefixed, found);
            check_pat_collision_in_expr(&then_br.node, target, prefixed, found);
            check_pat_collision_in_expr(&else_br.node, target, prefixed, found);
        }
        Expr::Assume { cond, body } => {
            check_pat_collision_in_expr(&cond.node, target, prefixed, found);
            check_pat_collision_in_expr(&body.node, target, prefixed, found);
        }
        Expr::Lambda { params, body } => {
            for p in params {
                if pattern_contains_span(&p.node, p.span, target) {
                    let mut names = Vec::new();
                    for q in params {
                        collect_pattern_var_names(&q.node, &mut |n| names.push(n.to_owned()));
                    }
                    if names.iter().any(|n| n == prefixed) {
                        *found = true;
                        return;
                    }
                }
            }
            check_pat_collision_in_expr(&body.node, target, prefixed, found);
        }
        Expr::Tuple(xs) | Expr::List(xs) => {
            for x in xs {
                check_pat_collision_in_expr(&x.node, target, prefixed, found);
            }
        }
        _ => {}
    }
}

fn pattern_contains_span(pat: &Pattern, pat_span: ByteRange, target: ByteRange) -> bool {
    let _ = pat;
    pat_span.start <= target.start && target.end <= pat_span.end
}

fn is_punned_record_field_pat(src: &str, module: &Module, span: ByteRange, name: &str) -> bool {
    for decl in &module.decls {
        if let Decl::FunEq(eq) = &decl.node
            && eq
                .params
                .iter()
                .any(|p| pat_has_punned_field(&p.node, span, name, src))
        {
            return true;
        }
    }
    false
}

fn pat_has_punned_field(pat: &Pattern, span: ByteRange, name: &str, src: &str) -> bool {
    match pat {
        Pattern::Record { fields, .. } => fields.iter().any(|(fname, fpat)| {
            (fname == name
                && matches!(&fpat.node, Pattern::Var(v) if v == name)
                && fpat.span == span
                && !src[..span.start].trim_end().ends_with('='))
                || pat_has_punned_field(&fpat.node, span, name, src)
        }),
        Pattern::Lazy(inner) => pat_has_punned_field(&inner.node, span, name, src),
        Pattern::Tuple(xs) | Pattern::List(xs) => xs
            .iter()
            .any(|x| pat_has_punned_field(&x.node, span, name, src)),
        Pattern::Cons(h, t) => {
            pat_has_punned_field(&h.node, span, name, src)
                || pat_has_punned_field(&t.node, span, name, src)
        }
        Pattern::Con { args, .. } => args
            .iter()
            .any(|a| pat_has_punned_field(&a.node, span, name, src)),
        _ => false,
    }
}

fn make_text_edit(text: &str, range: ByteRange, new_text: String) -> JsonValue {
    JsonValue::Object(vec![
        (
            "range".into(),
            byte_range_to_lsp_range(text, range.start, range.end),
        ),
        ("newText".into(), JsonValue::String(new_text)),
    ])
}

fn make_quickfix_action(title: &str, uri: &str, edits: Vec<JsonValue>) -> JsonValue {
    JsonValue::Object(vec![
        ("title".into(), JsonValue::String(title.to_owned())),
        ("kind".into(), JsonValue::String("quickfix".into())),
        (
            "edit".into(),
            JsonValue::Object(vec![(
                "changes".into(),
                JsonValue::Object(vec![(uri.to_owned(), JsonValue::Array(edits))]),
            )]),
        ),
    ])
}

// ============================================================================
// Common JSON-RPC, URI, Span & Token Helpers
// ============================================================================

fn publish_diagnostics_notif(uri: &str, diags: &[Diagnostic], text: &str) -> JsonValue {
    let line_index = (!text.is_empty() && !diags.is_empty()).then(|| Utf16LineIndex::new(text));
    publish_diagnostics_notif_inner(uri, diags, text, line_index.as_ref())
}

fn publish_diagnostics_notif_indexed(
    uri: &str,
    diags: &[Diagnostic],
    text: &str,
    line_index: &Utf16LineIndex,
) -> JsonValue {
    publish_diagnostics_notif_inner(uri, diags, text, Some(line_index))
}

fn publish_diagnostics_notif_inner(
    uri: &str,
    diags: &[Diagnostic],
    text: &str,
    line_index: Option<&Utf16LineIndex>,
) -> JsonValue {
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
            } else if let Some(idx) = line_index {
                byte_range_to_lsp_range_indexed(text, idx, d.span().range.start, d.span().range.end)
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

fn make_location(uri: &str, text: &str, span: ByteRange) -> JsonValue {
    JsonValue::Object(vec![
        ("uri".into(), JsonValue::String(uri.to_owned())),
        (
            "range".into(),
            byte_range_to_lsp_range(text, span.start, span.end),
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
    let (sl, sc) = utf8_offset_to_lsp_pos(text, start);
    let (el, ec) = utf8_offset_to_lsp_pos(text, end.max(start));
    lsp_range_json(sl, sc, el, ec)
}

fn byte_range_to_lsp_range_indexed(
    text: &str,
    line_index: &Utf16LineIndex,
    start: usize,
    end: usize,
) -> JsonValue {
    let (sl, sc) = line_index.utf8_to_lsp_pos(text, start);
    let (el, ec) = line_index.utf8_to_lsp_pos(text, end.max(start));
    lsp_range_json(sl, sc, el, ec)
}

fn lsp_range_json(sl: usize, sc: usize, el: usize, ec: usize) -> JsonValue {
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

fn extract_text_doc_pos(params: Option<&JsonValue>) -> Option<(&str, usize, usize)> {
    let p = params?;
    let uri = p.get("textDocument")?.get("uri")?.as_str()?;
    let pos = p.get("position")?;
    let line = usize::try_from(pos.get("line")?.as_u64()?).ok()?;
    let ch = usize::try_from(pos.get("character")?.as_u64()?).ok()?;
    Some((uri, line, ch))
}

type LspPos = (usize, usize);

fn extract_lsp_pos(pos: &JsonValue) -> Option<LspPos> {
    let line = usize::try_from(pos.get("line")?.as_u64()?).ok()?;
    let ch = usize::try_from(pos.get("character")?.as_u64()?).ok()?;
    Some((line, ch))
}

fn extract_text_doc_range(params: Option<&JsonValue>) -> Option<(&str, LspPos, LspPos)> {
    let p = params?;
    let uri = p.get("textDocument")?.get("uri")?.as_str()?;
    let range = p.get("range")?;
    Some((
        uri,
        extract_lsp_pos(range.get("start")?)?,
        extract_lsp_pos(range.get("end")?)?,
    ))
}

fn inlay_hint_json((line, ch): LspPos, site: crate::inlay::InlayHintSite) -> JsonValue {
    let mut fields = vec![
        (
            "position".into(),
            JsonValue::Object(vec![
                ("line".into(), JsonValue::Number(line.to_string())),
                ("character".into(), JsonValue::Number(ch.to_string())),
            ]),
        ),
        ("label".into(), JsonValue::String(site.label)),
        ("kind".into(), JsonValue::Number("1".into())),
        ("paddingLeft".into(), JsonValue::Bool(true)),
    ];
    if let Some(tooltip) = site.tooltip {
        fields.push(("tooltip".into(), JsonValue::String(tooltip)));
    }
    JsonValue::Object(fields)
}

const fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'\''
}

fn token_at_offset_cached(
    tokens: &[LosslessToken],
    text: &str,
    offset: usize,
) -> Option<LosslessToken> {
    let clamped = floor_char_boundary(text, offset);
    let idx = tokens.partition_point(|t| t.span.start <= clamped);
    if idx > 0 {
        let tok = &tokens[idx - 1];
        if tok.span.start <= clamped && clamped < tok.span.end {
            if matches!(tok.kind, LosslessTokKind::Newline) {
                return None;
            }
            return Some(tok.clone());
        }
        if tok.span.start < clamped
            && clamped == tok.span.end
            && matches!(tok.kind, LosslessTokKind::Word(_))
        {
            return Some(tok.clone());
        }
    }
    None
}

#[derive(Default)]
struct PrefixSkipState {
    in_ann_head: bool,
    after_ann_name: bool,
    skip_ann_parens: usize,
    skip_pub_parens: usize,
    after_pub: bool,
}

impl PrefixSkipState {
    fn step(&mut self, kind: &LosslessTokKind) -> bool {
        if self.skip_ann_parens > 0 {
            match kind {
                LosslessTokKind::LParen => self.skip_ann_parens += 1,
                LosslessTokKind::RParen => self.skip_ann_parens -= 1,
                _ => {}
            }
            return true;
        }
        if self.in_ann_head {
            self.in_ann_head = false;
            if matches!(kind, LosslessTokKind::Word(_)) {
                self.after_ann_name = true;
            }
            return true;
        }
        if self.after_ann_name {
            self.after_ann_name = false;
            match kind {
                LosslessTokKind::LParen => {
                    self.skip_ann_parens = 1;
                    return true;
                }
                LosslessTokKind::Word(w) if w == "()" => {
                    return true;
                }
                _ => {}
            }
        }
        if matches!(kind, LosslessTokKind::At) && self.skip_pub_parens == 0 {
            self.in_ann_head = true;
            return true;
        }
        match kind {
            LosslessTokKind::Word(w) if w == "pub" && self.skip_pub_parens == 0 => {
                self.after_pub = true;
                true
            }
            LosslessTokKind::LParen if self.after_pub => {
                self.skip_pub_parens += 1;
                true
            }
            LosslessTokKind::RParen if self.skip_pub_parens > 0 => {
                self.skip_pub_parens -= 1;
                if self.skip_pub_parens == 0 {
                    self.after_pub = false;
                }
                true
            }
            _ if self.skip_pub_parens > 0 => true,
            _ => {
                self.after_pub = false;
                false
            }
        }
    }
}

fn find_ident_span_in_tokens(
    tokens: &[LosslessToken],
    container: ByteRange,
    ident: &str,
) -> Option<ByteRange> {
    let start_idx = tokens.partition_point(|t| t.span.start < container.start);
    let mut skip = PrefixSkipState::default();
    for tok in &tokens[start_idx..] {
        if tok.span.start >= container.end {
            break;
        }
        if skip.step(&tok.kind) {
            continue;
        }
        if let LosslessTokKind::Word(w) = &tok.kind {
            if matches!(
                w.as_str(),
                "data" | "type" | "class" | "effect" | "instance" | "lazy"
            ) && w != ident
            {
                continue;
            }
            if w == ident {
                return Some(tok.span);
            }
        }
    }
    None
}

fn find_ident_span_in(source: &str, container: ByteRange, ident: &str) -> ByteRange {
    let slice = source.get(container.start..container.end).unwrap_or("");
    let toks = crate::cst::tokens_in(source, container);
    find_ident_span_in_tokens(&toks, ByteRange::new(0, slice.len()), ident)
        .map_or(container, |rel| {
            ByteRange::new(container.start + rel.start, container.start + rel.end)
        })
}

fn is_any_builtin_ident(name: &str) -> bool {
    prelude_exports().iter().any(|s| s.name == name)
        || BUILTIN_HOST_OPS
            .iter()
            .chain(BUILTIN_TEST_OPS.iter())
            .any(|s| s.effect == name || s.op == name)
        || matches!(
            name,
            "Nat"
                | "Int"
                | "Rat"
                | "Float"
                | "Double"
                | "Bool"
                | "Unit"
                | "Char"
                | "String"
                | "Symbol"
                | "Ordering"
                | "Bytes"
                | "ByteString"
                | "Text"
                | "Word"
                | "List"
                | "Maybe"
                | "NonEmpty"
                | "Set"
                | "Either"
                | "Map"
                | "IntMap"
                | "IntSet"
                | "Seq"
                | "ViewL"
                | "ViewR"
                | "Tree"
                | "Forest"
                | "Graph"
                | "Array"
                | "DenseArray"
                | "STRef"
                | "STArray"
                | "MutRef"
                | "MutArray"
                | "Vec"
                | "Fin"
                | "Proxy"
                | "EqType"
                | "True"
                | "False"
                | "Nothing"
                | "Just"
                | "Left"
                | "Right"
                | "LT"
                | "EQ"
                | "GT"
                | "Eq"
                | "Ord"
                | "Ix"
                | "Show"
                | "Read"
                | "Enum"
                | "Bounded"
                | "Num"
                | "Real"
                | "Integral"
                | "Fractional"
                | "RealFrac"
                | "Semigroup"
                | "Monoid"
                | "Functor"
                | "Applicative"
                | "Monad"
                | "MonadFail"
                | "Foldable"
                | "Traversable"
                | "not"
                | "eq"
                | "compare"
                | "show"
                | "otherwise"
        )
        || crate::stdlib::TYPECLASSOPEDIA_CLASS_NAMES.contains(&name)
}

fn uppercase_windows_drive(path: &str) -> String {
    if has_windows_drive_prefix(path)
        && (path.len() == 2 || matches!(path.as_bytes()[2], b'/' | b'\\'))
    {
        format!("{}{}", path[..1].to_ascii_uppercase(), &path[1..])
    } else {
        path.to_owned()
    }
}

fn path_to_uri_with_scheme(raw_path: &str, uri_scheme: &str) -> String {
    let norm = normalize_windows_path_str(raw_path);
    if uri_scheme == "mem:///" {
        return format!("mem:///{}", norm.trim_start_matches('/'));
    }
    let norm = uppercase_windows_drive(&norm);
    if norm.starts_with('/') {
        format!("file://{norm}")
    } else {
        format!("file:///{norm}")
    }
}

/// Converts a filesystem path string (including Windows `\\?\` verbatim paths)
/// into a `/`-normalized `file://` URI (e.g. `file:///C:/work/pkg/src/Main.emet`).
#[must_use]
pub fn path_to_file_uri_str(raw_path: &str) -> String {
    path_to_uri_with_scheme(raw_path, "file://")
}

/// Converts a `file://` or `mem:///` LSP URI into a `/`-normalized path string,
/// stripping the leading `/` on Windows drive-letter URIs (`file:///C:/...`).
#[must_use]
pub fn file_uri_to_path_str(uri: &str) -> Option<String> {
    if let Some(raw) = uri.strip_prefix("mem:///") {
        let decoded = percent_decode(raw);
        if decoded.is_empty() {
            return None;
        }
        return Some(normalize_windows_path_str(&decoded));
    }
    let raw = uri
        .strip_prefix("file://localhost")
        .or_else(|| uri.strip_prefix("file://"))?;
    let decoded = percent_decode(raw);
    if decoded.is_empty() {
        return None;
    }
    let normalized = normalize_windows_path_str(&decoded);
    if let Some(after_slash) = normalized.strip_prefix('/')
        && has_windows_drive_prefix(after_slash)
        && (after_slash.len() == 2 || after_slash.as_bytes()[2] == b'/')
    {
        return Some(uppercase_windows_drive(after_slash));
    }
    Some(uppercase_windows_drive(&normalized))
}

fn uri_to_path(uri: &str) -> Option<PathBuf> {
    file_uri_to_path_str(uri).map(PathBuf::from)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn render_type_expr(ty: &TypeExpr) -> String {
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
        TypeExpr::Fun {
            param, effect, ret, ..
        } => {
            let eff = effect.as_ref().map_or_else(String::new, |r| {
                if r.is_empty() {
                    String::new()
                } else {
                    let mut items: Vec<String> = r
                        .effects
                        .iter()
                        .map(|e| render_type_expr(&e.node))
                        .collect();
                    if let Some(tail) = &r.tail {
                        items.push(format!("| {}", tail.node));
                    }
                    format!("<{}> ", items.join(", "))
                }
            });
            format!(
                "{} -> {eff}{}",
                render_type_expr(&param.node),
                render_type_expr(&ret.node)
            )
        }
        TypeExpr::DepFun {
            param_name,
            param,
            ret,
            ..
        } => format!(
            "({param_name} :: {}) -> {}",
            render_type_expr(&param.node),
            render_type_expr(&ret.node)
        ),
        TypeExpr::Lazy(inner) => format!("lazy {}", render_type_expr(&inner.node)),
        // Emet ADR 0076.
        TypeExpr::Forall { binders, ty } => {
            let names: Vec<String> = binders
                .iter()
                .map(|b| match &b.kind {
                    Some(k) => format!("({} :: {})", b.name, render_kind_expr(&k.node)),
                    None => b.name.clone(),
                })
                .collect();
            format!(
                "(forall {}. {})",
                names.join(" "),
                render_type_expr(&ty.node)
            )
        }
        // Emet ADR 0077.
        TypeExpr::RowArg(row) => format!("({})", render_effect_row(row)),
        _ => "_".to_owned(),
    }
}

/// `<E1, E2 | e>`, `<|e>` or `<>`.
fn render_effect_row(row: &crate::syntax::EffectRowExpr) -> String {
    let items: Vec<String> = row
        .effects
        .iter()
        .map(|e| render_type_expr(&e.node))
        .collect();
    match &row.tail {
        Some(t) if items.is_empty() => format!("<|{}>", t.node),
        Some(t) => format!("<{} | {}>", items.join(", "), t.node),
        None => format!("<{}>", items.join(", ")),
    }
}

fn render_kind_expr(k: &crate::syntax::KindExpr) -> String {
    match k {
        crate::syntax::KindExpr::Star => "*".to_owned(),
        crate::syntax::KindExpr::Row => "Row".to_owned(),
        crate::syntax::KindExpr::Value(v) | crate::syntax::KindExpr::Var(v) => v.clone(),
        crate::syntax::KindExpr::Arrow(a, b) => match &a.node {
            crate::syntax::KindExpr::Arrow(..) => {
                format!(
                    "({}) -> {}",
                    render_kind_expr(&a.node),
                    render_kind_expr(&b.node)
                )
            }
            _ => format!(
                "{} -> {}",
                render_kind_expr(&a.node),
                render_kind_expr(&b.node)
            ),
        },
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

// ============================================================================
// JSON-RPC Framing (`--stdio`)
// ============================================================================

/// Entry point for `emet lsp`.
pub fn run_lsp_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let stdin = io::stdin();
    run_lsp_with_io(args, stdin.lock(), stdout, stderr)
}

enum FrameReadResult {
    Eof,
    Message(String),
    Error(i32, String),
}

/// Testable LSP stdio loop with explicit input reader.
pub fn run_lsp_with_io<R: BufRead>(
    args: &[String],
    mut input: R,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let mut profile = false;
    let mut profile_json = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                let _ = stdout.write_all(LSP_HELP.as_bytes());
                let _ = stdout.flush();
                return 0;
            }
            "--stdio" => {}
            opt if parse_profile_flag(opt, &mut profile, &mut profile_json) => {}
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

    let profile_mode = ProfileMode::from_flags(profile, profile_json);
    let mut server = LspServer::new();
    if profile_mode.is_enabled() {
        server.set_profiling(true);
    }
    while !server.exited {
        let payload = match read_lsp_frame(&mut input) {
            FrameReadResult::Eof => break,
            FrameReadResult::Error(code, msg) => {
                send_lsp_message(stdout, &json_error(JsonValue::Null, code, msg));
                break;
            }
            FrameReadResult::Message(p) => p,
        };
        let msg = match parse_json(&payload) {
            Ok(v) => v,
            Err(err) => {
                send_lsp_message(
                    stdout,
                    &json_error(JsonValue::Null, -32700, format!("parse error: {err}")),
                );
                continue;
            }
        };
        for resp in server.handle_message(&msg) {
            if profile_mode.is_enabled() {
                let ser_timer = ProfileTimer::start();
                let encoded = render_json(&resp);
                let _ = write!(stdout, "Content-Length: {}\r\n\r\n{encoded}", encoded.len());
                let _ = stdout.flush();
                if let Some(prof) = server.profile.as_mut() {
                    prof.json_serialize_us = prof
                        .json_serialize_us
                        .saturating_add(ser_timer.elapsed_us());
                }
            } else {
                send_lsp_message(stdout, &resp);
            }
        }
    }

    if let Some(prof) = server.profile_report() {
        write_profile_stderr(profile_mode, prof, stderr);
    }

    server.exit_code
}

fn send_lsp_message(stdout: &mut dyn Write, msg: &JsonValue) {
    let encoded = render_json(msg);
    let _ = write!(stdout, "Content-Length: {}\r\n\r\n{encoded}", encoded.len());
    let _ = stdout.flush();
}

fn read_lsp_frame<R: BufRead>(input: &mut R) -> FrameReadResult {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    let mut saw_header = false;
    loop {
        line.clear();
        let Ok(n) = input.read_line(&mut line) else {
            return FrameReadResult::Eof;
        };
        if n == 0 {
            return FrameReadResult::Eof;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if saw_header {
                break;
            }
            continue;
        }
        saw_header = true;
        if let Some((name, val)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = val.trim().parse::<usize>().ok();
        }
    }
    let Some(len) = content_length else {
        return FrameReadResult::Error(
            -32600,
            "missing or invalid Content-Length header".to_owned(),
        );
    };
    if len > MAX_LSP_FRAME_BYTES {
        return FrameReadResult::Error(
            -32600,
            format!("LSP frame size {len} exceeds maximum of {MAX_LSP_FRAME_BYTES} bytes"),
        );
    }
    let mut buf = vec![0u8; len];
    if input.read_exact(&mut buf).is_err() {
        return FrameReadResult::Eof;
    }
    match String::from_utf8(buf) {
        Ok(s) => FrameReadResult::Message(s),
        Err(_) => FrameReadResult::Error(-32700, "invalid UTF-8 in LSP frame payload".to_owned()),
    }
}

#[cfg(test)]
mod adr0139_tests {
    use super::LspServer;
    use crate::json::JsonValue;
    use crate::lint::lint_source;
    use std::collections::BTreeSet;

    fn notif(method: &str, params: JsonValue) -> JsonValue {
        JsonValue::Object(vec![
            ("jsonrpc".into(), JsonValue::String("2.0".into())),
            ("method".into(), JsonValue::String(method.to_owned())),
            ("params".into(), params),
        ])
    }

    fn pos(line: usize, ch: usize) -> JsonValue {
        JsonValue::Object(vec![
            ("line".into(), JsonValue::Number(line.to_string())),
            ("character".into(), JsonValue::Number(ch.to_string())),
        ])
    }

    fn lsp_codes(out: &[JsonValue], uri: &str) -> BTreeSet<String> {
        out.iter()
            .rev()
            .find(|n| {
                n.get("method").and_then(JsonValue::as_str)
                    == Some("textDocument/publishDiagnostics")
                    && n.get("params")
                        .and_then(|p| p.get("uri"))
                        .and_then(JsonValue::as_str)
                        == Some(uri)
            })
            .and_then(|n| n.get("params"))
            .and_then(|p| p.get("diagnostics"))
            .and_then(JsonValue::as_array)
            .expect("publishDiagnostics for the document")
            .iter()
            .filter_map(|d| d.get("code").and_then(JsonValue::as_str))
            .filter(|c| matches!(*c, "E07101" | "E07103"))
            .map(str::to_owned)
            .collect()
    }

    fn lint_codes(source: &str) -> BTreeSet<String> {
        lint_source("adr0139.emet", source)
            .resolve()
            .iter()
            .map(|d| d.code().as_str().to_owned())
            .filter(|c| matches!(c.as_str(), "E07101" | "E07103"))
            .collect()
    }

    /// ADR 0139 I5, A2: 言語サーバーと lint の E07101 と E07103 が一致する
    #[test]
    fn adr0139_i5_a2_lsp_and_lint_agree_on_doctest_uses() {
        let sources = [
            "import std::String::{trim}\n\n-- >>> trim \"  a  \"\n-- \"a\"\n",
            "import std::String::{trim}\n\n-- >>> 1 + 1\n-- 2\n",
            "helper :: Int -> Int\nhelper n = n + 1\n\n-- >>> helper 1\n-- 2\n",
        ];
        for (i, source) in sources.iter().enumerate() {
            let uri = format!("file:///adr0139_i5_{i}.emet");
            let mut lsp = LspServer::new();
            let out = lsp.handle_message(&notif(
                "textDocument/didOpen",
                JsonValue::Object(vec![(
                    "textDocument".into(),
                    JsonValue::Object(vec![
                        ("uri".into(), JsonValue::String(uri.clone())),
                        ("languageId".into(), JsonValue::String("emet".into())),
                        ("version".into(), JsonValue::Number("1".into())),
                        ("text".into(), JsonValue::String((*source).to_owned())),
                    ]),
                )]),
            ));
            assert_eq!(lsp_codes(&out, &uri), lint_codes(source), "{source:?}");
        }
        assert!(lint_codes(sources[0]).is_empty());
        assert!(lint_codes(sources[1]).contains("E07101"));
        assert!(lint_codes(sources[2]).is_empty());

        let removes_import = |source: &str| {
            code_action_titles(source)
                .iter()
                .any(|t| t.starts_with("Remove unused import"))
        };
        assert!(!removes_import(sources[0]));
        assert!(removes_import(sources[1]));
    }

    fn code_action_titles(source: &str) -> Vec<String> {
        let uri = "file:///adr0139_a2.emet";
        let mut lsp = LspServer::new();
        lsp.handle_message(&notif(
            "textDocument/didOpen",
            JsonValue::Object(vec![(
                "textDocument".into(),
                JsonValue::Object(vec![
                    ("uri".into(), JsonValue::String(uri.to_owned())),
                    ("languageId".into(), JsonValue::String("emet".into())),
                    ("version".into(), JsonValue::Number("1".into())),
                    ("text".into(), JsonValue::String(source.to_owned())),
                ]),
            )]),
        ));
        let resp = lsp.handle_message(&JsonValue::Object(vec![
            ("jsonrpc".into(), JsonValue::String("2.0".into())),
            ("id".into(), JsonValue::Number("2".into())),
            (
                "method".into(),
                JsonValue::String("textDocument/codeAction".into()),
            ),
            (
                "params".into(),
                JsonValue::Object(vec![
                    (
                        "textDocument".into(),
                        JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.into()))]),
                    ),
                    (
                        "range".into(),
                        JsonValue::Object(vec![
                            ("start".into(), pos(0, 0)),
                            ("end".into(), pos(0, 26)),
                        ]),
                    ),
                    (
                        "context".into(),
                        JsonValue::Object(vec![(
                            "diagnostics".into(),
                            JsonValue::Array(Vec::new()),
                        )]),
                    ),
                ]),
            ),
        ]));
        resp.iter()
            .find_map(|r| r.get("result").and_then(JsonValue::as_array))
            .into_iter()
            .flatten()
            .filter_map(|a| a.get("title").and_then(JsonValue::as_str))
            .map(str::to_owned)
            .collect()
    }
}
