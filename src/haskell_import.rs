//! Haskell 2010 module compilation, type-interface bridging, 2-pass mutual
//! recursion, and transparent thunk boundary generation via `mimoid-hs` (ADR 0103).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::compiler::mcore_ir::{FrontendCafDecl, FrontendCoreModule, shift_origins};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::eval::HaskellName;
use crate::module::{ImportItems, ModuleId};
#[cfg(feature = "haskell-import")]
use crate::syntax::Multiplicity;
#[cfg(feature = "haskell-import")]
use crate::typesys::{ClassConstraint, EffRow};
use crate::typesys::{Kind, KindScheme, Scheme as EmetScheme, Ty as EmetTy};
use crate::vfs::SourceProvider;

const CODE_HASKELL_IMPORT: DiagnosticCode = DiagnosticCode::from_static("E03006");

/// A single `.hs` source file discovered inside a `lang = "haskell"` dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaskellSourceFile {
    pub path: PathBuf,
    pub rel_path: String,
    pub source: String,
}

/// All `.hs` files belonging to one declared `lang = "haskell"` dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaskellDepSources {
    pub dep_name: String,
    pub files: Vec<HaskellSourceFile>,
    /// Verified extension names extracted from `.cabal` `default-extensions` and `default-language`.
    pub default_extensions: Vec<String>,
    /// The package that the `.cabal` file of the dependency names (ADR 0167).
    pub package: Option<HaskellPackageId>,
}

/// The name and the version of a Haskell package, from which mimoid makes its `Paths_`
/// module (ADR 0167).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaskellPackageId {
    pub name: String,
    pub version: Vec<u32>,
    /// The `.cabal` file, for the diagnostics.
    pub cabal_path: String,
}

impl HaskellPackageId {
    fn version_text(&self) -> String {
        let numbers: Vec<String> = self.version.iter().map(u32::to_string).collect();
        numbers.join(".")
    }
}

/// Normalized module metadata passed into Haskell compile error attribution and
/// transitive import closure extraction (ADR 0121).
#[derive(Debug, Clone)]
pub struct HsModuleInput<'a> {
    pub dep_name: &'a str,
    pub path: PathBuf,
    pub rel_path: &'a str,
    pub module_name: String,
    pub source: String,
}

fn strip_hs_comments_and_strings(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0usize;
    let mut block_depth = 0usize;
    let mut in_line_comment = false;
    let mut in_string = false;

    while i < bytes.len() {
        let ch = source[i..].chars().next().expect("valid utf-8 boundary");
        let ch_len = ch.len_utf8();

        if in_line_comment {
            if ch == '\n' {
                in_line_comment = false;
                out.push('\n');
            }
            i += ch_len;
            continue;
        }
        if block_depth > 0 {
            if ch == '{' && bytes.get(i + 1) == Some(&b'-') {
                block_depth += 1;
                i += 2;
                continue;
            }
            if ch == '-' && bytes.get(i + 1) == Some(&b'}') {
                block_depth -= 1;
                i += 2;
                if block_depth == 0 {
                    out.push(' ');
                }
                continue;
            }
            if ch == '\n' {
                out.push('\n');
            }
            i += ch_len;
            continue;
        }
        if in_string {
            if ch == '\\'
                && let Some(next_ch) = source[i + ch_len..].chars().next()
            {
                if next_ch == '\n' {
                    out.push('\n');
                }
                i += ch_len + next_ch.len_utf8();
                continue;
            }
            if ch == '"' {
                in_string = false;
                out.push(' ');
            } else if ch == '\n' {
                out.push('\n');
            }
            i += ch_len;
            continue;
        }

        if ch == '-' && bytes.get(i + 1) == Some(&b'-') {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if ch == '{' && bytes.get(i + 1) == Some(&b'-') {
            block_depth = 1;
            i += 2;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(' ');
            i += ch_len;
            continue;
        }
        out.push(ch);
        i += ch_len;
    }
    out
}

fn is_hs_mod_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '\''
}

fn extract_hs_module_name(source: &str, fallback_path: &Path) -> String {
    let cleaned = strip_hs_comments_and_strings(source);
    let mut tokens = cleaned.split_whitespace();
    if tokens.next() == Some("module")
        && let Some(raw_name) = tokens.next()
    {
        let trimmed: String = raw_name
            .chars()
            .take_while(|&c| is_hs_mod_id_char(c))
            .collect();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    fallback_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Main")
        .to_owned()
}

/// The modules that the sources of `dep` import and do not define themselves.
pub(crate) fn external_imports_of(dep: &HaskellDepSources) -> BTreeSet<String> {
    let own: BTreeSet<String> = dep
        .files
        .iter()
        .map(|file| extract_hs_module_name(&file.source, &file.path))
        .collect();
    dep.files
        .iter()
        .flat_map(|file| extract_hs_imports(&file.source))
        .filter(|name| !own.contains(name))
        .collect()
}

fn extract_hs_imports(source: &str) -> Vec<String> {
    let cleaned = strip_hs_comments_and_strings(source);
    let mut imports = Vec::new();
    for line in cleaned.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("import") else {
            continue;
        };
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let mut mod_name = None;
        for tok in rest.split_whitespace() {
            if matches!(tok, "qualified" | "safe") {
                continue;
            }
            let cand: String = tok.chars().take_while(|&c| is_hs_mod_id_char(c)).collect();
            if !cand.is_empty() && cand.starts_with(|c: char| c.is_ascii_uppercase()) {
                mod_name = Some(cand);
                break;
            }
        }
        if let Some(name) = mod_name {
            imports.push(name);
        }
    }
    imports
}

/// For each module that `source` imports, the names in its import lists. A module imported
/// without a list, or with `hiding`, has no names.
fn extract_hs_import_lists(source: &str) -> BTreeMap<String, BTreeSet<String>> {
    let cleaned = strip_hs_comments_and_strings(source);
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut rest = cleaned.as_str();
    let mut is_line_start = true;
    while !rest.is_empty() {
        let line = rest.split_inclusive('\n').next().unwrap_or(rest);
        if is_line_start
            && line.trim_start().starts_with("import")
            && let Some(module) = extract_hs_imports(line).into_iter().next()
        {
            let names = out.entry(module.clone()).or_default();
            let tail = &rest[rest.find(&module).map_or(0, |i| i + module.len())..];
            let mut list = tail.trim_start();
            if let Some(alias) = list.strip_prefix("as ") {
                list = alias
                    .trim_start()
                    .trim_start_matches(is_hs_mod_id_char)
                    .trim_start();
            }
            // A `(` at the start of a line begins another declaration.
            let is_same_decl = !tail[..tail.len() - list.len()].ends_with('\n');
            if let Some(body) = list.strip_prefix('(')
                && is_same_decl
            {
                let mut depth = 1usize;
                let end = body
                    .find(|c: char| {
                        match c {
                            '(' => depth += 1,
                            ')' => depth -= 1,
                            _ => {}
                        }
                        depth == 0
                    })
                    .unwrap_or(body.len());
                names.extend(
                    body[..end]
                        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '\'')))
                        .filter(|w| !w.is_empty())
                        .map(str::to_owned),
                );
            }
        }
        is_line_start = line.ends_with('\n');
        rest = &rest[line.len()..];
    }
    out
}

/// Whether `source` declares the data type `name`.
fn declares_data_type(source: &str, name: &str) -> bool {
    source.lines().any(|line| {
        let mut words = line.split_whitespace();
        matches!(words.next(), Some("data" | "newtype"))
            && words
                .next()
                .is_some_and(|w| w.split(['(', '=']).next() == Some(name))
    })
}

/// The tag that mimoid gives the Haskell constructor `name`, which is qualified with the module
/// that defines it.
pub(crate) fn haskell_ctor_tag(name: &str) -> u32 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    1 + ((hash & 0x0FFF_FFFF) % 90_000_000)
}

fn extract_quoted_after<'a>(msg: &'a str, prefix: &str) -> Option<&'a str> {
    let start = msg.find(prefix)? + prefix.len();
    let rest = &msg[start..];
    let end = rest.find('\'')?;
    Some(&rest[..end])
}

fn match_source_path_prefix<'a>(modules: &[HsModuleInput<'a>], error_msg: &str) -> Option<&'a str> {
    let mut best: Option<(usize, &'a str)> = None;
    for m in modules {
        let disp = m.path.display().to_string();
        for cand in [disp.as_str(), m.rel_path] {
            if cand.is_empty() {
                continue;
            }
            if error_msg.starts_with(cand)
                && error_msg[cand.len()..].starts_with(':')
                && best.is_none_or(|(len, _)| cand.len() > len)
            {
                best = Some((cand.len(), m.rel_path));
            }
        }
    }
    best.map(|(_, rel)| rel)
}

fn dep_topo_order(modules: &[HsModuleInput<'_>]) -> (Vec<usize>, bool) {
    let n = modules.len();
    let mut name_to_indices: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (idx, m) in modules.iter().enumerate() {
        name_to_indices
            .entry(m.module_name.as_str())
            .or_default()
            .push(idx);
    }

    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree: Vec<usize> = vec![0; n];
    for (u, m) in modules.iter().enumerate() {
        let mut seen_deps = BTreeSet::new();
        for imp_name in extract_hs_imports(&m.source) {
            if let Some(targets) = name_to_indices.get(imp_name.as_str()) {
                for &dep in targets {
                    if dep != u && seen_deps.insert(dep) {
                        dependents[dep].push(u);
                        in_degree[u] += 1;
                    }
                }
            }
        }
    }

    let mut ready = BTreeSet::new();
    for (u, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            ready.insert(u);
        }
    }

    let mut order = Vec::with_capacity(n);
    while let Some(dep) = ready.pop_first() {
        order.push(dep);
        for &u in &dependents[dep] {
            in_degree[u] -= 1;
            if in_degree[u] == 0 {
                ready.insert(u);
            }
        }
    }
    let is_dag = order.len() == n;
    if !is_dag {
        let in_order: BTreeSet<usize> = order.iter().copied().collect();
        for idx in 0..n {
            if !in_order.contains(&idx) {
                order.push(idx);
            }
        }
    }
    (order, is_dag)
}

fn is_spurious_unknown_module(sub_err: &str, orig_err: &str) -> bool {
    sub_err.starts_with("unknown module '") && !orig_err.starts_with("unknown module '")
}

fn strip_optional_line_col_prefix(mut rest: &str) -> &str {
    // Strip optional `<line>:` and `<col>:` numeric prefixes.
    for _ in 0..2 {
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 && rest.as_bytes().get(digits_len) == Some(&b':') {
            rest = &rest[digits_len + 1..];
        } else {
            break;
        }
    }
    rest.trim_start()
}

fn is_source_path_prefix(prefix: &str) -> bool {
    if prefix.is_empty()
        || prefix.contains('\n')
        || prefix.contains('\r')
        || prefix.contains('\'')
        || prefix.contains('"')
        || prefix.contains('[')
        || prefix.contains(']')
        || prefix.chars().any(char::is_whitespace)
    {
        return false;
    }
    // Reject colons inside the path except for a Windows drive letter prefix like `C:\...`.
    let after_drive = if prefix.len() >= 3
        && prefix.as_bytes()[0].is_ascii_alphabetic()
        && prefix.as_bytes()[1] == b':'
        && (prefix.as_bytes()[2] == b'\\' || prefix.as_bytes()[2] == b'/')
    {
        &prefix[2..]
    } else {
        prefix
    };
    if after_drive.contains(':') {
        return false;
    }
    prefix.ends_with(".hs")
        || prefix.ends_with(".lhs")
        || prefix.contains('/')
        || prefix.contains('\\')
}

fn normalize_error_signature(err: &str) -> &str {
    let trimmed = err.trim();
    if trimmed.is_empty() || trimmed.starts_with("error[") {
        return trimmed;
    }

    // Prefer stripping `<path>.hs:` / `<path>.lhs:` with optional `:<line>` / `:<col>`.
    for ext in [".hs:", ".lhs:"] {
        if let Some(pos) = trimmed.find(ext) {
            let prefix = &trimmed[..pos + ext.len() - 1];
            if is_source_path_prefix(prefix) {
                let rest = strip_optional_line_col_prefix(&trimmed[pos + ext.len()..]);
                return if rest.is_empty() { trimmed } else { rest };
            }
        }
    }

    // Also handle `<dir/file>:<line>:<col>: <msg>` or `<dir/file>: <msg>`.
    let search_start = if trimmed.len() >= 3
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
        && (trimmed.as_bytes()[2] == b'\\' || trimmed.as_bytes()[2] == b'/')
    {
        2
    } else {
        0
    };
    if let Some(rel_colon) = trimmed[search_start..].find(':') {
        let colon = search_start + rel_colon;
        let prefix = &trimmed[..colon];
        let after_colon = &trimmed[colon + 1..];
        let has_line_or_space = after_colon
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_digit() || b.is_ascii_whitespace());
        if has_line_or_space && is_source_path_prefix(prefix) {
            let rest = strip_optional_line_col_prefix(after_colon);
            return if rest.is_empty() { trimmed } else { rest };
        }
    }

    trimmed
}

fn matches_original_error(sub_err: &str, orig_err: &str) -> bool {
    if is_spurious_unknown_module(sub_err, orig_err) {
        return false;
    }
    normalize_error_signature(sub_err) == normalize_error_signature(orig_err)
}

/// Returns the transitive import closure indices starting with `entry_idx`
/// so `compile_program_with_parser_and_options` only receives required modules
/// when extracting `entry_idx`'s `HaskellInterface` (ADR 0121).
pub fn module_import_closure<'a>(modules: &'a [HsModuleInput<'a>], entry_idx: usize) -> Vec<usize> {
    if entry_idx >= modules.len() {
        return Vec::new();
    }
    let mut name_to_indices: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (idx, m) in modules.iter().enumerate() {
        name_to_indices
            .entry(m.module_name.as_str())
            .or_default()
            .push(idx);
    }

    let mut visited = vec![false; modules.len()];
    let mut queue = VecDeque::new();
    let mut out = Vec::new();

    visited[entry_idx] = true;
    queue.push_back(entry_idx);
    out.push(entry_idx);

    while let Some(cur) = queue.pop_front() {
        for imp_name in extract_hs_imports(&modules[cur].source) {
            if let Some(targets) = name_to_indices.get(imp_name.as_str()) {
                for &t in targets {
                    if !visited[t] {
                        visited[t] = true;
                        queue.push_back(t);
                        out.push(t);
                    }
                }
            }
        }
    }
    out
}

/// Attributes a `mimoid-hs` compile error to the failing module's `rel_path`
/// rather than blindly attributing every failure to `modules[0]` (ADR 0121).
///
/// `localize` is invoked only when path/module-name matching cannot identify
/// the failing module directly, and never runs on successful compilations.
pub fn attribute_hs_compile_error<'a>(
    modules: &[HsModuleInput<'a>],
    error_msg: &str,
    localize: impl Fn(&[HsModuleInput<'a>]) -> Result<(), String>,
) -> (&'a str, String) {
    let Some(first) = modules.first() else {
        return ("emet.toml", error_msg.to_owned());
    };
    if modules.len() == 1 {
        return (first.rel_path, error_msg.to_owned());
    }

    if let Some(rel) = match_source_path_prefix(modules, error_msg) {
        return (rel, error_msg.to_owned());
    }

    if let Some(mod_name) = extract_quoted_after(error_msg, "import cycle through module '")
        && let Some(m) = modules.iter().find(|m| m.module_name == mod_name)
    {
        return (m.rel_path, error_msg.to_owned());
    }
    if let Some(mod_name) = extract_quoted_after(error_msg, "module '")
        && error_msg.contains("is given twice")
    {
        let mut matching = modules.iter().filter(|m| m.module_name == mod_name);
        let first_match = matching.next();
        if let Some(m) = matching.next().or(first_match) {
            return (m.rel_path, error_msg.to_owned());
        }
    }
    if let Some(mod_name) = extract_quoted_after(error_msg, "unknown module '") {
        let importers: Vec<&HsModuleInput<'a>> = modules
            .iter()
            .filter(|m| {
                extract_hs_imports(&m.source)
                    .iter()
                    .any(|imp| imp == mod_name)
            })
            .collect();
        if importers.len() == 1 {
            return (importers[0].rel_path, error_msg.to_owned());
        }
    }

    let (order, is_dag) = dep_topo_order(modules);
    if is_dag {
        let mut lo = 0usize;
        let mut hi = order.len();
        let mut matched: Option<usize> = None;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let prefix: Vec<HsModuleInput<'a>> = order[..=mid]
                .iter()
                .map(|&idx| modules[idx].clone())
                .collect();
            match localize(&prefix) {
                Ok(()) => lo = mid + 1,
                Err(sub_err) if matches_original_error(&sub_err, error_msg) => {
                    matched = Some(mid);
                    hi = mid;
                }
                Err(_) => {
                    lo = mid + 1;
                }
            }
        }
        if let Some(idx) = matched {
            return (modules[order[idx]].rel_path, error_msg.to_owned());
        }
    }
    for &idx in &order {
        let closure = module_import_closure(modules, idx);
        let cand: Vec<HsModuleInput<'a>> = closure.iter().map(|&c| modules[c].clone()).collect();
        if let Err(sub_err) = localize(&cand)
            && matches_original_error(&sub_err, error_msg)
        {
            return (modules[idx].rel_path, error_msg.to_owned());
        }
    }

    (first.rel_path, error_msg.to_owned())
}

const SAFE_SUGAR_EXTENSIONS: &[&str] = &[
    "OverloadedStrings",
    "LambdaCase",
    "BangPatterns",
    "ScopedTypeVariables",
    "MultiWayIf",
    "TupleSections",
    "PatternSynonyms",
    "ViewPatterns",
    "Haskell2010",
    "MagicHash",
    "UnboxedTuples",
    "UnboxedSums",
    "RankNTypes",
];

const GHC2021_SAFE_SUGAR_EXTENSIONS: &[&str] = &["BangPatterns", "TupleSections"];

fn is_harmless_negative_extension(ext: &str) -> bool {
    ext.starts_with("No") && ext.len() > 2 && ext.as_bytes()[2].is_ascii_uppercase()
}

fn is_allowed_haskell_extension(ext: &str) -> bool {
    SAFE_SUGAR_EXTENSIONS.contains(&ext) || is_harmless_negative_extension(ext)
}

fn push_unique_extension(out: &mut Vec<String>, ext: &str) {
    if !out.iter().any(|existing| existing == ext) {
        out.push(ext.to_owned());
    }
}

/// Validates a Haskell source against `StrictHaskell2010SafeSugar` (ADR 0111):
/// allows only safe-sugar `LANGUAGE` extensions and rejects `foreign import` / `foreign export`.
pub fn validate_haskell_safe_sugar_source(
    source: &str,
    file_label: &str,
) -> Result<(), Box<Diagnostic>> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut prev_word = String::new();
    let mut prev_was_ident_char = false;

    while i < len {
        // Line comment `-- ...`
        if i + 1 < len && bytes[i] == b'-' && bytes[i + 1] == b'-' {
            prev_word.clear();
            prev_was_ident_char = false;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment or pragma `{- ... -}` / `{-# ... #-}`
        if i + 1 < len && bytes[i] == b'{' && bytes[i + 1] == b'-' {
            prev_word.clear();
            prev_was_ident_char = false;
            if i + 2 < len && bytes[i + 2] == b'#' {
                let pragma_start = i + 3;
                if let Some(rel_end) = source[pragma_start..].find("#-}") {
                    let pragma = &source[pragma_start..pragma_start + rel_end];
                    let mut tokens = pragma
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .filter(|w| !w.is_empty());
                    if tokens
                        .next()
                        .is_some_and(|w| w.eq_ignore_ascii_case("LANGUAGE"))
                    {
                        let body = pragma.trim();
                        let rest = body
                            .get(8..)
                            .unwrap_or("")
                            .trim_start_matches(|c: char| c.is_ascii_whitespace());
                        for raw_ext in rest.split(',') {
                            let ext = raw_ext.trim();
                            if ext.is_empty() {
                                continue;
                            }
                            if !is_allowed_haskell_extension(ext) {
                                return Err(Box::new(Diagnostic::error(
                                    CODE_HASKELL_IMPORT,
                                    Span::new(file_label, 1, 1, ByteRange::new(0, 0)),
                                    format!(
                                        "StrictHaskell2010SafeSugar rejects GHC LANGUAGE extension `{ext}` in `{{-#{}#-}}`",
                                        pragma.trim()
                                    ),
                                )));
                            }
                        }
                    }
                    i = pragma_start + rel_end + 3;
                    continue;
                }
            }
            let mut depth = 1usize;
            i += 2;
            while i + 1 < len && depth > 0 {
                if bytes[i] == b'{' && bytes[i + 1] == b'-' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'-' && bytes[i + 1] == b'}' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                i = len;
            }
            continue;
        }
        // String literal
        if bytes[i] == b'"' {
            prev_word.clear();
            prev_was_ident_char = false;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Char literal (when `'` is not a prime suffix on an identifier)
        if bytes[i] == b'\'' && !prev_was_ident_char {
            prev_word.clear();
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'\'' {
                    i += 1;
                    break;
                } else if bytes[i] == b'\n' {
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Identifier / keyword token
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'\'')
            {
                i += 1;
            }
            let word = &source[start..i];
            if prev_word == "foreign" && (word == "import" || word == "export") {
                return Err(Box::new(Diagnostic::error(
                    CODE_HASKELL_IMPORT,
                    Span::new(file_label, 1, 1, ByteRange::new(0, 0)),
                    format!("StrictHaskell2010SafeSugar rejects FFI declaration 'foreign {word}'"),
                )));
            }
            prev_word.clear();
            prev_word.push_str(word);
            prev_was_ident_char = true;
            continue;
        }
        if bytes[i].is_ascii_alphanumeric() {
            prev_was_ident_char = true;
            prev_word.clear();
            i += 1;
            continue;
        }
        if !bytes[i].is_ascii_whitespace() {
            prev_word.clear();
        }
        prev_was_ident_char = false;
        i += 1;
    }
    Ok(())
}

/// Why a Haskell name cannot be used from Emet, and what to do instead (ADR 0115, ADR 0141).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaskellIneligible {
    pub reason: String,
    pub help: Option<&'static str>,
}

/// Help for the types that a wrapper with a concrete type in the Haskell module avoids.
const HELP_CONCRETE_WRAPPER: &str = "export a wrapper with a concrete type from the Haskell module";

impl HaskellIneligible {
    fn new(reason: String) -> Self {
        Self { reason, help: None }
    }

    fn wrapper(reason: String) -> Self {
        Self {
            reason,
            help: Some(HELP_CONCRETE_WRAPPER),
        }
    }

    /// Adds the help text, if any, to `diag`.
    #[must_use]
    pub fn annotate(&self, diag: Diagnostic) -> Diagnostic {
        match self.help {
            Some(help) => diag.with_help(help),
            None => diag,
        }
    }
}

impl std::fmt::Display for HaskellIneligible {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

/// Exported Haskell function metadata prepared for Emet type checking and lowering.
#[derive(Debug, Clone)]
pub struct HaskellExportBridge {
    pub name: String,
    pub raw_core_symbol: String,
    pub prefixed_core_symbol: String,
    pub wrapper_symbol: String,
    pub arity: usize,
    pub core_params_len: usize,
    /// The type of the function, with the types of Haskell as types of their own (ADR 0153).
    pub emet_scheme: EmetScheme,
}

/// Exported Haskell constructor metadata.
#[derive(Debug, Clone)]
pub struct HaskellCtorBridge {
    pub name: String,
    pub hs_ctor_name: String,
    /// The tag that mimoid gives the constructor. Emet builds and matches the same value.
    pub tag: u32,
    pub arity: usize,
    pub fields: Vec<String>,
    /// Whether each field is declared strict (`!T`).
    pub strict_fields: Vec<bool>,
    pub emet_field_tys: Vec<EmetTy>,
    pub emet_ret_ty: EmetTy,
    pub quantified_vars: BTreeSet<String>,
}

/// Exported Haskell algebraic data type metadata.
#[derive(Debug, Clone)]
pub struct HaskellDataBridge {
    pub name: String,
    pub qualified_name: String,
    pub arity: usize,
    pub params: Vec<(String, Kind)>,
    pub kind_scheme: KindScheme,
    /// The constructors that the module exports and Emet can use.
    pub constructors: Vec<HaskellCtorBridge>,
    /// The names of all constructors of the declaration, exported or not, in its order. No
    /// message may show a name that is not in `constructors`.
    pub declared_constructors: Vec<String>,
    /// Whether some values match only `_`: the module does not export some constructor, or Emet
    /// can use none (ADR 0151).
    pub needs_wildcard: bool,
}

impl HaskellDataBridge {
    /// Adds the constructors that another module exports of the same type.
    pub(crate) fn merge(&mut self, other: &Self) {
        for ctor in &other.constructors {
            if self.constructors.iter().all(|c| c.name != ctor.name) {
                self.constructors.push(ctor.clone());
            }
        }
        let declared = &self.declared_constructors;
        self.constructors
            .sort_by_key(|c| declared.iter().position(|name| *name == c.name));
        self.needs_wildcard = needs_wildcard(&self.constructors, declared);
    }
}

fn needs_wildcard(usable: &[HaskellCtorBridge], declared: &[String]) -> bool {
    usable.is_empty()
        || declared
            .iter()
            .any(|name| usable.iter().all(|c| c.name != *name))
}

/// Whether the grammar of Emet reads `name` as the name of a constructor (`Upper`). It does
/// not read the name of an operator, such as `:+` (ADR 0163).
#[cfg_attr(not(feature = "haskell-import"), allow(dead_code))]
fn is_emet_constructor_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '\''))
}

/// Compiled Haskell dependency ready for Emet type checking and `FrontendCoreModule` merge.
#[derive(Debug, Clone)]
pub struct CompiledHaskellDep {
    pub dep_name: String,
    pub module_name: String,
    pub prefix: String,
    pub exports: Vec<HaskellExportBridge>,
    pub data_types: Vec<HaskellDataBridge>,
    /// Exported Haskell names excluded from Emet boundary wrapper generation with diagnostic reasons.
    pub ineligible_exports: BTreeMap<String, HaskellIneligible>,
    /// `Ty::Con` names of the Haskell types that the exports and data types mention.
    pub type_names: BTreeSet<String>,
    pub core: FrontendCoreModule,
}

impl CompiledHaskellDep {
    /// Returns `(aliases, hs_std_last_segment_alias)` for registering qualified lookups.
    #[must_use]
    pub fn qualified_aliases_for(&self) -> (Vec<String>, Option<String>) {
        let mut aliases = vec![
            self.dep_name.clone(),
            self.module_name.clone(),
            self.module_name.replace('.', "::"),
        ];
        let mut opt_last = None;
        if self.dep_name.starts_with("hs::") {
            if let Some(last_seg) = self.module_name.rsplit('.').next() {
                opt_last = Some(last_seg.to_owned());
            }
        } else if let Some((base_dep, _)) = self.dep_name.split_once("::") {
            let mod_colons = self.module_name.replace('.', "::");
            aliases.push(format!("{base_dep}::{mod_colons}"));
            if let Some(last_seg) = self.module_name.rsplit('.').next() {
                aliases.push(format!("{base_dep}::{last_seg}"));
            }
        } else if let Some(first) = self.dep_name.chars().next() {
            let mut rest = self.dep_name.chars();
            let _ = rest.next();
            aliases.push(format!("{}{}", first.to_ascii_uppercase(), rest.as_str()));
        }
        (aliases, opt_last)
    }

    /// The names that an import with `items` brings into scope, qualified ones included when
    /// `is_qualified`, as the type checker selects them.
    pub(crate) fn imported_names(
        &self,
        items: &ImportItems,
        is_qualified: bool,
    ) -> BTreeMap<String, HaskellName> {
        let mut names = BTreeMap::new();
        if matches!(items, ImportItems::Empty) {
            return names;
        }
        let is_selected = |name: &str| match items {
            ImportItems::All => true,
            ImportItems::Named(list) => list.iter().any(|(item, _)| item == name),
            ImportItems::Module | ImportItems::Empty => false,
        };
        let haskell_name = |name: &str, is_constructor| HaskellName {
            qualified: format!("{}::{name}", self.dep_name),
            is_constructor,
        };
        for data in &self.data_types {
            for ctor in &data.constructors {
                if is_selected(&data.name) || is_selected(&ctor.name) {
                    names.insert(ctor.name.clone(), haskell_name(&ctor.name, true));
                }
            }
        }
        let (mut aliases, last_segment) = self.qualified_aliases_for();
        aliases.extend(last_segment);
        for export in &self.exports {
            if is_selected(&export.name) {
                names.insert(export.name.clone(), haskell_name(&export.name, false));
            }
            if is_qualified {
                for alias in &aliases {
                    let name = format!("{alias}::{}", export.name);
                    names.insert(name, haskell_name(&export.name, false));
                }
            }
        }
        names
    }
}

/// All compiled Haskell dependencies and `hs::...` standard library modules for one build/check.
#[derive(Debug, Clone, Default)]
pub struct CompiledHaskellBundle {
    pub deps: BTreeMap<String, CompiledHaskellDep>,
    pub hs_std_modules: BTreeMap<String, CompiledHaskellDep>,
    /// Additional modules of multi-file `lang = "haskell"` dependencies, keyed by `(dep_name, module_name)`.
    pub dep_submodules: BTreeMap<(String, String), CompiledHaskellDep>,
}

impl CompiledHaskellBundle {
    /// Returns `true` when no Haskell dependencies or `hs::...` modules were compiled.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.deps.is_empty() && self.hs_std_modules.is_empty() && self.dep_submodules.is_empty()
    }

    /// Iterates over all compiled external Haskell dependencies and `hs::...` modules.
    pub fn all_deps(&self) -> impl Iterator<Item = &CompiledHaskellDep> {
        self.deps
            .values()
            .chain(self.hs_std_modules.values())
            .chain(self.dep_submodules.values())
    }

    /// Resolves the primary and/or submodule entries for `dep_name` given `segments` after the dep name.
    #[must_use]
    pub fn resolve_dep_modules<'a>(
        &'a self,
        dep_name: &str,
        segments: &[String],
    ) -> Vec<&'a CompiledHaskellDep> {
        let Some(primary) = self.deps.get(dep_name) else {
            return Vec::new();
        };
        let mut all_for_dep: Vec<&'a CompiledHaskellDep> = vec![primary];
        for ((dname, _), sub) in &self.dep_submodules {
            if dname == dep_name {
                all_for_dep.push(sub);
            }
        }
        if segments.is_empty() {
            return all_for_dep;
        }
        let seg_dot = segments.join(".");
        let exact: Vec<&'a CompiledHaskellDep> = all_for_dep
            .iter()
            .copied()
            .filter(|d| d.module_name == seg_dot)
            .collect();
        if !exact.is_empty() {
            return exact;
        }
        let suffix = format!(".{seg_dot}");
        all_for_dep
            .into_iter()
            .filter(|d| d.module_name.ends_with(&suffix))
            .collect()
    }

    /// Returns `(module_name, reason)` when `sym` is not an eligible export/data/ctor
    /// across `deps` and is listed in at least one module's `ineligible_exports`.
    #[must_use]
    pub fn find_ineligible_named_export<'a>(
        deps: &[&'a CompiledHaskellDep],
        sym: &str,
    ) -> Option<(&'a str, &'a HaskellIneligible)> {
        let is_eligible = deps.iter().any(|dep| {
            dep.exports.iter().any(|e| e.name == sym)
                || dep
                    .data_types
                    .iter()
                    .any(|d| d.name == sym || d.constructors.iter().any(|c| c.name == sym))
        });
        if is_eligible {
            return None;
        }
        deps.iter().find_map(|dep| {
            dep.ineligible_exports
                .get(sym)
                .map(|reason| (dep.module_name.as_str(), reason))
        })
    }
}

/// Result of matching `hs::<segments...>` against `mimoid_hs::program::BASE_LIBRARY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HsStdMatch {
    /// Canonical Haskell module name (e.g. `"Data.List"`, `"Data.Map.Strict"`).
    pub module_name: String,
    /// Module path segments under `hs::` (e.g. `["Data", "List"]`).
    pub module_segments: Vec<String>,
    /// Optional trailing single symbol when importing `hs::Data::List::sort`.
    pub trailing_symbol: Option<String>,
}

/// Resolves segments after `hs::` against `mimoid_hs::program::BASE_LIBRARY` by longest match.
#[must_use]
pub fn resolve_hs_std_segments(segments: &[String]) -> Option<HsStdMatch> {
    #[cfg(feature = "haskell-import")]
    {
        if segments.is_empty() {
            return None;
        }
        let full = segments.join(".");
        if mimoid_hs::program::BASE_LIBRARY
            .iter()
            .any(|(name, _)| *name == full)
        {
            return Some(HsStdMatch {
                module_name: full,
                module_segments: segments.to_vec(),
                trailing_symbol: None,
            });
        }
        if segments.len() >= 2 {
            let prefix_segs = &segments[..segments.len() - 1];
            let prefix = prefix_segs.join(".");
            if mimoid_hs::program::BASE_LIBRARY
                .iter()
                .any(|(name, _)| *name == prefix)
            {
                return Some(HsStdMatch {
                    module_name: prefix,
                    module_segments: prefix_segs.to_vec(),
                    trailing_symbol: segments.last().cloned(),
                });
            }
        }
        None
    }
    #[cfg(not(feature = "haskell-import"))]
    {
        let _ = segments;
        None
    }
}

/// Collects `.hs` source files for a `lang = "haskell"` dependency via `provider` and `overlay`.
pub fn collect_haskell_dep_sources(
    root_dir: &Path,
    dep_name: &str,
    rel_path: &str,
    provider: &dyn SourceProvider,
    overlay: &BTreeMap<PathBuf, String>,
) -> Result<HaskellDepSources, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    if !crate::manifest::is_valid_dependency_path(rel_path) {
        bag.push(Diagnostic::error(
            CODE_HASKELL_IMPORT,
            Span::new("emet.toml", 1, 1, ByteRange::new(0, 0)),
            format!(
                "invalid path `{rel_path}` for Haskell dependency `{dep_name}`: must be a forward-slash `/` relative path"
            ),
        ));
        return Err(bag);
    }

    let canon_root = provider
        .canonicalize(root_dir)
        .unwrap_or_else(|_| crate::vfs::normalize_fs_path(root_dir));
    let target = resolve_haskell_dep_target(&canon_root, root_dir, rel_path, provider, overlay);

    let mut hs_paths = Vec::new();
    let norm_target = normalize_path(&target);
    let (is_single_hs_file, cabal_config_opt) = if provider.is_file(&target)
        || overlay.contains_key(&norm_target)
    {
        if target.extension().and_then(|e| e.to_str()) != Some("hs") {
            bag.push(Diagnostic::error(
                    CODE_HASKELL_IMPORT,
                    Span::new("emet.toml", 1, 1, ByteRange::new(0, 0)),
                    format!(
                        "Haskell dependency `{dep_name}` path `{rel_path}` is not a `.hs` file or directory"
                    ),
                ));
            return Err(bag);
        }
        hs_paths.push(target.clone());
        (true, None)
    } else {
        let cfg = collect_and_validate_cabal_config(&target, false, dep_name, provider, overlay)?;
        let restricted_dirs = cfg.as_ref().and_then(|(cabal_path, cabal_cfg)| {
            if cabal_path.parent().map(normalize_path).as_ref() == Some(&norm_target) {
                cabal_cfg.library_source_dirs.as_deref()
            } else {
                None
            }
        });
        if let Some(src_dirs) = restricted_dirs {
            for src_dir in src_dirs {
                let scan_target = if src_dir == "." {
                    target.clone()
                } else {
                    normalize_path(&provider.join(&target, Path::new(src_dir)))
                };
                collect_hs_files_in_dir(&scan_target, provider, overlay, &mut hs_paths);
            }
        } else {
            collect_hs_files_in_dir(&target, provider, overlay, &mut hs_paths);
        }
        (false, cfg)
    };

    hs_paths.sort();
    hs_paths.dedup();
    if hs_paths.is_empty() {
        bag.push(Diagnostic::error(
            CODE_HASKELL_IMPORT,
            Span::new("emet.toml", 1, 1, ByteRange::new(0, 0)),
            format!("Haskell dependency `{dep_name}` at `{rel_path}` contains no `.hs` files"),
        ));
        return Err(bag);
    }

    let cabal_config = if is_single_hs_file {
        collect_and_validate_cabal_config(&target, true, dep_name, provider, overlay)?
    } else {
        cabal_config_opt
    };
    let (default_extensions, package) = cabal_config.map_or_else(Default::default, |(_, cfg)| {
        (cfg.default_extensions, cfg.package)
    });

    let norm_root_dir = crate::vfs::normalize_fs_path(root_dir);
    let mut files = Vec::with_capacity(hs_paths.len());
    for path in hs_paths {
        let norm = normalize_path(&path);
        let rel_display = crate::vfs::display_path_slashes(
            norm.strip_prefix(&canon_root)
                .or_else(|_| path.strip_prefix(&canon_root))
                .or_else(|_| path.strip_prefix(&norm_root_dir))
                .unwrap_or(&norm),
        );
        let source = if let Some(ov) = overlay.get(&norm) {
            ov.clone()
        } else {
            match provider.read_file(&path) {
                Ok(text) => text,
                Err(err) => {
                    bag.push(Diagnostic::error(
                        CODE_HASKELL_IMPORT,
                        Span::new(rel_display, 1, 1, ByteRange::new(0, 0)),
                        format!("failed to read Haskell source: {err}"),
                    ));
                    return Err(bag);
                }
            }
        };
        if let Err(diag) = validate_haskell_safe_sugar_source(&source, &rel_display) {
            bag.push(*diag);
            return Err(bag);
        }
        files.push(HaskellSourceFile {
            path,
            rel_path: rel_display,
            source,
        });
    }

    Ok(HaskellDepSources {
        dep_name: dep_name.to_owned(),
        files,
        default_extensions,
        package,
    })
}

fn resolve_haskell_dep_target(
    canon_root: &Path,
    root_dir: &Path,
    rel_path: &str,
    provider: &dyn SourceProvider,
    overlay: &BTreeMap<PathBuf, String>,
) -> PathBuf {
    let primary = normalize_path(&provider.join(canon_root, Path::new(rel_path)));
    if provider.exists(&primary) || overlay_has_target(&primary, overlay) {
        return primary;
    }
    let fallback = normalize_path(&provider.join(root_dir, Path::new(rel_path)));
    if provider.exists(&fallback) || overlay_has_target(&fallback, overlay) {
        return fallback;
    }
    primary
}

fn overlay_has_target(target: &Path, overlay: &BTreeMap<PathBuf, String>) -> bool {
    if overlay.contains_key(target) {
        return true;
    }
    let prefix = if target.as_os_str().is_empty() {
        String::new()
    } else {
        format!("{}/", target.to_string_lossy().trim_end_matches('/'))
    };
    overlay
        .keys()
        .any(|p| p.to_string_lossy().starts_with(&prefix))
}

struct CabalConfig {
    default_extensions: Vec<String>,
    /// `.cabal` に無名メイン `library` スタンザが存在する場合のみ `Some`。
    /// 要素はパッケージルートからの相対パス（`hs-source-dirs` 省略時は `["."]`）。
    library_source_dirs: Option<Vec<String>>,
    /// `None` when there is no `name` or no `version`, or when mimoid does not take the name.
    package: Option<HaskellPackageId>,
}

/// The package that the top-level fields `name` and `version` of a `.cabal` file give
/// (ADR 0167).
fn cabal_package(
    name: Option<String>,
    version: Option<String>,
    cabal_label: &str,
) -> Result<Option<HaskellPackageId>, Box<Diagnostic>> {
    let is_part = |part: &str| {
        part.bytes().all(|b| b.is_ascii_alphanumeric())
            && part.bytes().any(|b| b.is_ascii_alphabetic())
    };
    let (Some(name), Some(version)) = (name, version) else {
        return Ok(None);
    };
    if !name.split('-').all(is_part) {
        return Ok(None);
    }
    let number = |n: &str| {
        let canonical = matches!(n.len(), 1..=9)
            && n.bytes().all(|b| b.is_ascii_digit())
            && (n == "0" || !n.starts_with('0'));
        n.parse().ok().filter(|_| canonical)
    };
    let Some(numbers) = version.split('.').map(number).collect() else {
        return Err(Box::new(
            Diagnostic::error(
                CODE_HASKELL_IMPORT,
                Span::new(cabal_label, 1, 1, ByteRange::new(0, 0)),
                format!("invalid `version` `{version}` in `{cabal_label}`"),
            )
            .with_help("write numbers of 1 to 9 digits without leading zeros, joined by `.`"),
        ));
    };
    Ok(Some(HaskellPackageId {
        name,
        version: numbers,
        cabal_path: cabal_label.to_owned(),
    }))
}

fn collect_and_validate_cabal_config(
    target: &Path,
    is_single_hs_file: bool,
    dep_name: &str,
    provider: &dyn SourceProvider,
    overlay: &BTreeMap<PathBuf, String>,
) -> Result<Option<(PathBuf, CabalConfig)>, DiagnosticBag> {
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    let base_dir = if is_single_hs_file {
        target.parent()
    } else {
        Some(target)
    };
    if let Some(dir) = base_dir {
        search_dirs.push(normalize_path(dir));
        if let Some(parent) = dir.parent() {
            let norm_parent = normalize_path(parent);
            if !search_dirs.contains(&norm_parent) {
                search_dirs.push(norm_parent);
            }
        }
    }

    let mut cabal_files: Vec<PathBuf> = Vec::new();
    for dir in &search_dirs {
        if let Ok(names) = provider.read_dir_names(dir) {
            for name in names {
                if name.ends_with(".cabal") {
                    let child = normalize_path(&provider.join(dir, Path::new(&name)));
                    if provider.is_file(&child) && !cabal_files.contains(&child) {
                        cabal_files.push(child);
                    }
                }
            }
        }
        for ov_path in overlay.keys() {
            if ov_path.extension().and_then(|e| e.to_str()) == Some("cabal")
                && ov_path.parent().map(normalize_path).as_ref() == Some(dir)
                && !cabal_files.contains(ov_path)
            {
                cabal_files.push(ov_path.clone());
            }
        }
    }

    cabal_files.sort();
    cabal_files.dedup();
    if cabal_files.is_empty() {
        return Ok(None);
    }
    if cabal_files.len() > 1 {
        let joined = cabal_files
            .iter()
            .map(|p| crate::vfs::display_path_slashes(p))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(DiagnosticBag::new().with(Diagnostic::error(
            CODE_HASKELL_IMPORT,
            Span::new("emet.toml", 1, 1, ByteRange::new(0, 0)),
            format!("ambiguous `.cabal` files for Haskell dependency `{dep_name}`: {joined}"),
        )));
    }

    let cabal_path = cabal_files.remove(0);
    let cabal_display = crate::vfs::display_path_slashes(&cabal_path);
    let cabal_text = if let Some(ov) = overlay.get(&cabal_path) {
        ov.clone()
    } else {
        provider.read_file(&cabal_path).map_err(|err| {
            DiagnosticBag::new().with(Diagnostic::error(
                CODE_HASKELL_IMPORT,
                Span::new(cabal_display.clone(), 1, 1, ByteRange::new(0, 0)),
                format!("failed to read `.cabal` file: {err}"),
            ))
        })?
    };

    let cfg = parse_cabal_config(&cabal_text, &cabal_display)
        .map_err(|diag| DiagnosticBag::new().with(*diag))?;
    Ok(Some((cabal_path, cfg)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CabalField {
    DefaultExtensions,
    DefaultLanguage,
    HsSourceDirs,
    Name,
    Version,
}

fn validate_cabal_source_dir(token: &str, cabal_label: &str) -> Result<(), Box<Diagnostic>> {
    let invalid = |reason: &str| {
        Box::new(Diagnostic::error(
            CODE_HASKELL_IMPORT,
            Span::new(cabal_label, 1, 1, ByteRange::new(0, 0)),
            format!("invalid `.cabal` library `hs-source-dirs` entry `{token}`: {reason}"),
        ))
    };
    if token.contains('\0') {
        return Err(invalid("must not contain NUL byte"));
    }
    if token.contains('\\') {
        return Err(invalid("must not contain backslash `\\`"));
    }
    if token.starts_with('/') || Path::new(token).is_absolute() {
        return Err(invalid("must be a relative path"));
    }
    let mut depth: isize = 0;
    for seg in token.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            depth -= 1;
            if depth < 0 {
                return Err(invalid("must not escape package root via `..`"));
            }
        } else {
            depth += 1;
        }
    }
    Ok(())
}

fn parse_cabal_config(cabal_text: &str, cabal_label: &str) -> Result<CabalConfig, Box<Diagnostic>> {
    let mut active: Option<(CabalField, usize)> = None;
    let mut extensions = Vec::new();
    let mut has_ghc2021 = false;
    let mut in_main_library = false;
    let mut has_main_library = false;
    let mut hs_source_dirs = Vec::new();
    let mut name = None;
    let mut version = None;

    for raw_line in cabal_text.lines() {
        let without_comment = strip_cabal_line_comment(raw_line);
        let trimmed = without_comment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = without_comment
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();

        if let Some((field, field_indent)) = active {
            if indent > field_indent {
                if let CabalField::Name | CabalField::Version = field {
                    let value = if field == CabalField::Name {
                        &mut name
                    } else {
                        &mut version
                    };
                    let value: &mut String = value.get_or_insert_default();
                    if !value.is_empty() {
                        value.push(' ');
                    }
                    value.push_str(trimmed);
                    continue;
                }
                apply_cabal_field_value(
                    field,
                    trimmed,
                    cabal_label,
                    &mut extensions,
                    &mut has_ghc2021,
                    &mut hs_source_dirs,
                )?;
                continue;
            }
            active = None;
        }

        if indent == 0 {
            if trimmed.eq_ignore_ascii_case("library") {
                in_main_library = true;
                has_main_library = true;
                continue;
            }
            in_main_library = false;
        }

        if let Some((key, val)) = trimmed.split_once(':') {
            let key_trimmed = key.trim();
            // The last of several fields counts, as in Cabal.
            if indent == 0 && key_trimmed.eq_ignore_ascii_case("name") {
                active = Some((CabalField::Name, indent));
                name = Some(val.trim().to_owned());
            } else if indent == 0 && key_trimmed.eq_ignore_ascii_case("version") {
                active = Some((CabalField::Version, indent));
                version = Some(val.trim().to_owned());
            } else if key_trimmed.eq_ignore_ascii_case("default-extensions") {
                active = Some((CabalField::DefaultExtensions, indent));
                apply_cabal_field_value(
                    CabalField::DefaultExtensions,
                    val.trim(),
                    cabal_label,
                    &mut extensions,
                    &mut has_ghc2021,
                    &mut hs_source_dirs,
                )?;
            } else if key_trimmed.eq_ignore_ascii_case("default-language") {
                active = Some((CabalField::DefaultLanguage, indent));
                apply_cabal_field_value(
                    CabalField::DefaultLanguage,
                    val.trim(),
                    cabal_label,
                    &mut extensions,
                    &mut has_ghc2021,
                    &mut hs_source_dirs,
                )?;
            } else if in_main_library && key_trimmed.eq_ignore_ascii_case("hs-source-dirs") {
                active = Some((CabalField::HsSourceDirs, indent));
                apply_cabal_field_value(
                    CabalField::HsSourceDirs,
                    val.trim(),
                    cabal_label,
                    &mut extensions,
                    &mut has_ghc2021,
                    &mut hs_source_dirs,
                )?;
            }
        }
    }

    if has_ghc2021 {
        for ext in GHC2021_SAFE_SUGAR_EXTENSIONS {
            push_unique_extension(&mut extensions, ext);
        }
    }

    let library_source_dirs = if has_main_library {
        if hs_source_dirs.is_empty() {
            Some(vec![".".to_owned()])
        } else {
            Some(hs_source_dirs)
        }
    } else {
        None
    };

    Ok(CabalConfig {
        default_extensions: extensions,
        library_source_dirs,
        package: cabal_package(name, version, cabal_label)?,
    })
}

fn strip_cabal_line_comment(line: &str) -> &str {
    match line.find("--") {
        Some(idx) => &line[..idx],
        None => line,
    }
}

fn apply_cabal_field_value(
    field: CabalField,
    value: &str,
    cabal_label: &str,
    extensions: &mut Vec<String>,
    has_ghc2021: &mut bool,
    hs_source_dirs: &mut Vec<String>,
) -> Result<(), Box<Diagnostic>> {
    for token in value
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        match field {
            CabalField::DefaultExtensions => {
                if !is_allowed_haskell_extension(token) {
                    return Err(Box::new(Diagnostic::error(
                        CODE_HASKELL_IMPORT,
                        Span::new(cabal_label, 1, 1, ByteRange::new(0, 0)),
                        format!(
                            "StrictHaskell2010SafeSugar rejects `.cabal` default-extension `{token}`"
                        ),
                    )));
                }
                push_unique_extension(extensions, token);
            }
            CabalField::DefaultLanguage => {
                if token.eq_ignore_ascii_case("GHC2021") {
                    *has_ghc2021 = true;
                } else if !token.eq_ignore_ascii_case("Haskell2010") {
                    return Err(Box::new(Diagnostic::error(
                        CODE_HASKELL_IMPORT,
                        Span::new(cabal_label, 1, 1, ByteRange::new(0, 0)),
                        format!(
                            "StrictHaskell2010SafeSugar rejects `.cabal` default-language `{token}`"
                        ),
                    )));
                }
            }
            CabalField::HsSourceDirs => {
                validate_cabal_source_dir(token, cabal_label)?;
                if !hs_source_dirs.iter().any(|existing| existing == token) {
                    hs_source_dirs.push(token.to_owned());
                }
            }
            // `parse_cabal_config` reads these whole.
            CabalField::Name | CabalField::Version => {}
        }
    }
    Ok(())
}

fn collect_hs_files_in_dir(
    target: &Path,
    provider: &dyn SourceProvider,
    overlay: &BTreeMap<PathBuf, String>,
    out: &mut Vec<PathBuf>,
) {
    let norm_target = normalize_path(target);
    if provider.is_dir(target) {
        collect_hs_files_recursive(target, provider, out);
        for ov_path in overlay.keys() {
            if ov_path.starts_with(&norm_target)
                && ov_path.extension().and_then(|e| e.to_str()) == Some("hs")
                && !out.iter().any(|p| normalize_path(p) == *ov_path)
            {
                out.push(ov_path.clone());
            }
        }
    } else {
        // Check if overlay contains virtual files under `norm_target/`.
        let prefix = if norm_target.as_os_str().is_empty() {
            String::new()
        } else {
            format!("{}/", norm_target.to_string_lossy().trim_end_matches('/'))
        };
        for ov_path in overlay.keys() {
            let ov_str = ov_path.to_string_lossy();
            if ov_str.starts_with(&prefix)
                && ov_path.extension().and_then(|e| e.to_str()) == Some("hs")
            {
                out.push(ov_path.clone());
            }
        }
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    crate::vfs::canonicalize_normalized(path)
        .unwrap_or_else(|_| crate::vfs::normalize_fs_path(path))
}

fn collect_hs_files_recursive(dir: &Path, provider: &dyn SourceProvider, out: &mut Vec<PathBuf>) {
    let Ok(entries) = provider.read_dir_names(dir) else {
        return;
    };
    for name in entries {
        let child = provider.join(dir, Path::new(&name));
        if provider.is_dir(&child) {
            collect_hs_files_recursive(&child, provider, out);
        } else if provider.is_file(&child)
            && child.extension().and_then(|e| e.to_str()) == Some("hs")
        {
            out.push(child);
        }
    }
}

/// The names under which Haskell sources can import the Emet module `mod_id`.
pub(crate) fn haskell_module_names(
    mod_id: &ModuleId,
    is_entry: bool,
    package_name: &str,
) -> Vec<String> {
    let mut names = vec!["EmetHost".to_owned()];
    if is_entry {
        names.push("Main".to_owned());
    }
    if !package_name.is_empty() {
        names.push(to_pascal_case(package_name));
    }
    if !mod_id.segments.is_empty() {
        let seg_pascal: Vec<String> = mod_id.segments.iter().map(|s| to_pascal_case(s)).collect();
        names.push(seg_pascal.join("."));
        if let Some(last) = seg_pascal.last() {
            names.push(last.clone());
        }
    }
    names.sort();
    names.dedup();
    names
}

fn to_pascal_case(raw: &str) -> String {
    let mut out = String::new();
    for part in raw.split(|c: char| !c.is_ascii_alphanumeric()) {
        if part.is_empty() {
            continue;
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
    }
    if out.is_empty() {
        "Main".to_owned()
    } else {
        out
    }
}

mod exports;
pub(crate) mod names;

pub use exports::{ExternalEmetBridge, extract_emet_external_symbols};

#[cfg(feature = "haskell-import")]
mod imp {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    use mimoid::frontend_ir::{
        FrontendCoreModule as MfeCore, FrontendExpr, FrontendFunc, FrontendValType, InlineHint,
        force_thunk_boundary,
    };
    use mimoid_hs::types as hty;
    use mimoid_hs::{
        HASKELL_GRAMMAR, HaskellCompileOptions, HaskellExternalSymbol, HaskellInterface,
        HaskellPackage, HaskellSubsetPolicy, compile_base_library_module_with_parser_and_options,
        compile_program_with_parser_and_options,
    };

    const HS_TAG_NIL: u32 = 100;
    const HS_TAG_CONS: u32 = 101;
    const HS_NIL: &str = "__HsNil";
    const HS_CONS: &str = "__HsCons";

    /// Combined input for resolving modules across multiple `lang = "haskell"`
    /// dependencies in a single compilation space (ADR 0118).
    struct CombinedHaskellProgram<'a> {
        /// Normalized module entries; duplicate fully-qualified module names
        /// are rejected with `E03006` during construction.
        modules: Vec<HsModuleInput<'a>>,
    }

    impl<'a> CombinedHaskellProgram<'a> {
        fn from_deps(deps: &'a BTreeMap<String, HaskellDepSources>) -> Result<Self, DiagnosticBag> {
            let mut modules = Vec::new();
            let mut seen_module_owners: BTreeMap<String, (&str, &str)> = BTreeMap::new();

            for (dep_name, dep_src) in deps {
                for ext in &dep_src.default_extensions {
                    if !super::is_allowed_haskell_extension(ext) {
                        return Err(DiagnosticBag::new().with(Diagnostic::error(
                            CODE_HASKELL_IMPORT,
                            Span::new("emet.toml", 1, 1, ByteRange::new(0, 0)),
                            format!(
                                "StrictHaskell2010SafeSugar rejects `.cabal` default-extension `{ext}`"
                            ),
                        )));
                    }
                }
                let has_cabal_overloaded_strings = dep_src
                    .default_extensions
                    .iter()
                    .any(|ext| ext == "OverloadedStrings");
                for f in &dep_src.files {
                    super::validate_haskell_safe_sugar_source(&f.source, &f.rel_path)
                        .map_err(|diag| DiagnosticBag::new().with(*diag))?;
                    let effective_src = if has_cabal_overloaded_strings
                        && !f.source.contains("OverloadedStrings")
                    {
                        format!("{{-# LANGUAGE OverloadedStrings #-}} {}", f.source)
                    } else {
                        f.source.clone()
                    };
                    let mod_name = super::extract_hs_module_name(&effective_src, &f.path);
                    if let Some((prev_dep, prev_path)) = seen_module_owners
                        .insert(mod_name.clone(), (dep_name.as_str(), f.rel_path.as_str()))
                    {
                        return Err(DiagnosticBag::new().with(Diagnostic::error(
                            CODE_HASKELL_IMPORT,
                            Span::new(f.rel_path.as_str(), 1, 1, ByteRange::new(0, 0)),
                            format!(
                                "duplicate Haskell module `{mod_name}` defined in dependency `{prev_dep}` ({prev_path}) and `{dep_name}` ({})",
                                f.rel_path
                            ),
                        )));
                    }
                    modules.push(HsModuleInput {
                        dep_name: dep_name.as_str(),
                        path: f.path.clone(),
                        rel_path: f.rel_path.as_str(),
                        module_name: mod_name,
                        source: effective_src,
                    });
                }
            }

            Ok(Self { modules })
        }
    }

    /// The packages of the dependencies, in the order of their names (ADR 0167).
    fn packages_of(
        deps: &BTreeMap<String, HaskellDepSources>,
    ) -> Result<Vec<HaskellPackage>, DiagnosticBag> {
        let mut packages: BTreeMap<&str, &HaskellPackageId> = BTreeMap::new();
        for package in deps.values().filter_map(|dep| dep.package.as_ref()) {
            let first = *packages.entry(&package.name).or_insert(package);
            if first.version != package.version {
                return Err(DiagnosticBag::new().with(Diagnostic::error(
                    CODE_HASKELL_IMPORT,
                    Span::new(package.cabal_path.as_str(), 1, 1, ByteRange::new(0, 0)),
                    format!(
                        "Haskell package `{}` has version {} in `{}` and version {} in `{}`",
                        package.name,
                        first.version_text(),
                        first.cabal_path,
                        package.version_text(),
                        package.cabal_path,
                    ),
                )));
            }
        }
        Ok(packages
            .into_values()
            .map(|package| HaskellPackage {
                name: package.name.clone(),
                version: package.version.clone(),
            })
            .collect())
    }

    /// Whether `msg` says that a `Paths_` module is missing, which cabal generates.
    fn misses_paths_module(msg: &str) -> bool {
        msg.contains("unknown module 'Paths_")
    }

    /// The error of mimoid for `file`.
    fn compile_error(file: &str, msg: String) -> DiagnosticBag {
        let misses_paths = misses_paths_module(&msg);
        let diag = Diagnostic::error(
            CODE_HASKELL_IMPORT,
            Span::new(file, 1, 1, ByteRange::new(0, 0)),
            msg,
        );
        DiagnosticBag::new().with(if misses_paths {
            diag.with_help(
                "this module is generated from the `name` and `version` of a `.cabal` file; no Haskell dependency has a `.cabal` file that names this package",
            )
        } else {
            diag
        })
    }

    pub fn compile_bundle(
        deps: &BTreeMap<String, HaskellDepSources>,
        hs_std_modules: &BTreeSet<String>,
        external_symbols: &[ExternalEmetBridge],
    ) -> Result<CompiledHaskellBundle, DiagnosticBag> {
        let mut bundle = CompiledHaskellBundle::default();
        if deps.is_empty() && hs_std_modules.is_empty() {
            return Ok(bundle);
        }

        let combined = CombinedHaskellProgram::from_deps(deps)?;
        let (hs_externals, rejected) =
            build_hs_external_symbols(external_symbols, &combined.modules);
        for module in &combined.modules {
            if let Some(found) = rejected_import(&rejected, module, None) {
                return Err(DiagnosticBag::new().with(found.diagnostic(module)));
            }
        }
        let opts = HaskellCompileOptions {
            policy: HaskellSubsetPolicy::Standard,
            external_symbols: hs_externals,
            packages: packages_of(deps)?,
            ..Default::default()
        };
        let std_opts = HaskellCompileOptions {
            policy: HaskellSubsetPolicy::StrictHaskell2010,
            ..Default::default()
        };
        type ParseCache = RefCell<BTreeMap<(String, String), Vec<u8>>>;
        let parse_cache: Rc<ParseCache> = Rc::default();
        let cache = Rc::clone(&parse_cache);
        let parser = move |grammar: &str, input: &str| -> Result<Vec<u8>, String> {
            let effective_grammar = if grammar.trim().is_empty() {
                HASKELL_GRAMMAR
            } else {
                grammar
            };
            let key = (effective_grammar.to_owned(), input.to_owned());
            if let Some(cached) = cache.borrow().get(&key) {
                return Ok(cached.clone());
            }
            let bytes = crate::peg_json::parse_grammar_cbor_bytes(effective_grammar, input)?;
            cache.borrow_mut().insert(key, bytes.clone());
            Ok(bytes)
        };

        // The note of mimoid on a missing `Paths_` module names an option of its command.
        let compile = |files: &[(PathBuf, String)]| {
            compile_program_with_parser_and_options(files, &opts, &parser).map_err(|msg| {
                if !misses_paths_module(&msg) {
                    return msg;
                }
                let lines: Vec<&str> = msg.lines().filter(|l| !l.starts_with("note:")).collect();
                lines.join("\n")
            })
        };

        if !combined.modules.is_empty() {
            let files: Vec<(PathBuf, String)> = combined
                .modules
                .iter()
                .map(|m| (m.path.clone(), m.source.clone()))
                .collect();
            let compiled = compile(&files).map_err(|msg| {
                if let Some(name) = extract_quoted_after(&msg, "unknown function '")
                    .or_else(|| extract_quoted_after(&msg, "does not export '"))
                    && let Some(diag) = combined.modules.iter().find_map(|m| {
                        Some(rejected_import(&rejected, m, Some(name))?.diagnostic(m))
                    })
                {
                    return DiagnosticBag::new().with(diag);
                }
                let (attr_file, attr_msg) =
                    super::attribute_hs_compile_error(&combined.modules, &msg, |cand| {
                        let cand_files: Vec<(PathBuf, String)> = cand
                            .iter()
                            .map(|m| (m.path.clone(), m.source.clone()))
                            .collect();
                        compile(&cand_files).map(|_| ())
                    });
                compile_error(attr_file, attr_msg)
            })?;

            let hs_prefix = if deps.len() == 1 {
                let only_dep = deps.keys().next().map_or("", String::as_str);
                format!("__hs_{}__", sanitize_ident(only_dep))
            } else {
                "__hs_combined__".to_owned()
            };

            let mut entry_outputs: Vec<(&str, mimoid_hs::HaskellInterface)> =
                Vec::with_capacity(files.len());
            let mut seen_mods: BTreeSet<String> = BTreeSet::new();
            seen_mods.insert(compiled.interface.module_name.clone());
            entry_outputs.push((combined.modules[0].dep_name, compiled.interface));

            if files.len() > 1 {
                for idx in 1..files.len() {
                    let closure = super::module_import_closure(&combined.modules, idx);
                    let subset_files: Vec<(PathBuf, String)> =
                        closure.iter().map(|&i| files[i].clone()).collect();
                    let sub_compiled = compile(&subset_files).map_err(|msg| {
                        let subset_inputs: Vec<HsModuleInput<'_>> = closure
                            .iter()
                            .map(|&i| combined.modules[i].clone())
                            .collect();
                        let (attr_file, attr_msg) =
                            super::attribute_hs_compile_error(&subset_inputs, &msg, |cand| {
                                let cand_files: Vec<(PathBuf, String)> = cand
                                    .iter()
                                    .map(|m| (m.path.clone(), m.source.clone()))
                                    .collect();
                                compile(&cand_files).map(|_| ())
                            });
                        compile_error(attr_file, attr_msg)
                    })?;
                    if seen_mods.insert(sub_compiled.interface.module_name.clone()) {
                        entry_outputs
                            .push((combined.modules[idx].dep_name, sub_compiled.interface));
                    }
                }
            }

            let all_hs_data: Vec<mimoid_hs::HaskellDataSig> = entry_outputs
                .iter()
                .flat_map(|(_, iface)| iface.data_types.iter().cloned())
                .collect();

            let mut empty_core_template = compiled.core.clone();
            empty_core_template.ctors.clear();
            empty_core_template.builtins.clear();
            empty_core_template.host_effects.clear();
            empty_core_template.funcs.clear();
            empty_core_template.cafs.clear();
            empty_core_template.origins.clear();

            let (mfe_core, shared_meta) = prepare_primary_core_and_meta(compiled.core, &hs_prefix);
            let shared_types = SharedBoundaryTypes::new(&all_hs_data, &parse_cache.borrow());

            let mut primary_core_slot = Some(mfe_core);
            for (idx, (dep_name, iface)) in entry_outputs.into_iter().enumerate() {
                let sanitized_dep = sanitize_ident(dep_name);
                let is_primary_for_dep = !bundle.deps.contains_key(dep_name);
                let use_primary_core = idx == 0;
                let core_for_entry = if use_primary_core {
                    primary_core_slot
                        .take()
                        .unwrap_or_else(|| empty_core_template.clone())
                } else {
                    empty_core_template.clone()
                };
                let externals_for_entry = if use_primary_core {
                    external_symbols
                } else {
                    &[]
                };

                if is_primary_for_dep {
                    let dep = build_compiled_dep_from_parts(
                        dep_name,
                        &hs_prefix,
                        &format!("__hs_wrap__{sanitized_dep}__"),
                        iface,
                        core_for_entry,
                        externals_for_entry,
                        &shared_meta,
                        &shared_types,
                    )?;
                    bundle.deps.insert(dep_name.to_owned(), dep);
                } else {
                    let sub_mod_name = iface.module_name.clone();
                    let sanitized_mod = sanitize_ident(&sub_mod_name);
                    let sub_dep_key = format!("{dep_name}::{sub_mod_name}");
                    let sub_dep = build_compiled_dep_from_parts(
                        &sub_dep_key,
                        &hs_prefix,
                        &format!("__hs_wrap__{sanitized_dep}__{sanitized_mod}__"),
                        iface,
                        core_for_entry,
                        externals_for_entry,
                        &shared_meta,
                        &shared_types,
                    )?;
                    bundle
                        .dep_submodules
                        .insert((dep_name.to_owned(), sub_mod_name), sub_dep);
                }
            }
        }

        for mod_name in hs_std_modules {
            if !mimoid_hs::program::BASE_LIBRARY
                .iter()
                .any(|(name, _)| *name == mod_name)
            {
                return Err(DiagnosticBag::new().with(Diagnostic::error(
                    CODE_HASKELL_IMPORT,
                    Span::new("emet.toml", 1, 1, ByteRange::new(0, 0)),
                    format!("unknown Haskell standard library module `{mod_name}`"),
                )));
            }
            let compiled =
                compile_base_library_module_with_parser_and_options(mod_name, &std_opts, &parser)
                    .map_err(|msg| {
                    DiagnosticBag::new().with(Diagnostic::error(
                        CODE_HASKELL_IMPORT,
                        Span::new(mod_name.as_str(), 1, 1, ByteRange::new(0, 0)),
                        msg,
                    ))
                })?;

            let sanitized_mod = sanitize_ident(mod_name);
            let dep_key = format!("hs::{}", mod_name.replace('.', "::"));
            let hs_prefix = format!("__hs_std__{sanitized_mod}__");
            let (core, meta) = prepare_primary_core_and_meta(compiled.core, &hs_prefix);
            let shared_types =
                SharedBoundaryTypes::new(&compiled.interface.data_types, &parse_cache.borrow());
            let dep = build_compiled_dep_from_parts(
                &dep_key,
                &hs_prefix,
                &format!("__hs_std__wrap__{sanitized_mod}__"),
                compiled.interface,
                core,
                &[],
                &meta,
                &shared_types,
            )?;
            bundle.hs_std_modules.insert(mod_name.clone(), dep);
        }

        Ok(bundle)
    }

    fn sanitize_ident(raw: &str) -> String {
        raw.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect()
    }

    fn hs_gen_var_name(idx: u32) -> String {
        let letters = b"abcdefghijklmnopqrstuvwxyz";
        let ch = letters[(idx % 26) as usize] as char;
        if idx < 26 {
            ch.to_string()
        } else {
            format!("{ch}{}", idx / 26)
        }
    }

    fn strip_hs_qual(raw: &str) -> &str {
        if let Some((_, rest)) = raw.rsplit_once('.') {
            rest
        } else {
            raw
        }
    }

    /// The `Ty::Con` name of the type constructor `raw`. mimoid qualifies every type with the
    /// module that defines it, except those with a syntax of their own.
    fn hs_con_name(raw: &str) -> String {
        match raw {
            "->" => "Prelude.Fn".to_owned(),
            "[]" => "Prelude.List".to_owned(),
            "()" => "Prelude.Unit".to_owned(),
            c if c.starts_with("(,") => format!("Prelude.Tuple{}", c.len() - 1),
            c if c.contains('.') => c.to_owned(),
            c => format!("Prelude.{c}"),
        }
    }

    /// The inverse of `hs_con_name`.
    fn hs_con_of(name: &str) -> hty::Ty {
        match name {
            "Prelude.Fn" => hty::tcon("->"),
            "Prelude.List" => hty::tcon("[]"),
            "Prelude.Unit" => hty::tcon("()"),
            _ => match name
                .strip_prefix("Prelude.Tuple")
                .and_then(|n| n.parse::<usize>().ok())
            {
                Some(n) => hty::tcon(&format!("({})", ",".repeat(n.saturating_sub(1)))),
                None => hty::tcon(name),
            },
        }
    }

    /// The Haskell type `ty` as Emet sees it. Only the arrows of a function itself become
    /// arrows of Emet; a function inside another type is a `Prelude.Fn` (ADR 0153).
    fn hs_ty_to_emet(ty: &hty::Ty) -> EmetTy {
        match ty.as_fun() {
            Some((param, ret)) => EmetTy::Fun {
                multiplicity: Multiplicity::Many,
                param_name: None,
                param: Box::new(hs_value_ty_to_emet(param)),
                effect: EffRow::pure(),
                ret: Box::new(hs_ty_to_emet(ret)),
            },
            None => hs_value_ty_to_emet(ty),
        }
    }

    fn hs_value_ty_to_emet(ty: &hty::Ty) -> EmetTy {
        match ty {
            hty::Ty::Gen(i) => EmetTy::Var(hs_gen_var_name(*i)),
            hty::Ty::Var(v) => EmetTy::Var(format!("_hv{v}")),
            hty::Ty::Con(c) => EmetTy::Con(hs_con_name(c)),
            hty::Ty::App(f, a) => EmetTy::App(
                Box::new(hs_value_ty_to_emet(f)),
                Box::new(hs_value_ty_to_emet(a)),
            ),
            // The checks at the boundary reject everything that has this type.
            hty::Ty::Forall(_) | hty::Ty::Bound(..) => EmetTy::Con("forall".to_owned()),
        }
    }

    fn hs_scheme_to_emet(scheme: &hty::Scheme, arities: &ParamArities) -> EmetScheme {
        let mut vars = vec![0; usize::try_from(scheme.ngen).unwrap_or(0)];
        note_param_arities(&scheme.ty, arities, &mut vars);
        let var_kinds = (0..scheme.ngen)
            .zip(&vars)
            .map(|(i, arity)| (hs_gen_var_name(i), super::names::kind_of_arity(*arity)))
            .collect();
        let constraints = scheme
            .preds
            .iter()
            .map(|p| ClassConstraint {
                class_name: strip_hs_qual(&p.class).to_owned(),
                args: p.args.iter().map(hs_value_ty_to_emet).collect(),
            })
            .collect();
        EmetScheme {
            constraints,
            var_kinds,
            kind_vars: Vec::new(),
            ty: hs_ty_to_emet(&scheme.ty),
            literals: None,
        }
    }

    /// For each data type, how many arguments each of its type parameters takes.
    type ParamArities = BTreeMap<String, Vec<usize>>;

    /// Raises `vars[i]` to the number of arguments that `ty` applies `Gen(i)` to, or that the
    /// data type it is passed to applies it to.
    fn note_param_arities(ty: &hty::Ty, arities: &ParamArities, vars: &mut [usize]) {
        let gen_index = |t: &hty::Ty| match t {
            hty::Ty::Gen(i) => usize::try_from(*i).ok(),
            _ => None,
        };
        let raise = |vars: &mut [usize], i: Option<usize>, n: usize| {
            if let Some(slot) = i.and_then(|i| vars.get_mut(i)) {
                *slot = (*slot).max(n);
            }
        };
        let (head, args) = ty.spine();
        raise(vars, gen_index(head), args.len());
        if let hty::Ty::Con(c) = head
            && let Some(params) = arities.get(c)
        {
            for (arg, n) in args.iter().zip(params) {
                raise(vars, gen_index(arg), *n);
            }
        }
        for arg in args {
            note_param_arities(arg, arities, vars);
        }
    }

    fn param_arities(data: &[mimoid_hs::HaskellDataSig]) -> ParamArities {
        let mut arities: ParamArities = data
            .iter()
            .map(|d| (d.qualified_name.clone(), vec![0; d.arity]))
            .collect();
        loop {
            let mut changed = false;
            for d in data {
                let mut vars = arities[&d.qualified_name].clone();
                for c in &d.constructors {
                    for field in split_hs_fun_params_raw(&c.scheme.ty) {
                        note_param_arities(field, &arities, &mut vars);
                    }
                }
                if arities[&d.qualified_name] != vars {
                    arities.insert(d.qualified_name.clone(), vars);
                    changed = true;
                }
            }
            if !changed {
                return arities;
            }
        }
    }

    /// The type of an Emet function for the Haskell type checker, with `ty` from
    /// `exports::haskell_signature`.
    fn emet_ty_to_hs(ty: &EmetTy, vars: &mut Vec<String>) -> hty::Ty {
        match ty {
            EmetTy::Fun { param, ret, .. } => {
                hty::fun(emet_ty_to_hs(param, vars), emet_ty_to_hs(ret, vars))
            }
            EmetTy::App(f, a) => hty::tapp(emet_ty_to_hs(f, vars), emet_ty_to_hs(a, vars)),
            EmetTy::Var(name) => {
                let index = vars.iter().position(|v| v == name).unwrap_or_else(|| {
                    vars.push(name.clone());
                    vars.len() - 1
                });
                hty::Ty::Gen(u32::try_from(index).unwrap_or(0))
            }
            EmetTy::Con(name) => hs_con_of(name),
            _ => hty::tcon("()"),
        }
    }

    /// An Emet function whose type mentions an Emet type, which Haskell cannot import.
    struct RejectedEmetFunction<'a> {
        bridge: &'a ExternalEmetBridge,
        emet_type: String,
    }

    impl RejectedEmetFunction<'_> {
        fn diagnostic(&self, module: &HsModuleInput<'_>) -> Diagnostic {
            let (at, width) = import_position(&module.source, &self.bridge.hs_module_names);
            Diagnostic::error(
                CODE_HASKELL_IMPORT,
                Span::from_source(module.rel_path, &module.source, at, at + width),
                format!(
                    "Emet function `{}` uses the Emet type `{}`",
                    self.bridge.shown_name, self.emet_type
                ),
            )
            .with_help("write its type with hs::Prelude::Int and convert inside with std::Haskell")
            .with_related(crate::diagnostic::RelatedSpan::new(
                self.bridge.sig_span.clone(),
                "the Emet function is declared here",
            ))
        }
    }

    /// The byte offset and length of the import of one of `names` in a Haskell source.
    fn import_position(source: &str, names: &[String]) -> (usize, usize) {
        let mut offset = 0;
        for line in source.split_inclusive('\n') {
            if line.trim_start().starts_with("import")
                && super::extract_hs_imports(line)
                    .iter()
                    .any(|m| names.contains(m))
            {
                return (offset, line.trim_end().len());
            }
            offset += line.len();
        }
        (0, 0)
    }

    /// The Emet functions in the import lists of `module`, or named by `unknown`, the name
    /// that the Haskell compiler did not find.
    fn rejected_import<'r, 'a>(
        rejected: &'r [RejectedEmetFunction<'a>],
        module: &HsModuleInput<'_>,
        unknown: Option<&str>,
    ) -> Option<&'r RejectedEmetFunction<'a>> {
        let imported: BTreeMap<String, BTreeSet<String>> =
            super::extract_hs_import_lists(&module.source);
        rejected.iter().find(|r| {
            r.bridge.hs_module_names.iter().any(|m| {
                imported.get(m).is_some_and(|names| {
                    names.contains(&r.bridge.name)
                        || unknown.is_some_and(|u| strip_hs_qual(u) == r.bridge.name)
                })
            })
        })
    }

    fn build_hs_external_symbols<'a>(
        bridges: &'a [ExternalEmetBridge],
        modules: &[HsModuleInput<'_>],
    ) -> (Vec<HaskellExternalSymbol>, Vec<RejectedEmetFunction<'a>>) {
        let owner_of = |path: &[String]| type_owner(path, modules);
        let mut out = Vec::new();
        let mut rejected = Vec::new();
        for b in bridges {
            let ty = match super::exports::haskell_signature(&b.emet_sig_ty, &owner_of) {
                Ok(ty) => ty,
                Err(emet_type) => {
                    rejected.push(RejectedEmetFunction {
                        bridge: b,
                        emet_type,
                    });
                    continue;
                }
            };
            let mut vars = Vec::new();
            let hs_ty = emet_ty_to_hs(&ty, &mut vars);
            let scheme = hty::Scheme {
                ngen: u32::try_from(vars.len()).unwrap_or(0),
                preds: Vec::new(),
                equalities: Vec::new(),
                ty: hs_ty,
            };
            for mod_name in &b.hs_module_names {
                out.push(HaskellExternalSymbol {
                    module_name: mod_name.clone(),
                    name: b.name.clone(),
                    core_symbol: b.bridge_core_symbol.clone(),
                    scheme: scheme.clone(),
                });
            }
        }
        (out, rejected)
    }

    /// The qualified name of the data type that `path`, such as `hs::Data::Map::Map`, names,
    /// found by following the imports from the named module to the declaration.
    fn type_owner(path: &[String], modules: &[HsModuleInput<'_>]) -> Option<String> {
        let (root, rest) = path.split_first()?;
        let (name, module) = rest.split_last()?;
        let module = module.join(".");
        let suffix = format!(".{module}");
        let mut queue: VecDeque<String> = if root == "hs" {
            VecDeque::from([module])
        } else {
            modules
                .iter()
                .filter(|m| m.dep_name == root)
                .map(|m| m.module_name.clone())
                .filter(|m| module.is_empty() || *m == module || m.ends_with(&suffix))
                .collect()
        };
        let mut seen = BTreeSet::new();
        while let Some(current) = queue.pop_front() {
            if !seen.insert(current.clone()) {
                continue;
            }
            let source = modules
                .iter()
                .find(|m| m.module_name == current)
                .map(|m| m.source.as_str())
                .or_else(|| {
                    mimoid_hs::program::BASE_LIBRARY
                        .iter()
                        .find(|(m, _)| *m == current)
                        .map(|(_, source)| *source)
                });
            let Some(source) = source else { continue };
            if super::declares_data_type(source, name) {
                return Some(format!("{current}.{name}"));
            }
            queue.extend(super::extract_hs_imports(source));
        }
        None
    }

    /// The strict fields of the constructors of `modules`, by the name of the constructor in
    /// the Haskell core. `parsed` holds the syntax trees that the compiler asked for.
    fn strict_fields_of(
        parsed: &BTreeMap<(String, String), Vec<u8>>,
        modules: &BTreeSet<&str>,
    ) -> BTreeMap<String, Vec<bool>> {
        let mut out = BTreeMap::new();
        for ((_, source), cbor) in parsed {
            let module = super::extract_hs_module_name(source, Path::new("Main.hs"));
            if !modules.contains(module.as_str()) || !source.contains('!') {
                continue;
            }
            let cbor = cbor.clone();
            let parser = move |_: &str, _: &str| Ok(cbor.clone());
            let Ok(root) = mimoid_hs::lower::parse_module_with_parser(source, None, &parser) else {
                continue;
            };
            for decl in mimoid_hs::infer::top_decls(&root) {
                let Some(data) = decl.child_rule("DataDecl") else {
                    continue;
                };
                for ctor in data.child_rules("ConDef") {
                    let Some(name) = ctor.child_rule("ConId") else {
                        continue;
                    };
                    let records = ctor.child_rules("FieldDecl");
                    let strict: Vec<bool> = if records.is_empty() {
                        ctor.child_rules("ArgType")
                            .iter()
                            .map(|a| a.child_rule("StrictMark").is_some())
                            .collect()
                    } else {
                        records
                            .iter()
                            .flat_map(|f| {
                                let strict = f.child_rule("StrictMark").is_some();
                                f.child_rules("VarId").into_iter().map(move |_| strict)
                            })
                            .collect()
                    };
                    if strict.contains(&true) {
                        out.insert(format!("{module}.{}", name.collect_text().trim()), strict);
                    }
                }
            }
        }
        out
    }

    struct SharedCoreMeta {
        defined_in_hs: BTreeSet<String>,
        /// For each function, the function to call in its place and its number of parameters.
        definitions: BTreeMap<String, (String, usize)>,
        ctor_tags: BTreeMap<String, u32>,
    }

    fn check_ineligible_con_name(c: &str, ineligible_data: &BTreeSet<String>) -> Option<String> {
        if c == "->" {
            return None;
        }
        let short = strip_hs_qual(c);
        if matches!(
            short,
            "Int#"
                | "Word#"
                | "Word8#"
                | "Word16#"
                | "Word32#"
                | "Word64#"
                | "Int8#"
                | "Int16#"
                | "Int32#"
                | "Int64#"
                | "Float#"
                | "Double#"
                | "Char#"
                | "Addr#"
                | "ByteArray#"
                | "MutableByteArray#"
                | "MutableArray#"
                | "SmallMutableArray#"
                | "Array#"
                | "State#"
                | "RealWorld"
        ) || short.ends_with('#')
            || c.starts_with("_UTuple")
            || short.starts_with("_UTuple")
            || c.starts_with("_USum")
            || short.starts_with("_USum")
        {
            return Some(format!("uses unboxed or internal Haskell type `{c}`"));
        }
        if c == "GHC.Exts.Any" || c == "GHC.Prim.Any" || c == "Any" {
            return Some(format!("uses unboxed or internal Haskell type `{c}`"));
        }
        if matches!(
            c,
            "IO" | "Prelude.IO"
                | "GHC.IO.IO"
                | "System.IO.IO"
                | "ST"
                | "Control.Monad.ST.ST"
                | "GHC.ST.ST"
                | "Handle"
                | "System.IO.Handle"
                | "GHC.IO.Handle.Types.Handle"
                | "GHC.Internal.Handle.Handle"
                | "IORef"
                | "Data.IORef.IORef"
                | "STRef"
                | "Data.STRef.STRef"
                | "MutableArray"
                | "SmallMutableArray"
                | "Ptr"
                | "Foreign.Ptr.Ptr"
                | "GHC.Ptr.Ptr"
                | "GHC.Exts.Ptr"
                | "ForeignPtr"
                | "Foreign.ForeignPtr.ForeignPtr"
                | "GHC.ForeignPtr.ForeignPtr"
                | "GHC.ForeignPtr.ForeignPtrContents"
        ) {
            return Some(format!("uses effectful or low-level Haskell type `{c}`"));
        }
        if matches!(
            c,
            "Data.Array.Byte.ByteArray" | "Data.Array.Byte.MutableByteArray"
        ) {
            return Some(format!("uses opaque low-level Haskell standard type `{c}`"));
        }
        if ineligible_data.contains(c) {
            return Some(format!("uses boundary-ineligible Haskell data type `{c}`"));
        }
        None
    }

    fn hs_ty_boundary_ineligible_reason(
        ty: &hty::Ty,
        ineligible_data: &BTreeSet<String>,
    ) -> Option<String> {
        let mut stack = vec![ty];
        while let Some(cur) = stack.pop() {
            match cur {
                hty::Ty::Con(c) => {
                    if let Some(reason) = check_ineligible_con_name(c, ineligible_data) {
                        return Some(reason);
                    }
                }
                hty::Ty::App(f, a) => {
                    stack.push(a);
                    stack.push(f);
                }
                hty::Ty::Forall(_) | hty::Ty::Bound(..) => {
                    return Some("uses a type with a `forall` or a context of its own".to_owned());
                }
                hty::Ty::Var(_) | hty::Ty::Gen(_) => {}
            }
        }
        None
    }

    pub(super) fn hs_scheme_boundary_ineligible_reason(
        scheme: &hty::Scheme,
        ineligible_data: &BTreeSet<String>,
    ) -> Option<String> {
        let equal = scheme.equalities.iter().flat_map(|(a, b)| [a, b]);
        scheme
            .preds
            .iter()
            .flat_map(|pred| &pred.args)
            .chain(equal)
            .chain([&scheme.ty])
            .find_map(|ty| hs_ty_boundary_ineligible_reason(ty, ineligible_data))
            .or_else(|| {
                // Emet cannot check that the types of a call satisfy an equality.
                let (a, b) = scheme.equalities.iter().find(|(a, b)| a != b)?;
                let [a, b] = [a, b].map(hs_value_ty_to_emet);
                Some(format!("requires the type equality `{a} ~ {b}`"))
            })
    }

    fn split_hs_fun_params_raw(mut ty: &hty::Ty) -> Vec<&hty::Ty> {
        let mut params = Vec::new();
        while let Some((p, r)) = ty.as_fun() {
            params.push(p);
            ty = r;
        }
        params
    }

    /// What the modules of one compilation declare about their data types.
    struct SharedBoundaryTypes {
        /// The data types that cannot cross the boundary, by qualified name, with the reason.
        ineligible: BTreeMap<String, String>,
        arities: ParamArities,
        /// By the name of the constructor in the Haskell core.
        strict_fields: BTreeMap<String, Vec<bool>>,
    }

    impl SharedBoundaryTypes {
        fn new(
            data: &[mimoid_hs::HaskellDataSig],
            parsed: &BTreeMap<(String, String), Vec<u8>>,
        ) -> Self {
            let mut ineligible: BTreeMap<String, String> = BTreeMap::new();
            loop {
                let names: BTreeSet<String> = ineligible.keys().cloned().collect();
                let found: Vec<(String, String)> = data
                    .iter()
                    .filter(|d| !names.contains(&d.qualified_name))
                    .filter_map(|d| {
                        let reason = d.constructors.iter().find_map(|c| {
                            hs_scheme_boundary_ineligible_reason(&c.scheme, &names)
                        })?;
                        Some((d.qualified_name.clone(), reason))
                    })
                    .collect();
                if found.is_empty() {
                    break;
                }
                ineligible.extend(found);
            }
            let modules: BTreeSet<&str> = data
                .iter()
                .filter(|d| !d.constructors.is_empty())
                .map(|d| defining_module(&d.qualified_name))
                .collect();
            Self {
                ineligible,
                arities: param_arities(data),
                strict_fields: strict_fields_of(parsed, &modules),
            }
        }
    }

    fn defining_module(qualified_name: &str) -> &str {
        qualified_name.rsplit_once('.').map_or("", |(m, _)| m)
    }

    /// Whether Emet can make and match the values of `c`. An existential constructor holds
    /// dictionaries or types that only Haskell knows.
    pub(super) fn is_usable_constructor(c: &mimoid_hs::HaskellCtorSig) -> bool {
        !c.is_existential && super::is_emet_constructor_name(&c.name)
    }

    /// The data type `d` as the module that exports it shows it.
    fn data_bridge(
        d: &mimoid_hs::HaskellDataSig,
        ctor_tags: &BTreeMap<String, u32>,
        shared: &SharedBoundaryTypes,
    ) -> HaskellDataBridge {
        let def_module = defining_module(&d.qualified_name);
        let params: Vec<(String, Kind)> = (0..d.arity)
            .map(|i| {
                let arity = shared
                    .arities
                    .get(&d.qualified_name)
                    .and_then(|a| a.get(i))
                    .copied()
                    .unwrap_or(0);
                (
                    hs_gen_var_name(u32::try_from(i).unwrap_or(0)),
                    super::names::kind_of_arity(arity),
                )
            })
            .collect();
        let kind = params.iter().rev().fold(Kind::Star, |k, (_, p)| {
            Kind::Arrow(Box::new(p.clone()), Box::new(k))
        });
        // A value of `Bool` is a raw `0` or `1`, not a constructor.
        let is_bool = d.qualified_name == "Prelude.Bool";
        let constructors: Vec<HaskellCtorBridge> = d
            .constructors
            .iter()
            .filter(|c| !is_bool && is_usable_constructor(c))
            .map(|c| {
                let hs_ctor_name = if c.name.contains('.') || def_module.is_empty() {
                    c.name.clone()
                } else {
                    format!("{def_module}.{}", c.name)
                };
                let (emet_field_tys, emet_ret_ty) = split_emet_fun_ty(&hs_ty_to_emet(&c.scheme.ty));
                HaskellCtorBridge {
                    name: c.name.clone(),
                    tag: ctor_tags
                        .get(&hs_ctor_name)
                        .copied()
                        .unwrap_or_else(|| super::haskell_ctor_tag(&hs_ctor_name)),
                    arity: c.arity,
                    fields: c.fields.clone(),
                    strict_fields: shared
                        .strict_fields
                        .get(&hs_ctor_name)
                        .cloned()
                        .unwrap_or_else(|| vec![false; c.arity]),
                    hs_ctor_name,
                    emet_field_tys,
                    emet_ret_ty,
                    quantified_vars: (0..c.scheme.ngen).map(hs_gen_var_name).collect(),
                }
            })
            .collect();
        HaskellDataBridge {
            name: d.name.clone(),
            qualified_name: d.qualified_name.clone(),
            arity: d.arity,
            params,
            kind_scheme: KindScheme::mono(kind),
            needs_wildcard: super::needs_wildcard(&constructors, &d.declared_constructors),
            declared_constructors: d.declared_constructors.clone(),
            constructors,
        }
    }

    /// Adds the `Ty::Con` names in `ty` to `out`.
    fn collect_con_names(ty: &EmetTy, out: &mut BTreeSet<String>) {
        match ty {
            EmetTy::Con(name) => {
                out.insert(name.clone());
            }
            EmetTy::App(f, a) => {
                collect_con_names(f, out);
                collect_con_names(a, out);
            }
            EmetTy::Fun { param, ret, .. } => {
                collect_con_names(param, out);
                collect_con_names(ret, out);
            }
            _ => {}
        }
    }

    fn prepare_primary_core_and_meta(
        mut mfe_core: MfeCore,
        prefix: &str,
    ) -> (MfeCore, SharedCoreMeta) {
        // 1. Rename Haskell Nil/Cons (100/101) -> __HsNil/__HsCons so Emet Nil/Cons (0/1) never collide.
        rename_hs_list_ctors(&mut mfe_core);

        // 2. Prefix all functions defined inside this Haskell module so nothing collides with Emet.
        mfe_core
            .funcs
            .retain(|f| f.name != "mimoid_entry" && f.name != "_hs_main");
        mfe_core
            .cafs
            .retain(|c| c.func != "mimoid_entry" && c.func != "_hs_main");
        for caf in &mut mfe_core.cafs {
            caf.func.insert_str(0, prefix);
        }
        let defined_in_hs: BTreeSet<String> =
            mfe_core.funcs.iter().map(|f| f.name.clone()).collect();
        for func in &mut mfe_core.funcs {
            func.name = format!("{prefix}{}", func.name);
            func.is_pub = false;
            rewrite_hs_func_refs(&mut func.body, &defined_in_hs, prefix);
        }

        let ctor_tags: BTreeMap<String, u32> = mfe_core
            .ctors
            .iter()
            .map(|c| (c.name.clone(), c.tag))
            .collect();
        let funcs: BTreeMap<&str, &FrontendFunc> = mfe_core
            .funcs
            .iter()
            .map(|f| (f.name.as_str(), f))
            .collect();
        let definitions = funcs
            .keys()
            .map(|name| ((*name).to_owned(), definition_of(&funcs, name)))
            .collect();
        (
            mfe_core,
            SharedCoreMeta {
                defined_in_hs,
                definitions,
                ctor_tags,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_compiled_dep_from_parts(
        dep_name: &str,
        prefix: &str,
        wrap_prefix: &str,
        interface: HaskellInterface,
        mut mfe_core: MfeCore,
        external_symbols: &[ExternalEmetBridge],
        meta: &SharedCoreMeta,
        shared_types: &SharedBoundaryTypes,
    ) -> Result<CompiledHaskellDep, DiagnosticBag> {
        let HaskellInterface {
            module_name,
            exports: hs_exports,
            data_types: hs_data,
            ..
        } = interface;
        let prefix = prefix.to_owned();

        let ineligible_names: BTreeSet<String> = shared_types.ineligible.keys().cloned().collect();
        let mut ineligible_exports: BTreeMap<String, HaskellIneligible> = BTreeMap::new();
        let mut data_types = Vec::new();
        for d in &hs_data {
            let Some(reason) = shared_types.ineligible.get(&d.qualified_name) else {
                data_types.push(data_bridge(d, &meta.ctor_tags, shared_types));
                for c in d.constructors.iter().filter(|c| c.is_existential) {
                    let reason = format!(
                        "is a constructor of `{}` with type variables or a context of its own",
                        d.qualified_name
                    );
                    ineligible_exports.insert(c.name.clone(), HaskellIneligible::new(reason));
                }
                continue;
            };
            for name in std::iter::once(&d.name).chain(d.constructors.iter().map(|c| &c.name)) {
                ineligible_exports
                    .entry(name.clone())
                    .or_insert_with(|| HaskellIneligible::new(reason.clone()));
            }
        }

        // Build HaskellExportBridge list and boundary wrapper functions inside `mfe_core`.
        let mut wrappers = Vec::new();
        let mut exports = Vec::with_capacity(hs_exports.len());
        for exp in hs_exports {
            if let Some(reason) =
                hs_scheme_boundary_ineligible_reason(&exp.scheme, &ineligible_names)
            {
                ineligible_exports.insert(exp.name, HaskellIneligible::new(reason));
                continue;
            }
            if let Some(pred) = exp.scheme.preds.first() {
                let reason = format!(
                    "class constraint {}{} is not supported at the Emet boundary",
                    strip_hs_qual(&pred.class),
                    pred.args
                        .iter()
                        .map(|ty| format!(" {}", hs_value_ty_to_emet(ty)))
                        .collect::<String>()
                );
                ineligible_exports.insert(exp.name, HaskellIneligible::wrapper(reason));
                continue;
            }
            let prefixed_core_symbol = if meta.defined_in_hs.contains(&exp.core_symbol) {
                format!("{prefix}{}", exp.core_symbol)
            } else {
                exp.core_symbol.clone()
            };
            let arity = split_hs_fun_params_raw(&exp.scheme.ty).len();
            let (definition, core_params_len) = meta
                .definitions
                .get(&prefixed_core_symbol)
                .cloned()
                .unwrap_or_else(|| (prefixed_core_symbol.clone(), exp.arity));
            let wrapper_symbol = format!("{wrap_prefix}{}", sanitize_ident(&exp.name));
            wrappers.push(haskell_call_wrapper(
                &wrapper_symbol,
                &definition,
                core_params_len,
                arity,
            ));
            exports.push(HaskellExportBridge {
                emet_scheme: hs_scheme_to_emet(&exp.scheme, &shared_types.arities),
                name: exp.name,
                raw_core_symbol: exp.core_symbol,
                prefixed_core_symbol,
                wrapper_symbol,
                arity,
                core_params_len,
            });
        }

        let mut type_names = BTreeSet::new();
        for ty in exports.iter().map(|e| &e.emet_scheme.ty).chain(
            data_types
                .iter()
                .flat_map(|d| &d.constructors)
                .flat_map(|c| &c.emet_field_tys),
        ) {
            collect_con_names(ty, &mut type_names);
        }
        type_names.extend(data_types.iter().map(|d| d.qualified_name.clone()));

        // Emit Haskell -> Emet bridge wrappers for mutual recursion external symbols.
        for ext in external_symbols {
            if !wrappers.iter().any(|f| f.name == ext.bridge_core_symbol) {
                wrappers.push(emet_call_wrapper(ext));
            }
        }
        mfe_core.funcs.extend(wrappers);

        let mcor_bytes = mfe_core.to_binary_bytes();
        let emet_core = FrontendCoreModule::from_binary_bytes(&mcor_bytes)?;

        Ok(CompiledHaskellDep {
            dep_name: dep_name.to_owned(),
            module_name,
            prefix,
            exports,
            data_types,
            ineligible_exports,
            type_names,
            core: emet_core,
        })
    }

    fn split_emet_fun_ty(mut ty: &EmetTy) -> (Vec<EmetTy>, EmetTy) {
        let mut params = Vec::new();
        while let EmetTy::Fun { param, ret, .. } = ty {
            params.push((**param).clone());
            ty = ret;
        }
        (params, ty.clone())
    }

    fn rename_hs_list_ctors(core: &mut MfeCore) {
        for ctor in &mut core.ctors {
            if ctor.name == "Nil" && ctor.tag == HS_TAG_NIL {
                ctor.name = HS_NIL.to_owned();
            } else if ctor.name == "Cons" && ctor.tag == HS_TAG_CONS {
                ctor.name = HS_CONS.to_owned();
            }
        }
        for func in &mut core.funcs {
            rename_expr_list_ctors(&mut func.body);
        }
    }

    fn rename_expr_list_ctors(expr: &mut FrontendExpr) {
        visit_mfe_expr_mut(expr, &mut |node| match node {
            FrontendExpr::MakeCon { tag, ctor_name, .. } => {
                if ctor_name == "Nil" && *tag == HS_TAG_NIL {
                    *ctor_name = HS_NIL.to_owned();
                } else if ctor_name == "Cons" && *tag == HS_TAG_CONS {
                    *ctor_name = HS_CONS.to_owned();
                }
            }
            FrontendExpr::Case { alts, .. } => {
                for alt in alts {
                    if alt.ctor_name == "Nil" && alt.tag == HS_TAG_NIL {
                        alt.ctor_name = HS_NIL.to_owned();
                    } else if alt.ctor_name == "Cons" && alt.tag == HS_TAG_CONS {
                        alt.ctor_name = HS_CONS.to_owned();
                    }
                }
            }
            _ => {}
        });
    }

    fn rewrite_hs_func_refs(expr: &mut FrontendExpr, defined: &BTreeSet<String>, prefix: &str) {
        visit_mfe_expr_mut(expr, &mut |node| match node {
            FrontendExpr::App { func, .. } | FrontendExpr::Closure { func, .. }
                if defined.contains(func.as_str()) =>
            {
                *func = format!("{prefix}{func}");
            }
            _ => {}
        });
    }

    fn visit_mfe_expr_mut(expr: &mut FrontendExpr, f: &mut impl FnMut(&mut FrontendExpr)) {
        let mut stack: Vec<*mut FrontendExpr> = vec![expr as *mut FrontendExpr];
        while let Some(ptr) = stack.pop() {
            // SAFETY: each pointer in `stack` refers to a distinct AST node inside `expr`.
            let node = unsafe { &mut *ptr };
            f(node);
            // The Haskell frontend does not emit Emet's effect witnesses.
            #[allow(unreachable_patterns)]
            match node {
                FrontendExpr::Var(_)
                | FrontendExpr::IntLit(_)
                | FrontendExpr::BoolLit(_)
                | FrontendExpr::StrLit(_)
                | FrontendExpr::HostOpaqueLit { .. }
                | FrontendExpr::BigIntLit { .. }
                | FrontendExpr::FloatLit(_)
                | FrontendExpr::UnitLit
                | FrontendExpr::Erased => {}
                FrontendExpr::Let { value, body, .. }
                | FrontendExpr::LetThunk { value, body, .. } => {
                    stack.push(&mut **body);
                    stack.push(&mut **value);
                }
                FrontendExpr::LetRec { bindings, body } => {
                    stack.push(&mut **body);
                    for b in bindings {
                        stack.push(&mut *b.value);
                    }
                }
                FrontendExpr::Force(e)
                | FrontendExpr::Resume(e)
                | FrontendExpr::Throw(e)
                | FrontendExpr::Assume { body: e, .. }
                | FrontendExpr::RecordGet { record: e, .. } => stack.push(&mut **e),
                FrontendExpr::Join { body, cont, .. } => {
                    stack.push(&mut **cont);
                    stack.push(&mut **body);
                }
                FrontendExpr::Jump { args, .. }
                | FrontendExpr::Prim { args, .. }
                | FrontendExpr::App { args, .. }
                | FrontendExpr::BuiltinCall { args, .. }
                | FrontendExpr::HostCall { args, .. }
                | FrontendExpr::Perform { args, .. } => {
                    for a in args {
                        stack.push(a);
                    }
                }
                FrontendExpr::MakeCon { fields, .. } => {
                    for fld in fields {
                        stack.push(fld);
                    }
                }
                FrontendExpr::Case {
                    scrutinee,
                    alts,
                    default,
                } => {
                    stack.push(&mut **scrutinee);
                    for alt in alts {
                        stack.push(&mut alt.body);
                    }
                    if let Some(d) = default {
                        stack.push(&mut **d);
                    }
                }
                FrontendExpr::If {
                    cond,
                    then_br,
                    else_br,
                } => {
                    stack.push(&mut **else_br);
                    stack.push(&mut **then_br);
                    stack.push(&mut **cond);
                }
                FrontendExpr::Closure { captures, .. } => {
                    for c in captures {
                        stack.push(c);
                    }
                }
                FrontendExpr::CallClosure { closure, args, .. } => {
                    stack.push(&mut **closure);
                    for a in args {
                        stack.push(a);
                    }
                }
                FrontendExpr::Handle {
                    body,
                    handlers,
                    ret,
                } => {
                    stack.push(&mut **body);
                    for h in handlers {
                        stack.push(&mut h.body);
                    }
                    if let Some((_, rb)) = ret {
                        stack.push(&mut **rb);
                    }
                }
                FrontendExpr::While { cond, body } => {
                    stack.push(&mut **body);
                    stack.push(&mut **cond);
                }
                FrontendExpr::TryCatch { body, handler, .. } => {
                    stack.push(&mut **handler);
                    stack.push(&mut **body);
                }
                FrontendExpr::RecordMake { fields } => {
                    for (_, v) in fields {
                        stack.push(v);
                    }
                }
                FrontendExpr::RecordSet { record, value, .. } => {
                    stack.push(&mut **value);
                    stack.push(&mut **record);
                }
                _ => {}
            }
        }
    }

    fn wrapper_func(name: &str, arity: usize, body: FrontendExpr) -> FrontendFunc {
        FrontendFunc {
            name: name.to_owned(),
            is_pub: false,
            params: param_names(arity),
            param_types: vec![FrontendValType::Unknown; arity],
            ret_type: FrontendValType::Unknown,
            constraints: Vec::new(),
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: InlineHint::None,
            body,
        }
    }

    fn param_names(arity: usize) -> Vec<String> {
        (0..arity).map(|i| format!("p{i}")).collect()
    }

    /// The function that `name` calls, and its number of parameters, when `name` is the function
    /// that mimoid makes for an export; otherwise `name` itself. That function evaluates the
    /// parts of a tuple in the result, and the arguments of a definition that names fewer
    /// parameters than its type has. Haskell evaluates neither (ADR 0142).
    fn definition_of(funcs: &BTreeMap<&str, &FrontendFunc>, name: &str) -> (String, usize) {
        fn callee(e: &FrontendExpr) -> Option<(&str, &[FrontendExpr])> {
            match e {
                FrontendExpr::Force(e) => callee(e),
                FrontendExpr::Case {
                    scrutinee, alts, ..
                } => match alts.as_slice() {
                    [alt] if alt.bindings.first().is_some_and(|b| b == "_rf0") => callee(scrutinee),
                    _ => None,
                },
                FrontendExpr::CallClosure { closure, .. } => callee(closure),
                FrontendExpr::App { func, args, .. } => Some((func, args)),
                _ => None,
            }
        }
        fn is_param(e: &FrontendExpr, param: &str) -> bool {
            match e {
                FrontendExpr::Force(e) => is_param(e, param),
                FrontendExpr::Var(v) => v == param,
                _ => false,
            }
        }
        let mut name = name;
        loop {
            let params = funcs.get(name).map_or(&[][..], |f| f.params.as_slice());
            let next = funcs
                .get(name)
                .and_then(|f| callee(&f.body))
                .filter(|(next, args)| {
                    params
                        .iter()
                        .enumerate()
                        .all(|(i, p)| *p == format!("_arg{i}"))
                        && args.len() <= params.len()
                        && args.iter().zip(params).all(|(a, p)| is_param(a, p))
                        && *next != name
                        && funcs
                            .get(next)
                            .is_some_and(|f| f.params.len() == args.len())
                });
            match next {
                Some((next, _)) if !params.is_empty() || next.ends_with("__1inner") => name = next,
                _ => return (name.to_owned(), params.len()),
            }
        }
    }

    /// The function that Emet calls for the Haskell function `hs_sym`. It passes its arguments
    /// as they are, evaluated or not, and evaluates the result to its outermost constructor
    /// (ADR 0142, ADR 0153).
    fn haskell_call_wrapper(
        name: &str,
        hs_sym: &str,
        core_params_len: usize,
        arity: usize,
    ) -> FrontendFunc {
        let mut args: Vec<FrontendExpr> = param_names(arity)
            .into_iter()
            .map(FrontendExpr::Var)
            .collect();
        let extra = args.split_off(args.len().min(core_params_len));
        let call = force_thunk_boundary(FrontendExpr::App {
            func: hs_sym.to_owned(),
            args,
            is_tail: false,
        });
        let body = extra.into_iter().fold(call, |closure, arg| {
            force_thunk_boundary(FrontendExpr::CallClosure {
                closure: Box::new(closure),
                args: vec![arg],
                is_tail: false,
            })
        });
        wrapper_func(name, arity, body)
    }

    /// The function that Haskell calls for the Emet function of `ext`. The parameters of an
    /// Emet function are strict unless it declares them `lazy` (ADR 0142).
    fn emet_call_wrapper(ext: &ExternalEmetBridge) -> FrontendFunc {
        let args = param_names(ext.arity)
            .into_iter()
            .enumerate()
            .map(|(i, p)| {
                let arg = FrontendExpr::Var(p);
                if ext.lazy_params.get(i).copied().unwrap_or(false) {
                    arg
                } else {
                    force_thunk_boundary(arg)
                }
            })
            .collect();
        let call = FrontendExpr::App {
            func: ext.emet_core_symbol.clone(),
            args,
            is_tail: false,
        };
        wrapper_func(
            &ext.bridge_core_symbol,
            ext.arity,
            force_thunk_boundary(call),
        )
    }
}

/// Compiles all declared Haskell dependencies under `StrictHaskell2010` with 2-pass external symbols.
pub fn compile_haskell_deps(
    deps: &BTreeMap<String, HaskellDepSources>,
    external_symbols: &[ExternalEmetBridge],
) -> Result<CompiledHaskellBundle, DiagnosticBag> {
    compile_haskell_deps_and_std(deps, &BTreeSet::new(), external_symbols)
}

/// Compiles declared Haskell dependencies and `hs::...` standard library modules.
pub fn compile_haskell_deps_and_std(
    deps: &BTreeMap<String, HaskellDepSources>,
    hs_std_modules: &BTreeSet<String>,
    external_symbols: &[ExternalEmetBridge],
) -> Result<CompiledHaskellBundle, DiagnosticBag> {
    #[cfg(feature = "haskell-import")]
    {
        imp::compile_bundle(deps, hs_std_modules, external_symbols)
    }
    #[cfg(not(feature = "haskell-import"))]
    {
        let _ = external_symbols;
        if deps.is_empty() && hs_std_modules.is_empty() {
            return Ok(CompiledHaskellBundle::default());
        }
        Err(DiagnosticBag::new().with(Diagnostic::error(
            CODE_HASKELL_IMPORT,
            Span::new("emet.toml", 1, 1, ByteRange::new(0, 0)),
            "Haskell dependency imports require the `haskell-import` feature",
        )))
    }
}

/// The `hs::` modules whose types `source` names, such as `Data.Map` for `hs::Data::Map::Map`,
/// except for the types that Emet knows without compiling a module (ADR 0153).
pub(crate) fn named_hs_std_modules(source: &str) -> BTreeSet<String> {
    let is_path = |c: char| c.is_alphanumeric() || matches!(c, '_' | '\'' | ':');
    source
        .match_indices("hs::")
        .filter(|(at, _)| !source[..*at].ends_with(is_path))
        .filter_map(|(at, _)| {
            let path = &source[at..];
            let path = &path[..path.find(|c| !is_path(c)).unwrap_or(path.len())];
            let segs: Vec<String> = path.split("::").map(str::to_owned).collect();
            let names_type = segs.last()?.starts_with(char::is_uppercase);
            if !names_type || names::builtin_type(&segs).is_some() {
                return None;
            }
            let found = resolve_hs_std_segments(&segs[1..])?;
            found.trailing_symbol.map(|_| found.module_name)
        })
        .collect()
}

/// Merges compiled Haskell `FrontendCoreModule`s and boundary wrappers into Emet's `FrontendCoreModule`.
pub fn merge_haskell_into_frontend(
    emet_frontend: &mut FrontendCoreModule,
    bundle: &CompiledHaskellBundle,
) -> Result<(), DiagnosticBag> {
    if bundle.is_empty() {
        return Ok(());
    }
    merge_cores(emet_frontend, bundle.all_deps().map(|dep| &dep.core));
    emet_frontend.validate()?;
    Ok(())
}

fn merge_cores<'a>(
    emet_frontend: &mut FrontendCoreModule,
    cores: impl IntoIterator<Item = &'a FrontendCoreModule>,
) {
    let mut existing_ctors: BTreeSet<String> =
        emet_frontend.ctors.iter().map(|c| c.name.clone()).collect();
    let mut existing_builtins: BTreeSet<String> = emet_frontend
        .builtins
        .iter()
        .map(|b| b.name.clone())
        .collect();
    let mut existing_funcs: BTreeSet<String> =
        emet_frontend.funcs.iter().map(|f| f.name.clone()).collect();

    for core in cores {
        for ctor in &core.ctors {
            if existing_ctors.insert(ctor.name.clone()) {
                emet_frontend.ctors.push(ctor.clone());
            }
        }
        for builtin in &core.builtins {
            if existing_builtins.insert(builtin.name.clone()) {
                emet_frontend.builtins.push(builtin.clone());
            }
        }
        for he in &core.host_effects {
            if !emet_frontend
                .host_effects
                .iter()
                .any(|e| e.eff == he.eff && e.op == he.op)
            {
                emet_frontend.host_effects.push(he.clone());
            }
        }
        let base = u32::try_from(emet_frontend.origins.len())
            .expect("the number of origins fits in 32 bits");
        emet_frontend.origins.extend(core.origins.iter().cloned());
        let mut copied = BTreeSet::new();
        for func in &core.funcs {
            if existing_funcs.insert(func.name.clone()) {
                copied.insert(func.name.as_str());
                let mut func = func.clone();
                if base > 0 {
                    shift_origins(&mut func.body, base);
                }
                emet_frontend.funcs.push(func);
            }
        }
        // A function that another module already defined keeps the row of that module.
        let cafs = core
            .cafs
            .iter()
            .filter(|caf| copied.contains(caf.func.as_str()));
        emet_frontend.cafs.extend(cafs.map(|caf| FrontendCafDecl {
            func: caf.func.clone(),
            origin: caf.origin.map(|o| o + base),
        }));
        if core.schema_version > emet_frontend.schema_version {
            emet_frontend.schema_version = core.schema_version;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adr0167_cabal_name_and_version() {
        let read = |text: &str| {
            parse_cabal_config(text, "p.cabal").map(|cfg| {
                cfg.package
                    .map(|p| format!("{} {} {}", p.name, p.version_text(), p.cabal_path))
            })
        };
        let package = |text: &str| read(text).expect("a valid file");
        let my_pkg = |version: &str| Some(format!("my-pkg {version} p.cabal"));
        for (text, version) in [
            ("name: my-pkg\nversion: 0.1.0.0\n", "0.1.0.0"),
            ("Name:   my-pkg\nVERSION:\n  1.2\n", "1.2"),
            ("name:\n    my-pkg\nversion: 1.2 -- old\n", "1.2"),
            ("name: my-pkg\nversion: 1.2\nversion: 1.3\n", "1.3"),
            ("version: 1.2\ncabal-version: 2.4\nname: my-pkg\n", "1.2"),
            (
                "name: my-pkg\nversion: 1.2\nlibrary\n  name: other\n  version: 9\n  hs-source-dirs: src\n",
                "1.2",
            ),
            ("name: my-pkg\nversion: 0.999999999\n", "0.999999999"),
        ] {
            assert_eq!(package(text), my_pkg(version), "{text}");
        }
        for text in [
            "",
            "name: my-pkg\n",
            "version: 1\n",
            "cabal-version: 2.4\nname: my-pkg\n",
            "name: my-pkg\nlibrary\n  version: 1\n",
            "name: \u{e9}\nversion: 1\n",
            "name: my-1\nversion: 1\n",
            "name: my pkg\nversion: 1\n",
        ] {
            assert_eq!(package(text), None, "{text}");
        }
        for version in ["abc", "01", "1234567890", "1..2", "1.", "-1", "", "1 2"] {
            let text = format!("name: my-pkg\nversion: {version}\n");
            let diag = read(&text).expect_err(version);
            assert_eq!(diag.code(), CODE_HASKELL_IMPORT);
            assert!(diag.message().contains("`p.cabal`"), "{diag:?}");
        }
    }

    #[test]
    fn import_lists_of_haskell_sources() {
        let source = "module A where\nimport M (f, (<+>),\n  T (..))\nimport qualified N as Q (g)\nimport O hiding (h)\nimport P\n(+++) a b = a\n-- import R (x)\n";
        let lists = extract_hs_import_lists(source);
        let of = |m: &str| -> Vec<&str> { lists[m].iter().map(String::as_str).collect() };
        assert_eq!(of("M"), ["T", "f"]);
        assert_eq!(of("N"), ["g"]);
        assert!(of("O").is_empty() && of("P").is_empty());
        assert!(!lists.contains_key("R"));
    }

    #[test]
    fn hs_scheme_boundary_eligibility_filters_unboxed_and_effectful_types() {
        use mimoid_hs::types as hty;

        let ineligible = BTreeSet::new();
        let pure_scheme = hty::Scheme::mono(hty::fun(
            hty::tcon("Peg.Runtime.Position.Pos"),
            hty::tcon("Prelude.Int"),
        ));
        assert_eq!(
            imp::hs_scheme_boundary_ineligible_reason(&pure_scheme, &ineligible),
            None
        );

        for ty in [
            hty::tcon("GHC.Exts.Int#"),
            hty::tapp(
                hty::tcon("GHC.Prim.State#"),
                hty::tcon("GHC.Prim.RealWorld"),
            ),
            hty::utuple(vec![hty::tcon("Prelude.Int"), hty::tcon("Prelude.Int")]),
            hty::usum(vec![hty::tcon("Prelude.Int"), hty::tcon("Prelude.Bool")]),
            hty::tcon("GHC.Exts.Any"),
            hty::tapp(hty::tcon("GHC.IO.IO"), hty::tcon("()")),
            hty::tapp(
                hty::tapp(hty::tcon("Control.Monad.ST.ST"), hty::Ty::Gen(0)),
                hty::tcon("Prelude.Int"),
            ),
            hty::tcon("System.IO.Handle"),
            hty::tcon("Data.Array.Byte.ByteArray"),
        ] {
            let scheme = hty::Scheme::mono(ty);
            let reason = imp::hs_scheme_boundary_ineligible_reason(&scheme, &ineligible);
            assert!(
                reason.is_some(),
                "expected ineligible reason for {:?}",
                scheme.ty
            );
        }
    }

    #[test]
    fn adr0159_moved_handle_type_is_ineligible() {
        let name = "GHC.Internal.Handle.Handle";
        for scheme in [
            mimoid_hs::types::Scheme::mono(mimoid_hs::types::tcon(name)),
            mimoid_hs::types::Scheme::mono(mimoid_hs::types::fun(
                mimoid_hs::types::tcon(name),
                mimoid_hs::types::tcon("Prelude.Int"),
            )),
        ] {
            let reason = imp::hs_scheme_boundary_ineligible_reason(&scheme, &BTreeSet::new());
            assert!(reason.is_some(), "{:?}", scheme.ty);
        }
    }

    #[test]
    fn adr0153_i1_quantified_types_and_equalities_are_ineligible() {
        use mimoid_hs::types::{Quantified, Scheme, Ty, fun, tcon};

        let reason =
            |scheme: &Scheme| imp::hs_scheme_boundary_ineligible_reason(scheme, &BTreeSet::new());
        let int = || tcon("Prelude.Int");
        let id = Ty::Forall(Box::new(Quantified {
            nvars: 1,
            preds: Vec::new(),
            ty: fun(Ty::Bound(0, 0), Ty::Bound(0, 0)),
        }));
        assert!(reason(&Scheme::mono(fun(id, int()))).is_some());

        let mut scheme = Scheme::mono(fun(Ty::Gen(0), Ty::Gen(0)));
        scheme.ngen = 1;
        scheme.equalities = vec![(int(), int())];
        assert_eq!(reason(&scheme), None);
        scheme.equalities.push((Ty::Gen(0), int()));
        assert!(reason(&scheme).is_some_and(|r| r.contains("requires the type equality")));
    }

    #[test]
    fn adr0153_i1_existential_constructors_are_hidden() {
        use mimoid_hs::types::{Scheme, tcon};

        let constructor = |name: &str, is_existential| mimoid_hs::HaskellCtorSig {
            name: name.to_owned(),
            arity: 0,
            fields: Vec::new(),
            scheme: Scheme::mono(tcon("Q.Shape")),
            is_existential,
        };
        assert!(imp::is_usable_constructor(&constructor("Dot", false)));
        assert!(!imp::is_usable_constructor(&constructor("Shape", true)));
        assert!(!imp::is_usable_constructor(&constructor(":+", false)));
    }

    #[test]
    fn adr0163_i1_only_names_of_emet_are_constructor_names() {
        for name in ["A", "C'", "Node_2", "MkT"] {
            assert!(is_emet_constructor_name(name), "{name}");
        }
        for name in [":+", ":|", ":.", "", "Éa", "Aé"] {
            assert!(!is_emet_constructor_name(name), "{name}");
        }
    }

    #[test]
    fn adr0163_i2_hidden_constructors_need_a_wildcard() {
        let ctor = |name: &str| HaskellCtorBridge {
            name: name.to_owned(),
            hs_ctor_name: format!("M.{name}"),
            tag: 0,
            arity: 0,
            fields: Vec::new(),
            strict_fields: Vec::new(),
            emet_field_tys: Vec::new(),
            emet_ret_ty: EmetTy::Con("M.T".to_owned()),
            quantified_vars: BTreeSet::new(),
        };
        let declared = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert!(!needs_wildcard(&[ctor("A")], &declared(&["A"])));
        assert!(needs_wildcard(&[ctor("A")], &declared(&["A", ":+"])));
        assert!(needs_wildcard(&[], &declared(&[":+"])));
        assert!(needs_wildcard(&[], &[]));

        let data = |names: &[&str]| HaskellDataBridge {
            name: "T".to_owned(),
            qualified_name: "M.T".to_owned(),
            arity: 0,
            params: Vec::new(),
            kind_scheme: KindScheme::mono(Kind::Star),
            constructors: names.iter().map(|n| ctor(n)).collect(),
            declared_constructors: declared(&["P", "Q"]),
            needs_wildcard: names.len() < 2,
        };
        let mut merged = data(&["Q"]);
        merged.merge(&data(&["P"]));
        let names: Vec<&str> = merged
            .constructors
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["P", "Q"]);
        assert!(!merged.needs_wildcard);
    }

    #[test]
    fn adr0159_copied_origins_and_cafs_keep_their_messages() {
        use crate::compiler::mcore_ir::{
            CycleMode, FrontendExpr, FrontendFunc, FrontendInlineHint, FrontendOrigin,
            FrontendValType, MCORE_IR_SCHEMA_VERSION_V2,
        };

        let module = |name: &str| {
            let mut core = FrontendCoreModule {
                origins: ["first", "second"]
                    .map(|origin| FrontendOrigin {
                        cyclic_message: format!("{name} {origin}"),
                    })
                    .to_vec(),
                cafs: Vec::new(),
                schema_version: MCORE_IR_SCHEMA_VERSION_V2,
                source_lang: None,
                ctors: Vec::new(),
                builtins: Vec::new(),
                host_effects: Vec::new(),
                funcs: Vec::new(),
            };
            for (func, origin) in [("shared".to_owned(), 0), (format!("{name}_own"), 1)] {
                core.cafs.push(FrontendCafDecl {
                    func: func.clone(),
                    origin: Some(origin),
                });
                core.funcs.push(FrontendFunc {
                    name: func,
                    is_pub: false,
                    params: Vec::new(),
                    param_types: Vec::new(),
                    ret_type: FrontendValType::Unknown,
                    constraints: Vec::new(),
                    erased_params: BTreeSet::new(),
                    unique_params: BTreeSet::new(),
                    assumes: Vec::new(),
                    inline_hint: FrontendInlineHint::default(),
                    body: FrontendExpr::LetThunk {
                        name: "t".to_owned(),
                        value: Box::new(FrontendExpr::IntLit(1)),
                        body: Box::new(FrontendExpr::Var("t".to_owned())),
                        cycle_mode: CycleMode::BlackholeAt(origin),
                    },
                });
            }
            core
        };
        let mut merged = module("emet");
        merge_cores(&mut merged, [&module("a"), &module("b")]);

        let message = |origin: u32| merged.origins[origin as usize].cyclic_message.as_str();
        let cafs: Vec<_> = merged
            .cafs
            .iter()
            .map(|caf| (caf.func.as_str(), message(caf.origin.expect("origin"))))
            .collect();
        let expected = [
            ("shared", "emet first"),
            ("emet_own", "emet second"),
            ("a_own", "a second"),
            ("b_own", "b second"),
        ];
        assert_eq!(cafs, expected);
        let thunks: Vec<_> = merged
            .funcs
            .iter()
            .map(|func| match &func.body {
                FrontendExpr::LetThunk {
                    cycle_mode: CycleMode::BlackholeAt(origin),
                    ..
                } => (func.name.as_str(), message(*origin)),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(thunks, expected);
    }
}
