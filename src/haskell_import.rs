//! Haskell 2010 module compilation, type-interface bridging, 2-pass mutual
//! recursion, and transparent thunk boundary generation via `mimoid-hs` (ADR 0103).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::compiler::mcore_ir::FrontendCoreModule;
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::eval::HaskellName;
use crate::module::{ImportItems, ModuleId};
#[cfg(feature = "haskell-import")]
use crate::syntax::Multiplicity;
use crate::syntax::{Decl, Module, TypeExpr, VisibilitySpec};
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

/// Type-directed boundary representation used to bridge Emet strict values and
/// Haskell lazy thunks/constructors across `FrontendCoreModule`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum HsBoundaryTy {
    Int,
    Bool,
    Char,
    Unit,
    Float,
    ByteString,
    Text,
    List(Box<HsBoundaryTy>),
    Maybe(Box<HsBoundaryTy>),
    Either(Box<HsBoundaryTy>, Box<HsBoundaryTy>),
    Tuple(Vec<HsBoundaryTy>),
    Fun(Box<HsBoundaryTy>, Box<HsBoundaryTy>),
    Data {
        name: String,
        qualified_name: String,
        args: Vec<HsBoundaryTy>,
    },
    /// The `i`-th type parameter of the enclosing data declaration. It only appears in
    /// `HaskellCtorBridge::field_tys` and is replaced by the `i`-th argument of `Data` (ADR 0141).
    Param(u32),
    Poly,
}

impl HsBoundaryTy {
    /// Replaces every `Param(i)` with `args[i]`.
    #[must_use]
    pub fn instantiate(&self, args: &[Self]) -> Self {
        let sub = |t: &Self| Box::new(t.instantiate(args));
        let sub_all = |ts: &[Self]| ts.iter().map(|t| t.instantiate(args)).collect();
        match self {
            Self::Param(i) => usize::try_from(*i)
                .ok()
                .and_then(|i| args.get(i))
                .cloned()
                .unwrap_or(Self::Poly),
            Self::List(e) => Self::List(sub(e)),
            Self::Maybe(e) => Self::Maybe(sub(e)),
            Self::Either(l, r) => Self::Either(sub(l), sub(r)),
            Self::Tuple(ts) => Self::Tuple(sub_all(ts)),
            Self::Fun(p, r) => Self::Fun(sub(p), sub(r)),
            Self::Data {
                name,
                qualified_name,
                args: data_args,
            } => Self::Data {
                name: name.clone(),
                qualified_name: qualified_name.clone(),
                args: sub_all(data_args),
            },
            Self::Int
            | Self::Bool
            | Self::Char
            | Self::Unit
            | Self::Float
            | Self::ByteString
            | Self::Text
            | Self::Poly => self.clone(),
        }
    }

    /// Whether a value of this type crosses the boundary without being rebuilt.
    /// `transparent` holds the qualified names of the data types that are rebuilt.
    fn is_unconverted(&self, transparent: &BTreeSet<String>) -> bool {
        match self {
            Self::Int
            | Self::Bool
            | Self::Char
            | Self::Unit
            | Self::Float
            | Self::Param(_)
            | Self::Poly => true,
            Self::Data { qualified_name, .. } => !transparent.contains(qualified_name),
            _ => false,
        }
    }

    /// Whether a raw Haskell value returned at type `ret` can be passed to a Haskell parameter
    /// of type `self` without going through Emet. A type variable carries the Emet
    /// representation, so it only matches a type that is not converted (ADR 0141).
    #[must_use]
    pub fn accepts_raw(&self, ret: &Self, transparent: &BTreeSet<String>) -> bool {
        match (self, ret) {
            (Self::Poly, t) | (t, Self::Poly) => t.is_unconverted(transparent),
            (Self::List(a), Self::List(b)) | (Self::Maybe(a), Self::Maybe(b)) => {
                a.accepts_raw(b, transparent)
            }
            (Self::Either(a, b), Self::Either(c, d)) | (Self::Fun(a, b), Self::Fun(c, d)) => {
                a.accepts_raw(c, transparent) && b.accepts_raw(d, transparent)
            }
            (Self::Tuple(xs), Self::Tuple(ys)) => {
                xs.len() == ys.len()
                    && xs
                        .iter()
                        .zip(ys)
                        .all(|(x, y)| x.accepts_raw(y, transparent))
            }
            (
                Self::Data {
                    qualified_name: q1,
                    args: a1,
                    ..
                },
                Self::Data {
                    qualified_name: q2,
                    args: a2,
                    ..
                },
            ) => {
                q1 == q2
                    && (!transparent.contains(q1)
                        || (a1.len() == a2.len()
                            && a1
                                .iter()
                                .zip(a2)
                                .all(|(x, y)| x.accepts_raw(y, transparent))))
            }
            _ => self == ret,
        }
    }
}

/// Why a Haskell name cannot be used from Emet, and what to do instead (ADR 0115, ADR 0141).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaskellIneligible {
    pub reason: String,
    pub help: Option<&'static str>,
}

/// Help for the types that a wrapper with a concrete type in the Haskell module avoids.
const HELP_CONCRETE_WRAPPER: &str = "export a wrapper with a concrete type from the Haskell module";
/// Help for a type variable stored inside an opaque Haskell type.
pub(crate) const HELP_CONCRETE_FUNCTION: &str =
    "export a function with a concrete type from the Haskell module";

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
    pub ret_wrapper_symbol: String,
    pub arity: usize,
    pub core_params_len: usize,
    pub emet_scheme: EmetScheme,
    pub param_tys: Vec<HsBoundaryTy>,
    pub ret_ty: HsBoundaryTy,
    /// Type variables of `emet_scheme` stored inside an opaque Haskell type, with the name of
    /// that type. They only accept types with the same representation on both sides (ADR 0141).
    pub opaque_vars: BTreeMap<String, String>,
}

/// Exported Haskell constructor metadata.
#[derive(Debug, Clone)]
pub struct HaskellCtorBridge {
    pub name: String,
    pub hs_ctor_name: String,
    pub hs_tag: u32,
    pub emet_tag: u32,
    pub arity: usize,
    pub fields: Vec<String>,
    /// Field types, with the `i`-th type variable of the data type as `HsBoundaryTy::Param(i)`.
    pub field_tys: Vec<HsBoundaryTy>,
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
    /// Empty for an opaque data type, whose values Emet never looks into (ADR 0141).
    pub constructors: Vec<HaskellCtorBridge>,
}

impl HaskellDataBridge {
    /// Whether values of this type are rebuilt at the boundary.
    #[must_use]
    pub fn is_transparent(&self) -> bool {
        !self.constructors.is_empty()
    }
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
    /// Emet names of the opaque Haskell types that the exports mention (ADR 0141).
    pub opaque_types: BTreeSet<String>,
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
    pub wrapper_to_raw: BTreeMap<String, (String, String)>,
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

/// An Emet top-level function signature injected into Haskell compilation for 2-pass mutual recursion.
#[derive(Debug, Clone)]
pub struct ExternalEmetBridge {
    pub hs_module_names: Vec<String>,
    pub name: String,
    pub emet_core_symbol: String,
    pub bridge_core_symbol: String,
    pub param_tys: Vec<HsBoundaryTy>,
    pub ret_ty: HsBoundaryTy,
    pub emet_sig_ty: TypeExpr,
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

    let default_extensions = if is_single_hs_file {
        collect_and_validate_cabal_config(&target, true, dep_name, provider, overlay)?
            .map(|(_, cfg)| cfg.default_extensions)
            .unwrap_or_default()
    } else {
        cabal_config_opt
            .map(|(_, cfg)| cfg.default_extensions)
            .unwrap_or_default()
    };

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
            if key_trimmed.eq_ignore_ascii_case("default-extensions") {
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

/// Extracts exportable Emet function signatures for pass-1 Haskell external symbol injection.
#[must_use]
pub fn extract_emet_external_symbols(
    parsed_modules: &BTreeMap<ModuleId, (String, String, Module)>,
    entry_id: &ModuleId,
    package_name: &str,
) -> Vec<ExternalEmetBridge> {
    let mut out = Vec::new();
    for (mod_id, (_, _, module)) in parsed_modules {
        let is_entry = mod_id == entry_id;
        let mod_id_str = mod_id.to_string();
        let hs_module_names = haskell_module_names(mod_id, is_entry, package_name);

        let mut fun_names = BTreeSet::new();
        for decl in &module.decls {
            if let Decl::FunEq(eq) = &decl.node {
                fun_names.insert(eq.name.clone());
            }
        }

        for decl in &module.decls {
            if let Decl::TypeSig { vis, name, ty, .. } = &decl.node {
                if !is_entry && *vis == VisibilitySpec::Private {
                    continue;
                }
                if !fun_names.contains(name) {
                    continue;
                }
                let Some((param_tys, ret_ty)) = type_expr_to_boundary_sig(&ty.node) else {
                    continue;
                };
                let emet_core_symbol =
                    crate::compiler::mcore::mangle_module_symbol(&mod_id_str, is_entry, name);
                let bridge_core_symbol = format!("__hs_to_emet__{emet_core_symbol}");
                out.push(ExternalEmetBridge {
                    hs_module_names: hs_module_names.clone(),
                    name: name.clone(),
                    emet_core_symbol,
                    bridge_core_symbol,
                    param_tys,
                    ret_ty,
                    emet_sig_ty: ty.node.clone(),
                });
            }
        }
    }
    out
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

fn type_expr_to_boundary_ty(ty: &TypeExpr) -> Option<HsBoundaryTy> {
    match ty {
        TypeExpr::Forall { ty: inner, .. }
        | TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Lazy(inner) => type_expr_to_boundary_ty(&inner.node),
        TypeExpr::Refined { base, .. } => type_expr_to_boundary_ty(&base.node),
        TypeExpr::Unit => Some(HsBoundaryTy::Unit),
        TypeExpr::Var(_) => Some(HsBoundaryTy::Poly),
        TypeExpr::Con(c) => match c.as_str() {
            "Int" | "Nat" => Some(HsBoundaryTy::Int),
            "Bool" => Some(HsBoundaryTy::Bool),
            "Char" => Some(HsBoundaryTy::Char),
            "Rat" | "Float" | "Double" => Some(HsBoundaryTy::Float),
            "ByteString" | "Data.ByteString.ByteString" | "Data.ByteString.Internal.ByteString" => {
                Some(HsBoundaryTy::ByteString)
            }
            "Text" | "Data.Text.Text" | "Data.Text.Internal.Text" => Some(HsBoundaryTy::Text),
            _ => Some(HsBoundaryTy::Data {
                name: c.clone(),
                qualified_name: c.clone(),
                args: Vec::new(),
            }),
        },
        TypeExpr::QualifiedCon(segs) => {
            let joined = segs.join(".");
            match joined.as_str() {
                "Data.ByteString.ByteString" | "Data.ByteString.Internal.ByteString" => {
                    Some(HsBoundaryTy::ByteString)
                }
                "Data.Text.Text" | "Data.Text.Internal.Text" => Some(HsBoundaryTy::Text),
                _ => {
                    let name = segs.last().cloned().unwrap_or_else(|| joined.clone());
                    Some(HsBoundaryTy::Data {
                        name,
                        qualified_name: joined,
                        args: Vec::new(),
                    })
                }
            }
        }
        TypeExpr::Tuple(elems) => {
            let mut conv = Vec::with_capacity(elems.len());
            for e in elems {
                conv.push(type_expr_to_boundary_ty(&e.node)?);
            }
            Some(HsBoundaryTy::Tuple(conv))
        }
        TypeExpr::App(f, a) => {
            let (head, mut args) = flatten_type_expr_app(&f.node);
            args.push(&a.node);
            match head {
                TypeExpr::Con(c) if c == "List" && args.len() == 1 => Some(HsBoundaryTy::List(
                    Box::new(type_expr_to_boundary_ty(args[0])?),
                )),
                TypeExpr::Con(c) if c == "Maybe" && args.len() == 1 => Some(HsBoundaryTy::Maybe(
                    Box::new(type_expr_to_boundary_ty(args[0])?),
                )),
                TypeExpr::Con(c) if c == "Either" && args.len() == 2 => Some(HsBoundaryTy::Either(
                    Box::new(type_expr_to_boundary_ty(args[0])?),
                    Box::new(type_expr_to_boundary_ty(args[1])?),
                )),
                TypeExpr::Con(c) => {
                    let mut b_args = Vec::with_capacity(args.len());
                    for arg in args {
                        b_args.push(type_expr_to_boundary_ty(arg)?);
                    }
                    Some(HsBoundaryTy::Data {
                        name: c.clone(),
                        qualified_name: c.clone(),
                        args: b_args,
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn flatten_type_expr_app(ty: &TypeExpr) -> (&TypeExpr, Vec<&TypeExpr>) {
    match ty {
        TypeExpr::App(f, a) => {
            let (head, mut args) = flatten_type_expr_app(&f.node);
            args.push(&a.node);
            (head, args)
        }
        other => (other, Vec::new()),
    }
}

fn type_expr_to_boundary_sig(ty: &TypeExpr) -> Option<(Vec<HsBoundaryTy>, HsBoundaryTy)> {
    let mut cur = ty;
    let mut params = Vec::new();
    loop {
        match cur {
            TypeExpr::Forall { ty: inner, .. }
            | TypeExpr::Constrained { ty: inner, .. }
            | TypeExpr::EffectAnnotated { ty: inner, .. } => cur = &inner.node,
            TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
                params.push(type_expr_to_boundary_ty(&param.node)?);
                cur = &ret.node;
            }
            other => {
                let ret = type_expr_to_boundary_ty(other)?;
                return Some((params, ret));
            }
        }
    }
}

#[cfg(feature = "haskell-import")]
mod imp {
    use super::*;
    use mimoid::frontend_ir::{
        BuiltinKind, CycleMode, FrontendAlt, FrontendBuiltin, FrontendCoreModule as MfeCore,
        FrontendCtor, FrontendExpr, FrontendFunc, FrontendValType, InlineHint, PrimOp,
        force_thunk_boundary, wrap_strict_to_lazy_call, wrap_thunk_boundary,
    };
    use mimoid_hs::types as hty;
    use mimoid_hs::{
        HASKELL_GRAMMAR, HaskellCompileOptions, HaskellExternalSymbol, HaskellInterface,
        HaskellSubsetPolicy, compile_base_library_module_with_parser_and_options,
        compile_program_with_parser_and_options,
    };

    const HS_TAG_NIL: u32 = 100;
    const HS_TAG_CONS: u32 = 101;
    const HS_NIL: &str = "__HsNil";
    const HS_CONS: &str = "__HsCons";
    const EMET_TAG_NIL: u32 = 0;
    const EMET_TAG_CONS: u32 = 1;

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

    pub fn compile_bundle(
        deps: &BTreeMap<String, HaskellDepSources>,
        hs_std_modules: &BTreeSet<String>,
        external_symbols: &[ExternalEmetBridge],
    ) -> Result<CompiledHaskellBundle, DiagnosticBag> {
        let mut bundle = CompiledHaskellBundle::default();
        if deps.is_empty() && hs_std_modules.is_empty() {
            return Ok(bundle);
        }

        let hs_externals = build_hs_external_symbols(external_symbols);
        let opts = HaskellCompileOptions {
            policy: HaskellSubsetPolicy::Standard,
            external_symbols: hs_externals,
        };
        let std_opts = HaskellCompileOptions {
            policy: HaskellSubsetPolicy::StrictHaskell2010,
            external_symbols: Vec::new(),
        };
        let parse_cache: std::cell::RefCell<BTreeMap<(String, String), Vec<u8>>> =
            std::cell::RefCell::new(BTreeMap::new());
        let parser = move |grammar: &str, input: &str| -> Result<Vec<u8>, String> {
            let effective_grammar = if grammar.trim().is_empty() {
                HASKELL_GRAMMAR
            } else {
                grammar
            };
            let key = (effective_grammar.to_owned(), input.to_owned());
            if let Some(cached) = parse_cache.borrow().get(&key) {
                return Ok(cached.clone());
            }
            let bytes = crate::peg_json::parse_grammar_cbor_bytes(effective_grammar, input)?;
            parse_cache.borrow_mut().insert(key, bytes.clone());
            Ok(bytes)
        };

        let combined = CombinedHaskellProgram::from_deps(deps)?;
        if !combined.modules.is_empty() {
            let files: Vec<(PathBuf, String)> = combined
                .modules
                .iter()
                .map(|m| (m.path.clone(), m.source.clone()))
                .collect();
            let compiled = compile_program_with_parser_and_options(&files, &opts, &parser)
                .map_err(|msg| {
                    let (attr_file, attr_msg) =
                        super::attribute_hs_compile_error(&combined.modules, &msg, |cand| {
                            let cand_files: Vec<(PathBuf, String)> = cand
                                .iter()
                                .map(|m| (m.path.clone(), m.source.clone()))
                                .collect();
                            compile_program_with_parser_and_options(&cand_files, &opts, &parser)
                                .map(|_| ())
                        });
                    DiagnosticBag::new().with(Diagnostic::error(
                        CODE_HASKELL_IMPORT,
                        Span::new(attr_file, 1, 1, ByteRange::new(0, 0)),
                        attr_msg,
                    ))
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
                    let sub_compiled =
                        compile_program_with_parser_and_options(&subset_files, &opts, &parser)
                            .map_err(|msg| {
                                let subset_inputs: Vec<HsModuleInput<'_>> = closure
                                    .iter()
                                    .map(|&i| combined.modules[i].clone())
                                    .collect();
                                let (attr_file, attr_msg) = super::attribute_hs_compile_error(
                                    &subset_inputs,
                                    &msg,
                                    |cand| {
                                        let cand_files: Vec<(PathBuf, String)> = cand
                                            .iter()
                                            .map(|m| (m.path.clone(), m.source.clone()))
                                            .collect();
                                        compile_program_with_parser_and_options(
                                            &cand_files,
                                            &opts,
                                            &parser,
                                        )
                                        .map(|_| ())
                                    },
                                );
                                DiagnosticBag::new().with(Diagnostic::error(
                                    CODE_HASKELL_IMPORT,
                                    Span::new(attr_file, 1, 1, ByteRange::new(0, 0)),
                                    attr_msg,
                                ))
                            })?;
                    if seen_mods.insert(sub_compiled.interface.module_name.clone()) {
                        entry_outputs
                            .push((combined.modules[idx].dep_name, sub_compiled.interface));
                    }
                }
            }

            // A type can be abstract in one module and exported with its constructors in another:
            // keep the signature with the constructors, so that every module converts it alike.
            let mut all_hs_data: Vec<mimoid_hs::HaskellDataSig> = Vec::new();
            let mut data_index: BTreeMap<String, usize> = BTreeMap::new();
            for (_, iface) in &entry_outputs {
                for d in &iface.data_types {
                    match data_index.get(&d.qualified_name) {
                        Some(&i) if all_hs_data[i].constructors.len() < d.constructors.len() => {
                            all_hs_data[i] = d.clone();
                        }
                        Some(_) => {}
                        None => {
                            data_index.insert(d.qualified_name.clone(), all_hs_data.len());
                            all_hs_data.push(d.clone());
                        }
                    }
                }
            }

            let mut empty_core_template = compiled.core.clone();
            empty_core_template.ctors.clear();
            empty_core_template.builtins.clear();
            empty_core_template.host_effects.clear();
            empty_core_template.funcs.clear();

            let (mfe_core, shared_meta) = prepare_primary_core_and_meta(compiled.core, &hs_prefix);
            let shared_types =
                compute_shared_boundary_types(&all_hs_data, &shared_meta.ctor_tags, true);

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
                        &format!("__hs_ret__{sanitized_dep}__"),
                        iface,
                        core_for_entry,
                        externals_for_entry,
                        &shared_meta,
                        &shared_types,
                        !use_primary_core,
                    )?;
                    for exp in &dep.exports {
                        bundle.wrapper_to_raw.insert(
                            exp.wrapper_symbol.clone(),
                            (
                                exp.prefixed_core_symbol.clone(),
                                exp.ret_wrapper_symbol.clone(),
                            ),
                        );
                    }
                    bundle.deps.insert(dep_name.to_owned(), dep);
                } else {
                    let sub_mod_name = iface.module_name.clone();
                    let sanitized_mod = sanitize_ident(&sub_mod_name);
                    let sub_dep_key = format!("{dep_name}::{sub_mod_name}");
                    let sub_dep = build_compiled_dep_from_parts(
                        &sub_dep_key,
                        &hs_prefix,
                        &format!("__hs_wrap__{sanitized_dep}__{sanitized_mod}__"),
                        &format!("__hs_ret__{sanitized_dep}__{sanitized_mod}__"),
                        iface,
                        core_for_entry,
                        externals_for_entry,
                        &shared_meta,
                        &shared_types,
                        true,
                    )?;
                    for exp in &sub_dep.exports {
                        bundle.wrapper_to_raw.insert(
                            exp.wrapper_symbol.clone(),
                            (
                                exp.prefixed_core_symbol.clone(),
                                exp.ret_wrapper_symbol.clone(),
                            ),
                        );
                    }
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
            let dep = build_compiled_dep_with_prefix(
                &dep_key,
                &format!("__hs_std__{sanitized_mod}__"),
                &format!("__hs_std__wrap__{sanitized_mod}__"),
                &format!("__hs_std__ret__{sanitized_mod}__"),
                compiled,
                &[],
            )?;
            for exp in &dep.exports {
                bundle.wrapper_to_raw.insert(
                    exp.wrapper_symbol.clone(),
                    (
                        exp.prefixed_core_symbol.clone(),
                        exp.ret_wrapper_symbol.clone(),
                    ),
                );
            }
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

    /// The data type that `raw` names. A qualified name only matches the same qualified name,
    /// so that types of the same name in two modules stay apart (ADR 0141).
    fn lookup_data<'m>(raw: &str, data_map: &'m BTreeMap<String, String>) -> Option<&'m String> {
        data_map.get(raw)
    }

    /// Whether `raw` is a data type of a user module that reuses the name of a builtin type.
    fn is_user_data(raw: &str, data_map: &BTreeMap<String, String>) -> bool {
        lookup_data(raw, data_map).is_some_and(|q| q.contains('.') && !is_std_module_type(q))
    }

    fn resolve_emet_hs_con_name(raw: &str, data_map: &BTreeMap<String, String>) -> String {
        if let Some(qual) = lookup_data(raw, data_map) {
            return qual.clone();
        }
        if raw.contains('.') && !raw.starts_with("Prelude.") {
            return raw.to_owned();
        }
        strip_hs_qual(raw).to_owned()
    }

    fn hs_ty_to_emet(
        ty: &hty::Ty,
        data_map: &BTreeMap<String, String>,
        map_bytestring_text: bool,
    ) -> EmetTy {
        match ty.spine() {
            (hty::Ty::Con(c), args) if c == "->" && args.len() == 2 => EmetTy::Fun {
                multiplicity: Multiplicity::Many,
                param_name: None,
                param: Box::new(hs_ty_to_emet(args[0], data_map, map_bytestring_text)),
                effect: EffRow::pure(),
                ret: Box::new(hs_ty_to_emet(args[1], data_map, map_bytestring_text)),
            },
            (hty::Ty::Con(c), args) if (c == "[]" || c == "Prelude.[]") && args.len() == 1 => {
                EmetTy::List(Box::new(hs_ty_to_emet(
                    args[0],
                    data_map,
                    map_bytestring_text,
                )))
            }
            (hty::Ty::Con(c), args)
                if (c == "Maybe" || c == "Prelude.Maybe") && args.len() == 1 =>
            {
                EmetTy::Maybe(Box::new(hs_ty_to_emet(
                    args[0],
                    data_map,
                    map_bytestring_text,
                )))
            }
            (hty::Ty::Con(c), args)
                if c.starts_with("(,") && args.len() == c.len().saturating_sub(1) =>
            {
                EmetTy::Tuple(
                    args.iter()
                        .map(|a| hs_ty_to_emet(a, data_map, map_bytestring_text))
                        .collect(),
                )
            }
            (hty::Ty::Con(c), args) if !args.is_empty() => {
                let head = EmetTy::Con(resolve_emet_hs_con_name(c, data_map));
                args.iter().fold(head, |acc, arg| {
                    EmetTy::App(
                        Box::new(acc),
                        Box::new(hs_ty_to_emet(arg, data_map, map_bytestring_text)),
                    )
                })
            }
            _ => match ty {
                hty::Ty::Gen(i) => EmetTy::Var(hs_gen_var_name(*i)),
                hty::Ty::Var(v) => EmetTy::Var(format!("_hv{v}")),
                hty::Ty::Con(c) if is_user_data(c, data_map) => {
                    EmetTy::Con(resolve_emet_hs_con_name(c, data_map))
                }
                hty::Ty::Con(c) => match strip_hs_qual(c) {
                    "Int" | "Integer" => EmetTy::Int,
                    "Bool" => EmetTy::Bool,
                    "Char" => EmetTy::Char,
                    "String" => EmetTy::List(Box::new(EmetTy::Char)),
                    "()" => EmetTy::Unit,
                    "Double" | "Float" => EmetTy::Rat,
                    _ if map_bytestring_text
                        && matches!(
                            c.as_str(),
                            "ByteString"
                                | "Data.ByteString.ByteString"
                                | "Data.ByteString.Internal.ByteString"
                        ) =>
                    {
                        EmetTy::Con("ByteString".to_owned())
                    }
                    _ if map_bytestring_text
                        && matches!(
                            c.as_str(),
                            "Text" | "Data.Text.Text" | "Data.Text.Internal.Text"
                        ) =>
                    {
                        EmetTy::Con("Text".to_owned())
                    }
                    _ => EmetTy::Con(resolve_emet_hs_con_name(c, data_map)),
                },
                hty::Ty::App(f, a) => EmetTy::App(
                    Box::new(hs_ty_to_emet(f, data_map, map_bytestring_text)),
                    Box::new(hs_ty_to_emet(a, data_map, map_bytestring_text)),
                ),
            },
        }
    }

    fn hs_scheme_to_emet(
        scheme: &hty::Scheme,
        data_map: &BTreeMap<String, String>,
        map_bytestring_text: bool,
    ) -> EmetScheme {
        let mut var_kinds = BTreeMap::new();
        for i in 0..scheme.ngen {
            var_kinds.insert(hs_gen_var_name(i), Kind::Star);
        }
        let constraints = scheme
            .preds
            .iter()
            .map(|p| ClassConstraint {
                class_name: strip_hs_qual(&p.class).to_owned(),
                args: vec![hs_ty_to_emet(&p.ty, data_map, map_bytestring_text)],
            })
            .collect();
        EmetScheme {
            constraints,
            var_kinds,
            kind_vars: Vec::new(),
            ty: hs_ty_to_emet(&scheme.ty, data_map, map_bytestring_text),
        }
    }

    /// The boundary type of `ty`, with `var` as the type of its type variables:
    /// `HsBoundaryTy::Param` in a data declaration and `HsBoundaryTy::Poly` in a function.
    fn hs_ty_to_boundary(
        ty: &hty::Ty,
        data_map: &BTreeMap<String, String>,
        var: fn(u32) -> HsBoundaryTy,
    ) -> HsBoundaryTy {
        match ty.spine() {
            (hty::Ty::Gen(i), args) if args.is_empty() => var(*i),
            (hty::Ty::Con(c), args) if c == "->" && args.len() == 2 => HsBoundaryTy::Fun(
                Box::new(hs_ty_to_boundary(args[0], data_map, var)),
                Box::new(hs_ty_to_boundary(args[1], data_map, var)),
            ),
            (hty::Ty::Con(c), args) if (c == "[]" || c == "Prelude.[]") && args.len() == 1 => {
                HsBoundaryTy::List(Box::new(hs_ty_to_boundary(args[0], data_map, var)))
            }
            (hty::Ty::Con(c), args)
                if (c == "Maybe" || c == "Prelude.Maybe") && args.len() == 1 =>
            {
                HsBoundaryTy::Maybe(Box::new(hs_ty_to_boundary(args[0], data_map, var)))
            }
            (hty::Ty::Con(c), args)
                if (c == "Either" || c == "Prelude.Either" || c == "Data.Either.Either")
                    && args.len() == 2 =>
            {
                HsBoundaryTy::Either(
                    Box::new(hs_ty_to_boundary(args[0], data_map, var)),
                    Box::new(hs_ty_to_boundary(args[1], data_map, var)),
                )
            }
            (hty::Ty::Con(c), args)
                if c.starts_with("(,") && args.len() == c.len().saturating_sub(1) =>
            {
                HsBoundaryTy::Tuple(
                    args.iter()
                        .map(|a| hs_ty_to_boundary(a, data_map, var))
                        .collect(),
                )
            }
            (hty::Ty::Con(c), args) => {
                let short = strip_hs_qual(c);
                if args.is_empty() && !is_user_data(c, data_map) {
                    match c.as_str() {
                        "ByteString"
                        | "Data.ByteString.ByteString"
                        | "Data.ByteString.Internal.ByteString" => {
                            return HsBoundaryTy::ByteString;
                        }
                        "Text" | "Data.Text.Text" | "Data.Text.Internal.Text" => {
                            return HsBoundaryTy::Text;
                        }
                        _ => {}
                    }
                    match short {
                        "Int" | "Integer" => return HsBoundaryTy::Int,
                        "Bool" => return HsBoundaryTy::Bool,
                        "Char" => return HsBoundaryTy::Char,
                        "()" => return HsBoundaryTy::Unit,
                        "Double" | "Float" => return HsBoundaryTy::Float,
                        "String" => return HsBoundaryTy::List(Box::new(HsBoundaryTy::Char)),
                        _ => {}
                    }
                }
                if let Some(qual) = lookup_data(c, data_map) {
                    return HsBoundaryTy::Data {
                        name: short.to_owned(),
                        qualified_name: qual.clone(),
                        args: args
                            .iter()
                            .map(|a| hs_ty_to_boundary(a, data_map, var))
                            .collect(),
                    };
                }
                HsBoundaryTy::Poly
            }
            _ => HsBoundaryTy::Poly,
        }
    }

    fn poly_var(_: u32) -> HsBoundaryTy {
        HsBoundaryTy::Poly
    }

    fn split_hs_fun_ty(
        mut ty: &hty::Ty,
        data_map: &BTreeMap<String, String>,
        var: fn(u32) -> HsBoundaryTy,
    ) -> (Vec<HsBoundaryTy>, HsBoundaryTy) {
        let mut params = Vec::new();
        while let Some((p, r)) = ty.as_fun() {
            params.push(hs_ty_to_boundary(p, data_map, var));
            ty = r;
        }
        (params, hs_ty_to_boundary(ty, data_map, var))
    }

    fn emet_type_expr_to_hs_ty(
        ty: &TypeExpr,
        var_map: &mut BTreeMap<String, u32>,
    ) -> Option<hty::Ty> {
        match ty {
            TypeExpr::Forall { binders, ty: inner } => {
                for b in binders {
                    let next = u32::try_from(var_map.len()).ok()?;
                    var_map.entry(b.name.clone()).or_insert(next);
                }
                emet_type_expr_to_hs_ty(&inner.node, var_map)
            }
            TypeExpr::Constrained { ty: inner, .. }
            | TypeExpr::EffectAnnotated { ty: inner, .. }
            | TypeExpr::Lazy(inner) => emet_type_expr_to_hs_ty(&inner.node, var_map),
            TypeExpr::Refined { base, .. } => emet_type_expr_to_hs_ty(&base.node, var_map),
            TypeExpr::Unit => Some(hty::tcon("()")),
            TypeExpr::Var(v) => {
                let idx = if let Some(&existing) = var_map.get(v) {
                    existing
                } else {
                    let next = u32::try_from(var_map.len()).ok()?;
                    var_map.insert(v.clone(), next);
                    next
                };
                Some(hty::Ty::Gen(idx))
            }
            TypeExpr::Con(c) => Some(match c.as_str() {
                "Nat" => hty::tcon("Int"),
                "Rat" => hty::tcon("Double"),
                other => hty::tcon(other),
            }),
            TypeExpr::Tuple(elems) => {
                let mut conv = Vec::with_capacity(elems.len());
                for e in elems {
                    conv.push(emet_type_expr_to_hs_ty(&e.node, var_map)?);
                }
                Some(hty::tuple(conv))
            }
            TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
                let p = emet_type_expr_to_hs_ty(&param.node, var_map)?;
                let r = emet_type_expr_to_hs_ty(&ret.node, var_map)?;
                Some(hty::fun(p, r))
            }
            TypeExpr::App(f, a) => {
                if let TypeExpr::Con(c) = &f.node
                    && c == "List"
                {
                    return Some(hty::list(emet_type_expr_to_hs_ty(&a.node, var_map)?));
                }
                Some(hty::tapp(
                    emet_type_expr_to_hs_ty(&f.node, var_map)?,
                    emet_type_expr_to_hs_ty(&a.node, var_map)?,
                ))
            }
            _ => None,
        }
    }

    fn build_hs_external_symbols(bridges: &[ExternalEmetBridge]) -> Vec<HaskellExternalSymbol> {
        let mut out = Vec::new();
        for b in bridges {
            let mut var_map = BTreeMap::new();
            let Some(hs_ty) = emet_type_expr_to_hs_ty(&b.emet_sig_ty, &mut var_map) else {
                continue;
            };
            let ngen = u32::try_from(var_map.len()).unwrap_or(0);
            let scheme = hty::Scheme {
                ngen,
                preds: Vec::new(),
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
        out
    }

    struct SharedCoreMeta {
        defined_in_hs: BTreeSet<String>,
        fn_param_counts: BTreeMap<String, usize>,
        ctor_tags: BTreeMap<String, u32>,
    }

    fn check_ineligible_con_name(
        c: &str,
        data_map: &BTreeMap<String, String>,
        ineligible_data: &BTreeSet<String>,
    ) -> Option<String> {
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
        if c == "GHC.Exts.Any"
            || c == "GHC.Prim.Any"
            || (c == "Any" && !data_map.contains_key("Any"))
        {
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
        ) || (!data_map.contains_key(c)
            && !data_map.contains_key(short)
            && matches!(
                short,
                "IO" | "ST"
                    | "Handle"
                    | "IORef"
                    | "STRef"
                    | "MutableArray"
                    | "SmallMutableArray"
                    | "Ptr"
                    | "ForeignPtr"
            ))
        {
            return Some(format!("uses effectful or low-level Haskell type `{c}`"));
        }
        if matches!(
            c,
            "Data.Array.Byte.ByteArray"
                | "Data.Array.Byte.MutableByteArray"
                | "Data.ByteString.Lazy.ByteString"
                | "Data.Text.Lazy.Text"
                | "Data.ByteString.Builder.Builder"
                | "Data.ByteString.Builder.BufferRange"
                | "Data.ByteString.Builder.BuildSignal"
                | "Data.Text.Lazy.Builder.Builder"
        ) {
            return Some(format!("uses opaque low-level Haskell standard type `{c}`"));
        }
        if ineligible_data.contains(c) || (!c.contains('.') && ineligible_data.contains(short)) {
            return Some(format!("uses boundary-ineligible Haskell data type `{c}`"));
        }
        None
    }

    fn hs_ty_boundary_ineligible_reason(
        ty: &hty::Ty,
        data_map: &BTreeMap<String, String>,
        ineligible_data: &BTreeSet<String>,
    ) -> Option<String> {
        let mut stack = vec![ty];
        while let Some(cur) = stack.pop() {
            match cur {
                hty::Ty::Con(c) => {
                    if let Some(reason) = check_ineligible_con_name(c, data_map, ineligible_data) {
                        return Some(reason);
                    }
                }
                hty::Ty::App(f, a) => {
                    stack.push(a);
                    stack.push(f);
                }
                hty::Ty::Var(_) | hty::Ty::Gen(_) => {}
            }
        }
        None
    }

    fn hs_scheme_boundary_ineligible_reason_with_data(
        scheme: &hty::Scheme,
        data_map: &BTreeMap<String, String>,
        ineligible_data: &BTreeSet<String>,
    ) -> Option<String> {
        for pred in &scheme.preds {
            if let Some(reason) =
                hs_ty_boundary_ineligible_reason(&pred.ty, data_map, ineligible_data)
            {
                return Some(reason);
            }
        }
        hs_ty_boundary_ineligible_reason(&scheme.ty, data_map, ineligible_data)
    }

    #[cfg(test)]
    pub(super) fn hs_scheme_boundary_ineligible_reason(
        scheme: &hty::Scheme,
        data_map: &BTreeMap<String, String>,
    ) -> Option<String> {
        hs_scheme_boundary_ineligible_reason_with_data(scheme, data_map, &BTreeSet::new())
    }

    fn split_hs_fun_params_raw(mut ty: &hty::Ty) -> Vec<&hty::Ty> {
        let mut params = Vec::new();
        while let Some((p, r)) = ty.as_fun() {
            params.push(p);
            ty = r;
        }
        params
    }

    struct SharedBoundaryTypes {
        ineligible_data: BTreeSet<String>,
        ineligible_data_reasons: BTreeMap<String, HaskellIneligible>,
        data_map: BTreeMap<String, String>,
        all_data_types: Vec<HaskellDataBridge>,
        /// Field types of the transparent data types, by qualified name.
        transparent_fields: BTreeMap<String, Vec<hty::Ty>>,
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
        let fn_param_counts: BTreeMap<String, usize> = mfe_core
            .funcs
            .iter()
            .map(|f| (f.name.clone(), f.params.len()))
            .collect();
        (
            mfe_core,
            SharedCoreMeta {
                defined_in_hs,
                fn_param_counts,
                ctor_tags,
            },
        )
    }

    fn compute_shared_boundary_types(
        all_hs_data: &[mimoid_hs::HaskellDataSig],
        ctor_tags: &BTreeMap<String, u32>,
        map_bytestring_text: bool,
    ) -> SharedBoundaryTypes {
        let empty_data_map = BTreeMap::new();
        let mut ineligible_data: BTreeSet<String> = BTreeSet::new();
        let mut ineligible_data_reasons: BTreeMap<String, HaskellIneligible> = BTreeMap::new();
        let transparent_fields: BTreeMap<String, Vec<hty::Ty>> = all_hs_data
            .iter()
            .filter(|d| !d.constructors.is_empty() && !is_opaque_hs_std_type(&d.qualified_name))
            .map(|d| {
                let fields = d
                    .constructors
                    .iter()
                    .flat_map(|c| split_hs_fun_params_raw(&c.scheme.ty))
                    .cloned()
                    .collect();
                (d.qualified_name.clone(), fields)
            })
            .collect();
        for d in all_hs_data {
            if let Some(reason) = unsupported_data_reason(d, &transparent_fields) {
                ineligible_data.insert(d.name.clone());
                ineligible_data.insert(d.qualified_name.clone());
                ineligible_data_reasons
                    .insert(d.qualified_name.clone(), HaskellIneligible::wrapper(reason));
            }
        }
        loop {
            let mut changed = false;
            for d in all_hs_data {
                if ineligible_data.contains(&d.qualified_name) {
                    continue;
                }
                let mut bad_reason: Option<String> = None;
                for c in &d.constructors {
                    for pred in &c.scheme.preds {
                        if let Some(reason) = hs_ty_boundary_ineligible_reason(
                            &pred.ty,
                            &empty_data_map,
                            &ineligible_data,
                        ) {
                            bad_reason = Some(reason);
                            break;
                        }
                    }
                    if bad_reason.is_some() {
                        break;
                    }
                    for arg_ty in split_hs_fun_params_raw(&c.scheme.ty) {
                        if let Some(reason) = hs_ty_boundary_ineligible_reason(
                            arg_ty,
                            &empty_data_map,
                            &ineligible_data,
                        ) {
                            bad_reason = Some(reason);
                            break;
                        }
                    }
                    if bad_reason.is_some() {
                        break;
                    }
                }
                if let Some(reason) = bad_reason {
                    ineligible_data.insert(d.name.clone());
                    ineligible_data.insert(d.qualified_name.clone());
                    ineligible_data_reasons
                        .insert(d.qualified_name.clone(), HaskellIneligible::new(reason));
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let mut data_map = BTreeMap::new();
        for d in all_hs_data {
            if ineligible_data.contains(&d.qualified_name) {
                continue;
            }
            data_map.insert(d.name.clone(), d.qualified_name.clone());
            data_map.insert(d.qualified_name.clone(), d.qualified_name.clone());
        }

        let mut all_data_types = Vec::with_capacity(all_hs_data.len());
        for d in all_hs_data {
            if ineligible_data.contains(&d.qualified_name) {
                continue;
            }
            let def_module = d.qualified_name.rsplit_once('.').map_or("", |(m, _)| m);
            let mut kind = Kind::Star;
            let mut params = Vec::with_capacity(d.arity);
            for i in 0..d.arity {
                kind = Kind::Arrow(Box::new(Kind::Star), Box::new(kind));
                params.push((hs_gen_var_name(u32::try_from(i).unwrap_or(0)), Kind::Star));
            }
            let kind_scheme = KindScheme::mono(kind);
            let mut ctors = Vec::with_capacity(d.constructors.len());
            // Emet neither builds nor matches a value of an opaque type (ADR 0141).
            let visible_ctors = if transparent_fields.contains_key(&d.qualified_name) {
                d.constructors.as_slice()
            } else {
                &[]
            };
            for (emet_tag_idx, c) in visible_ctors.iter().enumerate() {
                let hs_ctor_name = if c.name.contains('.') || def_module.is_empty() {
                    c.name.clone()
                } else {
                    format!("{def_module}.{}", c.name)
                };
                let hs_tag = ctor_tags
                    .get(&hs_ctor_name)
                    .copied()
                    .unwrap_or_else(|| ctor_hash_u32(&hs_ctor_name));
                let (param_b_tys, _) =
                    split_hs_fun_ty(&c.scheme.ty, &data_map, HsBoundaryTy::Param);
                let emet_scheme = hs_scheme_to_emet(&c.scheme, &data_map, map_bytestring_text);
                let (emet_field_tys, emet_ret_ty) = split_emet_fun_ty(&emet_scheme.ty);
                let mut qvars = BTreeSet::new();
                for i in 0..c.scheme.ngen {
                    qvars.insert(hs_gen_var_name(i));
                }
                ctors.push(HaskellCtorBridge {
                    name: c.name.clone(),
                    hs_ctor_name,
                    hs_tag,
                    emet_tag: u32::try_from(emet_tag_idx).unwrap_or(0),
                    arity: c.arity,
                    fields: c.fields.clone(),
                    field_tys: param_b_tys,
                    emet_field_tys,
                    emet_ret_ty,
                    quantified_vars: qvars,
                });
            }
            all_data_types.push(HaskellDataBridge {
                name: d.name.clone(),
                qualified_name: d.qualified_name.clone(),
                arity: d.arity,
                params,
                kind_scheme,
                constructors: ctors,
            });
        }

        SharedBoundaryTypes {
            ineligible_data,
            ineligible_data_reasons,
            data_map,
            all_data_types,
            transparent_fields,
        }
    }

    /// Why a data type cannot cross the boundary because of the shape of its declaration.
    fn unsupported_data_reason(
        d: &mimoid_hs::HaskellDataSig,
        transparent_fields: &BTreeMap<String, Vec<hty::Ty>>,
    ) -> Option<String> {
        let qual = &d.qualified_name;
        let fields = transparent_fields.get(qual)?;
        if fields.iter().any(|f| {
            any_subterm(
                f,
                &mut |t| matches!(t.spine(), (hty::Ty::Gen(_), args) if !args.is_empty()),
            )
        }) {
            return Some(format!("data type {qual} takes a type constructor"));
        }
        // The type arguments of the declaration itself: `Gen(0) .. Gen(arity - 1)`.
        let is_own_vars = |args: &[&hty::Ty]| {
            args.len() == d.arity
                && args
                    .iter()
                    .enumerate()
                    .all(|(i, a)| matches!(a, hty::Ty::Gen(g) if usize::try_from(*g) == Ok(i)))
        };
        fields
            .iter()
            .any(|f| {
                any_subterm(f, &mut |t| match t.spine() {
                    (hty::Ty::Con(c), args) => {
                        !is_own_vars(&args) && data_reaches(c, qual, transparent_fields)
                    }
                    _ => false,
                })
            })
            .then(|| format!("data type {qual} recurses at a different type argument"))
    }

    /// Whether `pred` holds for `ty` or one of the types it is made of. The head of an
    /// application is only seen together with its arguments.
    fn any_subterm(ty: &hty::Ty, pred: &mut dyn FnMut(&hty::Ty) -> bool) -> bool {
        pred(ty) || ty.spine().1.into_iter().any(|a| any_subterm(a, pred))
    }

    /// Whether the declaration of `from` mentions `to`, directly or through other data types.
    fn data_reaches(from: &str, to: &str, fields: &BTreeMap<String, Vec<hty::Ty>>) -> bool {
        let mut seen = BTreeSet::new();
        let mut stack = vec![from.to_owned()];
        while let Some(cur) = stack.pop() {
            if cur == to {
                return true;
            }
            for f in fields.get(&cur).into_iter().flatten() {
                any_subterm(f, &mut |t| {
                    if let (hty::Ty::Con(c), _) = t.spine()
                        && seen.insert(c.clone())
                    {
                        stack.push(c.clone());
                    }
                    false
                });
            }
        }
        false
    }

    /// Replaces the type variables of a field type with the arguments of its data type.
    fn subst_gens(ty: &hty::Ty, args: &[&hty::Ty]) -> hty::Ty {
        match ty {
            hty::Ty::Gen(i) => usize::try_from(*i)
                .ok()
                .and_then(|i| args.get(i))
                .map_or_else(|| ty.clone(), |a| (*a).clone()),
            hty::Ty::App(f, a) => hty::tapp(subst_gens(f, args), subst_gens(a, args)),
            hty::Ty::Con(_) | hty::Ty::Var(_) => ty.clone(),
        }
    }

    /// The opaque types that a type mentions, and the type variables stored inside them.
    #[derive(Default)]
    struct OpaqueUses {
        /// Emet names of the opaque types.
        types: BTreeSet<String>,
        /// Emet name of a type variable to the display name of the opaque type around it.
        vars: BTreeMap<String, String>,
        /// Data types already expanded, with their arguments.
        expanded: BTreeSet<String>,
    }

    impl OpaqueUses {
        /// Walks `ty`, with the transparent data types expanded down to their fields.
        /// It terminates because a data type that recurses at other arguments is ineligible.
        fn visit(&mut self, ty: &hty::Ty, shared: &SharedBoundaryTypes) {
            let (head, args) = ty.spine();
            let hty::Ty::Con(c) = head else {
                for a in args {
                    self.visit(a, shared);
                }
                return;
            };
            if let Some(fields) = shared.transparent_fields.get(c) {
                if self.expanded.insert(format!("{ty:?}")) {
                    for f in fields {
                        self.visit(&subst_gens(f, &args), shared);
                    }
                }
                return;
            }
            for a in &args {
                self.visit(a, shared);
            }
            if !matches!(
                hs_ty_to_boundary(ty, &shared.data_map, poly_var),
                HsBoundaryTy::Poly | HsBoundaryTy::Data { .. }
            ) {
                return;
            }
            self.types
                .insert(resolve_emet_hs_con_name(c, &shared.data_map));
            for a in args {
                any_subterm(a, &mut |t| {
                    if let hty::Ty::Gen(i) = t.spine().0 {
                        self.vars
                            .entry(hs_gen_var_name(*i))
                            .or_insert_with(|| opaque_display_name(c));
                    }
                    false
                });
            }
        }
    }

    /// The name to show for an opaque type: `Data.Map.Map` for `Data.Map.Internal.Map`.
    fn opaque_display_name(qualified_name: &str) -> String {
        qualified_name
            .rsplit_once('.')
            .and_then(|(m, t)| Some((m.strip_suffix(".Internal")?, t)))
            .filter(|(m, _)| is_std_module(m))
            .map_or_else(|| qualified_name.to_owned(), |(m, t)| format!("{m}.{t}"))
    }

    fn build_compiled_dep_with_prefix(
        dep_name: &str,
        prefix: &str,
        wrap_prefix: &str,
        ret_prefix: &str,
        compiled: mimoid_hs::HaskellCompileOutput,
        external_symbols: &[ExternalEmetBridge],
    ) -> Result<CompiledHaskellDep, DiagnosticBag> {
        let (mfe_core, meta) = prepare_primary_core_and_meta(compiled.core, prefix);
        let shared_types = compute_shared_boundary_types(
            &compiled.interface.data_types,
            &meta.ctor_tags,
            !dep_name.starts_with("hs::"),
        );
        build_compiled_dep_from_parts(
            dep_name,
            prefix,
            wrap_prefix,
            ret_prefix,
            compiled.interface,
            mfe_core,
            external_symbols,
            &meta,
            &shared_types,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_compiled_dep_from_parts(
        dep_name: &str,
        prefix: &str,
        wrap_prefix: &str,
        ret_prefix: &str,
        interface: HaskellInterface,
        mut mfe_core: MfeCore,
        external_symbols: &[ExternalEmetBridge],
        meta: &SharedCoreMeta,
        shared_types: &SharedBoundaryTypes,
        is_submodule: bool,
    ) -> Result<CompiledHaskellDep, DiagnosticBag> {
        let HaskellInterface {
            module_name,
            exports: hs_exports,
            data_types: hs_data,
        } = interface;
        let prefix = prefix.to_owned();

        let mut ineligible_exports: BTreeMap<String, HaskellIneligible> = BTreeMap::new();
        let mut opaque_types: BTreeSet<String> = BTreeSet::new();
        let mut eligible_quals: BTreeSet<String> = BTreeSet::new();
        for d in &hs_data {
            if shared_types.ineligible_data.contains(&d.qualified_name) {
                let reason = shared_types
                    .ineligible_data_reasons
                    .get(&d.qualified_name)
                    .cloned()
                    .unwrap_or_else(|| {
                        HaskellIneligible::new(format!(
                            "uses boundary-ineligible Haskell data type `{}`",
                            d.qualified_name
                        ))
                    });
                ineligible_exports
                    .entry(d.name.clone())
                    .or_insert_with(|| reason.clone());
                for c in &d.constructors {
                    ineligible_exports
                        .entry(c.name.clone())
                        .or_insert_with(|| reason.clone());
                }
            } else {
                eligible_quals.insert(d.qualified_name.clone());
            }
        }

        // Emet can reach an opaque type through a field, too.
        for q in &eligible_quals {
            let mut opaque = OpaqueUses::default();
            for f in shared_types.transparent_fields.get(q).into_iter().flatten() {
                opaque.visit(f, shared_types);
            }
            opaque_types.extend(opaque.types);
        }

        let data_types: Vec<HaskellDataBridge> = shared_types
            .all_data_types
            .iter()
            .filter(|d| eligible_quals.contains(&d.qualified_name))
            .cloned()
            .collect();

        // Build HaskellExportBridge list and boundary wrapper functions inside `mfe_core`.
        let helper_prefix = if is_submodule { wrap_prefix } else { &prefix };
        let mut bridge_gen =
            BridgeGen::new(helper_prefix, &shared_types.all_data_types, &meta.ctor_tags);

        let mut exports = Vec::with_capacity(hs_exports.len());
        for exp in hs_exports {
            if let Some(reason) = hs_scheme_boundary_ineligible_reason_with_data(
                &exp.scheme,
                &shared_types.data_map,
                &shared_types.ineligible_data,
            ) {
                let ineligible = unsupported_data_in(&exp.scheme.ty, shared_types)
                    .unwrap_or_else(|| HaskellIneligible::new(reason));
                ineligible_exports.insert(exp.name, ineligible);
                continue;
            }
            if let Some(pred) = exp.scheme.preds.first() {
                let arg = hs_ty_to_emet(&pred.ty, &shared_types.data_map, true);
                let reason = format!(
                    "class constraint {} {arg} is not supported at the Emet boundary",
                    strip_hs_qual(&pred.class)
                );
                ineligible_exports.insert(exp.name, HaskellIneligible::wrapper(reason));
                continue;
            }
            let mut opaque = OpaqueUses::default();
            opaque.visit(&exp.scheme.ty, shared_types);
            opaque_types.extend(opaque.types);
            let prefixed_core_symbol = if meta.defined_in_hs.contains(&exp.core_symbol) {
                format!("{prefix}{}", exp.core_symbol)
            } else {
                exp.core_symbol.clone()
            };
            let core_params_len = meta
                .fn_param_counts
                .get(&prefixed_core_symbol)
                .copied()
                .unwrap_or(exp.arity);
            let wrapper_symbol = format!("{wrap_prefix}{}", sanitize_ident(&exp.name));
            let ret_wrapper_symbol = format!("{ret_prefix}{}", sanitize_ident(&exp.name));
            let (param_tys, ret_ty) =
                split_hs_fun_ty(&exp.scheme.ty, &shared_types.data_map, poly_var);
            let emet_scheme = hs_scheme_to_emet(
                &exp.scheme,
                &shared_types.data_map,
                !dep_name.starts_with("hs::"),
            );

            bridge_gen.emit_emet_to_hs_wrapper(
                &wrapper_symbol,
                &prefixed_core_symbol,
                core_params_len,
                &param_tys,
                &ret_ty,
            );
            bridge_gen.emit_hs_ret_only_wrapper(
                &ret_wrapper_symbol,
                &prefixed_core_symbol,
                core_params_len,
                param_tys.len(),
                &ret_ty,
            );
            exports.push(HaskellExportBridge {
                name: exp.name,
                raw_core_symbol: exp.core_symbol,
                prefixed_core_symbol,
                wrapper_symbol,
                ret_wrapper_symbol,
                arity: param_tys.len(),
                core_params_len,
                emet_scheme,
                param_tys,
                ret_ty,
                opaque_vars: opaque.vars,
            });
        }

        // Emit Haskell -> Emet bridge wrappers for mutual recursion external symbols.
        for ext in external_symbols {
            bridge_gen.emit_hs_to_emet_external_wrapper(ext);
        }

        bridge_gen.finish(&mut mfe_core);

        let mcor_bytes = mfe_core.to_binary_bytes();
        let emet_core = FrontendCoreModule::from_binary_bytes(&mcor_bytes)?;

        Ok(CompiledHaskellDep {
            dep_name: dep_name.to_owned(),
            module_name,
            prefix,
            exports,
            data_types,
            ineligible_exports,
            opaque_types,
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

    fn is_std_module(mod_name: &str) -> bool {
        mimoid_hs::program::BASE_LIBRARY
            .iter()
            .any(|(m, _)| *m == mod_name)
    }

    fn is_std_module_type(qualified_name: &str) -> bool {
        qualified_name
            .rsplit_once('.')
            .is_some_and(|(mod_name, _)| is_std_module(mod_name))
    }

    fn is_opaque_hs_std_type(qualified_name: &str) -> bool {
        qualified_name != "Prelude.Ordering" && is_std_module_type(qualified_name)
    }

    /// The first data type in `ty` whose declaration has an unsupported shape (ADR 0141).
    fn unsupported_data_in(
        ty: &hty::Ty,
        shared: &SharedBoundaryTypes,
    ) -> Option<HaskellIneligible> {
        let mut found = None;
        any_subterm(ty, &mut |t| {
            if let (hty::Ty::Con(c), _) = t.spine()
                && let Some(why) = shared.ineligible_data_reasons.get(c)
                && why.help.is_some()
            {
                found = Some(why.clone());
            }
            found.is_some()
        });
        found
    }

    fn ctor_hash_u32(name: &str) -> u32 {
        let mut h: u32 = 2_166_136_261;
        for b in name.as_bytes() {
            h ^= u32::from(*b);
            h = h.wrapping_mul(16_777_619);
        }
        1024 + (h & 0x00ff_ffff)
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
            }
        }
    }

    struct BridgeGen<'a> {
        prefix: &'a str,
        /// The data types that are rebuilt at the boundary, by qualified name.
        transparent: BTreeMap<&'a str, &'a HaskellDataBridge>,
        ctor_tags: &'a BTreeMap<String, u32>,
        extra_funcs: Vec<FrontendFunc>,
        extra_ctors: Vec<FrontendCtor>,
        extra_builtins: Vec<FrontendBuiltin>,
        list_hs_to_emet_cache: BTreeMap<String, String>,
        list_emet_to_hs_cache: BTreeMap<String, String>,
        /// Conversion functions of data types, by direction, qualified name, and type arguments.
        data_conv_cache: BTreeMap<(ConvDir, String, Vec<HsBoundaryTy>), String>,
        seq: usize,
    }

    /// Direction of a boundary conversion.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum ConvDir {
        HsToEmet,
        EmetToHs,
    }

    impl<'a> BridgeGen<'a> {
        fn new(
            prefix: &'a str,
            data_types: &'a [HaskellDataBridge],
            ctor_tags: &'a BTreeMap<String, u32>,
        ) -> Self {
            Self {
                prefix,
                transparent: data_types
                    .iter()
                    .filter(|d| d.is_transparent())
                    .map(|d| (d.qualified_name.as_str(), d))
                    .collect(),
                ctor_tags,
                extra_funcs: Vec::new(),
                extra_ctors: Vec::new(),
                extra_builtins: Vec::new(),
                list_hs_to_emet_cache: BTreeMap::new(),
                list_emet_to_hs_cache: BTreeMap::new(),
                data_conv_cache: BTreeMap::new(),
                seq: 0,
            }
        }

        fn ensure_builtin(&mut self, name: &str, arity: usize) {
            if !self.extra_builtins.iter().any(|b| b.name == name) {
                self.extra_builtins.push(FrontendBuiltin {
                    name: name.to_owned(),
                    arity,
                    kind: BuiltinKind::Stub,
                });
            }
        }

        fn ensure_text_ctor(&mut self) {
            const HS_TEXT_CTOR: &str = "Data.Text.Internal.Text";
            if !self.extra_ctors.iter().any(|c| c.name == HS_TEXT_CTOR)
                && !self.ctor_tags.contains_key(HS_TEXT_CTOR)
            {
                self.extra_ctors.push(FrontendCtor {
                    name: HS_TEXT_CTOR.to_owned(),
                    tag: self.hs_tag_for(HS_TEXT_CTOR),
                    arity: 3,
                    field_names: vec!["arr".to_owned(), "off".to_owned(), "len".to_owned()],
                    field_types: vec![
                        FrontendValType::HeapPtr,
                        FrontendValType::Scalar,
                        FrontendValType::Scalar,
                    ],
                });
            }
        }

        fn ensure_emet_list_ctors(&mut self) {
            if !self.extra_ctors.iter().any(|c| c.name == HS_NIL)
                && !self.ctor_tags.contains_key(HS_NIL)
            {
                self.extra_ctors.push(FrontendCtor {
                    name: HS_NIL.to_owned(),
                    tag: HS_TAG_NIL,
                    arity: 0,
                    field_names: Vec::new(),
                    field_types: Vec::new(),
                });
            }
            if !self.extra_ctors.iter().any(|c| c.name == HS_CONS)
                && !self.ctor_tags.contains_key(HS_CONS)
            {
                self.extra_ctors.push(FrontendCtor {
                    name: HS_CONS.to_owned(),
                    tag: HS_TAG_CONS,
                    arity: 2,
                    field_names: vec!["head".to_owned(), "tail".to_owned()],
                    field_types: vec![FrontendValType::Unknown, FrontendValType::Unknown],
                });
            }
        }

        fn hs_tag_for(&self, name: &str) -> u32 {
            self.ctor_tags
                .get(name)
                .copied()
                .unwrap_or_else(|| ctor_hash_u32(name))
        }

        fn emit_emet_to_hs_wrapper(
            &mut self,
            wrapper_name: &str,
            hs_sym: &str,
            core_params_len: usize,
            param_tys: &[HsBoundaryTy],
            ret_ty: &HsBoundaryTy,
        ) {
            let params: Vec<String> = (0..param_tys.len()).map(|i| format!("p{i}")).collect();
            let converted_args: Vec<FrontendExpr> = params
                .iter()
                .zip(param_tys)
                .map(|(p, ty)| self.conv_emet_to_hs(ty, FrontendExpr::Var(p.clone())))
                .collect();
            let call = self.build_hs_call(hs_sym, core_params_len, converted_args);
            let body = self.conv_hs_to_emet(ret_ty, call);
            self.extra_funcs.push(FrontendFunc {
                name: wrapper_name.to_owned(),
                is_pub: false,
                param_types: vec![FrontendValType::Unknown; params.len()],
                params,
                ret_type: FrontendValType::Unknown,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: InlineHint::None,
                body,
            });
        }

        fn emit_hs_ret_only_wrapper(
            &mut self,
            wrapper_name: &str,
            hs_sym: &str,
            core_params_len: usize,
            arity: usize,
            ret_ty: &HsBoundaryTy,
        ) {
            let params: Vec<String> = (0..arity).map(|i| format!("p{i}")).collect();
            let args: Vec<FrontendExpr> = params.iter().cloned().map(FrontendExpr::Var).collect();
            let call = self.build_hs_call_prethunked(hs_sym, core_params_len, args);
            let body = self.conv_hs_to_emet(ret_ty, call);
            self.extra_funcs.push(FrontendFunc {
                name: wrapper_name.to_owned(),
                is_pub: false,
                param_types: vec![FrontendValType::Unknown; params.len()],
                params,
                ret_type: FrontendValType::Unknown,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: InlineHint::None,
                body,
            });
        }

        fn emit_hs_to_emet_external_wrapper(&mut self, ext: &ExternalEmetBridge) {
            if self
                .extra_funcs
                .iter()
                .any(|f| f.name == ext.bridge_core_symbol)
            {
                return;
            }
            let params: Vec<String> = (0..ext.param_tys.len()).map(|i| format!("p{i}")).collect();
            let emet_args: Vec<FrontendExpr> = params
                .iter()
                .zip(&ext.param_tys)
                .map(|(p, ty)| self.conv_hs_to_emet(ty, FrontendExpr::Var(p.clone())))
                .collect();
            let call = FrontendExpr::App {
                func: ext.emet_core_symbol.clone(),
                args: emet_args,
                is_tail: false,
            };
            let body = self.conv_emet_to_hs(&ext.ret_ty, call);
            self.extra_funcs.push(FrontendFunc {
                name: ext.bridge_core_symbol.clone(),
                is_pub: false,
                param_types: vec![FrontendValType::Unknown; params.len()],
                params,
                ret_type: FrontendValType::Unknown,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: InlineHint::None,
                body,
            });
        }

        fn build_hs_call(
            &self,
            hs_sym: &str,
            core_params_len: usize,
            mut args: Vec<FrontendExpr>,
        ) -> FrontendExpr {
            if args.len() <= core_params_len {
                wrap_strict_to_lazy_call(hs_sym, args, CycleMode::Blackhole, true, "hs_arg")
            } else {
                let extra = args.split_off(core_params_len);
                let mut cur =
                    wrap_strict_to_lazy_call(hs_sym, args, CycleMode::Blackhole, true, "hs_arg");
                for (idx, a) in extra.into_iter().enumerate() {
                    let thunked =
                        wrap_thunk_boundary(format!("hs_extra_{idx}"), CycleMode::Blackhole, a);
                    cur = force_thunk_boundary(FrontendExpr::CallClosure {
                        closure: Box::new(cur),
                        args: vec![thunked],
                        is_tail: false,
                    });
                }
                cur
            }
        }

        fn build_hs_call_prethunked(
            &self,
            hs_sym: &str,
            core_params_len: usize,
            mut args: Vec<FrontendExpr>,
        ) -> FrontendExpr {
            if args.len() <= core_params_len {
                FrontendExpr::App {
                    func: hs_sym.to_owned(),
                    args,
                    is_tail: false,
                }
            } else {
                let extra = args.split_off(core_params_len);
                let mut cur = FrontendExpr::App {
                    func: hs_sym.to_owned(),
                    args,
                    is_tail: false,
                };
                for a in extra {
                    cur = force_thunk_boundary(FrontendExpr::CallClosure {
                        closure: Box::new(cur),
                        args: vec![a],
                        is_tail: false,
                    });
                }
                cur
            }
        }

        fn conv_hs_to_emet(&mut self, ty: &HsBoundaryTy, expr: FrontendExpr) -> FrontendExpr {
            let forced = force_thunk_boundary(expr);
            match ty {
                HsBoundaryTy::Int
                | HsBoundaryTy::Bool
                | HsBoundaryTy::Char
                | HsBoundaryTy::Unit
                | HsBoundaryTy::Float
                | HsBoundaryTy::Param(_)
                | HsBoundaryTy::Poly => forced,
                HsBoundaryTy::ByteString => {
                    self.ensure_builtin("ByteString.fromBytes", 1);
                    FrontendExpr::BuiltinCall {
                        name: "ByteString.fromBytes".to_owned(),
                        args: vec![forced],
                    }
                }
                HsBoundaryTy::Text => {
                    self.ensure_text_ctor();
                    self.ensure_builtin("ByteString.fromBytes", 1);
                    self.ensure_builtin("ByteString.slice", 3);
                    self.ensure_builtin("Text.Encoding.decodeUtf8Lenient", 1);
                    let hs_text_tag = self.hs_tag_for("Data.Text.Internal.Text");
                    let seq = self.seq;
                    self.seq += 1;
                    let arr_var = format!("_hs_txt_arr_{seq}");
                    let off_var = format!("_hs_txt_off_{seq}");
                    let len_var = format!("_hs_txt_len_{seq}");
                    let off_forced_var = format!("_hs_txt_off_f_{seq}");
                    let len_forced_var = format!("_hs_txt_len_f_{seq}");

                    let bs_expr = FrontendExpr::BuiltinCall {
                        name: "ByteString.fromBytes".to_owned(),
                        args: vec![force_thunk_boundary(FrontendExpr::Var(arr_var.clone()))],
                    };
                    let end_expr = FrontendExpr::Prim {
                        op: PrimOp::Add,
                        args: vec![
                            FrontendExpr::Var(off_forced_var.clone()),
                            FrontendExpr::Var(len_forced_var.clone()),
                        ],
                    };
                    let sliced_expr = FrontendExpr::BuiltinCall {
                        name: "ByteString.slice".to_owned(),
                        args: vec![FrontendExpr::Var(off_forced_var.clone()), end_expr, bs_expr],
                    };
                    let decoded_expr = FrontendExpr::BuiltinCall {
                        name: "Text.Encoding.decodeUtf8Lenient".to_owned(),
                        args: vec![sliced_expr],
                    };
                    let body = FrontendExpr::Let {
                        name: off_forced_var,
                        value: Box::new(force_thunk_boundary(FrontendExpr::Var(off_var.clone()))),
                        body: Box::new(FrontendExpr::Let {
                            name: len_forced_var,
                            value: Box::new(force_thunk_boundary(FrontendExpr::Var(
                                len_var.clone(),
                            ))),
                            body: Box::new(decoded_expr),
                            purity: None,
                        }),
                        purity: None,
                    };
                    FrontendExpr::Case {
                        scrutinee: Box::new(forced),
                        alts: vec![FrontendAlt {
                            tag: hs_text_tag,
                            ctor_name: "Data.Text.Internal.Text".to_owned(),
                            bindings: vec![arr_var, off_var, len_var],
                            body,
                        }],
                        default: None,
                    }
                }
                HsBoundaryTy::List(elem) => {
                    let fn_name = self.ensure_list_hs_to_emet(elem);
                    FrontendExpr::App {
                        func: fn_name,
                        args: vec![forced],
                        is_tail: false,
                    }
                }
                HsBoundaryTy::Maybe(inner) => {
                    let hs_nothing = self.hs_tag_for("Prelude.Nothing");
                    let hs_just = self.hs_tag_for("Prelude.Just");
                    let inner_body = self.conv_field_hs_to_emet(inner, "_v");
                    FrontendExpr::Case {
                        scrutinee: Box::new(forced),
                        alts: vec![
                            FrontendAlt {
                                tag: hs_nothing,
                                ctor_name: "Prelude.Nothing".to_owned(),
                                bindings: Vec::new(),
                                body: FrontendExpr::MakeCon {
                                    tag: 0,
                                    ctor_name: "Nothing".to_owned(),
                                    fields: Vec::new(),
                                },
                            },
                            FrontendAlt {
                                tag: hs_just,
                                ctor_name: "Prelude.Just".to_owned(),
                                bindings: vec!["_v".to_owned()],
                                body: FrontendExpr::MakeCon {
                                    tag: 1,
                                    ctor_name: "Just".to_owned(),
                                    fields: vec![inner_body],
                                },
                            },
                        ],
                        default: None,
                    }
                }
                HsBoundaryTy::Either(l, r) => {
                    let (hs_left_name, hs_right_name) =
                        if self.ctor_tags.contains_key("Prelude.Left") {
                            ("Prelude.Left", "Prelude.Right")
                        } else {
                            ("Data.Either.Left", "Data.Either.Right")
                        };
                    let hs_left = self.hs_tag_for(hs_left_name);
                    let hs_right = self.hs_tag_for(hs_right_name);
                    let l_body = self.conv_field_hs_to_emet(l, "_v");
                    let r_body = self.conv_field_hs_to_emet(r, "_v");
                    FrontendExpr::Case {
                        scrutinee: Box::new(forced),
                        alts: vec![
                            FrontendAlt {
                                tag: hs_left,
                                ctor_name: hs_left_name.to_owned(),
                                bindings: vec!["_v".to_owned()],
                                body: FrontendExpr::MakeCon {
                                    tag: 0,
                                    ctor_name: "Left".to_owned(),
                                    fields: vec![l_body],
                                },
                            },
                            FrontendAlt {
                                tag: hs_right,
                                ctor_name: hs_right_name.to_owned(),
                                bindings: vec!["_v".to_owned()],
                                body: FrontendExpr::MakeCon {
                                    tag: 1,
                                    ctor_name: "Right".to_owned(),
                                    fields: vec![r_body],
                                },
                            },
                        ],
                        default: None,
                    }
                }
                HsBoundaryTy::Tuple(elems) => {
                    let n = elems.len();
                    let hs_name = format!("_Tuple{n}");
                    let hs_tag = self.hs_tag_for(&hs_name);
                    let emet_name = format!("__Tuple{n}");
                    let bindings: Vec<String> = (0..n).map(|i| format!("_f{i}")).collect();
                    let fields: Vec<FrontendExpr> = bindings
                        .iter()
                        .zip(elems)
                        .map(|(b, ety)| self.conv_field_hs_to_emet(ety, b))
                        .collect();
                    FrontendExpr::Case {
                        scrutinee: Box::new(forced),
                        alts: vec![FrontendAlt {
                            tag: hs_tag,
                            ctor_name: hs_name,
                            bindings,
                            body: FrontendExpr::MakeCon {
                                tag: 0,
                                ctor_name: emet_name,
                                fields,
                            },
                        }],
                        default: None,
                    }
                }
                HsBoundaryTy::Fun(param, ret) => {
                    let fn_name = self.ensure_fn_hs_to_emet(param, ret);
                    FrontendExpr::Closure {
                        func: fn_name,
                        captures: vec![forced],
                    }
                }
                HsBoundaryTy::Data {
                    qualified_name,
                    args,
                    ..
                } => match self.ensure_data_conv(ConvDir::HsToEmet, qualified_name, args) {
                    Some(fn_name) => FrontendExpr::App {
                        func: fn_name,
                        args: vec![forced],
                        is_tail: false,
                    },
                    None => forced,
                },
            }
        }

        fn conv_emet_to_hs(&mut self, ty: &HsBoundaryTy, expr: FrontendExpr) -> FrontendExpr {
            match ty {
                HsBoundaryTy::Int
                | HsBoundaryTy::Bool
                | HsBoundaryTy::Char
                | HsBoundaryTy::Unit
                | HsBoundaryTy::Float
                | HsBoundaryTy::Param(_)
                | HsBoundaryTy::Poly => expr,
                HsBoundaryTy::ByteString => {
                    self.ensure_builtin("ByteString.toBytes", 1);
                    FrontendExpr::BuiltinCall {
                        name: "ByteString.toBytes".to_owned(),
                        args: vec![expr],
                    }
                }
                HsBoundaryTy::Text => {
                    self.ensure_text_ctor();
                    self.ensure_builtin("Text.Encoding.encodeUtf8", 1);
                    self.ensure_builtin("ByteString.toBytes", 1);
                    let hs_text_tag = self.hs_tag_for("Data.Text.Internal.Text");
                    let seq = self.seq;
                    self.seq += 1;
                    let bytes_var = format!("_emet_txt_bytes_{seq}");
                    let encoded = FrontendExpr::BuiltinCall {
                        name: "Text.Encoding.encodeUtf8".to_owned(),
                        args: vec![expr],
                    };
                    let to_bytes = FrontendExpr::BuiltinCall {
                        name: "ByteString.toBytes".to_owned(),
                        args: vec![encoded],
                    };
                    let len_expr = FrontendExpr::Prim {
                        op: PrimOp::BytesLen,
                        args: vec![FrontendExpr::Var(bytes_var.clone())],
                    };
                    FrontendExpr::Let {
                        name: bytes_var.clone(),
                        value: Box::new(to_bytes),
                        body: Box::new(FrontendExpr::MakeCon {
                            tag: hs_text_tag,
                            ctor_name: "Data.Text.Internal.Text".to_owned(),
                            fields: vec![
                                FrontendExpr::Var(bytes_var),
                                FrontendExpr::IntLit(0),
                                len_expr,
                            ],
                        }),
                        purity: None,
                    }
                }
                HsBoundaryTy::List(elem) => {
                    let fn_name = self.ensure_list_emet_to_hs(elem);
                    FrontendExpr::App {
                        func: fn_name,
                        args: vec![expr],
                        is_tail: false,
                    }
                }
                HsBoundaryTy::Maybe(inner) => {
                    let hs_nothing = self.hs_tag_for("Prelude.Nothing");
                    let hs_just = self.hs_tag_for("Prelude.Just");
                    let inner_body = self.conv_field_emet_to_hs(inner, "_v", "_hs_just");
                    FrontendExpr::Case {
                        scrutinee: Box::new(expr),
                        alts: vec![
                            FrontendAlt {
                                tag: 0,
                                ctor_name: "Nothing".to_owned(),
                                bindings: Vec::new(),
                                body: FrontendExpr::MakeCon {
                                    tag: hs_nothing,
                                    ctor_name: "Prelude.Nothing".to_owned(),
                                    fields: Vec::new(),
                                },
                            },
                            FrontendAlt {
                                tag: 1,
                                ctor_name: "Just".to_owned(),
                                bindings: vec!["_v".to_owned()],
                                body: FrontendExpr::MakeCon {
                                    tag: hs_just,
                                    ctor_name: "Prelude.Just".to_owned(),
                                    fields: vec![inner_body],
                                },
                            },
                        ],
                        default: None,
                    }
                }
                HsBoundaryTy::Either(l, r) => {
                    let (hs_left_name, hs_right_name) =
                        if self.ctor_tags.contains_key("Prelude.Left") {
                            ("Prelude.Left", "Prelude.Right")
                        } else {
                            ("Data.Either.Left", "Data.Either.Right")
                        };
                    let hs_left = self.hs_tag_for(hs_left_name);
                    let hs_right = self.hs_tag_for(hs_right_name);
                    let l_body = self.conv_field_emet_to_hs(l, "_v", "_hs_left");
                    let r_body = self.conv_field_emet_to_hs(r, "_v", "_hs_right");
                    FrontendExpr::Case {
                        scrutinee: Box::new(expr),
                        alts: vec![
                            FrontendAlt {
                                tag: 0,
                                ctor_name: "Left".to_owned(),
                                bindings: vec!["_v".to_owned()],
                                body: FrontendExpr::MakeCon {
                                    tag: hs_left,
                                    ctor_name: hs_left_name.to_owned(),
                                    fields: vec![l_body],
                                },
                            },
                            FrontendAlt {
                                tag: 1,
                                ctor_name: "Right".to_owned(),
                                bindings: vec!["_v".to_owned()],
                                body: FrontendExpr::MakeCon {
                                    tag: hs_right,
                                    ctor_name: hs_right_name.to_owned(),
                                    fields: vec![r_body],
                                },
                            },
                        ],
                        default: None,
                    }
                }
                HsBoundaryTy::Tuple(elems) => {
                    let n = elems.len();
                    let hs_name = format!("_Tuple{n}");
                    let hs_tag = self.hs_tag_for(&hs_name);
                    let emet_name = format!("__Tuple{n}");
                    let bindings: Vec<String> = (0..n).map(|i| format!("_f{i}")).collect();
                    let fields: Vec<FrontendExpr> = bindings
                        .iter()
                        .zip(elems)
                        .enumerate()
                        .map(|(i, (b, ety))| {
                            self.conv_field_emet_to_hs(ety, b, format!("_hs_tf_{i}"))
                        })
                        .collect();
                    FrontendExpr::Case {
                        scrutinee: Box::new(expr),
                        alts: vec![FrontendAlt {
                            tag: 0,
                            ctor_name: emet_name,
                            bindings,
                            body: FrontendExpr::MakeCon {
                                tag: hs_tag,
                                ctor_name: hs_name,
                                fields,
                            },
                        }],
                        default: None,
                    }
                }
                HsBoundaryTy::Fun(param, ret) => {
                    let fn_name = self.ensure_fn_emet_to_hs(param, ret);
                    FrontendExpr::Closure {
                        func: fn_name,
                        captures: vec![expr],
                    }
                }
                HsBoundaryTy::Data {
                    qualified_name,
                    args,
                    ..
                } => match self.ensure_data_conv(ConvDir::EmetToHs, qualified_name, args) {
                    Some(fn_name) => FrontendExpr::App {
                        func: fn_name,
                        args: vec![expr],
                        is_tail: false,
                    },
                    None => expr,
                },
            }
        }

        /// Converts one constructor field, bound to `var`, from Haskell to Emet.
        fn conv_field_hs_to_emet(&mut self, ty: &HsBoundaryTy, var: &str) -> FrontendExpr {
            self.conv_hs_to_emet(ty, FrontendExpr::Var(var.to_owned()))
        }

        /// Converts one constructor field, bound to `var`, from Emet to a Haskell thunk.
        fn conv_field_emet_to_hs(
            &mut self,
            ty: &HsBoundaryTy,
            var: &str,
            thunk_name: impl Into<String>,
        ) -> FrontendExpr {
            let conv = self.conv_emet_to_hs(ty, FrontendExpr::Var(var.to_owned()));
            wrap_thunk_boundary(thunk_name, CycleMode::Blackhole, conv)
        }

        /// The function that converts the data type `qualified_name` at `args`, or `None` when
        /// the type is opaque. The name is registered before the body is made, so that a
        /// recursive field calls the function itself (ADR 0141).
        fn ensure_data_conv(
            &mut self,
            dir: ConvDir,
            qualified_name: &str,
            args: &[HsBoundaryTy],
        ) -> Option<String> {
            let data = *self.transparent.get(qualified_name)?;
            let key = (dir, qualified_name.to_owned(), args.to_vec());
            if let Some(existing) = self.data_conv_cache.get(&key) {
                return Some(existing.clone());
            }
            let label = match dir {
                ConvDir::HsToEmet => "hs_to_emet",
                ConvDir::EmetToHs => "emet_to_hs",
            };
            let fn_name = format!("{}__data_{label}_{}", self.prefix, self.seq);
            self.seq += 1;
            self.data_conv_cache.insert(key, fn_name.clone());

            let alts = data
                .constructors
                .iter()
                .map(|c| {
                    let bindings: Vec<String> = (0..c.arity).map(|i| format!("_f{i}")).collect();
                    let fields: Vec<FrontendExpr> = bindings
                        .iter()
                        .zip(&c.field_tys)
                        .enumerate()
                        .map(|(i, (b, ty))| {
                            let ty = ty.instantiate(args);
                            match dir {
                                ConvDir::HsToEmet => self.conv_field_hs_to_emet(&ty, b),
                                ConvDir::EmetToHs => {
                                    self.conv_field_emet_to_hs(&ty, b, format!("_hs_df_{i}"))
                                }
                            }
                        })
                        .collect();
                    let hs = (c.hs_tag, c.hs_ctor_name.clone());
                    let emet = (c.emet_tag, c.name.clone());
                    let (from, to) = match dir {
                        ConvDir::HsToEmet => (hs, emet),
                        ConvDir::EmetToHs => (emet, hs),
                    };
                    FrontendAlt {
                        tag: from.0,
                        ctor_name: from.1,
                        bindings,
                        body: FrontendExpr::MakeCon {
                            tag: to.0,
                            ctor_name: to.1,
                            fields,
                        },
                    }
                })
                .collect();
            self.extra_funcs.push(FrontendFunc {
                name: fn_name.clone(),
                is_pub: false,
                params: vec!["x".to_owned()],
                param_types: vec![FrontendValType::Unknown],
                ret_type: FrontendValType::Unknown,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: InlineHint::None,
                body: FrontendExpr::Case {
                    scrutinee: Box::new(FrontendExpr::Var("x".to_owned())),
                    alts,
                    default: None,
                },
            });
            Some(fn_name)
        }

        fn ensure_list_hs_to_emet(&mut self, elem: &HsBoundaryTy) -> String {
            self.ensure_emet_list_ctors();
            let key = format!("{elem:?}");
            if let Some(existing) = self.list_hs_to_emet_cache.get(&key) {
                return existing.clone();
            }
            let fn_name = format!("{}__list_hs_to_emet_{}", self.prefix, self.seq);
            self.seq += 1;
            self.list_hs_to_emet_cache.insert(key, fn_name.clone());

            let head_conv = self.conv_field_hs_to_emet(elem, "h");
            let tail_conv = FrontendExpr::App {
                func: fn_name.clone(),
                args: vec![FrontendExpr::Var("t".to_owned())],
                is_tail: false,
            };
            let body = FrontendExpr::Case {
                scrutinee: Box::new(force_thunk_boundary(FrontendExpr::Var("xs".to_owned()))),
                alts: vec![
                    FrontendAlt {
                        tag: HS_TAG_NIL,
                        ctor_name: HS_NIL.to_owned(),
                        bindings: Vec::new(),
                        body: FrontendExpr::MakeCon {
                            tag: EMET_TAG_NIL,
                            ctor_name: "Nil".to_owned(),
                            fields: Vec::new(),
                        },
                    },
                    FrontendAlt {
                        tag: HS_TAG_CONS,
                        ctor_name: HS_CONS.to_owned(),
                        bindings: vec!["h".to_owned(), "t".to_owned()],
                        body: FrontendExpr::Let {
                            name: "_eh".to_owned(),
                            value: Box::new(head_conv),
                            body: Box::new(FrontendExpr::Let {
                                name: "_et".to_owned(),
                                value: Box::new(tail_conv),
                                body: Box::new(FrontendExpr::MakeCon {
                                    tag: EMET_TAG_CONS,
                                    ctor_name: "Cons".to_owned(),
                                    fields: vec![
                                        FrontendExpr::Var("_eh".to_owned()),
                                        FrontendExpr::Var("_et".to_owned()),
                                    ],
                                }),
                                purity: None,
                            }),
                            purity: None,
                        },
                    },
                ],
                default: None,
            };
            self.extra_funcs.push(FrontendFunc {
                name: fn_name.clone(),
                is_pub: false,
                params: vec!["xs".to_owned()],
                param_types: vec![FrontendValType::Unknown],
                ret_type: FrontendValType::HeapPtr,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: InlineHint::None,
                body,
            });
            fn_name
        }

        fn ensure_list_emet_to_hs(&mut self, elem: &HsBoundaryTy) -> String {
            self.ensure_emet_list_ctors();
            let key = format!("{elem:?}");
            if let Some(existing) = self.list_emet_to_hs_cache.get(&key) {
                return existing.clone();
            }
            let fn_name = format!("{}__list_emet_to_hs_{}", self.prefix, self.seq);
            self.seq += 1;
            self.list_emet_to_hs_cache.insert(key, fn_name.clone());

            let head_conv = self.conv_field_emet_to_hs(elem, "h", "_hh");
            let tail_conv = FrontendExpr::App {
                func: fn_name.clone(),
                args: vec![FrontendExpr::Var("t".to_owned())],
                is_tail: false,
            };
            let body = FrontendExpr::Case {
                scrutinee: Box::new(FrontendExpr::Var("xs".to_owned())),
                alts: vec![
                    FrontendAlt {
                        tag: EMET_TAG_NIL,
                        ctor_name: "Nil".to_owned(),
                        bindings: Vec::new(),
                        body: FrontendExpr::MakeCon {
                            tag: HS_TAG_NIL,
                            ctor_name: HS_NIL.to_owned(),
                            fields: Vec::new(),
                        },
                    },
                    FrontendAlt {
                        tag: EMET_TAG_CONS,
                        ctor_name: "Cons".to_owned(),
                        bindings: vec!["h".to_owned(), "t".to_owned()],
                        body: FrontendExpr::MakeCon {
                            tag: HS_TAG_CONS,
                            ctor_name: HS_CONS.to_owned(),
                            fields: vec![
                                head_conv,
                                wrap_thunk_boundary("_ht", CycleMode::Blackhole, tail_conv),
                            ],
                        },
                    },
                ],
                default: None,
            };
            self.extra_funcs.push(FrontendFunc {
                name: fn_name.clone(),
                is_pub: false,
                params: vec!["xs".to_owned()],
                param_types: vec![FrontendValType::HeapPtr],
                ret_type: FrontendValType::HeapPtr,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: InlineHint::None,
                body,
            });
            fn_name
        }

        fn ensure_fn_hs_to_emet(&mut self, param: &HsBoundaryTy, ret: &HsBoundaryTy) -> String {
            let fn_name = format!("{}__fn_hs_to_emet_{}", self.prefix, self.seq);
            self.seq += 1;
            let hs_arg = wrap_thunk_boundary(
                "_hs_fn_arg",
                CycleMode::Blackhole,
                self.conv_emet_to_hs(param, FrontendExpr::Var("emet_arg".to_owned())),
            );
            let call = force_thunk_boundary(FrontendExpr::CallClosure {
                closure: Box::new(force_thunk_boundary(FrontendExpr::Var(
                    "captured_hs_fn".to_owned(),
                ))),
                args: vec![hs_arg],
                is_tail: false,
            });
            let body = self.conv_hs_to_emet(ret, call);
            self.extra_funcs.push(FrontendFunc {
                name: fn_name.clone(),
                is_pub: false,
                params: vec!["captured_hs_fn".to_owned(), "emet_arg".to_owned()],
                param_types: vec![FrontendValType::Unknown, FrontendValType::Unknown],
                ret_type: FrontendValType::Unknown,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: InlineHint::None,
                body,
            });
            fn_name
        }

        fn ensure_fn_emet_to_hs(&mut self, param: &HsBoundaryTy, ret: &HsBoundaryTy) -> String {
            let fn_name = format!("{}__fn_emet_to_hs_{}", self.prefix, self.seq);
            self.seq += 1;
            let emet_arg = self.conv_hs_to_emet(param, FrontendExpr::Var("hs_arg".to_owned()));
            let call = FrontendExpr::CallClosure {
                closure: Box::new(force_thunk_boundary(FrontendExpr::Var(
                    "captured_emet_fn".to_owned(),
                ))),
                args: vec![emet_arg],
                is_tail: false,
            };
            let body = self.conv_emet_to_hs(ret, call);
            self.extra_funcs.push(FrontendFunc {
                name: fn_name.clone(),
                is_pub: false,
                params: vec!["captured_emet_fn".to_owned(), "hs_arg".to_owned()],
                param_types: vec![FrontendValType::Unknown, FrontendValType::Unknown],
                ret_type: FrontendValType::Unknown,
                constraints: Vec::new(),
                erased_params: BTreeSet::new(),
                unique_params: BTreeSet::new(),
                assumes: Vec::new(),
                inline_hint: InlineHint::None,
                body,
            });
            fn_name
        }

        fn finish(self, core: &mut MfeCore) {
            for ctor in self.extra_ctors {
                if !core.ctors.iter().any(|c| c.name == ctor.name) {
                    core.ctors.push(ctor);
                }
            }
            for builtin in self.extra_builtins {
                if !core.builtins.iter().any(|b| b.name == builtin.name) {
                    core.builtins.push(builtin);
                }
            }
            core.funcs.extend(self.extra_funcs);
        }
    }

    #[cfg(test)]
    pub(super) fn hs_ty_to_boundary_for_test(
        ty: &hty::Ty,
        data_map: &BTreeMap<String, String>,
    ) -> HsBoundaryTy {
        hs_ty_to_boundary(ty, data_map, poly_var)
    }

    #[cfg(test)]
    pub(super) fn emit_boundary_pair_for_test(
        ty: &HsBoundaryTy,
    ) -> (FrontendExpr, FrontendExpr, Vec<String>) {
        let data_types = Vec::new();
        let ctor_tags = BTreeMap::new();
        let mut bridge_gen = BridgeGen::new("__test__", &data_types, &ctor_tags);
        let hs_to_emet = bridge_gen.conv_hs_to_emet(ty, FrontendExpr::Var("x".to_owned()));
        let emet_to_hs = bridge_gen.conv_emet_to_hs(ty, FrontendExpr::Var("y".to_owned()));
        let builtins = bridge_gen
            .extra_builtins
            .into_iter()
            .map(|b| b.name)
            .collect();
        (hs_to_emet, emet_to_hs, builtins)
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

/// Merges compiled Haskell `FrontendCoreModule`s and boundary wrappers into Emet's `FrontendCoreModule`.
pub fn merge_haskell_into_frontend(
    emet_frontend: &mut FrontendCoreModule,
    bundle: &CompiledHaskellBundle,
) -> Result<(), DiagnosticBag> {
    if bundle.is_empty() {
        return Ok(());
    }
    let mut existing_ctors: BTreeSet<String> =
        emet_frontend.ctors.iter().map(|c| c.name.clone()).collect();
    let mut existing_builtins: BTreeSet<String> = emet_frontend
        .builtins
        .iter()
        .map(|b| b.name.clone())
        .collect();
    let mut existing_funcs: BTreeSet<String> =
        emet_frontend.funcs.iter().map(|f| f.name.clone()).collect();

    for dep in bundle.all_deps() {
        for ctor in &dep.core.ctors {
            if existing_ctors.insert(ctor.name.clone()) {
                emet_frontend.ctors.push(ctor.clone());
            }
        }
        for builtin in &dep.core.builtins {
            if existing_builtins.insert(builtin.name.clone()) {
                emet_frontend.builtins.push(builtin.clone());
            }
        }
        for he in &dep.core.host_effects {
            if !emet_frontend
                .host_effects
                .iter()
                .any(|e| e.eff == he.eff && e.op == he.op)
            {
                emet_frontend.host_effects.push(he.clone());
            }
        }
        for func in &dep.core.funcs {
            if existing_funcs.insert(func.name.clone()) {
                emet_frontend.funcs.push(func.clone());
            }
        }
        if dep.core.schema_version > emet_frontend.schema_version {
            emet_frontend.schema_version = dep.core.schema_version;
        }
    }

    emet_frontend.validate()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::Spanned;

    fn sp(ty: TypeExpr) -> Spanned<TypeExpr> {
        Spanned::new(ty, ByteRange::new(0, 0))
    }

    #[test]
    fn type_expr_maps_strict_bytestring_and_text_only() {
        assert_eq!(
            type_expr_to_boundary_ty(&TypeExpr::Con("ByteString".to_owned())),
            Some(HsBoundaryTy::ByteString)
        );
        assert_eq!(
            type_expr_to_boundary_ty(&TypeExpr::Con("Data.ByteString.ByteString".to_owned())),
            Some(HsBoundaryTy::ByteString)
        );
        assert_eq!(
            type_expr_to_boundary_ty(&TypeExpr::QualifiedCon(vec![
                "Data".to_owned(),
                "ByteString".to_owned(),
                "Internal".to_owned(),
                "ByteString".to_owned(),
            ])),
            Some(HsBoundaryTy::ByteString)
        );
        assert_eq!(
            type_expr_to_boundary_ty(&TypeExpr::Con("Text".to_owned())),
            Some(HsBoundaryTy::Text)
        );
        assert_eq!(
            type_expr_to_boundary_ty(&TypeExpr::Con("Data.Text.Text".to_owned())),
            Some(HsBoundaryTy::Text)
        );
        assert_eq!(
            type_expr_to_boundary_ty(&TypeExpr::QualifiedCon(vec![
                "Data".to_owned(),
                "Text".to_owned(),
                "Internal".to_owned(),
                "Text".to_owned(),
            ])),
            Some(HsBoundaryTy::Text)
        );
        // Lazy variants must remain generic Data, not strict ByteString/Text.
        assert_eq!(
            type_expr_to_boundary_ty(&TypeExpr::Con("Data.ByteString.Lazy.ByteString".to_owned())),
            Some(HsBoundaryTy::Data {
                name: "Data.ByteString.Lazy.ByteString".to_owned(),
                qualified_name: "Data.ByteString.Lazy.ByteString".to_owned(),
                args: Vec::new(),
            })
        );
        assert_eq!(
            type_expr_to_boundary_ty(&TypeExpr::Con("Data.Text.Lazy.Text".to_owned())),
            Some(HsBoundaryTy::Data {
                name: "Data.Text.Lazy.Text".to_owned(),
                qualified_name: "Data.Text.Lazy.Text".to_owned(),
                args: Vec::new(),
            })
        );
        // Nested in List / Maybe.
        let list_text = TypeExpr::App(
            Box::new(sp(TypeExpr::Con("List".to_owned()))),
            Box::new(sp(TypeExpr::Con("Text".to_owned()))),
        );
        assert_eq!(
            type_expr_to_boundary_ty(&list_text),
            Some(HsBoundaryTy::List(Box::new(HsBoundaryTy::Text)))
        );
    }

    #[cfg(feature = "haskell-import")]
    #[test]
    fn hs_ty_maps_strict_bytestring_and_text_only() {
        use mimoid_hs::types as hty;

        let data_map = BTreeMap::new();
        for name in [
            "ByteString",
            "Data.ByteString.ByteString",
            "Data.ByteString.Internal.ByteString",
        ] {
            assert_eq!(
                imp::hs_ty_to_boundary_for_test(&hty::Ty::Con(name.to_owned()), &data_map),
                HsBoundaryTy::ByteString
            );
        }
        for name in ["Text", "Data.Text.Text", "Data.Text.Internal.Text"] {
            assert_eq!(
                imp::hs_ty_to_boundary_for_test(&hty::Ty::Con(name.to_owned()), &data_map),
                HsBoundaryTy::Text
            );
        }
        assert_eq!(
            imp::hs_ty_to_boundary_for_test(
                &hty::Ty::Con("Data.ByteString.Lazy.ByteString".to_owned()),
                &data_map
            ),
            HsBoundaryTy::Poly
        );
        assert_eq!(
            imp::hs_ty_to_boundary_for_test(
                &hty::Ty::Con("Data.Text.Lazy.Text".to_owned()),
                &data_map
            ),
            HsBoundaryTy::Poly
        );
    }

    #[cfg(feature = "haskell-import")]
    #[test]
    fn bridge_gen_emits_bytestring_and_text_wrappers() {
        use mimoid::frontend_ir::FrontendExpr;

        let (bs_hs_to_emet, bs_emet_to_hs, bs_builtins) =
            imp::emit_boundary_pair_for_test(&HsBoundaryTy::ByteString);
        assert!(matches!(
            bs_hs_to_emet,
            FrontendExpr::BuiltinCall { ref name, .. } if name == "ByteString.fromBytes"
        ));
        assert!(matches!(
            bs_emet_to_hs,
            FrontendExpr::BuiltinCall { ref name, .. } if name == "ByteString.toBytes"
        ));
        assert!(bs_builtins.contains(&"ByteString.fromBytes".to_owned()));
        assert!(bs_builtins.contains(&"ByteString.toBytes".to_owned()));

        let (txt_hs_to_emet, txt_emet_to_hs, txt_builtins) =
            imp::emit_boundary_pair_for_test(&HsBoundaryTy::Text);
        assert!(matches!(txt_hs_to_emet, FrontendExpr::Case { .. }));
        assert!(matches!(txt_emet_to_hs, FrontendExpr::Let { .. }));
        for expected in [
            "ByteString.fromBytes",
            "ByteString.slice",
            "Text.Encoding.decodeUtf8Lenient",
            "Text.Encoding.encodeUtf8",
            "ByteString.toBytes",
        ] {
            assert!(
                txt_builtins.contains(&expected.to_owned()),
                "missing builtin {expected}"
            );
        }
    }

    #[cfg(feature = "haskell-import")]
    #[test]
    fn hs_scheme_boundary_eligibility_filters_unboxed_and_effectful_types() {
        use mimoid_hs::types as hty;

        let mut data_map = BTreeMap::new();
        data_map.insert("Pos".to_owned(), "Peg.Runtime.Position.Pos".to_owned());

        let pure_scheme = hty::Scheme::mono(hty::fun(
            hty::tcon("Peg.Runtime.Position.Pos"),
            hty::tcon("Prelude.Int"),
        ));
        assert_eq!(
            imp::hs_scheme_boundary_ineligible_reason(&pure_scheme, &data_map),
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
            let reason = imp::hs_scheme_boundary_ineligible_reason(&scheme, &data_map);
            assert!(
                reason.is_some(),
                "expected ineligible reason for {:?}",
                scheme.ty
            );
        }
    }
}
