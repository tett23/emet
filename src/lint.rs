//! Static lint analyzer and `emet lint` CLI driver (ADR 0005, ADR 0006, ADR 0020).
//!
//! Runs `parse_module` + `check_module` (which reports `E02109` unused
//! `where` bindings and `E07100` unreachable branches), resolves lexical scopes
//! via `crate::scope`, and reports unused `import` declarations (`E07101`),
//! unused pattern/parameter variables (`E07102`), and unused private top-level
//! declarations (`E07103`). When `emet.toml` is detected, performs full
//! cross-module project resolution and type checking (`ADR 0020`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::check::{check_module, check_module_profiled};
use crate::diagnostic::{
    Diagnostic, DiagnosticBag, DiagnosticCode, OutputFormat, Severity, SourceLineIndex, SourceMap,
    format_diagnostics,
};
use crate::embed::HostModuleSpec;
use crate::fmt::discover_emet_files;
use crate::manifest::find_manifest_root;
use crate::module::{ModuleId, PackageOrigin, ProjectResolution};
use crate::profiler::{
    LintProfile, ProfileMode, ProfileTimer, TypeCheckProfile, measure_opt_us, parse_profile_flag,
    write_profile_stderr,
};
use crate::scope::{
    ExportedModuleSymbols, Namespace, ScopeIndex, ScopeTarget, TopLevelKey, host_module_exports,
    resolve_module_scope, resolve_module_scope_with_deps_rel_and_host,
};
use crate::syntax::{Decl, Module, Spanned, parse_module};
use crate::testing::doc::extract_doctests_from_source;
use crate::typesys::{
    TypeCheckArtifacts, check_module_with_host_and_allowed_profiled,
    check_project_modules_with_provider_overlay_host_options_and_profile, test_tree_binding_names,
};
use crate::vfs::{OsSourceProvider, SourceProvider};

pub const LINT_HELP: &str = "\
Run static lint checks on Emet source files

Usage:
  emet lint [OPTIONS] [<PATH>...]

Arguments:
  <PATH>...    Files or directories to lint (defaults to current directory)

Options:
      --deny warnings    Treat lint warnings as errors (exit code 1)
      --no-notices       Suppress notice and info diagnostics
      --profile          Print lint phase profile table to stderr
      --profile-json     Print lint phase profile as single-line JSON to stderr
      --format <FMT>     Diagnostic output format: human or json
  -h, --help             Print help information
";

const CODE_UNUSED_IMPORT: DiagnosticCode = DiagnosticCode::from_static("E07101");
const CODE_UNUSED_PARAM: DiagnosticCode = DiagnosticCode::from_static("E07102");
const CODE_UNUSED_PRIVATE_DECL: DiagnosticCode = DiagnosticCode::from_static("E07103");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LintConfig {
    pub deny_warnings: bool,
    pub no_notices: bool,
    pub profile: bool,
    pub profile_json: bool,
    pub format: OutputFormat,
}

impl Default for LintConfig {
    fn default() -> Self {
        Self {
            deny_warnings: false,
            no_notices: false,
            profile: false,
            profile_json: false,
            format: OutputFormat::Human,
        }
    }
}

/// Runs syntax, type/effect/exhaustiveness checks, and scope-resolved lint rules on `source`.
#[must_use]
pub fn lint_source(file: &str, source: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    let Some(module) = parse_module(file, source, &mut bag) else {
        return bag;
    };
    check_module(file, source, &module, &mut bag);
    let mod_id = ModuleId::root(PackageOrigin::Current);
    let scope = resolve_module_scope(&mod_id, Some(source), &module, &BTreeMap::new());
    let doctest = collect_doctest_uses(file, source, &module, |m| {
        resolve_module_scope(&mod_id, Some(source), m, &BTreeMap::new())
    });
    emit_scope_lints(file, source, &module, &scope, None, &doctest, &mut bag);
    bag
}

/// Resolves, typechecks, and lints an entire `emet.toml` project directory deterministically.
#[must_use]
pub fn lint_project_dir(dir: &Path) -> DiagnosticBag {
    lint_project_with_sources(dir).0
}

/// Resolves, typechecks, and lints an entire `emet.toml` project via `provider`.
#[must_use]
pub fn lint_project_with_provider(dir: &Path, provider: &dyn SourceProvider) -> DiagnosticBag {
    lint_project_with_provider_and_overlay(dir, &BTreeMap::new(), provider).bag
}

/// Resolves, typechecks, and lints an entire `emet.toml` project via `provider`
/// with registered host modules, `closure_only`, and optional `allowed_effects`
/// enforcement (ADR 0122).
#[must_use]
pub fn lint_project_with_provider_and_host_options(
    dir: &Path,
    provider: &dyn SourceProvider,
    host_modules: &[HostModuleSpec],
    closure_only: bool,
    allowed_effects: Option<&BTreeSet<String>>,
) -> DiagnosticBag {
    lint_project_with_provider_overlay_host_options_profiled(
        dir,
        &BTreeMap::new(),
        provider,
        host_modules,
        closure_only,
        allowed_effects,
        None,
        None,
        None,
    )
    .bag
}

pub(crate) struct WorkspaceLintAnalysis {
    pub resolution: ProjectResolution,
    pub parsed: BTreeMap<ModuleId, (String, String, Module)>,
    pub artifacts: BTreeMap<ModuleId, TypeCheckArtifacts>,
    pub scopes: BTreeMap<ModuleId, ScopeIndex>,
    pub exports: BTreeMap<ModuleId, ExportedModuleSymbols>,
    pub bag: DiagnosticBag,
}

fn lint_project_with_sources(dir: &Path) -> (DiagnosticBag, SourceMap) {
    let analysis = lint_project_with_overlay(dir, &BTreeMap::new());
    (analysis.bag, analysis.resolution.sources)
}

pub(crate) fn lint_project_with_overlay(
    dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
) -> WorkspaceLintAnalysis {
    lint_project_with_provider_and_overlay(dir, overlay, &OsSourceProvider::new())
}

pub(crate) fn lint_project_with_provider_and_overlay(
    dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
) -> WorkspaceLintAnalysis {
    lint_project_with_provider_and_overlay_profiled(dir, overlay, provider, None, None, None)
}

pub(crate) fn lint_project_with_provider_and_overlay_profiled(
    dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
    typecheck_profile: Option<&mut TypeCheckProfile>,
    scope_resolve_us: Option<&mut u64>,
    scope_lint_us: Option<&mut u64>,
) -> WorkspaceLintAnalysis {
    lint_project_with_provider_overlay_host_options_profiled(
        dir,
        overlay,
        provider,
        &[],
        false,
        None,
        typecheck_profile,
        scope_resolve_us,
        scope_lint_us,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn lint_project_with_provider_overlay_host_options_profiled(
    dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
    host_modules: &[HostModuleSpec],
    closure_only: bool,
    allowed_effects: Option<&BTreeSet<String>>,
    mut typecheck_profile: Option<&mut TypeCheckProfile>,
    scope_resolve_us: Option<&mut u64>,
    scope_lint_us: Option<&mut u64>,
) -> WorkspaceLintAnalysis {
    let checked = check_project_modules_with_provider_overlay_host_options_and_profile(
        dir,
        overlay,
        provider,
        host_modules,
        closure_only,
        allowed_effects,
        typecheck_profile.as_deref_mut(),
    );
    let mut bag = checked.bag;
    let res = checked.resolution;
    let mut parsed = checked.parsed;
    let mut artifacts = checked.artifacts;
    let declared_deps: BTreeSet<String> = res.manifest.dependencies.keys().cloned().collect();
    let host_names: BTreeSet<String> = host_modules.iter().map(|h| h.module_name.clone()).collect();
    let host_exports = host_module_exports(host_modules);

    // Even when a cycle or unresolved module prevented full topological checking,
    // parse all discovered project modules so per-file lint diagnostics still run.
    if res.topological_order.is_none() {
        for (mod_id, file_label) in &res.module_files {
            if matches!(
                mod_id.package,
                PackageOrigin::Std | PackageOrigin::HsStd | PackageOrigin::Host
            ) || parsed.contains_key(mod_id)
            {
                continue;
            }
            let Some(src) = res.sources.get(file_label) else {
                continue;
            };
            let mut parse_bag = DiagnosticBag::new();
            let parsed_mod = parse_module(file_label, src, &mut parse_bag);
            bag.extend_bag(parse_bag);
            if let Some(m) = parsed_mod {
                let art = check_module_with_host_and_allowed_profiled(
                    file_label,
                    src,
                    &m,
                    Some(mod_id),
                    host_modules,
                    allowed_effects,
                    &mut bag,
                    typecheck_profile.as_deref_mut(),
                );
                artifacts.insert(mod_id.clone(), art);
                parsed.insert(mod_id.clone(), (file_label.clone(), src.to_owned(), m));
            }
        }
    }

    let mut resolved_scopes: Vec<(ModuleId, String, String, Module, ScopeIndex, DoctestUses)> =
        Vec::new();
    let mut scopes_map = BTreeMap::new();
    let mut exports_map = BTreeMap::new();
    for (host_id, exp) in &host_exports {
        exports_map.insert(host_id.clone(), exp.clone());
    }
    for (mod_id, (_, _, dep_mod)) in &parsed {
        exports_map.insert(
            mod_id.clone(),
            ExportedModuleSymbols::from_module(Some(mod_id), dep_mod),
        );
    }

    measure_opt_us(scope_resolve_us, || {
        for (mod_id, (file_label, src, module)) in &parsed {
            if mod_id.package != PackageOrigin::Current {
                continue;
            }
            let mut external_exports = BTreeMap::new();
            for (host_id, exp) in &host_exports {
                external_exports.insert(host_id.clone(), exp.clone());
            }
            for (dep_id, (_, _, dep_mod)) in &parsed {
                if dep_id != mod_id {
                    external_exports.insert(
                        dep_id.clone(),
                        ExportedModuleSymbols::from_module_for_caller(
                            dep_id,
                            mod_id,
                            dep_mod,
                            &declared_deps,
                        ),
                    );
                }
            }
            let mut relative_targets = BTreeMap::new();
            if let Some(imports) = res.module_imports.get(mod_id) {
                for imp in imports {
                    if let (Some(rel), Some(tid)) = (&imp.relative_path, &imp.resolved_module) {
                        relative_targets.insert(rel.clone(), tid.clone());
                    }
                }
            }
            let resolve = |m: &Module| {
                resolve_module_scope_with_deps_rel_and_host(
                    mod_id,
                    Some(src.as_str()),
                    m,
                    &external_exports,
                    &declared_deps,
                    &relative_targets,
                    &host_names,
                )
            };
            let scope = resolve(module);
            let doctest = collect_doctest_uses(file_label, src, module, resolve);
            scopes_map.insert(mod_id.clone(), scope.clone());
            resolved_scopes.push((
                mod_id.clone(),
                file_label.clone(),
                src.clone(),
                module.clone(),
                scope,
                doctest,
            ));
        }
    });

    // Aggregate cross-module references to private declarations visible to descendants.
    let mut cross_refs: BTreeMap<ModuleId, BTreeSet<(Namespace, String)>> = BTreeMap::new();
    for (caller_id, _, _, _, scope, _) in &resolved_scopes {
        for r in &scope.refs {
            if let ScopeTarget::TopLevel(target_mod, ns, name) = &r.target
                && target_mod != caller_id
            {
                cross_refs
                    .entry(target_mod.clone())
                    .or_default()
                    .insert((*ns, name.clone()));
            }
        }
    }

    measure_opt_us(scope_lint_us, || {
        for (mod_id, file_label, src, module, scope, doctest) in &resolved_scopes {
            emit_scope_lints(
                file_label,
                src,
                module,
                scope,
                cross_refs.get(mod_id),
                doctest,
                &mut bag,
            );
        }
    });

    WorkspaceLintAnalysis {
        resolution: res,
        parsed,
        artifacts,
        scopes: scopes_map,
        exports: exports_map,
        bag,
    }
}

/// Names that the doctest inputs of one file use (Emet ADR 0139).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DoctestUses {
    /// `import_index` of every `import` used by the file or its doctest inputs.
    imports: BTreeSet<usize>,
    /// Top-level declarations of the file that the doctest inputs reference.
    top_levels: BTreeSet<(Namespace, String)>,
}

const DOCTEST_DECL_PREFIX: &str = "__emet_doctest_expr_";

fn doctest_decl_name(i: usize) -> String {
    format!("{DOCTEST_DECL_PREFIX}{i}__")
}

/// Returns the trimmed doctest inputs of `source` (`-- >>>` and `:{` / `:}`).
pub(crate) fn doctest_inputs(file: &str, source: &str) -> Vec<String> {
    extract_doctests_from_source(file, source)
        .into_iter()
        .map(|case| case.input_expr.trim().to_owned())
        .collect()
}

/// Parses doctest inputs into `__emet_doctest_expr_<i>__` declarations (Emet ADR 0139).
///
/// All inputs are joined and parsed once. When that parse fails or reports a
/// diagnostic, each input is parsed alone in the two shapes that `emet test`
/// tries, and inputs that do not parse add no declaration.
pub(crate) fn parse_doctest_decls(inputs: &[String]) -> Vec<Spanned<Decl>> {
    if inputs.is_empty() {
        return Vec::new();
    }
    let joined: String = inputs
        .iter()
        .enumerate()
        .map(|(i, input)| format!("{} = (\n{input}\n)\n", doctest_decl_name(i)))
        .collect();
    let mut bag = DiagnosticBag::new();
    if let Some(m) = parse_module("<doctest>", &joined, &mut bag)
        && bag.resolve().is_empty()
    {
        return m.decls;
    }
    inputs
        .iter()
        .enumerate()
        .flat_map(|(i, input)| parse_doctest_decl_alone(&doctest_decl_name(i), input))
        .collect()
}

fn parse_doctest_decl_alone(name: &str, input: &str) -> Vec<Spanned<Decl>> {
    let paren = format!("{name} = (\n{input}\n)\n");
    if let Some(m) = parse_module("<doctest>", &paren, &mut DiagnosticBag::new()) {
        return m.decls;
    }
    let indented = input
        .lines()
        .enumerate()
        .map(|(i, l)| {
            if i == 0 {
                l.to_owned()
            } else {
                format!("  {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let snippet = format!("{name} = {indented}\n");
    parse_module("<doctest>", &snippet, &mut DiagnosticBag::new())
        .map(|m| m.decls)
        .unwrap_or_default()
}

/// Resolves `module` with the doctest declarations added, via `resolve`, and
/// returns what the file and its doctest inputs use.
pub(crate) fn doctest_uses<R>(module: &Module, decls: &[Spanned<Decl>], resolve: R) -> DoctestUses
where
    R: FnOnce(&Module) -> ScopeIndex,
{
    if decls.is_empty() {
        return DoctestUses::default();
    }
    let mut combined = module.clone();
    combined.decls.extend(decls.iter().cloned());
    let scope = resolve(&combined);
    let imports = scope
        .imports
        .iter()
        .filter(|imp| imp.is_used())
        .map(|imp| imp.import_index)
        .collect();
    let top_levels = scope
        .refs
        .iter()
        .filter(|r| {
            matches!(&r.owner_decl, Some(TopLevelKey::Function(name))
                if name.starts_with(DOCTEST_DECL_PREFIX))
        })
        .filter_map(|r| match &r.target {
            ScopeTarget::TopLevel(target, ns, name) if *target == scope.module_id => {
                Some((*ns, name.clone()))
            }
            _ => None,
        })
        .collect();
    DoctestUses {
        imports,
        top_levels,
    }
}

/// Parses the doctest inputs of `source` and returns what they use.
pub(crate) fn collect_doctest_uses<R>(
    file: &str,
    source: &str,
    module: &Module,
    resolve: R,
) -> DoctestUses
where
    R: FnOnce(&Module) -> ScopeIndex,
{
    let decls = parse_doctest_decls(&doctest_inputs(file, source));
    doctest_uses(module, &decls, resolve)
}

pub(crate) fn emit_scope_lints(
    file: &str,
    source: &str,
    module: &Module,
    scope: &ScopeIndex,
    extra_used: Option<&BTreeSet<(Namespace, String)>>,
    doctest: &DoctestUses,
    bag: &mut DiagnosticBag,
) {
    let line_index = SourceLineIndex::new(source);
    for imp in scope
        .unused_imports()
        .into_iter()
        .filter(|imp| !doctest.imports.contains(&imp.import_index))
    {
        let key = imp.display_name();
        if !key.is_empty() {
            bag.push(
                Diagnostic::warning(
                    CODE_UNUSED_IMPORT,
                    line_index.span(file, source, imp.span.start, imp.span.end),
                    format!("unused import `{key}`"),
                )
                .with_help("remove the unused `import` declaration"),
            );
        }
    }

    for binder in scope.unused_local_binders() {
        bag.push(
            Diagnostic::warning(
                CODE_UNUSED_PARAM,
                line_index.span(file, source, binder.span.start, binder.span.end),
                format!("unused pattern or parameter variable `{}`", binder.name),
            )
            .with_help(format!(
                "prefix with `_{}` or replace with `_` if intentionally unused",
                binder.name
            )),
        );
    }

    let test_bindings: BTreeSet<String> = test_tree_binding_names(module).into_iter().collect();
    for decl in scope.unused_private_top_levels(&test_bindings) {
        let used_in = |used_set: &BTreeSet<(Namespace, String)>| {
            used_set.contains(&(decl.namespace, decl.name.clone()))
                || scope.top_levels.iter().any(|child| {
                    child.parent == Some(decl.index)
                        && used_set.contains(&(child.namespace, child.name.clone()))
                })
        };
        if extra_used.is_some_and(used_in) || used_in(&doctest.top_levels) {
            continue;
        }
        bag.push(
            Diagnostic::warning(
                CODE_UNUSED_PRIVATE_DECL,
                line_index.span(file, source, decl.span.start, decl.span.end),
                format!("unused private {} `{}`", decl.kind.label(), decl.name),
            )
            .with_help(format!(
                "remove the unused declaration or export `{}` with `pub`",
                decl.name
            )),
        );
    }
}

/// Entry point for `emet lint`.
pub fn run_lint_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let mut cfg = LintConfig::default();
    let mut paths: Vec<PathBuf> = Vec::new();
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
                    let _ = stdout.write_all(LINT_HELP.as_bytes());
                    let _ = stdout.flush();
                    return 0;
                }
                "--deny" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--deny` requires `warnings`");
                        return 2;
                    };
                    if val != "warnings" {
                        let _ = writeln!(stderr, "error: unsupported `--deny` level `{val}`");
                        return 2;
                    }
                    cfg.deny_warnings = true;
                    idx += 2;
                    continue;
                }
                "--no-notices" => {
                    cfg.no_notices = true;
                    idx += 1;
                    continue;
                }
                opt if parse_profile_flag(opt, &mut cfg.profile, &mut cfg.profile_json) => {
                    idx += 1;
                    continue;
                }
                "--format" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--format` requires `human` or `json`");
                        return 2;
                    };
                    match val.as_str() {
                        "human" => cfg.format = OutputFormat::Human,
                        "json" => cfg.format = OutputFormat::Json,
                        other => {
                            let _ = writeln!(stderr, "error: unsupported format `{other}`");
                            return 2;
                        }
                    }
                    idx += 2;
                    continue;
                }
                opt if opt.starts_with('-') => {
                    let _ = writeln!(stderr, "error: unknown option `{opt}` for `lint`");
                    return 2;
                }
                _ => {}
            }
        }
        paths.push(PathBuf::from(arg));
        idx += 1;
    }

    let profile_mode = ProfileMode::from_flags(cfg.profile, cfg.profile_json);
    let total_timer = profile_mode.is_enabled().then(ProfileTimer::start);
    let mut lint_prof = profile_mode.is_enabled().then(LintProfile::default);

    let mut project_roots: BTreeSet<PathBuf> = BTreeSet::new();
    let mut standalone_files: Vec<PathBuf> = Vec::new();

    let disc_timer = lint_prof.as_ref().map(|_| ProfileTimer::start());
    if paths.is_empty() {
        let dot = Path::new(".");
        if let Ok(root) = find_manifest_root(dot) {
            project_roots.insert(root);
        } else {
            match discover_emet_files(dot) {
                Ok(list) => standalone_files = list,
                Err(msg) => {
                    let _ = writeln!(stderr, "error: {msg}");
                    return 2;
                }
            }
        }
    } else {
        for pb in paths {
            if !pb.exists() {
                let _ = writeln!(stderr, "error: path `{}` does not exist", pb.display());
                return 2;
            }
            if pb.is_dir() {
                if let Ok(root) = find_manifest_root(&pb) {
                    project_roots.insert(root);
                } else {
                    match discover_emet_files(&pb) {
                        Ok(mut sub) => standalone_files.append(&mut sub),
                        Err(msg) => {
                            let _ = writeln!(stderr, "error: {msg}");
                            return 2;
                        }
                    }
                }
            } else {
                standalone_files.push(pb);
            }
        }
        standalone_files.sort();
        standalone_files.dedup();
    }
    if let (Some(t), Some(p)) = (disc_timer, lint_prof.as_mut()) {
        p.discovery_us = t.elapsed_us();
    }

    let mut all_bag = DiagnosticBag::new();
    let mut source_map = SourceMap::new();

    for root in project_roots {
        let (proj_bag, proj_sources) = if let Some(p) = lint_prof.as_mut() {
            p.project_roots_count += 1;
            let analysis = lint_project_with_provider_and_overlay_profiled(
                &root,
                &BTreeMap::new(),
                &OsSourceProvider::new(),
                Some(&mut p.typecheck),
                Some(&mut p.scope_resolve_us),
                Some(&mut p.scope_lint_us),
            );
            p.files_count += analysis.parsed.len();
            (analysis.bag, analysis.resolution.sources)
        } else {
            lint_project_with_sources(&root)
        };
        for d in proj_bag.resolve() {
            if cfg.no_notices && matches!(d.severity(), Severity::Notice | Severity::Info) {
                continue;
            }
            let file_key = d.span().file.clone();
            if source_map.get(&file_key).is_none()
                && let Some(src) = proj_sources.get(&file_key)
            {
                source_map = source_map.with(file_key, src);
            }
            all_bag.push(d);
        }
    }

    for path in standalone_files {
        let label = crate::vfs::display_path_slashes(&path);
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) => {
                let _ = writeln!(stderr, "error: failed to read `{label}`: {err}");
                return 2;
            }
        };
        let file_bag = if let Some(p) = lint_prof.as_mut() {
            p.files_count += 1;
            lint_source_profiled(&label, &raw, p)
        } else {
            lint_source(&label, &raw)
        };
        for d in file_bag.resolve() {
            if cfg.no_notices && matches!(d.severity(), Severity::Notice | Severity::Info) {
                continue;
            }
            all_bag.push(d);
        }
        source_map = source_map.with(label, raw);
    }

    let rendered = measure_opt_us(
        lint_prof.as_mut().map(|p| &mut p.format_diagnostics_us),
        || format_diagnostics(&all_bag, &source_map, cfg.format, false),
    );
    if !rendered.is_empty() {
        let _ = stderr.write_all(rendered.as_bytes());
        let _ = stderr.flush();
    }

    if let (Some(t), Some(mut p)) = (total_timer, lint_prof) {
        p.diagnostics_count = all_bag.resolve().len();
        p.total_us = t.elapsed_us();
        write_profile_stderr(profile_mode, &p, stderr);
    }

    if all_bag.has_errors(cfg.deny_warnings) {
        1
    } else {
        0
    }
}

fn lint_source_profiled(file: &str, source: &str, prof: &mut LintProfile) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    let parse_timer = ProfileTimer::start();
    let parsed = parse_module(file, source, &mut bag);
    prof.parse_us = prof.parse_us.saturating_add(parse_timer.elapsed_us());
    let Some(module) = parsed else {
        return bag;
    };
    check_module_profiled(file, source, &module, &mut bag, Some(&mut prof.typecheck));
    let mod_id = ModuleId::root(PackageOrigin::Current);
    let scope_timer = ProfileTimer::start();
    let scope = resolve_module_scope(&mod_id, Some(source), &module, &BTreeMap::new());
    let doctest = collect_doctest_uses(file, source, &module, |m| {
        resolve_module_scope(&mod_id, Some(source), m, &BTreeMap::new())
    });
    prof.scope_resolve_us = prof
        .scope_resolve_us
        .saturating_add(scope_timer.elapsed_us());
    let lint_timer = ProfileTimer::start();
    emit_scope_lints(file, source, &module, &scope, None, &doctest, &mut bag);
    prof.scope_lint_us = prof.scope_lint_us.saturating_add(lint_timer.elapsed_us());
    bag
}
