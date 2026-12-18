//! `emet.toml` manifest parser, schema validator, and package root discovery.
//!
//! Implements ADR 0002 project manifest requirements without external crate
//! dependencies by providing a clean TOML subset parser with exact UTF-8 source
//! spans and deterministic `DiagnosticBag` error collection.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::vfs::{
    OsSourceProvider, SourceProvider, display_path_slashes, has_windows_drive_prefix,
};

const CODE_MISSING_MANIFEST: DiagnosticCode = DiagnosticCode::from_static("E03003");
const CODE_TOML_SYNTAX: DiagnosticCode = DiagnosticCode::from_static("E03004");
const CODE_MANIFEST_SCHEMA: DiagnosticCode = DiagnosticCode::from_static("E03005");

const MANIFEST_FILENAME: &str = "emet.toml";

/// Maximum nesting depth for TOML arrays, inline tables, and dotted key tables.
pub const MAX_TOML_DEPTH: usize = 128;

const RESERVED_PACKAGE_NAMES: &[&str] = &["std", "hs", "package", "self", "super", "crate"];

/// A TOML value annotated with its UTF-8 source span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spanned<T> {
    pub value: T,
    pub span: Span,
}

impl<T> Spanned<T> {
    /// Wraps a value with its source span.
    #[must_use]
    pub const fn new(value: T, span: Span) -> Self {
        Self { value, span }
    }
}

/// Supported TOML value subset for `emet.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TomlValue {
    String(String),
    Integer(i64),
    Boolean(bool),
    Array(Vec<Spanned<TomlValue>>),
    Table(BTreeMap<String, Spanned<TomlValue>>),
}

impl TomlValue {
    const fn type_name(&self) -> &'static str {
        match self {
            Self::String(_) => "string",
            Self::Integer(_) => "integer",
            Self::Boolean(_) => "boolean",
            Self::Array(_) => "array",
            Self::Table(_) => "table",
        }
    }
}

/// Parsed and schema-validated `emet.toml` project manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmetManifest {
    pub package: PackageConfig,
    pub targets: TargetsConfig,
    pub dependencies: BTreeMap<String, DependencySpec>,
    pub test: TestConfig,
}

/// `[package]` section of `emet.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageConfig {
    pub name: String,
    pub version: String,
    pub edition: Option<String>,
    pub entry: Option<String>,
}

/// `[targets]` section of `emet.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetsConfig {
    pub default: Option<String>,
    pub supported: Vec<String>,
    pub tail_call: bool,
    pub opt: bool,
    pub wasm_compiler: bool,
}

impl Default for TargetsConfig {
    fn default() -> Self {
        Self {
            default: None,
            supported: Vec::new(),
            tail_call: true,
            opt: true,
            wasm_compiler: false,
        }
    }
}

/// Language of a declared dependency package inside `[dependencies]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DependencyLang {
    #[default]
    Emet,
    Haskell,
}

/// Dependency declaration inside `[dependencies]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencySpec {
    pub version: Option<String>,
    pub path: Option<String>,
    pub lang: Option<DependencyLang>,
}

/// `[test]` section of `emet.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestConfig {
    pub jobs: Option<u64>,
    pub seed: Option<u64>,
    pub timings_file: Option<String>,
    pub timeout_ms: Option<u64>,
    pub doctests: bool,
}

impl Default for TestConfig {
    fn default() -> Self {
        Self {
            jobs: None,
            seed: None,
            timings_file: None,
            timeout_ms: None,
            doctests: true,
        }
    }
}

impl EmetManifest {
    /// Parses and validates an `emet.toml` source string.
    pub fn parse(file: &str, source: &str) -> Result<Self, DiagnosticBag> {
        let root_table = parse_toml(file, source)?;
        validate_manifest(file, source, &root_table)
    }

    /// Reads and validates `emet.toml` inside `root_dir`.
    pub fn load_from_dir(root_dir: &Path) -> Result<Self, DiagnosticBag> {
        Self::load_with_provider(root_dir, &OsSourceProvider::new())
    }

    /// Reads and validates `emet.toml` inside `root_dir` via `provider`.
    pub fn load_with_provider(
        root_dir: &Path,
        provider: &dyn SourceProvider,
    ) -> Result<Self, DiagnosticBag> {
        let manifest_path = provider.join(root_dir, Path::new(MANIFEST_FILENAME));
        let source = match provider.read_file(&manifest_path) {
            Ok(text) => text,
            Err(err) => {
                let mut bag = DiagnosticBag::new();
                bag.push(
                    Diagnostic::error(
                        CODE_MISSING_MANIFEST,
                        Span::new(MANIFEST_FILENAME, 1, 1, ByteRange::new(0, 0)),
                        format!("failed to read `{}`: {err}", manifest_path.display()),
                    )
                    .with_help("ensure `emet.toml` exists and is readable UTF-8"),
                );
                return Err(bag);
            }
        };
        Self::parse(MANIFEST_FILENAME, &source)
    }

    /// Returns the configured relative entry path, defaulting to `"src/main.emet"`.
    #[must_use]
    pub fn entry_relative_path(&self) -> &str {
        self.package.entry.as_deref().unwrap_or("src/main.emet")
    }

    /// Resolves the package root source file relative to `root_dir`, rejecting
    /// absolute paths, parent traversal (`..`), and symlinks escaping `root_dir`.
    ///
    /// When `[package].entry` is omitted, checks `src/main.emet` first and falls
    /// back to `src/lib.emet` if present on disk.
    pub fn resolve_entry_file(&self, root_dir: &Path) -> Result<PathBuf, DiagnosticBag> {
        self.resolve_entry_file_with_provider(root_dir, &OsSourceProvider::new())
    }

    /// Resolves the package root source file relative to `root_dir` via `provider`.
    pub fn resolve_entry_file_with_provider(
        &self,
        root_dir: &Path,
        provider: &dyn SourceProvider,
    ) -> Result<PathBuf, DiagnosticBag> {
        let make_err = |msg: String| {
            let mut bag = DiagnosticBag::new();
            bag.push(Diagnostic::error(
                CODE_MANIFEST_SCHEMA,
                Span::new(MANIFEST_FILENAME, 1, 1, ByteRange::new(0, 0)),
                msg,
            ));
            bag
        };

        if let Some(entry) = &self.package.entry {
            if !is_valid_relative_path(entry) {
                return Err(make_err(format!(
                    "invalid `package.entry` path `{entry}` (must be a relative path inside the package root)"
                )));
            }
            let canon_root = provider.canonicalize(root_dir).map_err(|err| {
                make_err(format!(
                    "failed to canonicalize package root `{}`: {err}",
                    root_dir.display()
                ))
            })?;
            return provider
                .resolve_contained(&canon_root, Path::new(entry))
                .map_err(|reason| {
                    make_err(format!("invalid `package.entry` path `{entry}`: {reason}"))
                });
        }

        let canon_root = provider.canonicalize(root_dir).map_err(|err| {
            make_err(format!(
                "failed to canonicalize package root `{}`: {err}",
                root_dir.display()
            ))
        })?;
        let main_path = provider
            .resolve_contained(&canon_root, Path::new("src/main.emet"))
            .map_err(|reason| {
                make_err(format!("invalid default entry `src/main.emet`: {reason}"))
            })?;
        if provider.is_file(&main_path) {
            return Ok(main_path);
        }
        let lib_path = provider
            .resolve_contained(&canon_root, Path::new("src/lib.emet"))
            .map_err(|reason| {
                make_err(format!("invalid default entry `src/lib.emet`: {reason}"))
            })?;
        if provider.is_file(&lib_path) {
            return Ok(lib_path);
        }
        Ok(main_path)
    }
}

/// Walks ancestors from `start_dir` to find the nearest directory containing `emet.toml`.
///
/// The returned path is canonicalized when possible so project resolution does
/// not depend on the caller's working directory representation.
pub fn find_manifest_root(start_dir: &Path) -> Result<PathBuf, DiagnosticBag> {
    find_manifest_root_with_provider(start_dir, &OsSourceProvider::new())
}

/// Walks ancestors from `start_dir` via `provider` to find the nearest directory containing `emet.toml`.
pub fn find_manifest_root_with_provider(
    start_dir: &Path,
    provider: &dyn SourceProvider,
) -> Result<PathBuf, DiagnosticBag> {
    let base = if provider.is_file(start_dir) {
        start_dir.parent().unwrap_or(start_dir)
    } else {
        start_dir
    };

    let search_start = provider
        .canonicalize(base)
        .unwrap_or_else(|_| base.to_path_buf());
    for candidate in search_start.ancestors() {
        if provider.is_file(&provider.join(candidate, Path::new(MANIFEST_FILENAME))) {
            let canonical = provider
                .canonicalize(candidate)
                .unwrap_or_else(|_| candidate.to_path_buf());
            return Ok(canonical);
        }
    }

    let mut bag = DiagnosticBag::new();
    bag.push(
        Diagnostic::error(
            CODE_MISSING_MANIFEST,
            Span::new(display_path_slashes(start_dir), 1, 1, ByteRange::new(0, 0)),
            format!(
                "could not find `{MANIFEST_FILENAME}` in `{}` or any parent directory",
                start_dir.display()
            ),
        )
        .with_help("run inside an Emet package directory containing `emet.toml`"),
    );
    Err(bag)
}

/// Parses a TOML subset document into a root table of spanned values.
pub fn parse_toml(
    file: &str,
    source: &str,
) -> Result<BTreeMap<String, Spanned<TomlValue>>, DiagnosticBag> {
    let mut parser = TomlParser::new(file, source);
    parser.parse_document()
}

struct TomlParser<'a> {
    file: &'a str,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    bag: DiagnosticBag,
    root: BTreeMap<String, Spanned<TomlValue>>,
    explicit_tables: BTreeSet<Vec<String>>,
    current_table: Vec<String>,
}

impl<'a> TomlParser<'a> {
    fn new(file: &'a str, src: &'a str) -> Self {
        Self {
            file,
            src,
            bytes: src.as_bytes(),
            pos: 0,
            bag: DiagnosticBag::new(),
            root: BTreeMap::new(),
            explicit_tables: BTreeSet::new(),
            current_table: Vec::new(),
        }
    }

    fn parse_document(&mut self) -> Result<BTreeMap<String, Spanned<TomlValue>>, DiagnosticBag> {
        if self.src.starts_with('\u{FEFF}') {
            self.push_syntax_error(0, 3, "unexpected UTF-8 BOM at start of `emet.toml`");
            self.pos = 3;
        }

        while !self.is_eof() {
            self.skip_ws_and_comments();
            if self.consume_newline() || self.is_eof() {
                continue;
            }

            if self.peek() == Some(b'[') {
                self.parse_table_header();
            } else {
                self.parse_key_value_line();
            }
        }

        if self.bag.has_errors(false) {
            Err(std::mem::take(&mut self.bag))
        } else {
            Ok(std::mem::take(&mut self.root))
        }
    }

    fn parse_table_header(&mut self) {
        let start = self.pos;
        self.pos += 1; // '['
        if self.peek() == Some(b'[') {
            self.push_syntax_error(
                start,
                self.pos + 1,
                "array of tables `[[...]]` is not supported in `emet.toml`",
            );
            self.skip_to_eol();
            return;
        }

        self.skip_inline_ws();
        let Some(path) = self.parse_dotted_key() else {
            self.skip_to_eol();
            return;
        };
        self.skip_inline_ws();

        if self.peek() != Some(b']') {
            self.push_syntax_error(
                start,
                self.pos.max(start + 1),
                "unterminated table header (expected `]`)",
            );
            self.skip_to_eol();
            return;
        }
        self.pos += 1; // ']'
        let end = self.pos;

        self.skip_ws_and_comments();
        if !self.is_eof() && !self.at_newline() {
            self.push_syntax_error(
                self.pos,
                self.pos + 1,
                "unexpected trailing tokens after table header",
            );
            self.skip_to_eol();
            return;
        }
        self.consume_newline();

        let key_names: Vec<String> = path.iter().map(|s| s.value.clone()).collect();
        if !self.explicit_tables.insert(key_names.clone()) {
            self.push_syntax_error(
                start,
                end,
                format!("duplicate table `[{}]`", key_names.join(".")),
            );
            return;
        }

        let header_span = self.span(start, end);
        if self.ensure_table_path(&path, header_span, true) {
            self.current_table = key_names;
        }
    }

    fn parse_key_value_line(&mut self) {
        let Some(rel_path) = self.parse_dotted_key() else {
            self.skip_to_eol();
            return;
        };
        self.skip_inline_ws();

        if self.peek() != Some(b'=') {
            let err_start = self.pos;
            self.push_syntax_error(
                err_start,
                (err_start + 1).min(self.bytes.len()),
                "expected `=` after key",
            );
            self.skip_to_eol();
            return;
        }
        self.pos += 1; // '='
        self.skip_inline_ws();

        let Some(value) = self.parse_value(0) else {
            self.skip_to_eol();
            return;
        };

        self.skip_ws_and_comments();
        if !self.is_eof() && !self.at_newline() {
            self.push_syntax_error(
                self.pos,
                self.pos + 1,
                "unexpected trailing tokens after value",
            );
            self.skip_to_eol();
            return;
        }
        self.consume_newline();

        let full_path: Vec<Spanned<String>> = self
            .current_table
            .iter()
            .map(|seg| Spanned::new(seg.clone(), value.span.clone()))
            .chain(rel_path)
            .collect();
        self.insert_path(&full_path, value);
    }

    fn ensure_table_path(
        &mut self,
        path: &[Spanned<String>],
        header_span: Span,
        is_explicit_header: bool,
    ) -> bool {
        if path.len() > MAX_TOML_DEPTH {
            let s = path.first().map_or(0, |p| p.span.range.start);
            let e = path.last().map_or(s, |p| p.span.range.end);
            self.push_syntax_error(
                s,
                e,
                format!("TOML table nesting depth exceeds maximum of {MAX_TOML_DEPTH}"),
            );
            return false;
        }
        if let Err((s, e, msg)) =
            ensure_table_recursive(&mut self.root, path, &header_span, is_explicit_header)
        {
            self.push_syntax_error(s, e, msg);
            false
        } else {
            true
        }
    }

    fn insert_path(&mut self, path: &[Spanned<String>], value: Spanned<TomlValue>) {
        if path.len() > MAX_TOML_DEPTH {
            let s = path.first().map_or(0, |p| p.span.range.start);
            let e = path.last().map_or(s, |p| p.span.range.end);
            self.push_syntax_error(
                s,
                e,
                format!("TOML key nesting depth exceeds maximum of {MAX_TOML_DEPTH}"),
            );
            return;
        }
        if let Err((s, e, msg)) = insert_recursive(&mut self.root, path, value) {
            self.push_syntax_error(s, e, msg);
        }
    }

    fn parse_dotted_key(&mut self) -> Option<Vec<Spanned<String>>> {
        let mut parts = Vec::new();
        loop {
            let seg = self.parse_single_key()?;
            parts.push(seg);
            self.skip_inline_ws();
            if self.peek() == Some(b'.') {
                self.pos += 1;
                self.skip_inline_ws();
            } else {
                break;
            }
        }
        Some(parts)
    }

    fn parse_single_key(&mut self) -> Option<Spanned<String>> {
        let start = self.pos;
        match self.peek() {
            Some(b'"') => self.parse_basic_string(),
            Some(b'\'') => self.parse_literal_string(),
            Some(b) if is_bare_key_byte(b) => {
                while self.peek().is_some_and(is_bare_key_byte) {
                    self.pos += 1;
                }
                let text = self.src[start..self.pos].to_owned();
                Some(Spanned::new(text, self.span(start, self.pos)))
            }
            _ => {
                self.push_syntax_error(
                    start,
                    (start + 1).min(self.bytes.len()),
                    "expected key name",
                );
                None
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Option<Spanned<TomlValue>> {
        let start = self.pos;
        match self.peek() {
            Some(b'"') => self
                .parse_basic_string()
                .map(|s| Spanned::new(TomlValue::String(s.value), s.span)),
            Some(b'\'') => self
                .parse_literal_string()
                .map(|s| Spanned::new(TomlValue::String(s.value), s.span)),
            Some(b'[') => self.parse_array(depth),
            Some(b'{') => self.parse_inline_table(depth),
            Some(b't' | b'f') => self.parse_boolean_or_invalid(),
            Some(b'+' | b'-' | b'0'..=b'9') => self.parse_integer(),
            _ => {
                self.push_syntax_error(
                    start,
                    (start + 1).min(self.bytes.len()),
                    "expected TOML value",
                );
                None
            }
        }
    }

    fn parse_basic_string(&mut self) -> Option<Spanned<String>> {
        let start = self.pos;
        self.pos += 1; // '"'
        let mut out = String::new();

        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    return Some(Spanned::new(out, self.span(start, self.pos)));
                }
                b'\n' | b'\r' => {
                    self.push_syntax_error(start, self.pos, "unterminated string literal");
                    return None;
                }
                b'\\' => {
                    self.pos += 1;
                    let esc_char = self.parse_escape(start)?;
                    out.push(esc_char);
                }
                _ => {
                    let ch = self.next_char()?;
                    out.push(ch);
                }
            }
        }

        self.push_syntax_error(start, self.pos, "unterminated string literal before EOF");
        None
    }

    fn parse_escape(&mut self, str_start: usize) -> Option<char> {
        let esc_start = self.pos.saturating_sub(1);
        let Some(code) = self.peek() else {
            self.push_syntax_error(str_start, self.pos, "unterminated escape in string literal");
            return None;
        };
        match code {
            b'"' => {
                self.pos += 1;
                Some('"')
            }
            b'\\' => {
                self.pos += 1;
                Some('\\')
            }
            b'b' => {
                self.pos += 1;
                Some('\u{0008}')
            }
            b'f' => {
                self.pos += 1;
                Some('\u{000C}')
            }
            b'n' => {
                self.pos += 1;
                Some('\n')
            }
            b'r' => {
                self.pos += 1;
                Some('\r')
            }
            b't' => {
                self.pos += 1;
                Some('\t')
            }
            b'u' => {
                self.pos += 1;
                self.parse_unicode_escape(esc_start, 4)
            }
            b'U' => {
                self.pos += 1;
                self.parse_unicode_escape(esc_start, 8)
            }
            _ => {
                let ch = self.next_char()?;
                self.push_syntax_error(
                    esc_start,
                    self.pos,
                    format!("invalid escape sequence `\\{ch}`"),
                );
                None
            }
        }
    }

    fn parse_unicode_escape(&mut self, esc_start: usize, digits: usize) -> Option<char> {
        let hex_start = self.pos;
        let raw_end = hex_start.saturating_add(digits);
        if raw_end > self.bytes.len() {
            self.push_syntax_error(esc_start, self.bytes.len(), "incomplete unicode escape");
            return None;
        }
        let hex_bytes = &self.bytes[hex_start..raw_end];
        if !hex_bytes.iter().all(u8::is_ascii_hexdigit) {
            let mut end = raw_end;
            while end < self.bytes.len() && !self.src.is_char_boundary(end) {
                end += 1;
            }
            self.pos = end;
            self.push_syntax_error(esc_start, self.pos, "invalid hex digits in unicode escape");
            return None;
        }
        let hex = std::str::from_utf8(hex_bytes).ok()?;
        self.pos = raw_end;
        let Ok(cp) = u32::from_str_radix(hex, 16) else {
            self.push_syntax_error(esc_start, self.pos, "invalid hex digits in unicode escape");
            return None;
        };
        let Some(ch) = char::from_u32(cp) else {
            self.push_syntax_error(esc_start, self.pos, "unicode escape is not a scalar value");
            return None;
        };
        Some(ch)
    }

    fn parse_literal_string(&mut self) -> Option<Spanned<String>> {
        let start = self.pos;
        self.pos += 1; // '\''
        let mut out = String::new();

        while let Some(b) = self.peek() {
            match b {
                b'\'' => {
                    self.pos += 1;
                    return Some(Spanned::new(out, self.span(start, self.pos)));
                }
                b'\n' | b'\r' => {
                    self.push_syntax_error(start, self.pos, "unterminated literal string");
                    return None;
                }
                _ => {
                    let ch = self.next_char()?;
                    out.push(ch);
                }
            }
        }

        self.push_syntax_error(start, self.pos, "unterminated literal string before EOF");
        None
    }

    fn parse_boolean_or_invalid(&mut self) -> Option<Spanned<TomlValue>> {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            self.pos += 1;
        }
        let word = &self.src[start..self.pos];
        match word {
            "true" => Some(Spanned::new(
                TomlValue::Boolean(true),
                self.span(start, self.pos),
            )),
            "false" => Some(Spanned::new(
                TomlValue::Boolean(false),
                self.span(start, self.pos),
            )),
            other => {
                self.push_syntax_error(
                    start,
                    self.pos,
                    format!("invalid bare value `{other}` (strings must be quoted)"),
                );
                None
            }
        }
    }

    fn parse_integer(&mut self) -> Option<Spanned<TomlValue>> {
        let start = self.pos;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        {
            self.pos += 1;
        }
        let raw = &self.src[start..self.pos];
        let digits_part = raw.strip_prefix(['+', '-']).unwrap_or(raw);
        let valid_underscores = !digits_part.is_empty()
            && !digits_part.starts_with('_')
            && !digits_part.ends_with('_')
            && !digits_part.contains("__")
            && digits_part.bytes().all(|b| b.is_ascii_digit() || b == b'_');
        let valid_leading_zero = !(digits_part.len() > 1 && digits_part.starts_with('0'));

        if !valid_underscores || !valid_leading_zero {
            self.push_syntax_error(start, self.pos, format!("invalid integer literal `{raw}`"));
            return None;
        }

        let cleaned: String = raw.chars().filter(|&c| c != '_').collect();
        match cleaned.parse::<i64>() {
            Ok(num) => Some(Spanned::new(
                TomlValue::Integer(num),
                self.span(start, self.pos),
            )),
            Err(_) => {
                self.push_syntax_error(
                    start,
                    self.pos,
                    format!("integer literal out of range `{raw}`"),
                );
                None
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Option<Spanned<TomlValue>> {
        let start = self.pos;
        let next_depth = depth.saturating_add(1);
        if next_depth > MAX_TOML_DEPTH {
            self.push_syntax_error(
                start,
                (start + 1).min(self.bytes.len()),
                format!("TOML nesting depth exceeds maximum of {MAX_TOML_DEPTH}"),
            );
            return None;
        }
        self.pos += 1; // '['
        let mut items = Vec::new();

        loop {
            self.skip_ws_comments_and_newlines();
            match self.peek() {
                None => {
                    self.push_syntax_error(start, self.pos, "unterminated array");
                    return None;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Some(Spanned::new(
                        TomlValue::Array(items),
                        self.span(start, self.pos),
                    ));
                }
                _ => {
                    let elem = self.parse_value(next_depth)?;
                    items.push(elem);
                    self.skip_ws_comments_and_newlines();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {}
                        _ => {
                            self.push_syntax_error(
                                self.pos,
                                (self.pos + 1).min(self.bytes.len()),
                                "expected `,` or `]` in array",
                            );
                            return None;
                        }
                    }
                }
            }
        }
    }

    fn parse_inline_table(&mut self, depth: usize) -> Option<Spanned<TomlValue>> {
        let start = self.pos;
        let next_depth = depth.saturating_add(1);
        if next_depth > MAX_TOML_DEPTH {
            self.push_syntax_error(
                start,
                (start + 1).min(self.bytes.len()),
                format!("TOML nesting depth exceeds maximum of {MAX_TOML_DEPTH}"),
            );
            return None;
        }
        self.pos += 1; // '{'
        let mut table = BTreeMap::new();

        loop {
            self.skip_inline_ws();
            match self.peek() {
                None | Some(b'\n' | b'\r') => {
                    self.push_syntax_error(start, self.pos, "unterminated inline table");
                    return None;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Some(Spanned::new(
                        TomlValue::Table(table),
                        self.span(start, self.pos),
                    ));
                }
                _ => {
                    let key_path = self.parse_dotted_key()?;
                    if next_depth.saturating_add(key_path.len()) > MAX_TOML_DEPTH.saturating_add(1)
                    {
                        self.push_syntax_error(
                            start,
                            (self.pos + 1).min(self.bytes.len()),
                            format!("TOML nesting depth exceeds maximum of {MAX_TOML_DEPTH}"),
                        );
                        return None;
                    }
                    self.skip_inline_ws();
                    if self.peek() != Some(b'=') {
                        self.push_syntax_error(
                            self.pos,
                            (self.pos + 1).min(self.bytes.len()),
                            "expected `=` in inline table",
                        );
                        return None;
                    }
                    self.pos += 1;
                    self.skip_inline_ws();
                    let val = self.parse_value(next_depth)?;
                    if !insert_into_map(
                        &mut table,
                        &key_path,
                        val,
                        &mut self.bag,
                        self.file,
                        self.src,
                    ) {
                        return None;
                    }
                    self.skip_inline_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {}
                        _ => {
                            self.push_syntax_error(
                                self.pos,
                                (self.pos + 1).min(self.bytes.len()),
                                "expected `,` or `}` in inline table",
                            );
                            return None;
                        }
                    }
                }
            }
        }
    }

    fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn skip_ws_and_comments(&mut self) {
        self.skip_inline_ws();
        if self.peek() == Some(b'#') {
            while let Some(b) = self.peek() {
                if b == b'\n' || b == b'\r' {
                    break;
                }
                self.pos += 1;
            }
        }
    }

    fn skip_ws_comments_and_newlines(&mut self) {
        loop {
            self.skip_ws_and_comments();
            if !self.consume_newline() {
                break;
            }
        }
    }

    fn skip_to_eol(&mut self) {
        while let Some(b) = self.peek() {
            if b == b'\n' || b == b'\r' {
                break;
            }
            self.pos += 1;
        }
        self.consume_newline();
    }

    fn at_newline(&self) -> bool {
        matches!(self.peek(), Some(b'\n' | b'\r'))
    }

    fn consume_newline(&mut self) -> bool {
        match self.peek() {
            Some(b'\n') => {
                self.pos += 1;
                true
            }
            Some(b'\r') => {
                self.pos += 1;
                if self.peek() == Some(b'\n') {
                    self.pos += 1;
                }
                true
            }
            _ => false,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.src[self.pos..].chars().next()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn span(&self, start: usize, end: usize) -> Span {
        Span::from_source(self.file, self.src, start, end)
    }

    fn push_syntax_error(&mut self, start: usize, end: usize, message: impl Into<String>) {
        self.bag.push(Diagnostic::error(
            CODE_TOML_SYNTAX,
            self.span(start, end),
            message,
        ));
    }
}

fn ensure_table_recursive(
    table: &mut BTreeMap<String, Spanned<TomlValue>>,
    path: &[Spanned<String>],
    header_span: &Span,
    is_explicit_header: bool,
) -> Result<(), (usize, usize, String)> {
    let Some((first, rest)) = path.split_first() else {
        return Ok(());
    };
    if !table.contains_key(&first.value) {
        let span = if rest.is_empty() && is_explicit_header {
            header_span.clone()
        } else {
            first.span.clone()
        };
        table.insert(
            first.value.clone(),
            Spanned::new(TomlValue::Table(BTreeMap::new()), span),
        );
    }
    let entry = table.get_mut(&first.value).expect("inserted above");
    match &mut entry.value {
        TomlValue::Table(sub) => ensure_table_recursive(sub, rest, header_span, is_explicit_header),
        other => Err((
            first.span.range.start,
            first.span.range.end,
            format!(
                "cannot redefine {} `{}` as a table",
                other.type_name(),
                first.value
            ),
        )),
    }
}

fn insert_recursive(
    table: &mut BTreeMap<String, Spanned<TomlValue>>,
    path: &[Spanned<String>],
    value: Spanned<TomlValue>,
) -> Result<(), (usize, usize, String)> {
    let Some((first, rest)) = path.split_first() else {
        return Ok(());
    };
    if rest.is_empty() {
        if table.contains_key(&first.value) {
            return Err((
                first.span.range.start,
                first.span.range.end,
                format!("duplicate key `{}`", first.value),
            ));
        }
        table.insert(first.value.clone(), value);
        return Ok(());
    }

    if !table.contains_key(&first.value) {
        table.insert(
            first.value.clone(),
            Spanned::new(TomlValue::Table(BTreeMap::new()), first.span.clone()),
        );
    }
    let entry = table.get_mut(&first.value).expect("inserted above");
    match &mut entry.value {
        TomlValue::Table(sub) => insert_recursive(sub, rest, value),
        other => Err((
            first.span.range.start,
            first.span.range.end,
            format!(
                "cannot extend {} `{}` with key `{}`",
                other.type_name(),
                first.value,
                rest[0].value
            ),
        )),
    }
}

fn insert_into_map(
    root: &mut BTreeMap<String, Spanned<TomlValue>>,
    path: &[Spanned<String>],
    value: Spanned<TomlValue>,
    bag: &mut DiagnosticBag,
    file: &str,
    src: &str,
) -> bool {
    if let Err((start, end, msg)) = insert_recursive(root, path, value) {
        bag.push(Diagnostic::error(
            CODE_TOML_SYNTAX,
            Span::from_source(file, src, start, end),
            msg,
        ));
        false
    } else {
        true
    }
}

const fn is_bare_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn validate_manifest(
    file: &str,
    _source: &str,
    root: &BTreeMap<String, Spanned<TomlValue>>,
) -> Result<EmetManifest, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let file_start = Span::new(file, 1, 1, ByteRange::new(0, 0));

    for (key, val) in root {
        if !matches!(
            key.as_str(),
            "package" | "targets" | "dependencies" | "test"
        ) {
            bag.push(
                Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!("unknown manifest key or section `{key}`"),
                )
                .with_help("allowed top-level sections are `package`, `targets`, `dependencies`, and `test`"),
            );
        }
    }

    let package = match root.get("package") {
        Some(spanned) => match &spanned.value {
            TomlValue::Table(tbl) => validate_package_section(tbl, &spanned.span, &mut bag),
            other => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!("`package` must be a table, found {}", other.type_name()),
                ));
                None
            }
        },
        None => {
            bag.push(
                Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    file_start,
                    "missing required `[package]` section in `emet.toml`",
                )
                .with_help("add `[package]` with `name` and `version` keys"),
            );
            None
        }
    };

    let targets = match root.get("targets") {
        Some(spanned) => match &spanned.value {
            TomlValue::Table(tbl) => validate_targets_section(tbl, &mut bag),
            other => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!("`targets` must be a table, found {}", other.type_name()),
                ));
                TargetsConfig::default()
            }
        },
        None => TargetsConfig::default(),
    };

    let dependencies = match root.get("dependencies") {
        Some(spanned) => match &spanned.value {
            TomlValue::Table(tbl) => validate_dependencies_section(tbl, &mut bag),
            other => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!(
                        "`dependencies` must be a table, found {}",
                        other.type_name()
                    ),
                ));
                BTreeMap::new()
            }
        },
        None => BTreeMap::new(),
    };

    let test = match root.get("test") {
        Some(spanned) => match &spanned.value {
            TomlValue::Table(tbl) => validate_test_section(tbl, &mut bag),
            other => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!("`test` must be a table, found {}", other.type_name()),
                ));
                TestConfig::default()
            }
        },
        None => TestConfig::default(),
    };

    if bag.has_errors(false) {
        Err(bag)
    } else {
        Ok(EmetManifest {
            package: package.expect("package must be present when no schema errors occurred"),
            targets,
            dependencies,
            test,
        })
    }
}

fn validate_package_section(
    tbl: &BTreeMap<String, Spanned<TomlValue>>,
    section_span: &Span,
    bag: &mut DiagnosticBag,
) -> Option<PackageConfig> {
    for (key, val) in tbl {
        if !matches!(key.as_str(), "name" | "version" | "edition" | "entry") {
            bag.push(Diagnostic::error(
                CODE_MANIFEST_SCHEMA,
                val.span.clone(),
                format!("unknown key `{key}` in `[package]`"),
            ));
        }
    }

    let name = match tbl.get("name") {
        Some(spanned) => match &spanned.value {
            TomlValue::String(s) if is_valid_package_name(s) => Some(s.clone()),
            TomlValue::String(s) => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!("invalid package name `{s}`"),
                ));
                None
            }
            other => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!(
                        "`package.name` must be a string, found {}",
                        other.type_name()
                    ),
                ));
                None
            }
        },
        None => {
            bag.push(Diagnostic::error(
                CODE_MANIFEST_SCHEMA,
                section_span.clone(),
                "missing required key `name` in `[package]`",
            ));
            None
        }
    };

    let version = match tbl.get("version") {
        Some(spanned) => match &spanned.value {
            TomlValue::String(s) if is_valid_semver(s) => Some(s.clone()),
            TomlValue::String(s) => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!("invalid package version `{s}` (expected `MAJOR.MINOR.PATCH`)"),
                ));
                None
            }
            other => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!(
                        "`package.version` must be a string, found {}",
                        other.type_name()
                    ),
                ));
                None
            }
        },
        None => {
            bag.push(Diagnostic::error(
                CODE_MANIFEST_SCHEMA,
                section_span.clone(),
                "missing required key `version` in `[package]`",
            ));
            None
        }
    };

    let edition = match tbl.get("edition") {
        Some(spanned) => match &spanned.value {
            TomlValue::String(s) if is_valid_edition(s) => Some(s.clone()),
            TomlValue::String(s) => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!("invalid edition `{s}` (expected a 4-digit year >= 2024)"),
                ));
                None
            }
            other => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!(
                        "`package.edition` must be a string, found {}",
                        other.type_name()
                    ),
                ));
                None
            }
        },
        None => None,
    };

    let entry = match tbl.get("entry") {
        Some(spanned) => match &spanned.value {
            TomlValue::String(s) if is_valid_relative_entry_path(s) => Some(s.clone()),
            TomlValue::String(s) => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!(
                        "invalid `package.entry` path `{s}` (must be a relative `.emet` path inside the package)"
                    ),
                ));
                None
            }
            other => {
                bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    spanned.span.clone(),
                    format!(
                        "`package.entry` must be a string, found {}",
                        other.type_name()
                    ),
                ));
                None
            }
        },
        None => None,
    };

    Some(PackageConfig {
        name: name?,
        version: version?,
        edition,
        entry,
    })
}

fn validate_targets_section(
    tbl: &BTreeMap<String, Spanned<TomlValue>>,
    bag: &mut DiagnosticBag,
) -> TargetsConfig {
    let mut cfg = TargetsConfig::default();

    for (key, val) in tbl {
        match key.as_str() {
            "default" => match &val.value {
                TomlValue::String(s) if is_valid_target_triple(s) => cfg.default = Some(s.clone()),
                TomlValue::String(s) => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!("invalid target triple `{s}` in `[targets].default`"),
                )),
                other => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!(
                        "`targets.default` must be a string, found {}",
                        other.type_name()
                    ),
                )),
            },
            "supported" => match &val.value {
                TomlValue::Array(items) => {
                    for item in items {
                        match &item.value {
                            TomlValue::String(s) if is_valid_target_triple(s) => {
                                cfg.supported.push(s.clone());
                            }
                            TomlValue::String(s) => bag.push(Diagnostic::error(
                                CODE_MANIFEST_SCHEMA,
                                item.span.clone(),
                                format!("invalid target triple `{s}` in `[targets].supported`"),
                            )),
                            other => bag.push(Diagnostic::error(
                                CODE_MANIFEST_SCHEMA,
                                item.span.clone(),
                                format!(
                                    "`targets.supported` elements must be strings, found {}",
                                    other.type_name()
                                ),
                            )),
                        }
                    }
                }
                other => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!(
                        "`targets.supported` must be an array, found {}",
                        other.type_name()
                    ),
                )),
            },
            "tail_call" => match &val.value {
                TomlValue::Boolean(b) => cfg.tail_call = *b,
                other => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!(
                        "`targets.tail_call` must be a boolean, found {}",
                        other.type_name()
                    ),
                )),
            },
            "opt" => match &val.value {
                TomlValue::Boolean(b) => cfg.opt = *b,
                other => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!(
                        "`targets.opt` must be a boolean, found {}",
                        other.type_name()
                    ),
                )),
            },
            "wasm_compiler" => match &val.value {
                TomlValue::Boolean(b) => cfg.wasm_compiler = *b,
                other => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!(
                        "`targets.wasm_compiler` must be a boolean, found {}",
                        other.type_name()
                    ),
                )),
            },
            _ => bag.push(Diagnostic::error(
                CODE_MANIFEST_SCHEMA,
                val.span.clone(),
                format!("unknown key `{key}` in `[targets]`"),
            )),
        }
    }

    cfg
}

fn validate_dependencies_section(
    tbl: &BTreeMap<String, Spanned<TomlValue>>,
    bag: &mut DiagnosticBag,
) -> BTreeMap<String, DependencySpec> {
    let mut deps = BTreeMap::new();

    for (name, val) in tbl {
        if !is_valid_package_name(name) {
            bag.push(Diagnostic::error(
                CODE_MANIFEST_SCHEMA,
                val.span.clone(),
                format!("invalid dependency package name `{name}`"),
            ));
            continue;
        }

        match &val.value {
            TomlValue::String(ver) => {
                if is_valid_semver(ver) {
                    deps.insert(
                        name.clone(),
                        DependencySpec {
                            version: Some(ver.clone()),
                            path: None,
                            lang: None,
                        },
                    );
                } else {
                    bag.push(Diagnostic::error(
                        CODE_MANIFEST_SCHEMA,
                        val.span.clone(),
                        format!("invalid version `{ver}` for dependency `{name}`"),
                    ));
                }
            }
            TomlValue::Table(spec_tbl) => {
                let mut version = None;
                let mut path = None;
                let mut has_path_key = false;
                let mut lang = None;
                for (k, v) in spec_tbl {
                    match k.as_str() {
                        "version" => match &v.value {
                            TomlValue::String(s) if is_valid_semver(s) => version = Some(s.clone()),
                            TomlValue::String(s) => bag.push(Diagnostic::error(
                                CODE_MANIFEST_SCHEMA,
                                v.span.clone(),
                                format!("invalid version `{s}` for dependency `{name}`"),
                            )),
                            other => bag.push(Diagnostic::error(
                                CODE_MANIFEST_SCHEMA,
                                v.span.clone(),
                                format!(
                                    "`dependencies.{name}.version` must be a string, found {}",
                                    other.type_name()
                                ),
                            )),
                        },
                        "path" => {
                            has_path_key = true;
                            match &v.value {
                                TomlValue::String(s) if is_valid_dependency_path(s) => {
                                    path = Some(s.clone())
                                }
                                TomlValue::String(s) if s.trim().is_empty() => {
                                    bag.push(Diagnostic::error(
                                        CODE_MANIFEST_SCHEMA,
                                        v.span.clone(),
                                        format!("`dependencies.{name}.path` must not be empty"),
                                    ))
                                }
                                TomlValue::String(s) => bag.push(Diagnostic::error(
                                    CODE_MANIFEST_SCHEMA,
                                    v.span.clone(),
                                    format!(
                                        "invalid `dependencies.{name}.path` `{s}` (must be a forward-slash `/` relative path)"
                                    ),
                                )),
                                other => bag.push(Diagnostic::error(
                                    CODE_MANIFEST_SCHEMA,
                                    v.span.clone(),
                                    format!(
                                        "`dependencies.{name}.path` must be a string, found {}",
                                        other.type_name()
                                    ),
                                )),
                            }
                        }
                        "lang" => match &v.value {
                            TomlValue::String(s) => match s.as_str() {
                                "emet" => lang = Some(DependencyLang::Emet),
                                "haskell" => lang = Some(DependencyLang::Haskell),
                                _ => bag.push(Diagnostic::error(
                                    CODE_MANIFEST_SCHEMA,
                                    v.span.clone(),
                                    format!(
                                        "invalid `dependencies.{name}.lang` `{s}` (expected `\"emet\"` or `\"haskell\"`)"
                                    ),
                                )),
                            },
                            other => bag.push(Diagnostic::error(
                                CODE_MANIFEST_SCHEMA,
                                v.span.clone(),
                                format!(
                                    "`dependencies.{name}.lang` must be a string, found {}",
                                    other.type_name()
                                ),
                            )),
                        },
                        _ => bag.push(Diagnostic::error(
                            CODE_MANIFEST_SCHEMA,
                            v.span.clone(),
                            format!("unknown key `{k}` in `dependencies.{name}`"),
                        )),
                    }
                }
                if lang == Some(DependencyLang::Haskell) && path.is_none() {
                    if !has_path_key {
                        bag.push(Diagnostic::error(
                            CODE_MANIFEST_SCHEMA,
                            val.span.clone(),
                            format!("Haskell dependency `{name}` must specify `path`"),
                        ));
                    }
                } else if version.is_none() && path.is_none() {
                    if !has_path_key {
                        bag.push(Diagnostic::error(
                            CODE_MANIFEST_SCHEMA,
                            val.span.clone(),
                            format!("dependency `{name}` must specify `version` or `path`"),
                        ));
                    }
                } else {
                    deps.insert(
                        name.clone(),
                        DependencySpec {
                            version,
                            path,
                            lang,
                        },
                    );
                }
            }
            other => bag.push(Diagnostic::error(
                CODE_MANIFEST_SCHEMA,
                val.span.clone(),
                format!(
                    "`dependencies.{name}` must be a version string or table, found {}",
                    other.type_name()
                ),
            )),
        }
    }

    deps
}

fn validate_test_section(
    tbl: &BTreeMap<String, Spanned<TomlValue>>,
    bag: &mut DiagnosticBag,
) -> TestConfig {
    let mut cfg = TestConfig::default();

    for (key, val) in tbl {
        match key.as_str() {
            "jobs" => match &val.value {
                TomlValue::Integer(n) if *n >= 1 => cfg.jobs = Some(*n as u64),
                TomlValue::Integer(n) => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!("`test.jobs` must be >= 1, got {n}"),
                )),
                other => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!(
                        "`test.jobs` must be an integer, found {}",
                        other.type_name()
                    ),
                )),
            },
            "seed" => match &val.value {
                TomlValue::Integer(n) if *n >= 0 => cfg.seed = Some(*n as u64),
                TomlValue::Integer(n) => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!("`test.seed` must be non-negative, got {n}"),
                )),
                other => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!(
                        "`test.seed` must be an integer, found {}",
                        other.type_name()
                    ),
                )),
            },
            "timeout_ms" => match &val.value {
                TomlValue::Integer(n) if *n >= 1 => cfg.timeout_ms = Some(*n as u64),
                TomlValue::Integer(n) => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!("`test.timeout_ms` must be >= 1, got {n}"),
                )),
                other => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!(
                        "`test.timeout_ms` must be an integer, found {}",
                        other.type_name()
                    ),
                )),
            },
            "timings_file" => match &val.value {
                TomlValue::String(s) if is_valid_relative_path(s) => {
                    cfg.timings_file = Some(s.clone())
                }
                TomlValue::String(s) => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!("invalid `test.timings_file` path `{s}`"),
                )),
                other => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!(
                        "`test.timings_file` must be a string, found {}",
                        other.type_name()
                    ),
                )),
            },
            "doctests" => match &val.value {
                TomlValue::Boolean(b) => cfg.doctests = *b,
                other => bag.push(Diagnostic::error(
                    CODE_MANIFEST_SCHEMA,
                    val.span.clone(),
                    format!(
                        "`test.doctests` must be a boolean, found {}",
                        other.type_name()
                    ),
                )),
            },
            _ => bag.push(Diagnostic::error(
                CODE_MANIFEST_SCHEMA,
                val.span.clone(),
                format!("unknown key `{key}` in `[test]`"),
            )),
        }
    }

    cfg
}

fn is_valid_package_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let valid_chars = (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    valid_chars && !RESERVED_PACKAGE_NAMES.contains(&name)
}

fn is_valid_semver(ver: &str) -> bool {
    let core = ver.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    parts.iter().all(|part| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_digit())
            && !(part.len() > 1 && part.starts_with('0'))
    })
}

fn is_valid_edition(ed: &str) -> bool {
    ed.len() == 4
        && ed.bytes().all(|b| b.is_ascii_digit())
        && ed.parse::<u32>().is_ok_and(|year| year >= 2024)
}

pub(crate) fn is_valid_dependency_path(path_str: &str) -> bool {
    if path_str.trim().is_empty()
        || path_str.contains('\\')
        || path_str.contains('\0')
        || path_str.starts_with('/')
        || has_windows_drive_prefix(path_str)
    {
        return false;
    }
    !Path::new(path_str).is_absolute()
}

fn is_valid_relative_path(path_str: &str) -> bool {
    if path_str.is_empty()
        || path_str.contains('\\')
        || path_str.contains('\0')
        || path_str.starts_with('/')
        || has_windows_drive_prefix(path_str)
    {
        return false;
    }
    let path = Path::new(path_str);
    if path.is_absolute() {
        return false;
    }
    path.components()
        .all(|comp| matches!(comp, Component::Normal(_)))
}

fn is_valid_relative_entry_path(path_str: &str) -> bool {
    is_valid_relative_path(path_str) && path_str.ends_with(".emet")
}

fn is_valid_target_triple(triple: &str) -> bool {
    !triple.is_empty()
        && !triple.chars().any(char::is_whitespace)
        && triple.split('-').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        && triple.contains('-')
}
