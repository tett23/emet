//! Deterministic, single-pass diagnostic model and renderers.
//!
//! Implements the three diagnostic principles from ADR 0005:
//! 1. One unique `E[0-9]{5}` code per distinct root cause.
//! 2. Deterministic output independent of thread count or evaluation order.
//! 3. Collect all independent errors while suppressing cascading secondary errors.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::io::IsTerminal;

/// Error returned when parsing a diagnostic code fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidDiagnosticCode {
    input: String,
}

impl InvalidDiagnosticCode {
    /// Returns the rejected input string.
    #[must_use]
    pub fn input(&self) -> &str {
        &self.input
    }
}

impl fmt::Display for InvalidDiagnosticCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid diagnostic code (expected E followed by 5 digits): {}",
            self.input
        )
    }
}

impl std::error::Error for InvalidDiagnosticCode {}

/// A validated diagnostic code matching `^E[0-9]{5}$`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DiagnosticCode([u8; 6]);

impl DiagnosticCode {
    /// Constructs a diagnostic code from a static string at compile time.
    ///
    /// Panics at compile time (or runtime if called dynamically) when `code`
    /// does not match `^E[0-9]{5}$`.
    #[must_use]
    pub const fn from_static(code: &'static str) -> Self {
        let bytes = code.as_bytes();
        assert!(bytes.len() == 6, "diagnostic code must be 6 ASCII bytes");
        assert!(bytes[0] == b'E', "diagnostic code must start with 'E'");
        let mut idx = 1;
        while idx < 6 {
            assert!(
                bytes[idx].is_ascii_digit(),
                "diagnostic code suffix must be 5 ASCII digits"
            );
            idx += 1;
        }
        Self([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]])
    }

    /// Parses a strict diagnostic code matching `^E[0-9]{5}$`.
    pub fn parse(input: &str) -> Result<Self, InvalidDiagnosticCode> {
        parse_code_bytes(input, false)
    }

    /// Parses a diagnostic code matching `^[Ee][0-9]{5}$` and normalizes `'e'` to `'E'`.
    pub fn parse_normalized(input: &str) -> Result<Self, InvalidDiagnosticCode> {
        parse_code_bytes(input, true)
    }

    /// Returns the canonical uppercase code string (e.g. `"E01001"`).
    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("E00000")
    }
}

fn parse_code_bytes(
    input: &str,
    allow_lowercase: bool,
) -> Result<DiagnosticCode, InvalidDiagnosticCode> {
    let bytes = input.as_bytes();
    let valid_prefix = bytes
        .first()
        .is_some_and(|&b| b == b'E' || (allow_lowercase && b == b'e'));
    let valid_digits = bytes.len() == 6 && bytes[1..6].iter().all(u8::is_ascii_digit);
    if valid_prefix && valid_digits {
        Ok(DiagnosticCode([
            b'E', bytes[1], bytes[2], bytes[3], bytes[4], bytes[5],
        ]))
    } else {
        Err(InvalidDiagnosticCode {
            input: input.to_owned(),
        })
    }
}

impl fmt::Display for DiagnosticCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Diagnostic severity level ordered from highest to lowest priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error,
    Warning,
    Notice,
    Info,
}

impl Severity {
    /// Returns the lowercase wire/display name for this severity.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Notice => "notice",
            Self::Info => "info",
        }
    }

    const fn ansi_prefix(self) -> &'static str {
        match self {
            Self::Error => "\x1b[1;31m",
            Self::Warning => "\x1b[1;33m",
            Self::Notice => "\x1b[1;36m",
            Self::Info => "\x1b[1;34m",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Half-open UTF-8 byte range `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteRange {
    pub start: usize,
    pub end: usize,
}

impl ByteRange {
    /// Creates a half-open byte range `[start, end)`, clamping `end >= start`.
    #[must_use]
    pub const fn new(start: usize, end: usize) -> Self {
        let clamped_end = if end < start { start } else { end };
        Self {
            start,
            end: clamped_end,
        }
    }
}

/// Source location with file path, 1-based line/column, and UTF-8 byte range.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Span {
    pub file: String,
    pub range: ByteRange,
    pub line: usize,
    pub column: usize,
}

impl Span {
    /// Creates a span from explicit coordinates.
    #[must_use]
    pub fn new(file: impl Into<String>, line: usize, column: usize, range: ByteRange) -> Self {
        Self {
            file: file.into(),
            range,
            line: line.max(1),
            column: column.max(1),
        }
    }

    /// Computes 1-based line and column from UTF-8 byte offsets in `source`.
    #[must_use]
    pub fn from_source(file: impl Into<String>, source: &str, start: usize, end: usize) -> Self {
        let safe_start = floor_char_boundary(source, start.min(source.len()));
        let safe_end = ceil_char_boundary(source, end.clamp(safe_start, source.len()));
        let prefix = &source[..safe_start];
        let line = 1 + prefix.bytes().filter(|&b| b == b'\n').count();
        let line_start = prefix.rfind('\n').map_or(0, |idx| idx + 1);
        let column = 1 + prefix[line_start..].chars().count();
        Self {
            file: file.into(),
            range: ByteRange::new(safe_start, safe_end),
            line,
            column,
        }
    }
}

/// Precomputed line-start byte offsets for fast batch `Span` construction.
#[derive(Debug, Clone)]
pub struct SourceLineIndex {
    line_starts: Vec<usize>,
}

impl SourceLineIndex {
    /// Builds a line-start offset index in a single pass over `source`.
    #[must_use]
    pub fn new(source: &str) -> Self {
        let mut line_starts = vec![0usize];
        for (idx, &b) in source.as_bytes().iter().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self { line_starts }
    }

    /// Computes a 1-based [`Span`] from UTF-8 byte offsets in `source`.
    #[must_use]
    pub fn span(&self, file: impl Into<String>, source: &str, start: usize, end: usize) -> Span {
        let safe_start = floor_char_boundary(source, start.min(source.len()));
        let safe_end = ceil_char_boundary(source, end.clamp(safe_start, source.len()));
        let line_idx = self
            .line_starts
            .partition_point(|&s| s <= safe_start)
            .saturating_sub(1);
        let line_start = self.line_starts[line_idx];
        let slice = &source[line_start..safe_start];
        let col_offset = if slice.is_ascii() {
            slice.len()
        } else {
            slice.chars().count()
        };
        Span {
            file: file.into(),
            range: ByteRange::new(safe_start, safe_end),
            line: line_idx + 1,
            column: 1 + col_offset,
        }
    }
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

/// Secondary span providing context for a diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelatedSpan {
    pub span: Span,
    pub message: String,
}

impl RelatedSpan {
    /// Creates a secondary span with an explanatory message.
    #[must_use]
    pub fn new(span: Span, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(crate) struct TestEvidence {
    pub(crate) range: Option<ByteRange>,
    pub(crate) assertion: Option<(String, String)>,
}

/// A single structured diagnostic item.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Diagnostic {
    span: Span,
    severity: Severity,
    code: DiagnosticCode,
    message: String,
    help: Option<String>,
    related: Vec<RelatedSpan>,
    root_cause: Option<String>,
    derived_from: Option<String>,
    test_evidence: Option<Box<TestEvidence>>,
}

impl Diagnostic {
    /// Constructs a diagnostic with the given code, severity, span, and message.
    #[must_use]
    pub fn new(
        code: DiagnosticCode,
        severity: Severity,
        span: Span,
        message: impl Into<String>,
    ) -> Self {
        Self {
            span,
            severity,
            code,
            message: message.into(),
            help: None,
            related: Vec::new(),
            root_cause: None,
            derived_from: None,
            test_evidence: None,
        }
    }

    /// Shorthand for constructing an error diagnostic.
    #[must_use]
    pub fn error(code: DiagnosticCode, span: Span, message: impl Into<String>) -> Self {
        Self::new(code, Severity::Error, span, message)
    }

    /// Shorthand for constructing a warning diagnostic.
    #[must_use]
    pub fn warning(code: DiagnosticCode, span: Span, message: impl Into<String>) -> Self {
        Self::new(code, Severity::Warning, span, message)
    }

    /// Shorthand for constructing a notice diagnostic.
    #[must_use]
    pub fn notice(code: DiagnosticCode, span: Span, message: impl Into<String>) -> Self {
        Self::new(code, Severity::Notice, span, message)
    }

    /// Attaches an optional remediation hint.
    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// Replaces the primary span.
    #[must_use]
    pub(crate) fn with_span(mut self, span: Span) -> Self {
        self.span = span;
        self
    }

    /// Attaches a secondary related span.
    #[must_use]
    pub fn with_related(mut self, related: RelatedSpan) -> Self {
        self.related.push(related);
        self
    }

    /// Renames the files this diagnostic points to, and frees it from the causes of its
    /// bag. Use it to merge the resolved diagnostics of several projects.
    #[must_use]
    pub(crate) fn settled(mut self, rename_file: impl Fn(&str) -> String) -> Self {
        self.span.file = rename_file(&self.span.file);
        for related in &mut self.related {
            related.span.file = rename_file(&related.span.file);
        }
        self.root_cause = None;
        self.derived_from = None;
        self
    }

    /// Marks this diagnostic as establishing a primary root-cause key.
    #[must_use]
    pub fn with_root_cause(mut self, cause_key: impl Into<String>) -> Self {
        self.root_cause = Some(cause_key.into());
        self
    }

    /// Marks this diagnostic as a cascading consequence of `cause_key`.
    ///
    /// If any diagnostic in the same `DiagnosticBag` establishes `cause_key`,
    /// this diagnostic is suppressed during resolution.
    #[must_use]
    pub fn derived_from(mut self, cause_key: impl Into<String>) -> Self {
        self.derived_from = Some(cause_key.into());
        self
    }

    pub(crate) fn add_test_assertion(&mut self, expected: String, actual: String) {
        self.test_evidence
            .get_or_insert_with(Box::default)
            .assertion = Some((expected, actual));
    }

    pub(crate) fn add_test_range(&mut self, range: ByteRange) {
        self.test_evidence
            .get_or_insert_with(Box::default)
            .range
            .get_or_insert(range);
    }

    pub(crate) fn test_evidence(&self) -> Option<&TestEvidence> {
        self.test_evidence.as_deref()
    }

    /// Returns the diagnostic code.
    #[must_use]
    pub const fn code(&self) -> DiagnosticCode {
        self.code
    }

    /// Returns the diagnostic severity.
    #[must_use]
    pub const fn severity(&self) -> Severity {
        self.severity
    }

    /// Returns the primary source span.
    #[must_use]
    pub const fn span(&self) -> &Span {
        &self.span
    }

    /// Returns the diagnostic message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Returns the optional remediation hint.
    #[must_use]
    pub fn help(&self) -> Option<&str> {
        self.help.as_deref()
    }

    /// Returns secondary related spans.
    #[must_use]
    pub fn related(&self) -> &[RelatedSpan] {
        &self.related
    }

    /// Returns the optional root-cause key established by this diagnostic.
    #[must_use]
    pub fn root_cause(&self) -> Option<&str> {
        self.root_cause.as_deref()
    }

    /// Returns the optional upstream root-cause key this diagnostic depends on.
    #[must_use]
    pub fn derived_from_cause(&self) -> Option<&str> {
        self.derived_from.as_deref()
    }
}

/// Thread-mergeable diagnostic collector guaranteeing deterministic order and
/// cascading-error suppression.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiagnosticBag {
    items: Vec<Diagnostic>,
}

impl DiagnosticBag {
    /// Creates an empty diagnostic bag.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a diagnostic to the bag.
    pub fn push(&mut self, diagnostic: Diagnostic) {
        self.items.push(diagnostic);
    }

    /// Returns a new bag with `diagnostic` appended (builder style).
    #[must_use]
    pub fn with(mut self, diagnostic: Diagnostic) -> Self {
        self.items.push(diagnostic);
        self
    }

    /// Pure monoid merge of two diagnostic bags.
    #[must_use]
    pub fn merge(mut self, other: Self) -> Self {
        self.items.extend(other.items);
        self
    }

    pub(crate) const fn len(&self) -> usize {
        self.items.len()
    }

    /// Rewrites the messages and helps of the diagnostics from the index `start` on.
    pub(crate) fn rewrite_text_from(&mut self, start: usize, rewrite: impl Fn(&str) -> String) {
        for diagnostic in self.items.iter_mut().skip(start) {
            diagnostic.message = rewrite(&diagnostic.message);
            if let Some(help) = &mut diagnostic.help {
                *help = rewrite(help);
            }
        }
    }

    /// Appends all diagnostics from `other` into `self`.
    pub fn extend_bag(&mut self, other: Self) {
        self.items.extend(other.items);
    }

    /// Suppresses cascading secondary diagnostics, sorts deterministically,
    /// and removes exact duplicates.
    ///
    /// Because root-cause collection and sorting depend only on the multiset of
    /// items, the output is invariant under insertion and parallel merge order.
    #[must_use]
    pub fn resolve(&self) -> Vec<Diagnostic> {
        let active_causes: BTreeSet<&str> = self
            .items
            .iter()
            .filter_map(|d| d.root_cause.as_deref())
            .collect();

        let mut resolved: Vec<Diagnostic> = self
            .items
            .iter()
            .filter(|d| {
                d.derived_from
                    .as_deref()
                    .is_none_or(|cause| !active_causes.contains(cause))
            })
            .cloned()
            .map(normalize_related)
            .collect();

        resolved.sort();
        resolved.dedup();
        resolved
    }

    /// Whether a diagnostic with `code` lies in the range `range` of `file`.
    pub(crate) fn has_code_in(&self, code: &str, file: &str, range: ByteRange) -> bool {
        self.items.iter().any(|d| {
            let at = d.span.range;
            d.code.as_str() == code
                && d.span.file == file
                && range.start <= at.start
                && at.end <= range.end
        })
    }

    /// The number of errors, including those that another diagnostic causes.
    pub(crate) fn error_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }

    /// Returns `true` if any resolved diagnostic is an error (or warning when `deny_warnings`).
    #[must_use]
    pub fn has_errors(&self, deny_warnings: bool) -> bool {
        self.resolve().iter().any(|d| match d.severity {
            Severity::Error => true,
            Severity::Warning => deny_warnings,
            Severity::Notice | Severity::Info => false,
        })
    }
}

impl FromIterator<Diagnostic> for DiagnosticBag {
    fn from_iter<T: IntoIterator<Item = Diagnostic>>(iter: T) -> Self {
        Self {
            items: iter.into_iter().collect(),
        }
    }
}

fn normalize_related(mut diag: Diagnostic) -> Diagnostic {
    diag.related.sort();
    diag.related.dedup();
    diag
}

/// Output format for diagnostic rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Human,
    Json,
}

/// In-memory map of source file paths to UTF-8 source contents for excerpt rendering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceMap {
    files: BTreeMap<String, String>,
}

impl SourceMap {
    /// Creates an empty source map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces source text for `file`.
    pub fn insert(&mut self, file: impl Into<String>, source: impl Into<String>) {
        self.files.insert(file.into(), source.into());
    }

    /// Inserts source text in builder style.
    #[must_use]
    pub fn with(mut self, file: impl Into<String>, source: impl Into<String>) -> Self {
        self.insert(file, source);
        self
    }

    /// Looks up source text by file path.
    #[must_use]
    pub fn get(&self, file: &str) -> Option<&str> {
        self.files.get(file).map(String::as_str)
    }

    /// Iterates over the files and their source text.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.files
            .iter()
            .map(|(file, source)| (file.as_str(), source.as_str()))
    }
}

/// Returns `true` when `NO_COLOR` is set to a non-empty value.
#[must_use]
pub fn no_color_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

/// Returns `true` when stderr is a terminal and `NO_COLOR` is not active.
#[must_use]
pub fn should_use_color_for_stderr() -> bool {
    !no_color_enabled() && std::io::stderr().is_terminal()
}

/// Formats resolved diagnostics from a bag in the requested output format.
#[must_use]
pub fn format_diagnostics(
    bag: &DiagnosticBag,
    sources: &SourceMap,
    format: OutputFormat,
    use_color: bool,
) -> String {
    let resolved = bag.resolve();
    match format {
        OutputFormat::Human => format_human(&resolved, sources, use_color),
        OutputFormat::Json => format_json_lines(&resolved),
    }
}

/// Renders diagnostics in human-readable form with source excerpts and underlines.
#[must_use]
pub fn format_human(diagnostics: &[Diagnostic], sources: &SourceMap, use_color: bool) -> String {
    let mut out = String::new();
    for (idx, diag) in diagnostics.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        render_human_diagnostic(&mut out, diag, sources, use_color);
    }
    out
}

fn render_human_diagnostic(
    out: &mut String,
    diag: &Diagnostic,
    sources: &SourceMap,
    use_color: bool,
) {
    let width = max_line_digits(diag);
    let pad = " ".repeat(width);
    let clean_msg = sanitize_line(&diag.message);

    if use_color {
        let _ = writeln!(
            out,
            "{}{}[{}]\x1b[0m: \x1b[1m{}\x1b[0m",
            diag.severity.ansi_prefix(),
            diag.severity.as_str(),
            diag.code.as_str(),
            clean_msg
        );
    } else {
        let _ = writeln!(
            out,
            "{}[{}]: {}",
            diag.severity.as_str(),
            diag.code.as_str(),
            clean_msg
        );
    }

    let _ = writeln!(
        out,
        "{pad} --> {}:{}:{}",
        diag.span.file, diag.span.line, diag.span.column
    );

    if let Some(src) = sources.get(&diag.span.file) {
        render_excerpt(
            out,
            &diag.span,
            src,
            width,
            '^',
            None,
            use_color,
            diag.severity,
        );
    }

    if let Some(help) = &diag.help {
        let _ = writeln!(out, "{pad} = help: {}", sanitize_line(help));
    }

    for rel in &diag.related {
        let clean_rel = sanitize_line(&rel.message);
        let _ = writeln!(out, "{pad} note: {clean_rel}");
        let _ = writeln!(
            out,
            "{pad} --> {}:{}:{}",
            rel.span.file, rel.span.line, rel.span.column
        );
        if let Some(src) = sources.get(&rel.span.file) {
            render_excerpt(
                out,
                &rel.span,
                src,
                width,
                '-',
                Some(clean_rel.as_str()),
                use_color,
                Severity::Info,
            );
        }
    }
}

fn max_line_digits(diag: &Diagnostic) -> usize {
    let max_line = diag
        .related
        .iter()
        .map(|r| r.span.line)
        .fold(diag.span.line, usize::max);
    max_line.to_string().len()
}

#[allow(clippy::too_many_arguments)]
fn render_excerpt(
    out: &mut String,
    span: &Span,
    source: &str,
    width: usize,
    marker: char,
    label: Option<&str>,
    use_color: bool,
    severity: Severity,
) {
    let Some((line_byte_start, raw_line)) = line_at(source, span.line) else {
        return;
    };
    let clean_line = sanitize_line(raw_line);
    let prefix_chars = raw_line[..span
        .range
        .start
        .saturating_sub(line_byte_start)
        .min(raw_line.len())]
        .chars()
        .count();
    let local_start = span
        .range
        .start
        .saturating_sub(line_byte_start)
        .min(raw_line.len());
    let local_end = span
        .range
        .end
        .saturating_sub(line_byte_start)
        .min(raw_line.len())
        .max(local_start);
    let span_chars = raw_line[local_start..local_end].chars().count().max(1);

    let pad = " ".repeat(width);
    let indent = " ".repeat(prefix_chars);
    let underline: String = std::iter::repeat_n(marker, span_chars).collect();

    let _ = writeln!(out, "{pad} |");
    let _ = writeln!(out, "{:>width$} | {clean_line}", span.line);
    if use_color {
        let _ = write!(
            out,
            "{pad} | {indent}{}{underline}\x1b[0m",
            severity.ansi_prefix()
        );
    } else {
        let _ = write!(out, "{pad} | {indent}{underline}");
    }
    if let Some(lbl) = label {
        let _ = write!(out, " {lbl}");
    }
    out.push('\n');
}

fn line_at(source: &str, target_line: usize) -> Option<(usize, &str)> {
    let target_idx = target_line.checked_sub(1)?;
    let mut offset = 0usize;
    for (idx, line) in source.split('\n').enumerate() {
        if idx == target_idx {
            let trimmed = line.strip_suffix('\r').unwrap_or(line);
            return Some((offset, trimmed));
        }
        offset += line.len() + 1;
    }
    None
}

fn sanitize_line(line: &str) -> String {
    line.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

/// Renders diagnostics as JSON Lines (one compact JSON object per line).
#[must_use]
pub fn format_json_lines(diagnostics: &[Diagnostic]) -> String {
    let mut out = String::new();
    for diag in diagnostics {
        push_json_diagnostic(&mut out, diag);
        out.push('\n');
    }
    out
}

fn push_json_diagnostic(out: &mut String, diag: &Diagnostic) {
    out.push_str("{\"code\":");
    push_json_str(out, diag.code.as_str());
    out.push_str(",\"severity\":");
    push_json_str(out, diag.severity.as_str());
    out.push_str(",\"message\":");
    push_json_str(out, &diag.message);
    out.push_str(",\"span\":");
    push_json_span(out, &diag.span);
    out.push_str(",\"help\":");
    match &diag.help {
        Some(h) => push_json_str(out, h),
        None => out.push_str("null"),
    }
    out.push_str(",\"related\":[");
    for (idx, rel) in diag.related.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"message\":");
        push_json_str(out, &rel.message);
        out.push_str(",\"span\":");
        push_json_span(out, &rel.span);
        out.push('}');
    }
    out.push_str("]}");
}

fn push_json_span(out: &mut String, span: &Span) {
    out.push_str("{\"file\":");
    push_json_str(out, &span.file);
    let _ = write!(
        out,
        ",\"line\":{},\"column\":{},\"start\":{},\"end\":{}}}",
        span.line, span.column, span.range.start, span.range.end
    );
}

fn push_json_str(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_color_and_ansi_escaping_check() {
        let src = "x = 1\n";
        let diag = Diagnostic::error(
            DiagnosticCode::from_static("E01001"),
            Span::from_source("a.emet", src, 4, 5),
            "bad\x1b[31m",
        );
        let sources = SourceMap::new().with("a.emet", src);

        let plain = format_human(std::slice::from_ref(&diag), &sources, false);
        assert!(!plain.contains('\x1b'));

        let colored = format_human(std::slice::from_ref(&diag), &sources, true);
        assert!(colored.contains("\x1b[1;31merror[E01001]\x1b[0m"));

        let json = format_json_lines(&[diag]);
        assert!(json.contains("\\u001b[31m"));
    }
}
