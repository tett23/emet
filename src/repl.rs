//! Interactive and piped Read-Eval-Print Loop (`emet repl`, ADR 0006, ADR 0022).
//!
//! Enforces deterministic step/depth limits, pure-effect default sandboxing
//! (`E04001` on unauthorized effects, `--allow-effect` opt-in), `--import-root`
//! module resolution, multi-line top-level declarations, pure Tab completion
//! (`complete_repl_input`), meta-commands (`:type`, `:help`, `:reset`, `:quit`),
//! terminal prompts (`emet> ` / `....> ` on stderr, `=> ` values on stdout),
//! piped single-line output, and graceful error recovery without terminating
//! the session.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use crate::diagnostic::{
    ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, OutputFormat, SourceMap, Span,
    format_diagnostics,
};
use crate::eval::{
    EvalConfig, HostEffectHandler, ImportedEvalModule, Value, eval_repl_expr_with_imports,
};
use crate::manifest::{EmetManifest, find_manifest_root};
use crate::profiler::{EvalProfile, ProfileMode, parse_profile_flag, write_profile_stderr};
use crate::runtime::RuntimeHostHandler;
use crate::stdlib::{all_exported_signatures, all_module_names, is_std_module, module_exports};
use crate::syntax::{Decl, ImportTarget, Module, VisibilitySpec, parse_module};
use crate::typesys::{ReplImportedModule, check_repl_decls, check_repl_expr};

pub const REPL_HELP: &str = "\
Start an interactive Emet evaluation session

Usage:
  emet repl [OPTIONS]

Options:
      --import-root <DIR>       Root directory for module imports
      --allow-effect <EFFECT>   Allow a host or test effect in this session (repeatable)
      --profile                 Print accumulated evaluation profile table to stderr on exit
      --profile-json            Print accumulated evaluation profile as single-line JSON to stderr on exit
  -h, --help                    Print help information
";

const REPL_INTERACTIVE_HELP: &str = "\
REPL meta-commands:
  :type <expr>    Show the inferred type of an expression
  :help           Show this help message
  :reset          Clear all session declarations and imports
  :quit           Exit the REPL session
";

const KEYWORDS: &[&str] = &[
    "assume",
    "case",
    "class",
    "data",
    "default",
    "deriving",
    "effect",
    "handle",
    "import",
    "in",
    "instance",
    "lazy",
    "of",
    "otherwise",
    "perform",
    "pub",
    "resume",
    "type",
    "where",
    "with",
];

const BUILTIN_SYMBOLS: &[&str] = &[
    "Bool", "Bytes", "Char", "Double", "Either", "False", "Float", "Int", "Just", "Left", "List",
    "Map", "Maybe", "Nat", "Nothing", "Ordering", "Rat", "Right", "Set", "String", "Symbol",
    "True", "Unit",
];

const META_COMMANDS: &[&str] = &[":help", ":quit", ":reset", ":type"];

/// Outcome of evaluating a complete REPL input block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplLineOutcome {
    Empty,
    Incomplete,
    Defined,
    Value(String),
    Info(String),
    Reset,
    Exit(i64),
    Quit,
    Error(DiagnosticBag),
}

/// Stateful REPL session maintaining accepted declarations, imports, and limits.
#[derive(Debug, Clone)]
pub struct ReplSession {
    pub decls_source: String,
    pub eval_config: EvalConfig,
    pub import_root: Option<PathBuf>,
    pub allowed_effects: BTreeSet<String>,
    profile: Option<EvalProfile>,
}

impl Default for ReplSession {
    fn default() -> Self {
        Self::new(None)
    }
}

impl ReplSession {
    /// Creates a new pure-effect REPL session with default deterministic limits.
    #[must_use]
    pub fn new(import_root: Option<PathBuf>) -> Self {
        Self {
            decls_source: String::new(),
            eval_config: EvalConfig::default(),
            import_root,
            allowed_effects: BTreeSet::new(),
            profile: None,
        }
    }

    /// Enables or disables cumulative evaluation profiling for this REPL session (`ADR 0039`).
    pub fn set_profiling(&mut self, enabled: bool) {
        self.eval_config.enable_profiling = enabled;
        if enabled {
            if self.profile.is_none() {
                self.profile = Some(EvalProfile::default());
            }
        } else {
            self.profile = None;
        }
    }

    /// Returns the accumulated [`EvalProfile`] for this REPL session when profiling is enabled.
    #[must_use]
    pub fn profile_report(&self) -> Option<&EvalProfile> {
        self.profile.as_ref()
    }

    /// Resets accumulated [`EvalProfile`] counters while preserving the enabled state.
    pub fn reset_profile(&mut self) {
        if self.eval_config.enable_profiling {
            self.profile = Some(EvalProfile::default());
        } else {
            self.profile = None;
        }
    }

    /// Configures the allowed effect names for this REPL session.
    #[must_use]
    pub fn with_allowed_effects<I, S>(mut self, effects: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_effects = effects.into_iter().map(Into::into).collect();
        self
    }

    /// Adds an allowed effect name to this REPL session.
    pub fn allow_effect(&mut self, effect: impl Into<String>) {
        self.allowed_effects.insert(effect.into());
    }

    /// Clears all accumulated declarations and imports while retaining configuration.
    pub fn reset(&mut self) {
        self.decls_source.clear();
    }

    /// Evaluates one input block (meta-command, declaration, or expression).
    pub fn eval_input(&mut self, input: &str) -> ReplLineOutcome {
        let mut sink = io::sink();
        self.eval_input_with_writer(input, &mut sink)
    }

    /// Evaluates one input block, routing allowed `Console.print` output to `console_out`.
    pub fn eval_input_with_writer(
        &mut self,
        input: &str,
        console_out: &mut dyn Write,
    ) -> ReplLineOutcome {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return ReplLineOutcome::Empty;
        }

        if let Some(meta) = self.try_eval_meta_command(trimmed) {
            return meta;
        }

        if needs_continuation(trimmed) {
            return ReplLineOutcome::Incomplete;
        }

        if looks_like_declaration(trimmed) {
            let mut candidate = self.decls_source.clone();
            if !candidate.is_empty() && !candidate.ends_with('\n') {
                candidate.push('\n');
            }
            candidate.push_str(trimmed);
            candidate.push('\n');

            let mut bag = DiagnosticBag::new();
            if let Some(module) = parse_module("<repl>", &candidate, &mut bag) {
                let resolved = resolve_repl_imports(
                    &candidate,
                    &module,
                    self.import_root.as_deref(),
                    &mut bag,
                );
                if !bag.has_errors(false) {
                    let type_imports = resolved.as_type_inputs();
                    check_repl_decls("<repl>", &candidate, &module, &type_imports, &mut bag);
                }
            }
            if bag.has_errors(false) {
                return ReplLineOutcome::Error(bag);
            }
            self.decls_source = candidate;
            return ReplLineOutcome::Defined;
        }

        let Some((base_mod, resolved, combined_src, parsed_combined, wrapper_name)) =
            self.prepare_expr_check(trimmed)
        else {
            // Re-run parse to collect the exact syntax diagnostics.
            let mut err_bag = DiagnosticBag::new();
            let _ = parse_wrapped_expr(&self.decls_source, trimmed, &mut err_bag);
            return ReplLineOutcome::Error(err_bag);
        };

        let mut bag = DiagnosticBag::new();
        let type_imports = resolved.as_type_inputs();
        let allowed_vec: Vec<String> = self.allowed_effects.iter().cloned().collect();
        let _inferred_ty = check_repl_expr(
            "<repl>",
            &combined_src,
            &parsed_combined,
            &type_imports,
            &wrapper_name,
            &allowed_vec,
            &mut bag,
        );
        if bag.has_errors(false) {
            return ReplLineOutcome::Error(bag);
        }

        let eval_imports = resolved.as_eval_inputs();
        let host_storage = if self.allowed_effects.is_empty() {
            None
        } else {
            Some(ReplHostAdapter::new(&self.allowed_effects, console_out))
        };
        let host_ref = host_storage.as_ref().map(|h| h as &dyn HostEffectHandler);

        match eval_repl_expr_with_imports(
            &base_mod,
            &eval_imports,
            trimmed,
            &self.eval_config,
            host_ref,
        ) {
            Ok(res) => {
                if self.eval_config.enable_profiling
                    && let Some(ref ep) = res.stats.profile
                {
                    self.profile
                        .get_or_insert_with(EvalProfile::default)
                        .merge_from(ep);
                }
                if let Some(code) = res.exit_code {
                    ReplLineOutcome::Exit(code)
                } else {
                    ReplLineOutcome::Value(res.rendered)
                }
            }
            Err(err_bag) => ReplLineOutcome::Error(err_bag),
        }
    }

    fn try_eval_meta_command(&mut self, trimmed: &str) -> Option<ReplLineOutcome> {
        if trimmed == ":quit" || trimmed == ":q" {
            return Some(ReplLineOutcome::Quit);
        }
        if trimmed == ":help" || trimmed == ":h" {
            return Some(ReplLineOutcome::Info(REPL_INTERACTIVE_HELP.to_owned()));
        }
        if trimmed == ":reset" || trimmed == ":r" {
            self.reset();
            return Some(ReplLineOutcome::Reset);
        }
        if trimmed == ":type"
            || trimmed == ":t"
            || trimmed.starts_with(":type ")
            || trimmed.starts_with(":t ")
        {
            let expr = trimmed
                .strip_prefix(":type")
                .or_else(|| trimmed.strip_prefix(":t"))
                .unwrap_or("")
                .trim();
            if expr.is_empty() {
                let diag = Diagnostic::error(
                    DiagnosticCode::from_static("E01009"),
                    Span::new("<repl>", 1, 1, ByteRange::new(0, 0)),
                    "`:type` requires an expression",
                );
                return Some(ReplLineOutcome::Error(DiagnosticBag::new().with(diag)));
            }
            return Some(self.infer_expr_type_outcome(expr));
        }
        None
    }

    fn infer_expr_type_outcome(&self, expr: &str) -> ReplLineOutcome {
        let mut bag = DiagnosticBag::new();
        let Some((_, resolved, combined_src, parsed_combined, wrapper_name)) =
            self.prepare_expr_check_with_bag(expr, &mut bag)
        else {
            return ReplLineOutcome::Error(bag);
        };
        let type_imports = resolved.as_type_inputs();
        let allowed_vec: Vec<String> = self.allowed_effects.iter().cloned().collect();
        let ty_opt = check_repl_expr(
            "<repl>",
            &combined_src,
            &parsed_combined,
            &type_imports,
            &wrapper_name,
            &allowed_vec,
            &mut bag,
        );
        if bag.has_errors(false) {
            return ReplLineOutcome::Error(bag);
        }
        let ty_str = ty_opt.unwrap_or_else(|| "?".to_owned());
        ReplLineOutcome::Info(format!("{expr} :: {ty_str}"))
    }

    fn prepare_expr_check(
        &self,
        expr: &str,
    ) -> Option<(Module, ResolvedReplImports, String, Module, String)> {
        let mut bag = DiagnosticBag::new();
        self.prepare_expr_check_with_bag(expr, &mut bag)
    }

    fn prepare_expr_check_with_bag(
        &self,
        expr: &str,
        bag: &mut DiagnosticBag,
    ) -> Option<(Module, ResolvedReplImports, String, Module, String)> {
        let wrapper_name = "__emet_repl_expr__".to_owned();
        let (combined_src, parsed_combined) = parse_wrapped_expr(&self.decls_source, expr, bag)?;
        let mut base_bag = DiagnosticBag::new();
        let base_mod = if self.decls_source.trim().is_empty() {
            Module::default()
        } else {
            parse_module("<repl>", &self.decls_source, &mut base_bag).unwrap_or_default()
        };
        let resolved = resolve_repl_imports(
            &self.decls_source,
            &base_mod,
            self.import_root.as_deref(),
            bag,
        );
        if bag.has_errors(false) {
            return None;
        }
        Some((
            base_mod,
            resolved,
            combined_src,
            parsed_combined,
            wrapper_name,
        ))
    }
}

fn parse_wrapped_expr(
    decls_source: &str,
    expr: &str,
    bag: &mut DiagnosticBag,
) -> Option<(String, Module)> {
    let wrapper_name = "__emet_repl_expr__";
    let mut combined_src = decls_source.to_owned();
    if !combined_src.is_empty() && !combined_src.ends_with('\n') {
        combined_src.push('\n');
    }
    let decl_offset = combined_src.len();
    let expr_wrapper = format!("{wrapper_name} = (\n{expr}\n)\n");
    combined_src.push_str(&expr_wrapper);

    let mut try_bag = DiagnosticBag::new();
    if let Some(m) = parse_module("<repl>", &combined_src, &mut try_bag)
        && !try_bag.has_errors(false)
    {
        return Some((combined_src, m));
    }

    let fallback_src = format!(
        "{}{} = {}\n",
        &combined_src[..decl_offset],
        wrapper_name,
        indent_continuation(expr)
    );
    let mut fallback_bag = DiagnosticBag::new();
    let m = parse_module("<repl>", &fallback_src, &mut fallback_bag);
    if m.is_some() && !fallback_bag.has_errors(false) {
        return m.map(|mod_val| (fallback_src, mod_val));
    }
    bag.extend_bag(try_bag);
    None
}

/// Computes deterministic sorted Tab-completion candidates for `line_prefix` (ADR 0022).
#[must_use]
pub fn complete_repl_input(session: &ReplSession, line_prefix: &str) -> Vec<String> {
    let token_start = line_prefix
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':')))
        .map_or(0, |idx| idx + 1);
    let token = &line_prefix[token_start..];
    let at_line_start = line_prefix[..token_start].trim().is_empty();

    let mut candidates: BTreeSet<String> = BTreeSet::new();

    if at_line_start {
        for cmd in META_COMMANDS {
            candidates.insert((*cmd).to_owned());
        }
    }

    for kw in KEYWORDS {
        candidates.insert((*kw).to_owned());
    }
    for sym in BUILTIN_SYMBOLS {
        candidates.insert((*sym).to_owned());
    }

    for mod_name in all_module_names() {
        let colonized = mod_name.replace('.', "::");
        candidates.insert(format!("std::{colonized}"));
    }
    for exp in all_exported_signatures() {
        candidates.insert(exp.canonical.to_owned());
        if exp.prelude_unqualified {
            candidates.insert(exp.name.to_owned());
        }
    }

    if !session.decls_source.trim().is_empty() {
        let mut parse_bag = DiagnosticBag::new();
        if let Some(module) = parse_module("<repl>", &session.decls_source, &mut parse_bag) {
            collect_module_completion_symbols(&module, &mut candidates, false);

            let mut import_bag = DiagnosticBag::new();
            let resolved = resolve_repl_imports(
                &session.decls_source,
                &module,
                session.import_root.as_deref(),
                &mut import_bag,
            );
            for item in &resolved.modules {
                if item.aliases.is_empty() && !item.import_all && item.import_named.is_none() {
                    continue;
                }
                let mut pub_syms = Vec::new();
                for decl in &item.module.decls {
                    match &decl.node {
                        Decl::TypeSig { vis, name, .. } if *vis != VisibilitySpec::Private => {
                            pub_syms.push(name.clone());
                        }
                        Decl::Data {
                            vis, name, ctors, ..
                        } if *vis != VisibilitySpec::Private => {
                            candidates.insert(name.clone());
                            for c in ctors {
                                candidates.insert(c.node.name.clone());
                            }
                        }
                        Decl::TypeAlias { vis, name, .. }
                        | Decl::Class { vis, name, .. }
                        | Decl::Effect { vis, name, .. }
                            if *vis != VisibilitySpec::Private =>
                        {
                            candidates.insert(name.clone());
                        }
                        _ => {}
                    }
                }
                for alias in &item.aliases {
                    candidates.insert(alias.clone());
                    for sym in &pub_syms {
                        candidates.insert(format!("{alias}.{sym}"));
                    }
                }
                if item.import_all {
                    candidates.extend(pub_syms);
                } else if let Some(named) = &item.import_named {
                    for sym in named {
                        if pub_syms.contains(sym) {
                            candidates.insert(sym.clone());
                        }
                    }
                }
            }

            for decl in &module.decls {
                if let Decl::Import {
                    target: ImportTarget::ModulePath(segs),
                    empty: false,
                    ..
                } = &decl.node
                    && segs.first().is_some_and(|s| s == "std")
                    && segs.len() > 1
                {
                    let mod_name = segs[1..].join(".");
                    for exp in module_exports(&mod_name) {
                        candidates.insert(exp.name.to_owned());
                        candidates.insert(exp.canonical.to_owned());
                    }
                }
            }
        }
    }

    candidates
        .into_iter()
        .filter(|c| c.starts_with(token))
        .collect()
}

fn collect_module_completion_symbols(
    module: &Module,
    out: &mut BTreeSet<String>,
    public_only: bool,
) {
    for decl in &module.decls {
        match &decl.node {
            Decl::TypeSig { vis, name, .. } => {
                if !public_only || *vis != VisibilitySpec::Private {
                    out.insert(name.clone());
                }
            }
            Decl::FunEq(eq) if !public_only => {
                out.insert(eq.name.clone());
            }
            Decl::Data {
                vis, name, ctors, ..
            } => {
                if !public_only || *vis != VisibilitySpec::Private {
                    out.insert(name.clone());
                    for c in ctors {
                        out.insert(c.node.name.clone());
                        if let crate::syntax::CtorKind::Record(fields) = &c.node.kind {
                            for f in fields {
                                out.insert(f.node.name.clone());
                            }
                        }
                    }
                }
            }
            Decl::TypeAlias { vis, name, .. } => {
                if !public_only || *vis != VisibilitySpec::Private {
                    out.insert(name.clone());
                }
            }
            Decl::Class {
                vis, name, methods, ..
            } => {
                if !public_only || *vis != VisibilitySpec::Private {
                    out.insert(name.clone());
                    for m in methods {
                        out.insert(m.node.name.clone());
                    }
                }
            }
            Decl::Effect { vis, name, ops, .. }
                if !public_only || *vis != VisibilitySpec::Private =>
            {
                out.insert(name.clone());
                for op in ops {
                    out.insert(op.node.name.clone());
                    out.insert(format!("{name}.{}", op.node.name));
                }
            }
            _ => {}
        }
    }
}

struct ReplHostAdapter<'a> {
    allowed_effects: &'a BTreeSet<String>,
    runtime: RuntimeHostHandler,
    console_out: RefCell<&'a mut dyn Write>,
}

impl<'a> ReplHostAdapter<'a> {
    fn new(allowed_effects: &'a BTreeSet<String>, console_out: &'a mut dyn Write) -> Self {
        Self {
            allowed_effects,
            runtime: RuntimeHostHandler::new(),
            console_out: RefCell::new(console_out),
        }
    }
}

impl HostEffectHandler for ReplHostAdapter<'_> {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, Diagnostic> {
        if !self.allowed_effects.contains(effect) {
            return Err(Diagnostic::error(
                DiagnosticCode::from_static("E04001"),
                Span::new("<repl>", 1, 1, ByteRange::new(0, 0)),
                format!("unauthorized host effect `{effect}.{op}` in REPL session"),
            ));
        }
        if effect == "Console"
            && op == "print"
            && let [Value::String(msg)] = args
        {
            let mut out = self.console_out.borrow_mut();
            writeln!(out, "{msg}").map_err(|e| {
                Diagnostic::error(
                    DiagnosticCode::from_static("E04001"),
                    Span::new("<repl>", 1, 1, ByteRange::new(0, 0)),
                    format!("Console.print failed: {e}"),
                )
            })?;
            let _ = out.flush();
            return Ok(Value::Unit);
        }
        self.runtime.handle_host_effect(effect, op, args)
    }
}

// ============================================================================
// REPL Module Import Resolution (--import-root & emet.toml / CWD)
// ============================================================================

#[derive(Debug, Clone, Default)]
struct ResolvedReplImports {
    modules: Vec<LoadedReplModule>,
}

#[derive(Debug, Clone)]
struct LoadedReplModule {
    module_key: String,
    aliases: Vec<String>,
    file: String,
    source: String,
    module: Module,
    import_all: bool,
    import_named: Option<Vec<String>>,
}

impl ResolvedReplImports {
    fn as_type_inputs(&self) -> Vec<ReplImportedModule<'_>> {
        self.modules
            .iter()
            .map(|m| ReplImportedModule {
                module_key: &m.module_key,
                aliases: &m.aliases,
                file: &m.file,
                source: &m.source,
                module: &m.module,
                import_all: m.import_all,
                import_named: m.import_named.as_deref(),
            })
            .collect()
    }

    fn as_eval_inputs(&self) -> Vec<ImportedEvalModule> {
        self.modules
            .iter()
            .map(|m| ImportedEvalModule {
                module_key: m.module_key.clone(),
                aliases: m.aliases.clone(),
                module: m.module.clone(),
                import_all: m.import_all,
                import_named: m.import_named.clone(),
                export_unqualified: false,
                resolved_imports: Vec::new(),
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
enum ImportItemFilter {
    Module,
    All,
    Named(Vec<String>),
    Empty,
}

#[derive(Debug, Clone)]
struct ReplImportSpec {
    segs: Vec<String>,
    relative_path: Option<String>,
    filter: ImportItemFilter,
    span: ByteRange,
}

fn parse_import_spec_from_slice(slice: &str, segs: &[String], span: ByteRange) -> ReplImportSpec {
    let filter = if let Some(brace_pos) = slice.find("::{")
        && let Some(end_brace) = slice[brace_pos + 3..].find('}')
    {
        let items_str = &slice[brace_pos + 3..brace_pos + 3 + end_brace];
        let names = items_str
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        ImportItemFilter::Named(names)
    } else if slice.trim_end().ends_with("::*") {
        ImportItemFilter::All
    } else {
        ImportItemFilter::Module
    };
    ReplImportSpec {
        segs: segs.to_vec(),
        relative_path: None,
        filter,
        span,
    }
}

fn collect_import_specs(source: &str, module: &Module) -> Vec<ReplImportSpec> {
    let mut specs = Vec::new();
    for decl in &module.decls {
        if let Decl::Import { target, empty, .. } = &decl.node {
            let slice = source
                .get(decl.span.start..decl.span.end.min(source.len()))
                .unwrap_or("");
            match target {
                ImportTarget::ModulePath(segs) => {
                    let mut spec = parse_import_spec_from_slice(slice, segs, decl.span);
                    if *empty {
                        spec.filter = ImportItemFilter::Empty;
                    }
                    specs.push(spec);
                }
                ImportTarget::RelativePath(p) => {
                    specs.push(ReplImportSpec {
                        segs: Vec::new(),
                        relative_path: Some(p.clone()),
                        filter: if *empty {
                            ImportItemFilter::Empty
                        } else {
                            ImportItemFilter::All
                        },
                        span: decl.span,
                    });
                }
            }
        }
    }
    specs
}

fn resolve_repl_imports(
    source: &str,
    module: &Module,
    import_root: Option<&Path>,
    bag: &mut DiagnosticBag,
) -> ResolvedReplImports {
    let specs = collect_import_specs(source, module);
    let non_std: Vec<ReplImportSpec> = specs
        .into_iter()
        .filter(|s| s.relative_path.is_some() || s.segs.first().is_some_and(|f| f != "std"))
        .collect();
    if non_std.is_empty() {
        return ResolvedReplImports::default();
    }

    let effective_root = match import_root {
        Some(dir) => dir.to_path_buf(),
        None => {
            let Ok(cwd) = std::env::current_dir() else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E03003"),
                    Span::new("<repl>", 1, 1, ByteRange::new(0, 0)),
                    "cannot determine working directory for module import resolution",
                ));
                return ResolvedReplImports::default();
            };
            find_manifest_root(&cwd).unwrap_or(cwd)
        }
    };

    let manifest_info = if effective_root.join("emet.toml").is_file() {
        match EmetManifest::load_from_dir(&effective_root) {
            Ok(manifest) => {
                let src_dir = manifest
                    .resolve_entry_file(&effective_root)
                    .ok()
                    .and_then(|p| p.parent().map(Path::to_path_buf))
                    .unwrap_or_else(|| {
                        let candidate = effective_root.join("src");
                        if candidate.is_dir() {
                            candidate
                        } else {
                            effective_root.clone()
                        }
                    });
                Some((manifest, src_dir))
            }
            Err(err_bag) => {
                bag.extend_bag(err_bag);
                return ResolvedReplImports::default();
            }
        }
    } else {
        None
    };

    let mut loader = ReplModuleLoader {
        root_dir: effective_root,
        manifest_info,
        active_stack: Vec::new(),
        loaded_keys: BTreeSet::new(),
        non_empty_deps: BTreeSet::new(),
        ordered: Vec::new(),
    };

    let mut direct_non_empty = BTreeSet::new();
    for spec in &non_std {
        let Some(mod_key) = loader.load_recursive("<repl>", source, &[], spec, bag, true) else {
            continue;
        };
        if !matches!(spec.filter, ImportItemFilter::Empty) {
            direct_non_empty.insert(mod_key.clone());
        }
        if let Some(entry) = loader.ordered.iter_mut().find(|m| m.module_key == mod_key) {
            match &spec.filter {
                ImportItemFilter::Module | ImportItemFilter::Empty => {}
                ImportItemFilter::All => entry.import_all = true,
                ImportItemFilter::Named(names) => {
                    let list = entry.import_named.get_or_insert_with(Vec::new);
                    for n in names {
                        if !list.contains(n) {
                            list.push(n.clone());
                        }
                    }
                }
            }
        }
    }

    for entry in &mut loader.ordered {
        if !direct_non_empty.contains(&entry.module_key)
            && !loader.non_empty_deps.contains(&entry.module_key)
        {
            entry.aliases.clear();
            entry.import_all = false;
            entry.import_named = None;
        }
    }

    ResolvedReplImports {
        modules: loader.ordered,
    }
}

struct ReplModuleLoader {
    root_dir: PathBuf,
    manifest_info: Option<(EmetManifest, PathBuf)>,
    active_stack: Vec<String>,
    loaded_keys: BTreeSet<String>,
    non_empty_deps: BTreeSet<String>,
    ordered: Vec<LoadedReplModule>,
}

impl ReplModuleLoader {
    fn resolve_target_path(
        &self,
        caller_segs: &[String],
        req_segs: &[String],
        caller_file: &str,
        caller_src: &str,
        span: ByteRange,
        bag: &mut DiagnosticBag,
    ) -> Option<(String, Vec<String>, PathBuf)> {
        let Some((first, rest)) = req_segs.split_first() else {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E03003"),
                Span::from_source(caller_file, caller_src, span.start, span.end),
                "empty module import path",
            ));
            return None;
        };

        // Handle dependency packages declared in `emet.toml`.
        if let Some((manifest, _)) = &self.manifest_info
            && let Some(dep) = manifest.dependencies.get(first)
            && let Some(rel_path) = &dep.path
        {
            let dep_root = self.root_dir.join(rel_path);
            let dep_manifest = match EmetManifest::load_from_dir(&dep_root) {
                Ok(m) => m,
                Err(err_bag) => {
                    bag.extend_bag(err_bag);
                    return None;
                }
            };
            let dep_entry = match dep_manifest.resolve_entry_file(&dep_root) {
                Ok(p) => p,
                Err(err_bag) => {
                    bag.extend_bag(err_bag);
                    return None;
                }
            };
            let dep_src = dep_entry.parent().unwrap_or(&dep_root).to_path_buf();
            let file_path = if rest.is_empty() {
                dep_entry
            } else {
                self.find_on_disk(&dep_src, rest, caller_file, caller_src, span, bag)?
            };
            return Some((req_segs.join("::"), req_segs.to_vec(), file_path));
        }

        let norm_segs: Vec<String> = match first.as_str() {
            "package" => rest.to_vec(),
            "self" => {
                let mut out = caller_segs.to_vec();
                out.extend(rest.iter().cloned());
                out
            }
            "super" => {
                let mut out = caller_segs.to_vec();
                let mut idx = 0usize;
                while idx < req_segs.len() && req_segs[idx] == "super" {
                    if out.pop().is_none() {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E03003"),
                            Span::from_source(caller_file, caller_src, span.start, span.end),
                            format!("`{}` escapes above root module", req_segs.join("::")),
                        ));
                        return None;
                    }
                    idx += 1;
                }
                out.extend(req_segs[idx..].iter().cloned());
                out
            }
            _ => {
                if !caller_segs.is_empty() && caller_segs.len() > 1 {
                    let mut sub_segs = caller_segs[..caller_segs.len() - 1].to_vec();
                    sub_segs.extend(req_segs.iter().cloned());
                    if let Some(p) = self.probe_candidate_bases(&sub_segs) {
                        return Some((sub_segs.join("::"), sub_segs, p));
                    }
                }
                req_segs.to_vec()
            }
        };

        if norm_segs.is_empty() {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E03003"),
                Span::from_source(caller_file, caller_src, span.start, span.end),
                format!("unresolved module `{}`", req_segs.join("::")),
            ));
            return None;
        }

        let mut bases = Vec::new();
        if let Some((_, src_dir)) = &self.manifest_info {
            bases.push(src_dir.clone());
        }
        if !bases.contains(&self.root_dir) {
            bases.push(self.root_dir.clone());
        }
        let src_sub = self.root_dir.join("src");
        if src_sub.is_dir() && !bases.contains(&src_sub) {
            bases.push(src_sub);
        }

        for base in bases {
            if let Some(found) =
                self.find_on_disk(&base, &norm_segs, caller_file, caller_src, span, bag)
            {
                return Some((norm_segs.join("::"), norm_segs, found));
            }
            if bag.has_errors(false) {
                return None;
            }
        }

        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E03003"),
            Span::from_source(caller_file, caller_src, span.start, span.end),
            format!("unresolved module `{}`", req_segs.join("::")),
        ));
        None
    }

    fn probe_candidate_bases(&self, segs: &[String]) -> Option<PathBuf> {
        let mut bases = Vec::new();
        if let Some((_, src_dir)) = &self.manifest_info {
            bases.push(src_dir.clone());
        }
        bases.push(self.root_dir.clone());
        for base in bases {
            let mut dir = base;
            for seg in &segs[..segs.len() - 1] {
                dir.push(seg);
            }
            let leaf = &segs[segs.len() - 1];
            let direct = dir.join(format!("{leaf}.emet"));
            let mod_file = dir.join(leaf).join("mod.emet");
            if direct.is_file() {
                return Some(direct);
            }
            if mod_file.is_file() {
                return Some(mod_file);
            }
        }
        None
    }

    fn find_on_disk(
        &self,
        base: &Path,
        segs: &[String],
        caller_file: &str,
        caller_src: &str,
        span: ByteRange,
        bag: &mut DiagnosticBag,
    ) -> Option<PathBuf> {
        let mut dir = base.to_path_buf();
        for seg in &segs[..segs.len() - 1] {
            dir.push(seg);
        }
        let leaf = segs.last()?;
        let direct = dir.join(format!("{leaf}.emet"));
        let mod_file = dir.join(leaf).join("mod.emet");
        match (direct.is_file(), mod_file.is_file()) {
            (true, true) => {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E03003"),
                    Span::from_source(caller_file, caller_src, span.start, span.end),
                    format!(
                        "ambiguous module `{}`: both `{}` and `{}` exist",
                        segs.join("::"),
                        direct.display(),
                        mod_file.display()
                    ),
                ));
                None
            }
            (true, false) => Some(direct),
            (false, true) => Some(mod_file),
            (false, false) => None,
        }
    }

    fn resolve_relative_target(
        &self,
        caller_file: &str,
        caller_src: &str,
        rel_str: &str,
        span: ByteRange,
        bag: &mut DiagnosticBag,
    ) -> Option<(String, Vec<String>, PathBuf)> {
        let diag_span = Span::from_source(caller_file, caller_src, span.start, span.end);
        if rel_str.is_empty()
            || rel_str.contains('\0')
            || rel_str.contains('\\')
            || rel_str.starts_with('/')
            || crate::vfs::has_windows_drive_prefix(rel_str)
            || Path::new(rel_str).is_absolute()
        {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E03006"),
                diag_span,
                format!("relative import `{rel_str}` escapes import root"),
            ));
            return None;
        }

        let Ok(canon_root) = crate::vfs::canonicalize_normalized(&self.root_dir) else {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E03006"),
                diag_span,
                format!("unresolved relative import `{rel_str}`"),
            ));
            return None;
        };

        let caller_rel_dir = if caller_file == "<repl>" {
            PathBuf::new()
        } else {
            let caller_path = crate::vfs::canonicalize_normalized(Path::new(caller_file))
                .unwrap_or_else(|_| crate::vfs::normalize_fs_path(Path::new(caller_file)));
            caller_path
                .strip_prefix(&canon_root)
                .ok()
                .or_else(|| caller_path.strip_prefix(&self.root_dir).ok())
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .unwrap_or_default()
        };

        let mut segs: Vec<std::ffi::OsString> = caller_rel_dir
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(s) => Some(s.to_os_string()),
                _ => None,
            })
            .collect();
        for comp in Path::new(rel_str).components() {
            match comp {
                std::path::Component::Normal(s) => segs.push(s.to_os_string()),
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    if segs.pop().is_none() {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E03006"),
                            diag_span,
                            format!("relative import `{rel_str}` escapes import root"),
                        ));
                        return None;
                    }
                }
                std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E03006"),
                        diag_span,
                        format!("relative import `{rel_str}` escapes import root"),
                    ));
                    return None;
                }
            }
        }
        if segs.is_empty() {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E03006"),
                diag_span,
                format!("invalid relative import `{rel_str}`"),
            ));
            return None;
        }
        let mut rel_from_root = PathBuf::new();
        for s in &segs {
            rel_from_root.push(s);
        }

        let resolved = match crate::runtime::resolve_contained_path(&canon_root, &rel_from_root) {
            Ok(p) => p,
            Err(reason) => {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E03006"),
                    diag_span,
                    format!("unresolved relative import `{rel_str}`: {reason}"),
                ));
                return None;
            }
        };
        if !resolved.is_file() {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E03006"),
                diag_span,
                format!("unresolved relative import `{rel_str}`"),
            ));
            return None;
        }
        let rel_key = segs
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        Some((format!("rel:{rel_key}"), Vec::new(), resolved))
    }

    fn load_recursive(
        &mut self,
        caller_file: &str,
        caller_src: &str,
        caller_segs: &[String],
        spec: &ReplImportSpec,
        bag: &mut DiagnosticBag,
        from_root_level: bool,
    ) -> Option<String> {
        let (mod_key, norm_segs, file_path) = if let Some(rel_str) = &spec.relative_path {
            self.resolve_relative_target(caller_file, caller_src, rel_str, spec.span, bag)?
        } else {
            self.resolve_target_path(
                caller_segs,
                &spec.segs,
                caller_file,
                caller_src,
                spec.span,
                bag,
            )?
        };

        if let Some(pos) = self.active_stack.iter().position(|k| k == &mod_key) {
            let mut chain: Vec<String> = self.active_stack[pos..].to_vec();
            chain.push(mod_key.clone());
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E03001"),
                Span::from_source(caller_file, caller_src, spec.span.start, spec.span.end),
                format!("cyclic module import detected: {}", chain.join(" -> ")),
            ));
            return None;
        }

        let is_non_empty = !matches!(spec.filter, ImportItemFilter::Empty);
        if !from_root_level && is_non_empty {
            self.non_empty_deps.insert(mod_key.clone());
        }

        if self.loaded_keys.contains(&mod_key) {
            return Some(mod_key);
        }

        let file_label = file_path.display().to_string();
        let src = match fs::read_to_string(&file_path) {
            Ok(s) => s,
            Err(err) => {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E03003"),
                    Span::from_source(caller_file, caller_src, spec.span.start, spec.span.end),
                    format!("failed to read module `{mod_key}`: {err}"),
                ));
                return None;
            }
        };

        let parsed = parse_module(&file_label, &src, bag)?;

        self.active_stack.push(mod_key.clone());
        let sub_specs = collect_import_specs(&src, &parsed);
        for sub in &sub_specs {
            if sub.relative_path.is_none() && sub.segs.first().is_some_and(|f| f == "std") {
                if sub.segs.len() < 2 || !is_std_module(&sub.segs[1..]) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E03006"),
                        Span::from_source(&file_label, &src, sub.span.start, sub.span.end),
                        format!(
                            "unresolved standard library module `{}`",
                            sub.segs.join("::")
                        ),
                    ));
                }
                continue;
            }
            let _ = self.load_recursive(&file_label, &src, &norm_segs, sub, bag, false);
        }
        self.active_stack.pop();

        let mut aliases = Vec::new();
        if spec.relative_path.is_none() {
            aliases.push(mod_key.clone());
            if let Some(last) = norm_segs.last() {
                if !aliases.contains(last) {
                    aliases.push(last.clone());
                }
                let mut chars = last.chars();
                if let Some(first_ch) = chars.next() {
                    let cap = format!("{}{}", first_ch.to_ascii_uppercase(), chars.as_str());
                    if !aliases.contains(&cap) {
                        aliases.push(cap);
                    }
                }
            }
            let req_joined = spec.segs.join("::");
            if !aliases.contains(&req_joined) {
                aliases.push(req_joined);
            }
        }

        self.loaded_keys.insert(mod_key.clone());
        self.ordered.push(LoadedReplModule {
            module_key: mod_key.clone(),
            aliases,
            file: file_label,
            source: src,
            module: parsed,
            import_all: false,
            import_named: None,
        });
        Some(mod_key)
    }
}

// ============================================================================
// Multi-line Declaration & Continuation Helpers
// ============================================================================

fn indent_continuation(src: &str) -> String {
    src.lines()
        .enumerate()
        .map(|(i, line)| {
            if i == 0 {
                line.to_owned()
            } else {
                format!("  {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn looks_like_declaration(trimmed: &str) -> bool {
    let first_word = trimmed.split_whitespace().next().unwrap_or("");
    if matches!(
        first_word,
        "data" | "type" | "class" | "instance" | "effect" | "import" | "default" | "pub"
    ) {
        return true;
    }
    if let Some(first_line) = trimmed.lines().next()
        && !first_line.starts_with('(')
    {
        if first_line.contains("::") {
            return true;
        }
        let bytes = first_line.as_bytes();
        let mut i = 0usize;
        let mut depth = 0usize;
        let mut in_str = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
                in_str = !in_str;
            } else if !in_str {
                match b {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                    b'=' if depth == 0 => {
                        let prev = i.checked_sub(1).and_then(|p| bytes.get(p).copied());
                        let next = bytes.get(i + 1).copied();
                        if !matches!(prev, Some(b'=' | b'<' | b'>' | b'/'))
                            && !matches!(next, Some(b'=' | b'>'))
                        {
                            return first_word
                                .chars()
                                .next()
                                .is_some_and(|c| c.is_ascii_lowercase() || c == '_');
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
    }
    false
}

fn has_unmatched_signature(src: &str) -> bool {
    let mut bag = DiagnosticBag::new();
    if let Some(m) = parse_module("<repl>", src, &mut bag) {
        let mut sig_names = BTreeSet::new();
        let mut eq_names = BTreeSet::new();
        for decl in &m.decls {
            match &decl.node {
                Decl::TypeSig { name, .. } => {
                    sig_names.insert(name.as_str());
                }
                Decl::FunEq(eq) => {
                    eq_names.insert(eq.name.as_str());
                }
                _ => {}
            }
        }
        if sig_names.iter().any(|n| !eq_names.contains(n)) {
            return true;
        }
    }

    // Fallback scan when syntax is still partial across lines.
    let mut sigs = BTreeSet::new();
    let mut eqs = BTreeSet::new();
    for line in src.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("--") {
            continue;
        }
        let first = t.split_whitespace().next().unwrap_or("");
        let name = if first == "pub" || first == "lazy" {
            t.split_whitespace().nth(1).unwrap_or("")
        } else {
            first
        };
        if name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        {
            if let Some(rest) = t.split_once("::") {
                let lhs_words: Vec<&str> = rest.0.split_whitespace().collect();
                if matches!(lhs_words.as_slice(), [_] | ["pub", _] | ["lazy", _]) {
                    sigs.insert(name);
                }
            } else if has_top_level_eq(t) {
                eqs.insert(name);
            }
        }
    }
    sigs.iter().any(|s| !eqs.contains(s))
}

fn has_top_level_eq(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_str = !in_str;
        } else if !in_str {
            match b {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                b'=' if depth == 0 => {
                    let prev = i.checked_sub(1).and_then(|p| bytes.get(p).copied());
                    let next = bytes.get(i + 1).copied();
                    if !matches!(prev, Some(b'=' | b'<' | b'>' | b'/'))
                        && !matches!(next, Some(b'=' | b'>'))
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    false
}

fn needs_continuation(src: &str) -> bool {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut in_str = false;
    let mut in_char = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'\'' => in_char = true,
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }

    if in_str || in_char || paren > 0 || bracket > 0 || brace > 0 {
        return true;
    }

    let trimmed = src.trim_end();
    if matches!(
        trimmed
            .rsplit(|c: char| c.is_whitespace())
            .next()
            .unwrap_or(""),
        "+" | "-"
            | "*"
            | "/"
            | "%"
            | "**"
            | "++"
            | "=="
            | "/="
            | "<"
            | "<="
            | ">"
            | ">="
            | "&&"
            | "||"
            | "="
            | "->"
            | "=>"
            | "::"
            | ","
            | "?"
            | "|"
            | "where"
            | "of"
            | "with"
    ) {
        return true;
    }

    if has_unmatched_signature(trimmed) {
        return true;
    }

    let first_line = trimmed.lines().next().unwrap_or("").trim();
    let mut words = first_line.split_whitespace();
    let first_word = match words.next() {
        Some("pub") => words.next().unwrap_or(""),
        Some(w) => w,
        None => "",
    };
    match first_word {
        "data" => !trimmed.contains('=') && !trimmed.contains("where"),
        "type" => !trimmed.contains('='),
        "class" | "effect" | "instance" => !trimmed.contains('{'),
        _ => false,
    }
}

fn is_multiline_decl_block_open(buffer: &str) -> bool {
    let trimmed = buffer.trim();
    if trimmed.is_empty() {
        return false;
    }
    if needs_continuation(trimmed) {
        return true;
    }
    let first_line = trimmed.lines().next().unwrap_or("").trim();
    let mut words = first_line.split_whitespace();
    let first_word = match words.next() {
        Some("pub") => words.next().unwrap_or(""),
        Some(w) => w,
        None => "",
    };
    if first_word == "data" && !trimmed.contains('{') {
        return true;
    }
    // Signature-led function block (`f :: ...` + `f x = ...`) waits for blank line / EOF / non-matching line.
    if first_line.contains("::") {
        return true;
    }
    false
}

fn line_continues_decl_block(buffer: &str, line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return false;
    }
    if needs_continuation(buffer) {
        return true;
    }
    if line.starts_with(' ') || line.starts_with('\t') {
        return true;
    }
    if t.starts_with('|')
        || t.starts_with("where")
        || t.starts_with("deriving")
        || t.starts_with('}')
    {
        return true;
    }
    let buf_first = buffer.trim().lines().next().unwrap_or("").trim();
    if buf_first.contains("::") {
        let mut bw = buf_first.split_whitespace();
        let fn_name = match bw.next() {
            Some("pub") | Some("lazy") => bw.next().unwrap_or(""),
            Some(w) => w,
            None => "",
        };
        let line_first = t.split_whitespace().next().unwrap_or("");
        if !fn_name.is_empty() && line_first == fn_name && (has_top_level_eq(t) || t.contains('|'))
        {
            return true;
        }
    }
    false
}

// ============================================================================
// CLI Option Parsing & Interactive / Piped Execution Loops
// ============================================================================

struct ReplCliConfig {
    help: bool,
    import_root: Option<PathBuf>,
    allowed_effects: BTreeSet<String>,
    profile: bool,
    profile_json: bool,
}

fn parse_repl_cli_args(args: &[String], stderr: &mut dyn Write) -> Result<ReplCliConfig, i32> {
    let mut import_root: Option<PathBuf> = None;
    let mut allowed_effects = BTreeSet::new();
    let mut profile = false;
    let mut profile_json = false;
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        match arg {
            "-h" | "--help" => {
                return Ok(ReplCliConfig {
                    help: true,
                    import_root,
                    allowed_effects,
                    profile,
                    profile_json,
                });
            }
            "--import-root" => {
                let Some(val) = args.get(idx + 1) else {
                    let _ = writeln!(stderr, "error: `--import-root` requires a directory");
                    return Err(2);
                };
                let pb = PathBuf::from(val);
                if !pb.is_dir() {
                    let _ = writeln!(
                        stderr,
                        "error: import root `{}` is not a directory",
                        pb.display()
                    );
                    return Err(2);
                }
                import_root = Some(pb);
                idx += 2;
            }
            "--allow-effect" => {
                let Some(val) = args.get(idx + 1) else {
                    let _ = writeln!(stderr, "error: `--allow-effect` requires an effect name");
                    return Err(2);
                };
                if !is_valid_effect_name(val) {
                    let _ = writeln!(
                        stderr,
                        "error: invalid effect name `{val}` for `--allow-effect`"
                    );
                    return Err(2);
                }
                allowed_effects.insert(val.clone());
                idx += 2;
            }
            opt if parse_profile_flag(opt, &mut profile, &mut profile_json) => {
                idx += 1;
            }
            opt if opt.starts_with('-') => {
                let _ = writeln!(stderr, "error: unknown option `{opt}` for `repl`");
                return Err(2);
            }
            extra => {
                let _ = writeln!(stderr, "error: unexpected argument `{extra}` for `repl`");
                return Err(2);
            }
        }
    }
    Ok(ReplCliConfig {
        help: false,
        import_root,
        allowed_effects,
        profile,
        profile_json,
    })
}

fn is_valid_effect_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Entry point for `emet repl`.
pub fn run_repl_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let stdin = io::stdin();
    let is_tty = stdin.is_terminal() && io::stderr().is_terminal();
    if is_tty && let Ok(_guard) = crate::runtime::os::RawTermiosGuard::enter(0) {
        return run_repl_raw_with_io(args, stdin.lock(), stdout, stderr);
    }
    run_repl_with_io(args, stdin.lock(), stdout, stderr, is_tty)
}

/// Testable line-buffered REPL loop with explicit input stream and TTY flag.
pub fn run_repl_with_io<R: BufRead>(
    args: &[String],
    mut input: R,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    is_tty: bool,
) -> i32 {
    let cfg = match parse_repl_cli_args(args, stderr) {
        Ok(c) => c,
        Err(code) => return code,
    };
    if cfg.help {
        let _ = stdout.write_all(REPL_HELP.as_bytes());
        let _ = stdout.flush();
        return 0;
    }

    let profile_mode = ProfileMode::from_flags(cfg.profile, cfg.profile_json);
    let mut session = ReplSession::new(cfg.import_root).with_allowed_effects(cfg.allowed_effects);
    if profile_mode.is_enabled() {
        session.set_profiling(true);
    }
    let mut buffer = String::new();
    let mut line = String::new();
    let mut exit_code = 0i32;

    loop {
        if is_tty {
            write_prompt(&buffer, stderr);
        }

        line.clear();
        match input.read_line(&mut line) {
            Ok(0) => {
                if !buffer.trim().is_empty() {
                    let out = session.eval_input_with_writer(&buffer, stdout);
                    if let Some(code) = handle_repl_outcome(out, &buffer, stdout, stderr, is_tty) {
                        exit_code = code;
                    }
                }
                break;
            }
            Ok(_) => {
                if let Some(code) =
                    process_repl_line(&mut session, &mut buffer, &line, stdout, stderr, is_tty)
                {
                    exit_code = code;
                    break;
                }
            }
            Err(err) => {
                let _ = writeln!(stderr, "error: failed to read input: {err}");
                return 1;
            }
        }
    }

    if let Some(prof) = session.profile_report() {
        write_profile_stderr(profile_mode, prof, stderr);
    }

    let _ = stdout.flush();
    let _ = stderr.flush();
    exit_code
}

/// Testable raw byte-mode TTY REPL loop supporting Tab completion and meta-commands (ADR 0022).
pub fn run_repl_raw_with_io<R: Read>(
    args: &[String],
    mut input: R,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let cfg = match parse_repl_cli_args(args, stderr) {
        Ok(c) => c,
        Err(code) => return code,
    };
    if cfg.help {
        let _ = stdout.write_all(REPL_HELP.as_bytes());
        let _ = stdout.flush();
        return 0;
    }

    let profile_mode = ProfileMode::from_flags(cfg.profile, cfg.profile_json);
    let mut session = ReplSession::new(cfg.import_root).with_allowed_effects(cfg.allowed_effects);
    if profile_mode.is_enabled() {
        session.set_profiling(true);
    }
    let mut buffer = String::new();
    let mut exit_code = 0i32;

    loop {
        let prompt = current_prompt(&buffer);
        let _ = stderr.write_all(prompt.as_bytes());
        let _ = stderr.flush();

        match read_raw_line(&mut input, &session, prompt, stderr) {
            Ok(None) => {
                if !buffer.trim().is_empty() {
                    let out = session.eval_input_with_writer(&buffer, stdout);
                    if let Some(code) = handle_repl_outcome(out, &buffer, stdout, stderr, true) {
                        exit_code = code;
                    }
                }
                break;
            }
            Ok(Some(line)) => {
                if let Some(code) =
                    process_repl_line(&mut session, &mut buffer, &line, stdout, stderr, true)
                {
                    exit_code = code;
                    break;
                }
            }
            Err(err) => {
                let _ = writeln!(stderr, "error: failed to read input: {err}");
                return 1;
            }
        }
    }

    if let Some(prof) = session.profile_report() {
        write_profile_stderr(profile_mode, prof, stderr);
    }

    let _ = stdout.flush();
    let _ = stderr.flush();
    exit_code
}

fn current_prompt(buffer: &str) -> &'static str {
    if buffer.is_empty() {
        "emet> "
    } else {
        "....> "
    }
}

fn write_prompt(buffer: &str, stderr: &mut dyn Write) {
    let _ = stderr.write_all(current_prompt(buffer).as_bytes());
    let _ = stderr.flush();
}

fn read_raw_line<R: Read>(
    input: &mut R,
    session: &ReplSession,
    prompt: &str,
    stderr: &mut dyn Write,
) -> io::Result<Option<String>> {
    let mut line_buf = String::new();
    let mut byte = [0u8; 1];

    loop {
        match input.read(&mut byte) {
            Ok(0) => {
                if line_buf.is_empty() {
                    return Ok(None);
                }
                line_buf.push('\n');
                return Ok(Some(line_buf));
            }
            Ok(_) => match byte[0] {
                b'\r' | b'\n' => {
                    let _ = stderr.write_all(b"\n");
                    let _ = stderr.flush();
                    line_buf.push('\n');
                    return Ok(Some(line_buf));
                }
                b'\t' => {
                    apply_tab_completion(session, &mut line_buf, prompt, stderr);
                }
                0x7f | 0x08 => {
                    if line_buf.pop().is_some() {
                        let _ = stderr.write_all(b"\x08 \x08");
                        let _ = stderr.flush();
                    }
                }
                0x04 => {
                    if line_buf.is_empty() {
                        let _ = stderr.write_all(b"\n");
                        let _ = stderr.flush();
                        return Ok(None);
                    }
                }
                0x03 => {
                    line_buf.clear();
                    let _ = writeln!(stderr, "^C");
                    let _ = stderr.write_all(prompt.as_bytes());
                    let _ = stderr.flush();
                }
                0x1b => {
                    // Consume CSI arrow sequences without corrupting line_buf.
                    let mut seq = [0u8; 2];
                    let _ = input.read(&mut seq);
                }
                b if !b.is_ascii_control() => {
                    line_buf.push(b as char);
                    let _ = stderr.write_all(&[b]);
                    let _ = stderr.flush();
                }
                _ => {}
            },
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn apply_tab_completion(
    session: &ReplSession,
    line_buf: &mut String,
    prompt: &str,
    stderr: &mut dyn Write,
) {
    let cands = complete_repl_input(session, line_buf);
    if cands.is_empty() {
        return;
    }
    let token_start = line_buf
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':')))
        .map_or(0, |idx| idx + 1);
    let token = &line_buf[token_start..];
    let lcp = longest_common_prefix(&cands);
    if lcp.len() > token.len() {
        let suffix = &lcp[token.len()..];
        line_buf.push_str(suffix);
        let _ = stderr.write_all(suffix.as_bytes());
        let _ = stderr.flush();
        return;
    }
    if cands.len() > 1 {
        let _ = writeln!(stderr);
        let _ = writeln!(stderr, "{}", cands.join("  "));
        let _ = write!(stderr, "{prompt}{line_buf}");
        let _ = stderr.flush();
    }
}

fn longest_common_prefix(items: &[String]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut prefix = first.as_str();
    for item in &items[1..] {
        let common_bytes = prefix
            .bytes()
            .zip(item.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        prefix = &prefix[..common_bytes];
        while !prefix.is_char_boundary(prefix.len()) {
            prefix = &prefix[..prefix.len() - 1];
        }
    }
    prefix.to_owned()
}

fn process_repl_line(
    session: &mut ReplSession,
    buffer: &mut String,
    line: &str,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    is_tty: bool,
) -> Option<i32> {
    if buffer.is_empty() {
        if line.trim().is_empty() {
            return None;
        }
        buffer.push_str(line);
        if !is_multiline_decl_block_open(buffer) {
            let submitted = std::mem::take(buffer);
            let outcome = session.eval_input_with_writer(&submitted, stdout);
            return handle_repl_outcome(outcome, &submitted, stdout, stderr, is_tty);
        }
        return None;
    }

    if line.trim().is_empty() {
        if needs_continuation(buffer) {
            buffer.push_str(line);
            return None;
        }
        let submitted = std::mem::take(buffer);
        let outcome = session.eval_input_with_writer(&submitted, stdout);
        return handle_repl_outcome(outcome, &submitted, stdout, stderr, is_tty);
    }

    if line_continues_decl_block(buffer, line) {
        buffer.push_str(line);
        if !is_multiline_decl_block_open(buffer) {
            let submitted = std::mem::take(buffer);
            let outcome = session.eval_input_with_writer(&submitted, stdout);
            return handle_repl_outcome(outcome, &submitted, stdout, stderr, is_tty);
        }
        return None;
    }

    // Current line starts a new declaration or expression; commit pending buffer first.
    let pending = std::mem::take(buffer);
    let outcome = session.eval_input_with_writer(&pending, stdout);
    if let Some(code) = handle_repl_outcome(outcome, &pending, stdout, stderr, is_tty) {
        return Some(code);
    }
    process_repl_line(session, buffer, line, stdout, stderr, is_tty)
}

fn handle_repl_outcome(
    outcome: ReplLineOutcome,
    submitted: &str,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    is_tty: bool,
) -> Option<i32> {
    match outcome {
        ReplLineOutcome::Empty | ReplLineOutcome::Incomplete | ReplLineOutcome::Defined => None,
        ReplLineOutcome::Reset => {
            if is_tty {
                let _ = writeln!(stderr, "session reset");
                let _ = stderr.flush();
            }
            None
        }
        ReplLineOutcome::Value(val) => {
            if is_tty {
                let _ = writeln!(stdout, "=> {val}");
            } else {
                let _ = writeln!(stdout, "{val}");
            }
            let _ = stdout.flush();
            None
        }
        ReplLineOutcome::Info(msg) => {
            if msg.ends_with('\n') {
                let _ = stdout.write_all(msg.as_bytes());
            } else {
                let _ = writeln!(stdout, "{msg}");
            }
            let _ = stdout.flush();
            None
        }
        ReplLineOutcome::Exit(code) => Some(i32::try_from(code).unwrap_or(1)),
        ReplLineOutcome::Quit => Some(0),
        ReplLineOutcome::Error(bag) => {
            let sm = SourceMap::new().with("<repl>", submitted);
            let rendered = format_diagnostics(&bag, &sm, OutputFormat::Human, false);
            if !rendered.is_empty() {
                let _ = stderr.write_all(rendered.as_bytes());
            } else {
                for d in bag.resolve() {
                    let _ = writeln!(stderr, "error[{}]: {}", d.code(), d.message());
                }
            }
            let _ = stderr.flush();
            None
        }
    }
}
