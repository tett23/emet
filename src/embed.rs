//! Embeddable library facade (`emet::embed`), host extension registry,
//! pure IDE query API (ADR 0024), and `mimoid` AOT compilation API (ADR 0025).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use crate::compiler::mcore::{OptimizationStats, optimize_mcore};
use crate::compiler::mcore_ir::{compile_source_to_mcore_ir, lower_core_to_mcore_ir_with_options};
use crate::compiler::{
    BuildConfig as IrBuildConfig, TargetTriple, compile_mcore_bytes_with_mimoid,
    emit_mcore_ir_from_project_modules, emit_package_mcore_ir_with_provider,
    lower_parsed_modules_with_res, map_mimoid_error,
};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::eval::{
    EvalConfig, EvalOutcome, EvalResult, HostEffectHandler, ImportedEvalModule, ResolvedEvalImport,
    Value, eval_modules_with_host_and_entry,
};
use crate::fmt::format_source;
use crate::json::JsonValue;
use crate::lint::lint_project_with_provider as lint_project_provider_impl;
use crate::lsp::LspServer;
use crate::manifest::EmetManifest;
use crate::module::{ImportItems, ModuleId, PackageOrigin, ProjectResolution};
use crate::numeric::{BigInt, BigNat, BigRat};
use crate::profiler::{CompilePipelineProfile, ProfileTimer};
use crate::syntax::{
    Annotation, Decl, ImportItems as SyntaxImportItems, Module, TypeExpr, VisibilitySpec,
    parse_module_recover,
};
use crate::typesys::{
    EffRow, ResolvedClassSites, RowTail, Ty, TypeCheckArtifacts,
    check_project_modules_with_provider_overlay_and_host,
    check_project_modules_with_provider_overlay_host_and_options, format_scheme_for_hover,
};

pub use crate::syntax::{AnnotationArg, AnnotationValue};
pub use crate::vfs::{MemorySourceProvider, OsSourceProvider, SourceProvider};
pub use mimoid::{
    AbiCtorSig, AbiFuncSig, AbiManifest, HostDispatchMode, MeteringMode, ResourceLimits, TrapMode,
    ValType as MimoidValType,
};

type HostCallInvoker<'a> = dyn FnMut(&str, Vec<Value>) -> Result<EvalResult, DiagnosticBag> + 'a;

/// Execution context passed to host-registered functions for re-entrant budget
/// inspection and sub-calls back into the loaded Emet program.
pub struct HostCallContext<'a> {
    remaining_steps: u64,
    invoker: &'a mut HostCallInvoker<'a>,
}

impl<'a> HostCallContext<'a> {
    pub(crate) fn new(remaining_steps: u64, invoker: &'a mut HostCallInvoker<'a>) -> Self {
        Self {
            remaining_steps,
            invoker,
        }
    }

    /// Returns the remaining evaluation step budget inherited from the active call.
    #[must_use]
    pub const fn remaining_steps(&self) -> u64 {
        self.remaining_steps
    }

    /// Invokes an Emet function re-entrantly within the caller's remaining budget
    /// and allowed-effect sandbox.
    pub fn call_function(
        &mut self,
        fn_name: &str,
        args: Vec<Value>,
    ) -> Result<EvalResult, DiagnosticBag> {
        (self.invoker)(fn_name, args)
    }
}

/// Thread-safe callback signature for host-defined Emet functions.
pub type HostFnCallback =
    Arc<dyn Fn(&mut HostCallContext<'_>, &[Value]) -> Result<Value, Box<Diagnostic>> + Send + Sync>;

/// Declaration of a host-provided opaque data type (e.g. `PdfDoc`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostOpaqueTypeSpec {
    pub name: String,
    pub type_params: Vec<String>,
}

/// Declaration and implementation of a host-provided function.
#[derive(Clone)]
pub struct HostFunctionSpec {
    pub name: String,
    pub signature: String,
    pub arity: usize,
    pub required_effect: Option<String>,
    pub callback: HostFnCallback,
}

impl std::fmt::Debug for HostFunctionSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostFunctionSpec")
            .field("name", &self.name)
            .field("signature", &self.signature)
            .field("arity", &self.arity)
            .field("required_effect", &self.required_effect)
            .finish()
    }
}

/// Operation signature within a [`HostEffectSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEffectOpSpec {
    pub op: String,
    pub args: Vec<String>,
    pub ret: String,
}

/// Declaration of a custom host effect (protected from user `handle` spoofing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEffectSpec {
    pub name: String,
    pub ops: Vec<HostEffectOpSpec>,
}

/// Specification of a host-provided module injected into [`EmbedEngine`].
#[derive(Debug, Clone, Default)]
pub struct HostModuleSpec {
    pub module_name: String,
    pub opaque_types: Vec<HostOpaqueTypeSpec>,
    pub functions: Vec<HostFunctionSpec>,
    pub effects: Vec<HostEffectSpec>,
}

impl HostModuleSpec {
    /// Validates that the host module specification does not collide with
    /// protected built-in host effects or built-in test effects.
    #[allow(clippy::result_large_err)]
    pub fn validate(&self) -> Result<(), Diagnostic> {
        let span = Span::new("<host-module>", 1, 1, ByteRange::new(0, 0));
        if self.module_name.trim().is_empty() {
            return Err(Diagnostic::error(
                DiagnosticCode::from_static("E03006"),
                span,
                "host module name must not be empty",
            ));
        }
        for eff in &self.effects {
            if crate::effects::is_protected_host_effect(&eff.name)
                || crate::effects::is_builtin_test_effect(&eff.name)
            {
                return Err(Diagnostic::error(
                    DiagnosticCode::from_static("E04006"),
                    span,
                    format!(
                        "host module `{}` cannot register protected or built-in effect `{}`",
                        self.module_name, eff.name
                    ),
                ));
            }
            if eff.name.trim().is_empty() {
                return Err(Diagnostic::error(
                    DiagnosticCode::from_static("E04002"),
                    span,
                    format!(
                        "host module `{}` contains an effect with an empty name",
                        self.module_name
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// Output artifact mode for embedded AOT compilation via `mimoid` (ADR 0025).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmbedEmitKind {
    #[default]
    Auto,
    Exe,
    Obj,
    StaticLib,
    SharedLib,
}

impl EmbedEmitKind {
    #[must_use]
    pub const fn to_mimoid(self) -> mimoid::EmitKind {
        match self {
            Self::Auto => mimoid::EmitKind::Auto,
            Self::Exe => mimoid::EmitKind::Exe,
            Self::Obj => mimoid::EmitKind::Obj,
            Self::StaticLib => mimoid::EmitKind::StaticLib,
            Self::SharedLib => mimoid::EmitKind::SharedLib,
        }
    }
}

/// Options controlling embedded compilation of a [`LoadedProgram`] via `mimoid` (ADR 0025).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedCompileOptions {
    pub target: TargetTriple,
    pub emit: EmbedEmitKind,
    pub optimize: bool,
    pub tail_call: bool,
    pub limits: ResourceLimits,
    pub host_import_module: String,
    pub host_dispatch: HostDispatchMode,
    pub symbol_prefix: Option<String>,
    pub enable_profiling: bool,
}

impl Default for EmbedCompileOptions {
    fn default() -> Self {
        Self {
            target: TargetTriple::Wasm32UnknownUnknown,
            emit: EmbedEmitKind::Auto,
            optimize: true,
            tail_call: true,
            limits: ResourceLimits::default(),
            host_import_module: "golem_host".to_owned(),
            host_dispatch: HostDispatchMode::ContextTable,
            symbol_prefix: None,
            enable_profiling: false,
        }
    }
}

/// Compiled target artifact and embedded ABI metadata produced by [`LoadedProgram::compile`].
#[derive(Debug, Clone)]
pub struct CompiledProgramArtifact {
    pub target: TargetTriple,
    pub artifact: Vec<u8>,
    pub wasm: Vec<u8>,
    pub mcore_ir: Vec<u8>,
    pub abi: AbiManifest,
    pub profile: Option<CompilePipelineProfile>,
}

/// Structured annotation metadata attached to a declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationInfo {
    pub name: String,
    pub args: Vec<AnnotationArg>,
}

impl From<&Annotation> for AnnotationInfo {
    fn from(ann: &Annotation) -> Self {
        Self {
            name: ann.name.clone(),
            args: ann.args.clone(),
        }
    }
}

/// Recursive structured representation of an Emet type for IDE / C ABI queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeStruct {
    Unit,
    Con {
        name: String,
        args: Vec<TypeStruct>,
    },
    QualCon {
        module: Vec<String>,
        name: String,
        args: Vec<TypeStruct>,
    },
    Var {
        name: String,
    },
    List {
        elem: Box<TypeStruct>,
    },
    Tuple {
        elems: Vec<TypeStruct>,
    },
    Arrow {
        param: Box<TypeStruct>,
        ret: Box<TypeStruct>,
        effects: Vec<String>,
        open_row: Option<String>,
    },
    App {
        head: Box<TypeStruct>,
        args: Vec<TypeStruct>,
    },
}

/// Public export metadata reported by [`LoadedProgram::exports`] and IDE queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportInfo {
    pub name: String,
    pub signature: String,
    pub arity: usize,
    pub visibility: String,
    pub annotations: Vec<AnnotationInfo>,
    pub params: Vec<TypeStruct>,
    pub return_type: TypeStruct,
    pub effects: Vec<String>,
    pub open_row: Option<String>,
    pub declaration_line: usize,
}

/// Configured in-process embedding engine for loading, checking, evaluating,
/// and lowering Emet packages without touching CLI or OS stdio.
#[derive(Clone, Default)]
pub struct EmbedEngine {
    eval_config: EvalConfig,
    host_handler: Option<Arc<dyn HostEffectHandler + Send + Sync>>,
    host_modules: Vec<HostModuleSpec>,
}

impl std::fmt::Debug for EmbedEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbedEngine")
            .field("eval_config", &self.eval_config)
            .field("has_host_handler", &self.host_handler.is_some())
            .field("host_module_count", &self.host_modules.len())
            .finish()
    }
}

impl EmbedEngine {
    /// Creates a new [`EmbedEngine`] with default evaluation settings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the default [`EvalConfig`] used by programs loaded from this engine.
    #[must_use]
    pub fn with_eval_config(mut self, config: EvalConfig) -> Self {
        self.eval_config = config;
        self
    }

    /// Replaces the engine's default [`EvalConfig`].
    pub fn set_eval_config(&mut self, config: EvalConfig) {
        self.eval_config = config;
    }

    /// Returns the engine's current [`EvalConfig`].
    #[must_use]
    pub const fn eval_config(&self) -> &EvalConfig {
        &self.eval_config
    }

    /// Registers a [`HostEffectHandler`] for protected and custom host effects.
    #[must_use]
    pub fn with_host_handler(mut self, handler: Arc<dyn HostEffectHandler + Send + Sync>) -> Self {
        self.host_handler = Some(handler);
        self
    }

    /// Sets or replaces the engine's [`HostEffectHandler`].
    pub fn set_host_handler(&mut self, handler: Arc<dyn HostEffectHandler + Send + Sync>) {
        self.host_handler = Some(handler);
    }

    /// Clears the engine's registered [`HostEffectHandler`].
    pub fn clear_host_handler(&mut self) {
        self.host_handler = None;
    }

    /// Registers a custom host module (opaque types, functions, and effects).
    #[must_use]
    pub fn with_host_module(mut self, spec: HostModuleSpec) -> Self {
        self.register_host_module(spec);
        self
    }

    /// Registers or replaces a custom host module by `module_name`.
    pub fn register_host_module(&mut self, spec: HostModuleSpec) {
        if let Some(existing) = self
            .host_modules
            .iter_mut()
            .find(|m| m.module_name == spec.module_name)
        {
            *existing = spec;
        } else {
            self.host_modules.push(spec);
        }
    }

    /// Validates and registers or replaces a custom host module by `module_name`.
    #[allow(clippy::result_large_err)]
    pub fn try_register_host_module(&mut self, spec: HostModuleSpec) -> Result<(), Diagnostic> {
        spec.validate()?;
        self.register_host_module(spec);
        Ok(())
    }

    /// Removes the host module matching `module_name`, returning whether one existed.
    pub fn unregister_host_module(&mut self, module_name: &str) -> bool {
        let before = self.host_modules.len();
        self.host_modules.retain(|m| m.module_name != module_name);
        self.host_modules.len() != before
    }

    /// Removes all registered custom host modules from this engine.
    pub fn clear_host_modules(&mut self) {
        self.host_modules.clear();
    }

    /// Returns the currently registered custom host modules.
    #[must_use]
    pub fn host_modules(&self) -> &[HostModuleSpec] {
        &self.host_modules
    }

    /// Loads, resolves, and statically typechecks an `emet.toml` project via `provider`.
    pub fn load_project(
        &self,
        root_dir: &Path,
        provider: &dyn SourceProvider,
    ) -> Result<LoadedProgram, DiagnosticBag> {
        let checked = check_project_modules_with_provider_overlay_host_and_options(
            root_dir,
            &BTreeMap::new(),
            provider,
            &self.host_modules,
            self.eval_config.closure_only,
            self.eval_config.allowed_effects.as_ref(),
        );
        if checked.bag.has_errors(false) || checked.resolution.topological_order.is_none() {
            return Err(checked.bag);
        }

        let res = checked.resolution;
        let order = res.topological_order.as_deref().unwrap_or(&[]);
        let entry_id = res.entry_module.clone();
        let host_names: BTreeSet<String> = self
            .host_modules
            .iter()
            .map(|h| h.module_name.clone())
            .collect();

        let mut parsed_modules: BTreeMap<ModuleId, Module> = BTreeMap::new();
        for (mid, (_, _, m)) in &checked.parsed {
            parsed_modules.insert(mid.clone(), m.clone());
        }

        let entry_module = parsed_modules.get(&entry_id).cloned().ok_or_else(|| {
            DiagnosticBag::new().with(Diagnostic::error(
                DiagnosticCode::from_static("E03006"),
                Span::new("emet.toml", 1, 1, ByteRange::new(0, 0)),
                format!("entry module `{entry_id}` could not be loaded"),
            ))
        })?;

        let mut entry_import_all: BTreeSet<ModuleId> = BTreeSet::new();
        let mut entry_import_named: BTreeMap<ModuleId, Vec<String>> = BTreeMap::new();
        if let Some(imports) = res.module_imports.get(&entry_id) {
            for imp in imports {
                if matches!(imp.items, ImportItems::Empty) {
                    continue;
                }
                if let Some(target_id) = res.resolve_import_target(&entry_id, imp, &host_names) {
                    match &imp.items {
                        ImportItems::Module | ImportItems::Empty => {}
                        ImportItems::All => {
                            entry_import_all.insert(target_id);
                        }
                        ImportItems::Named(items) => {
                            let list = entry_import_named.entry(target_id).or_default();
                            for (name, _) in items {
                                if !list.contains(name) {
                                    list.push(name.clone());
                                }
                            }
                        }
                    }
                }
            }
        }

        // Compute modules reachable from `entry_id` through non-empty imports or qualified
        // accesses only, ensuring empty imports (`import M ()`) neither expose symbols nor leak transitively.
        let mut reachable_non_empty: BTreeSet<ModuleId> = BTreeSet::new();
        let mut active_host_names: BTreeSet<String> = BTreeSet::new();
        let mut seen_empty_host_names: BTreeSet<String> = BTreeSet::new();
        let mut work: Vec<ModuleId> = vec![entry_id.clone()];
        while let Some(cur) = work.pop() {
            let mut empty_targets: BTreeSet<ModuleId> = BTreeSet::new();
            let mut non_empty_targets: BTreeSet<ModuleId> = BTreeSet::new();
            if let Some(imports) = res.module_imports.get(&cur) {
                for imp in imports {
                    if let Some(target_id) = res.resolve_import_target(&cur, imp, &host_names) {
                        if matches!(imp.items, ImportItems::Empty) {
                            if target_id.package == PackageOrigin::Host {
                                seen_empty_host_names.insert(target_id.segments.join("::"));
                            }
                            empty_targets.insert(target_id);
                            continue;
                        }
                        non_empty_targets.insert(target_id.clone());
                        if target_id.package == PackageOrigin::Host {
                            active_host_names.insert(target_id.segments.join("::"));
                        } else if reachable_non_empty.insert(target_id.clone()) {
                            work.push(target_id);
                        }
                    }
                }
            }
            for dep_id in res.graph.dependencies_of(&cur) {
                if empty_targets.contains(dep_id) && !non_empty_targets.contains(dep_id) {
                    continue;
                }
                if dep_id.package == PackageOrigin::Host {
                    active_host_names.insert(dep_id.segments.join("::"));
                } else if !matches!(dep_id.package, PackageOrigin::Std)
                    && reachable_non_empty.insert(dep_id.clone())
                {
                    work.push(dep_id.clone());
                }
            }
        }

        let mut imported = Vec::new();
        for mod_id in order {
            if *mod_id == entry_id
                || matches!(mod_id.package, PackageOrigin::Std | PackageOrigin::Host)
                || !reachable_non_empty.contains(mod_id)
            {
                continue;
            }
            let Some(m) = parsed_modules.get(mod_id) else {
                continue;
            };
            let mut aliases = vec![mod_id.to_string()];
            if !mod_id.segments.is_empty() {
                aliases.push(mod_id.segments.join("::"));
            }
            if let Some(last) = mod_id.segments.last() {
                aliases.push(last.clone());
                let mut chars = last.chars();
                if let Some(first) = chars.next() {
                    aliases.push(format!("{}{}", first.to_ascii_uppercase(), chars.as_str()));
                }
            }
            aliases.sort();
            aliases.dedup();
            let mut resolved_imports = Vec::new();
            if let Some(imports) = res.module_imports.get(mod_id) {
                for imp in imports {
                    if matches!(imp.items, ImportItems::Empty) {
                        continue;
                    }
                    if let Some(target_id) = res.resolve_import_target(mod_id, imp, &host_names) {
                        let syn_items = match &imp.items {
                            ImportItems::Module => SyntaxImportItems::Module,
                            ImportItems::All => SyntaxImportItems::All,
                            ImportItems::Named(list) => SyntaxImportItems::Named(
                                list.iter().map(|(n, _)| n.clone()).collect(),
                            ),
                            ImportItems::Empty => SyntaxImportItems::Empty,
                        };
                        resolved_imports.push(ResolvedEvalImport {
                            target_key: target_id.to_string(),
                            items: syn_items,
                        });
                    }
                }
            }
            imported.push(ImportedEvalModule {
                module_key: mod_id.to_string(),
                aliases,
                module: m.clone(),
                import_all: entry_import_all.contains(mod_id),
                import_named: entry_import_named.get(mod_id).cloned(),
                export_unqualified: false,
                resolved_imports,
            });
        }

        let active_host_modules: Vec<HostModuleSpec> = self
            .host_modules
            .iter()
            .filter(|h| {
                active_host_names.contains(&h.module_name)
                    || !seen_empty_host_names.contains(&h.module_name)
            })
            .cloned()
            .collect();

        let entry_file = checked
            .parsed
            .get(&entry_id)
            .map_or("src/main.emet", |(f, _, _)| f.as_str());
        let entry_src = checked
            .parsed
            .get(&entry_id)
            .map_or("", |(_, s, _)| s.as_str());
        let entry_art = checked.artifacts.get(&entry_id);
        let exports = extract_exports_from_module(entry_file, entry_src, &entry_module, entry_art);

        Ok(LoadedProgram {
            manifest: res.manifest.clone(),
            resolution: res,
            parsed_modules,
            resolved_class_sites: checked.resolved_class_sites,
            entry_module,
            imported,
            host_modules: active_host_modules,
            host_handler: self.host_handler.clone(),
            eval_config: self.eval_config.clone(),
            exports,
        })
    }

    /// Convenience wrapper that loads an in-memory project map via [`MemorySourceProvider`].
    pub fn load_memory_project(
        &self,
        files: &BTreeMap<String, String>,
    ) -> Result<LoadedProgram, DiagnosticBag> {
        let mem = MemorySourceProvider::from_files(files.clone()).map_err(|msg| {
            DiagnosticBag::new().with(Diagnostic::error(
                DiagnosticCode::from_static("E03005"),
                Span::new("<memory>", 1, 1, ByteRange::new(0, 0)),
                msg,
            ))
        })?;
        self.load_project(Path::new(""), &mem)
    }

    /// Compiles an `emet.toml` package via `provider` directly to `mcore-ir v1`/`v2` (`MCOR`) bytes.
    pub fn emit_mcore_ir(
        &self,
        root_dir: &Path,
        provider: &dyn SourceProvider,
        optimize: bool,
    ) -> Result<Vec<u8>, DiagnosticBag> {
        emit_package_mcore_ir_with_provider(root_dir, provider, &self.host_modules, optimize)
    }

    /// Loads and AOT-compiles an `emet.toml` package via `provider` using `mimoid`.
    pub fn compile_project(
        &self,
        root_dir: &Path,
        provider: &dyn SourceProvider,
        opts: &EmbedCompileOptions,
    ) -> Result<CompiledProgramArtifact, DiagnosticBag> {
        self.load_project(root_dir, provider)?.compile(opts)
    }

    /// Queries public exports of `file` within an in-memory project, using registered
    /// `host_modules` during typechecking and falling back to [`Decl::TypeSig`] syntax
    /// when a signature cannot be resolved.
    #[must_use]
    pub fn query_exports(
        &self,
        files: &BTreeMap<String, String>,
        file: &str,
    ) -> (Vec<ExportInfo>, DiagnosticBag) {
        let Ok(mem) = MemorySourceProvider::from_files(files.clone()) else {
            return (
                Vec::new(),
                DiagnosticBag::new().with(Diagnostic::error(
                    DiagnosticCode::from_static("E03005"),
                    Span::new(file, 1, 1, ByteRange::new(0, 0)),
                    "invalid virtual project file path",
                )),
            );
        };
        let checked = check_project_modules_with_provider_overlay_and_host(
            Path::new(""),
            &BTreeMap::new(),
            &mem,
            &self.host_modules,
        );
        let clean = file.trim_start_matches("./").trim_start_matches('/');
        for (mod_id, (label, src, module)) in &checked.parsed {
            let clean_label = label.trim_start_matches("./").trim_start_matches('/');
            if clean_label == clean || label == file {
                let art = checked.artifacts.get(mod_id);
                let exports = extract_exports_from_module(label, src, module, art);
                return (exports, checked.bag);
            }
        }
        if let Some(src) = files.get(file).or_else(|| files.get(clean)) {
            let mut bag = checked.bag;
            let exports = parse_module_recover(file, src, &mut bag)
                .map(|m| extract_exports_from_module(file, src, &m, None))
                .unwrap_or_default();
            return (exports, bag);
        }
        (Vec::new(), checked.bag)
    }

    /// Queries public exports from a standalone source buffer using [`Decl::TypeSig`] syntax.
    #[must_use]
    pub fn query_exports_source(
        &self,
        file: &str,
        source: &str,
    ) -> (Vec<ExportInfo>, DiagnosticBag) {
        let mut bag = DiagnosticBag::new();
        let exports = parse_module_recover(file, source, &mut bag)
            .map(|m| extract_exports_from_module(file, source, &m, None))
            .unwrap_or_default();
        (exports, bag)
    }

    /// Loads and AOT-compiles an in-memory project map using `mimoid`.
    pub fn compile_memory_project(
        &self,
        files: &BTreeMap<String, String>,
        opts: &EmbedCompileOptions,
    ) -> Result<CompiledProgramArtifact, DiagnosticBag> {
        self.load_memory_project(files)?.compile(opts)
    }

    /// Compiles a single Emet source string directly to `mcore-ir v1` (`MCOR`) bytes.
    pub fn emit_mcore_ir_from_source(
        &self,
        file: &str,
        source: &str,
        optimize: bool,
    ) -> Result<Vec<u8>, DiagnosticBag> {
        let cfg = IrBuildConfig {
            optimize,
            ..IrBuildConfig::default()
        };
        compile_source_to_mcore_ir(file, source, &cfg)
    }

    /// Statically links multiple in-memory `MCOR` binary modules and AOT-compiles
    /// them into the selected target artifact with an embedded [`AbiManifest`].
    pub fn link_and_compile_mcore_binaries(
        &self,
        binaries: &[&[u8]],
        opts: &EmbedCompileOptions,
    ) -> Result<CompiledProgramArtifact, DiagnosticBag> {
        let total_timer = opts.enable_profiling.then(ProfileTimer::start);
        let linked_mcor = mimoid::link_mcore_binaries(binaries).map_err(map_mimoid_error)?;
        let mimoid_opts = mimoid::CompileOptions {
            tail_call_mode: if opts.tail_call {
                mimoid::TailCallMode::ReturnCall
            } else {
                mimoid::TailCallMode::PlainCall
            },
            optimize: opts.optimize,
            target: opts.target.to_mimoid(),
            emit: opts.emit.to_mimoid(),
            limits: opts.limits,
            host_import_module: opts.host_import_module.clone(),
            host_dispatch: opts.host_dispatch,
            symbol_prefix: opts.symbol_prefix.clone(),
            enable_profiling: opts.enable_profiling,
            ..mimoid::CompileOptions::default()
        };
        let backend_timer = opts.enable_profiling.then(ProfileTimer::start);
        let out = compile_mcore_bytes_with_mimoid(&linked_mcor, &mimoid_opts)?;
        let profile = total_timer.map(|tt| {
            let mut p = CompilePipelineProfile::default();
            p.frontend_timings_us.backend_total_us = backend_timer.map_or(0, |t| t.elapsed_us());
            p.frontend_timings_us.total_us = tt.elapsed_us();
            p.frontend_ir.mcor_bytes = linked_mcor.len();
            p.mimoid = out.profile.clone();
            p
        });
        Ok(CompiledProgramArtifact {
            target: opts.target,
            artifact: out.artifact,
            wasm: out.wasm,
            mcore_ir: linked_mcor,
            abi: out.abi,
            profile,
        })
    }
}

/// Checked, ready-to-execute multi-module Emet program loaded by [`EmbedEngine`].
#[derive(Clone)]
pub struct LoadedProgram {
    manifest: EmetManifest,
    resolution: ProjectResolution,
    parsed_modules: BTreeMap<ModuleId, Module>,
    resolved_class_sites: BTreeMap<String, ResolvedClassSites>,
    entry_module: Module,
    imported: Vec<ImportedEvalModule>,
    host_modules: Vec<HostModuleSpec>,
    host_handler: Option<Arc<dyn HostEffectHandler + Send + Sync>>,
    eval_config: EvalConfig,
    exports: Vec<ExportInfo>,
}

impl std::fmt::Debug for LoadedProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedProgram")
            .field("package", &self.manifest.package.name)
            .field("exports", &self.exports)
            .finish()
    }
}

impl LoadedProgram {
    /// Returns the public exported bindings of the entry module.
    #[must_use]
    pub fn exports(&self) -> &[ExportInfo] {
        &self.exports
    }

    /// Returns the parsed `emet.toml` project manifest.
    #[must_use]
    pub const fn manifest(&self) -> &EmetManifest {
        &self.manifest
    }

    /// Returns the full module graph and resolution metadata.
    #[must_use]
    pub const fn resolution(&self) -> &ProjectResolution {
        &self.resolution
    }

    /// Calls `fn_name` with `args` using the engine's configured [`EvalConfig`].
    pub fn call_function(
        &self,
        fn_name: &str,
        args: Vec<Value>,
    ) -> Result<EvalOutcome, DiagnosticBag> {
        self.call_function_with_config(fn_name, args, &self.eval_config)
    }

    /// Calls `fn_name` with `args` under an explicit [`EvalConfig`].
    pub fn call_function_with_config(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        config: &EvalConfig,
    ) -> Result<EvalOutcome, DiagnosticBag> {
        let host_ref: Option<&dyn HostEffectHandler> = self
            .host_handler
            .as_deref()
            .map(|h| h as &dyn HostEffectHandler);
        let entry_key = self.resolution.entry_module.to_string();
        eval_modules_with_host_and_entry(
            &self.entry_module,
            &entry_key,
            &self.imported,
            &self.host_modules,
            fn_name,
            args,
            config,
            host_ref,
            Some(&self.resolved_class_sites),
        )
        .map_err(|d| DiagnosticBag::new().with(d))
    }

    /// Lowers this loaded multi-module program directly to `mcore-ir v1`/`v2` (`MCOR`) bytes.
    pub fn emit_mcore_ir(&self, optimize: bool) -> Result<Vec<u8>, DiagnosticBag> {
        self.emit_mcore_ir_v2(optimize)
    }

    /// Lowers this loaded multi-module program including `HostModuleSpec` declarations and
    /// >64-bit exact integers to `MCOR` v2 (or v1 when no v2 features are used).
    pub fn emit_mcore_ir_v2(&self, optimize: bool) -> Result<Vec<u8>, DiagnosticBag> {
        emit_mcore_ir_from_project_modules(
            &self.resolution,
            &self.parsed_modules,
            &self.resolved_class_sites,
            &self.host_modules,
            optimize,
        )
    }

    /// Compiles this loaded multi-module program in memory using the embedded `mimoid` backend.
    pub fn compile(
        &self,
        opts: &EmbedCompileOptions,
    ) -> Result<CompiledProgramArtifact, DiagnosticBag> {
        let mimoid_opts = mimoid::CompileOptions {
            tail_call_mode: if opts.tail_call {
                mimoid::TailCallMode::ReturnCall
            } else {
                mimoid::TailCallMode::PlainCall
            },
            optimize: opts.optimize,
            target: opts.target.to_mimoid(),
            emit: opts.emit.to_mimoid(),
            limits: opts.limits,
            host_import_module: opts.host_import_module.clone(),
            host_dispatch: opts.host_dispatch,
            symbol_prefix: opts.symbol_prefix.clone(),
            enable_profiling: opts.enable_profiling,
            ..mimoid::CompileOptions::default()
        };
        if !opts.enable_profiling {
            let mcor_bytes = self.emit_mcore_ir_v2(opts.optimize)?;
            let out = compile_mcore_bytes_with_mimoid(&mcor_bytes, &mimoid_opts)?;
            return Ok(CompiledProgramArtifact {
                target: opts.target,
                artifact: out.artifact,
                wasm: out.wasm,
                mcore_ir: mcor_bytes,
                abi: out.abi,
                profile: None,
            });
        }

        let total_timer = ProfileTimer::start();
        let lower_timer = ProfileTimer::start();
        let mut lowered = lower_parsed_modules_with_res(
            &self.resolution,
            &self.parsed_modules,
            &self.resolved_class_sites,
        )?;
        let opt_stats = if opts.optimize {
            optimize_mcore(&mut lowered.program)
        } else {
            OptimizationStats::default()
        };
        let mcore_lower_and_opt_us = lower_timer.elapsed_us();

        let encode_timer = ProfileTimer::start();
        let frontend = lower_core_to_mcore_ir_with_options(
            &lowered.program,
            &lowered.func_constraints,
            &self.host_modules,
        )?;
        let mcor_bytes = frontend.to_binary_bytes()?;
        let mcore_ir_encode_us = encode_timer.elapsed_us();

        let backend_timer = ProfileTimer::start();
        let out = compile_mcore_bytes_with_mimoid(&mcor_bytes, &mimoid_opts)?;
        let backend_total_us = backend_timer.elapsed_us();

        let mut prof = CompilePipelineProfile::default();
        prof.frontend_timings_us.mcore_lower_and_opt_us = mcore_lower_and_opt_us;
        prof.frontend_timings_us.mcore_ir_encode_us = mcore_ir_encode_us;
        prof.frontend_timings_us.backend_total_us = backend_total_us;
        prof.frontend_timings_us.total_us = total_timer.elapsed_us();
        prof.frontend_ir.modules_count = self.parsed_modules.len();
        prof.frontend_ir.decls_count = self.parsed_modules.values().map(|m| m.decls.len()).sum();
        prof.frontend_ir.mcore_funcs = lowered.program.funcs.len();
        prof.frontend_ir.mcore_ctors = lowered.program.ctors.len();
        prof.frontend_ir.mcor_bytes = mcor_bytes.len();
        prof.frontend_ir.optimization_stats = opt_stats;
        prof.mimoid = out.profile.clone();

        Ok(CompiledProgramArtifact {
            target: opts.target,
            artifact: out.artifact,
            wasm: out.wasm,
            mcore_ir: mcor_bytes,
            abi: out.abi,
            profile: Some(prof),
        })
    }
}

fn extract_exports_from_module(
    file: &str,
    src: &str,
    module: &Module,
    artifacts: Option<&TypeCheckArtifacts>,
) -> Vec<ExportInfo> {
    let mut arity_map: BTreeMap<String, usize> = BTreeMap::new();
    let mut eq_anns: BTreeMap<String, Vec<AnnotationInfo>> = BTreeMap::new();
    for decl in &module.decls {
        if let Decl::FunEq(eq) = &decl.node {
            arity_map.entry(eq.name.clone()).or_insert(eq.params.len());
            if !eq.annotations.is_empty() {
                eq_anns
                    .entry(eq.name.clone())
                    .or_default()
                    .extend(eq.annotations.iter().map(AnnotationInfo::from));
            }
        }
    }

    let mut exports = Vec::new();
    for decl in &module.decls {
        if let Decl::TypeSig {
            annotations,
            vis,
            name,
            ty,
            ..
        } = &decl.node
            && *vis != VisibilitySpec::Private
        {
            let mut combined_anns: Vec<AnnotationInfo> =
                annotations.iter().map(AnnotationInfo::from).collect();
            if let Some(extra) = eq_anns.get(name) {
                combined_anns.extend(extra.iter().cloned());
            }
            let (signature, params, return_type, effects, open_row) =
                if let Some(scheme) = artifacts.and_then(|a| a.top_level_schemes.get(name)) {
                    let (params, ret, effs, open) = extract_export_parts_from_ty(&scheme.ty);
                    (format_scheme_for_hover(scheme), params, ret, effs, open)
                } else {
                    let (params, ret, effs, open) = extract_export_parts_from_type_expr(&ty.node);
                    (format_type_expr_fallback(&ty.node), params, ret, effs, open)
                };
            let arity = arity_map
                .get(name)
                .copied()
                .unwrap_or_else(|| count_type_arrows(&ty.node));
            let declaration_line = if src.is_empty() {
                1
            } else {
                Span::from_source(file, src, decl.span.start, decl.span.end).line
            };
            exports.push(ExportInfo {
                name: name.clone(),
                signature,
                arity,
                visibility: vis.to_string(),
                annotations: combined_anns,
                params,
                return_type,
                effects,
                open_row,
                declaration_line,
            });
        }
    }
    exports
}

fn collect_eff_row_parts(
    row: &EffRow,
    dep_params: &[String],
    effects: &mut Vec<String>,
    open_row: &mut Option<String>,
) {
    for eff in &row.effects {
        let name = crate::typesys::format_effect_element(eff, dep_params);
        if !effects.contains(&name) {
            effects.push(name);
        }
    }
    match &row.tail {
        RowTail::Closed | RowTail::Meta { .. } => {}
        RowTail::Var(v) | RowTail::Skolem { name: v, .. } => {
            *open_row = Some(v.clone());
        }
    }
}

fn collect_eff_row_expr_parts(
    row: &crate::syntax::EffectRowExpr,
    effects: &mut Vec<String>,
    open_row: &mut Option<String>,
) {
    for eff in &row.effects {
        let name = format_type_expr_fallback(&eff.node);
        if !effects.contains(&name) {
            effects.push(name);
        }
    }
    if let Some(tail) = &row.tail {
        *open_row = Some(tail.node.clone());
    }
}

fn extract_export_parts_from_ty(
    mut ty: &Ty,
) -> (Vec<TypeStruct>, TypeStruct, Vec<String>, Option<String>) {
    let mut params = Vec::new();
    let mut effects = Vec::new();
    let mut open_row = None;
    let mut dep_params: Vec<String> = Vec::new();
    loop {
        match ty {
            Ty::Lazy(inner) | Ty::Refined { base: inner, .. } => ty = inner,
            Ty::Eff(row, inner) => {
                collect_eff_row_parts(row, &dep_params, &mut effects, &mut open_row);
                ty = inner;
            }
            Ty::Fun {
                param_name,
                param,
                effect,
                ret,
                ..
            } => {
                params.push(ty_to_type_struct(param));
                dep_params.extend(param_name.iter().cloned());
                collect_eff_row_parts(effect, &dep_params, &mut effects, &mut open_row);
                ty = ret;
            }
            other => return (params, ty_to_type_struct(other), effects, open_row),
        }
    }
}

fn extract_export_parts_from_type_expr(
    mut ty: &TypeExpr,
) -> (Vec<TypeStruct>, TypeStruct, Vec<String>, Option<String>) {
    let mut params = Vec::new();
    let mut effects = Vec::new();
    let mut open_row = None;
    loop {
        match ty {
            TypeExpr::Constrained { ty: inner, .. }
            | TypeExpr::Lazy(inner)
            | TypeExpr::Refined { base: inner, .. } => ty = &inner.node,
            TypeExpr::EffectAnnotated { effect, ty: inner } => {
                collect_eff_row_expr_parts(effect, &mut effects, &mut open_row);
                ty = &inner.node;
            }
            TypeExpr::Fun {
                param, effect, ret, ..
            }
            | TypeExpr::DepFun {
                param, effect, ret, ..
            } => {
                params.push(type_expr_to_type_struct(&param.node));
                if let Some(row) = effect {
                    collect_eff_row_expr_parts(row, &mut effects, &mut open_row);
                }
                ty = &ret.node;
            }
            other => return (params, type_expr_to_type_struct(other), effects, open_row),
        }
    }
}

fn split_dotted_con(raw: &str, args: Vec<TypeStruct>) -> TypeStruct {
    if let Some((prefix, last)) = raw.rsplit_once('.') {
        TypeStruct::QualCon {
            module: prefix.split('.').map(str::to_owned).collect(),
            name: last.to_owned(),
            args,
        }
    } else {
        TypeStruct::Con {
            name: raw.to_owned(),
            args,
        }
    }
}

fn ty_to_type_struct(ty: &Ty) -> TypeStruct {
    match ty {
        Ty::Unit => TypeStruct::Unit,
        Ty::Nat => TypeStruct::Con {
            name: "Nat".to_owned(),
            args: Vec::new(),
        },
        Ty::Int => TypeStruct::Con {
            name: "Int".to_owned(),
            args: Vec::new(),
        },
        Ty::Rat => TypeStruct::Con {
            name: "Rat".to_owned(),
            args: Vec::new(),
        },
        Ty::Bool => TypeStruct::Con {
            name: "Bool".to_owned(),
            args: Vec::new(),
        },
        Ty::Char => TypeStruct::Con {
            name: "Char".to_owned(),
            args: Vec::new(),
        },
        Ty::String => TypeStruct::Con {
            name: "String".to_owned(),
            args: Vec::new(),
        },
        Ty::Symbol => TypeStruct::Con {
            name: "Symbol".to_owned(),
            args: Vec::new(),
        },
        Ty::List(elem) => TypeStruct::List {
            elem: Box::new(ty_to_type_struct(elem)),
        },
        Ty::Maybe(elem) => TypeStruct::Con {
            name: "Maybe".to_owned(),
            args: vec![ty_to_type_struct(elem)],
        },
        Ty::Tuple(elems) => TypeStruct::Tuple {
            elems: elems.iter().map(ty_to_type_struct).collect(),
        },
        Ty::Con(name) => split_dotted_con(name, Vec::new()),
        Ty::Var(v) | Ty::Skolem { name: v, .. } => TypeStruct::Var { name: v.clone() },
        Ty::Meta { id, .. } => TypeStruct::Var {
            name: format!("?t{id}"),
        },
        Ty::Lazy(inner) | Ty::Refined { base: inner, .. } | Ty::Eff(_, inner) => {
            ty_to_type_struct(inner)
        }
        Ty::Fun {
            param_name,
            param,
            effect,
            ret,
            ..
        } => {
            let mut effects = Vec::new();
            let mut open_row = None;
            let dep_params: Vec<String> = param_name.iter().cloned().collect();
            collect_eff_row_parts(effect, &dep_params, &mut effects, &mut open_row);
            TypeStruct::Arrow {
                param: Box::new(ty_to_type_struct(param)),
                ret: Box::new(ty_to_type_struct(ret)),
                effects,
                open_row,
            }
        }
        Ty::App(f, a) => {
            let mut args = vec![ty_to_type_struct(a)];
            let mut head = f.as_ref();
            while let Ty::App(inf, ina) = head {
                args.push(ty_to_type_struct(ina));
                head = inf.as_ref();
            }
            args.reverse();
            match head {
                Ty::Con(name) if name == "List" && args.len() == 1 => TypeStruct::List {
                    elem: Box::new(args.remove(0)),
                },
                Ty::Con(name) => split_dotted_con(name, args),
                other => TypeStruct::App {
                    head: Box::new(ty_to_type_struct(other)),
                    args,
                },
            }
        }
        Ty::IntLit(n) => TypeStruct::Con {
            name: n.to_string(),
            args: Vec::new(),
        },
        Ty::Lit(_) | Ty::Arith(..) | Ty::Lam { .. } | Ty::Row(_) | Ty::RecordRow(_) => {
            TypeStruct::Con {
                name: ty.to_string(),
                args: Vec::new(),
            }
        }
        // The quantifier of a `forall` type is erased, as the type checker erases it
        // (Emet ADR 0076).
        Ty::Forall { body, .. } => ty_to_type_struct(body),
        Ty::SynApp { name, args } => TypeStruct::Con {
            name: name.clone(),
            args: args.iter().map(ty_to_type_struct).collect(),
        },
    }
}

fn type_expr_to_type_struct(ty: &TypeExpr) -> TypeStruct {
    match ty {
        TypeExpr::Unit => TypeStruct::Unit,
        TypeExpr::Con(name) => TypeStruct::Con {
            name: name.clone(),
            args: Vec::new(),
        },
        TypeExpr::QualifiedCon(segs) => {
            if let Some((last, prefix)) = segs.split_last() {
                if prefix.is_empty() {
                    TypeStruct::Con {
                        name: last.clone(),
                        args: Vec::new(),
                    }
                } else {
                    TypeStruct::QualCon {
                        module: prefix.to_vec(),
                        name: last.clone(),
                        args: Vec::new(),
                    }
                }
            } else {
                TypeStruct::Unit
            }
        }
        TypeExpr::Var(v) => TypeStruct::Var { name: v.clone() },
        TypeExpr::Tuple(elems) => TypeStruct::Tuple {
            elems: elems
                .iter()
                .map(|e| type_expr_to_type_struct(&e.node))
                .collect(),
        },
        TypeExpr::Fun {
            param, effect, ret, ..
        }
        | TypeExpr::DepFun {
            param, effect, ret, ..
        } => {
            let mut effects = Vec::new();
            let mut open_row = None;
            if let Some(row) = effect {
                collect_eff_row_expr_parts(row, &mut effects, &mut open_row);
            }
            TypeStruct::Arrow {
                param: Box::new(type_expr_to_type_struct(&param.node)),
                ret: Box::new(type_expr_to_type_struct(&ret.node)),
                effects,
                open_row,
            }
        }
        TypeExpr::App(f, a) => {
            let mut args = vec![type_expr_to_type_struct(&a.node)];
            let mut head = &f.node;
            while let TypeExpr::App(inf, ina) = head {
                args.push(type_expr_to_type_struct(&ina.node));
                head = &inf.node;
            }
            args.reverse();
            match head {
                TypeExpr::Con(name) if name == "List" && args.len() == 1 => TypeStruct::List {
                    elem: Box::new(args.remove(0)),
                },
                TypeExpr::Con(name) => TypeStruct::Con {
                    name: name.clone(),
                    args,
                },
                TypeExpr::QualifiedCon(segs) => {
                    if let Some((last, prefix)) = segs.split_last() {
                        TypeStruct::QualCon {
                            module: prefix.to_vec(),
                            name: last.clone(),
                            args,
                        }
                    } else {
                        TypeStruct::App {
                            head: Box::new(type_expr_to_type_struct(head)),
                            args,
                        }
                    }
                }
                other => TypeStruct::App {
                    head: Box::new(type_expr_to_type_struct(other)),
                    args,
                },
            }
        }
        TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Lazy(inner)
        | TypeExpr::Forall { ty: inner, .. }
        | TypeExpr::Refined { base: inner, .. } => type_expr_to_type_struct(&inner.node),
        TypeExpr::IntLit(n) => TypeStruct::Con {
            name: n.to_string(),
            args: Vec::new(),
        },
        TypeExpr::Lit(l) => TypeStruct::Con {
            name: l.to_string(),
            args: Vec::new(),
        },
        TypeExpr::Arith { .. } | TypeExpr::RowArg(_) | TypeExpr::Record { .. } => TypeStruct::Con {
            name: format_type_expr_fallback(ty),
            args: Vec::new(),
        },
    }
}

fn count_type_arrows(mut ty: &TypeExpr) -> usize {
    loop {
        match ty {
            TypeExpr::Constrained { ty: inner, .. }
            | TypeExpr::EffectAnnotated { ty: inner, .. } => ty = &inner.node,
            TypeExpr::Fun { ret, .. } | TypeExpr::DepFun { ret, .. } => {
                return 1 + count_type_arrows(&ret.node);
            }
            _ => return 0,
        }
    }
}

fn format_type_expr_fallback(ty: &TypeExpr) -> String {
    match ty {
        TypeExpr::Unit => "Unit".to_owned(),
        TypeExpr::Con(c) => c.clone(),
        TypeExpr::QualifiedCon(segs) => segs.join("::"),
        TypeExpr::Var(v) => v.clone(),
        TypeExpr::App(f, a) => format!(
            "{} {}",
            format_type_expr_fallback(&f.node),
            format_type_expr_fallback(&a.node)
        ),
        TypeExpr::Tuple(xs) => {
            let parts: Vec<String> = xs
                .iter()
                .map(|x| format_type_expr_fallback(&x.node))
                .collect();
            format!("({})", parts.join(", "))
        }
        TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => format!(
            "{} -> {}",
            format_type_expr_fallback(&param.node),
            format_type_expr_fallback(&ret.node)
        ),
        TypeExpr::IntLit(n) => n.to_string(),
        TypeExpr::Lit(l) => l.to_string(),
        // A row argument (Emet ADR 0077).
        TypeExpr::RowArg(row) => {
            let items: Vec<String> = row
                .effects
                .iter()
                .map(|e| format_type_expr_fallback(&e.node))
                .collect();
            match &row.tail {
                Some(t) if items.is_empty() => format!("(<|{}>)", t.node),
                Some(t) => format!("(<{} | {}>)", items.join(", "), t.node),
                None => format!("(<{}>)", items.join(", ")),
            }
        }
        _ => "<type>".to_owned(),
    }
}

// ============================================================================
// Pure IDE Query Facade (ADR 0019, 0020, 0021, 0024)
// ============================================================================

/// Zero-based UTF-16 editor cursor position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdePosition {
    pub line: usize,
    pub character: usize,
}

/// Zero-based UTF-16 editor range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdeRange {
    pub start: IdePosition,
    pub end: IdePosition,
}

/// File-qualified UTF-16 location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeLocation {
    pub file: String,
    pub range: IdeRange,
}

/// Single UTF-16 text replacement edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeTextEdit {
    pub range: IdeRange,
    pub new_text: String,
}

/// Hover documentation payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeHover {
    pub contents: String,
    pub range: Option<IdeRange>,
}

/// Completion item returned by [`completions_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeCompletionItem {
    pub label: String,
    pub kind: u32,
    pub detail: Option<String>,
}

/// Code action quick-fix returned by [`code_actions_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeCodeAction {
    pub title: String,
    pub kind: String,
    pub edits: BTreeMap<String, Vec<IdeTextEdit>>,
}

/// Hierarchical outline symbol returned by [`document_symbols`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeDocumentSymbol {
    pub name: String,
    pub detail: Option<String>,
    pub kind: u32,
    pub range: IdeRange,
    pub selection_range: IdeRange,
    pub children: Vec<IdeDocumentSymbol>,
    pub annotations: Vec<AnnotationInfo>,
}

/// Formats an Emet source buffer losslessly without touching disk or stdio.
pub fn format_text(file: &str, source: &str) -> Result<String, DiagnosticBag> {
    format_source(file, source)
}

/// Runs full static type, effect, and scope lint checks on an in-memory project.
#[must_use]
pub fn lint_project(files: &BTreeMap<String, String>) -> DiagnosticBag {
    let Ok(mem) = MemorySourceProvider::from_files(files.clone()) else {
        return DiagnosticBag::new().with(Diagnostic::error(
            DiagnosticCode::from_static("E03005"),
            Span::new("<memory>", 1, 1, ByteRange::new(0, 0)),
            "invalid virtual project file path",
        ));
    };
    lint_project_provider_impl(Path::new(""), &mem)
}

fn open_memory_lsp(files: &BTreeMap<String, String>, file: &str) -> Option<(LspServer, String)> {
    let mem = MemorySourceProvider::from_files(files.clone()).ok()?;
    let mut server = LspServer::with_memory_provider(mem);
    server.open_memory_files(files);
    let clean = file.trim_start_matches("./").trim_start_matches('/');
    Some((server, format!("mem:///{clean}")))
}

/// Returns LSP-compatible UTF-16 delta-encoded semantic tokens for `file`.
#[must_use]
pub fn semantic_tokens(files: &BTreeMap<String, String>, file: &str) -> Vec<u32> {
    let Some((server, uri)) = open_memory_lsp(files, file) else {
        return Vec::new();
    };
    let val = server.query_semantic_tokens(&uri);
    val.get("data")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|n| n.as_u64().and_then(|v| u32::try_from(v).ok()))
                .collect()
        })
        .unwrap_or_default()
}

/// Returns hierarchical document outline symbols for `file`.
#[must_use]
pub fn document_symbols(files: &BTreeMap<String, String>, file: &str) -> Vec<IdeDocumentSymbol> {
    let Some((server, uri)) = open_memory_lsp(files, file) else {
        return Vec::new();
    };
    let val = server.query_document_symbols(&uri);
    val.as_array()
        .map(|arr| arr.iter().filter_map(parse_doc_symbol).collect())
        .unwrap_or_default()
}

/// Returns markdown hover information and span at UTF-16 `(line, character)`.
#[must_use]
pub fn hover_at(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
) -> Option<IdeHover> {
    let (server, uri) = open_memory_lsp(files, file)?;
    let val = server.query_hover(&uri, line, character);
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let contents = val
        .get("contents")
        .and_then(|c| c.get("value"))
        .and_then(JsonValue::as_str)?
        .to_owned();
    let range = val.get("range").and_then(parse_range);
    Some(IdeHover { contents, range })
}

/// Resolves go-to-definition target at UTF-16 `(line, character)`.
#[must_use]
pub fn definition_at(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
) -> Option<IdeLocation> {
    let (server, uri) = open_memory_lsp(files, file)?;
    let val = server.query_definition(&uri, line, character);
    parse_location(&val)
}

/// Resolves go-to-type-definition targets at UTF-16 `(line, character)`.
#[must_use]
pub fn type_definition_at(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
) -> Vec<IdeLocation> {
    let Some((server, uri)) = open_memory_lsp(files, file) else {
        return Vec::new();
    };
    let val = server.query_type_definition(&uri, line, character);
    match val {
        JsonValue::Null => Vec::new(),
        JsonValue::Array(items) => items.iter().filter_map(parse_location).collect(),
        other => parse_location(&other).into_iter().collect(),
    }
}

/// Finds all references to the symbol at UTF-16 `(line, character)`.
#[must_use]
pub fn references_at(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
    include_declaration: bool,
) -> Vec<IdeLocation> {
    let Some((server, uri)) = open_memory_lsp(files, file) else {
        return Vec::new();
    };
    let val = server.query_references(&uri, line, character, include_declaration);
    val.as_array()
        .map(|arr| arr.iter().filter_map(parse_location).collect())
        .unwrap_or_default()
}

/// Computes scope- and module-aware completions at UTF-16 `(line, character)`.
#[must_use]
pub fn completions_at(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
) -> Vec<IdeCompletionItem> {
    let Some((server, uri)) = open_memory_lsp(files, file) else {
        return Vec::new();
    };
    let val = server.query_completions(&uri, line, character);
    val.get("items")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let label = item.get("label").and_then(JsonValue::as_str)?.to_owned();
                    let kind = item
                        .get("kind")
                        .and_then(JsonValue::as_u64)
                        .and_then(|v| u32::try_from(v).ok())
                        .unwrap_or(1);
                    let detail = item
                        .get("detail")
                        .and_then(JsonValue::as_str)
                        .map(str::to_owned);
                    Some(IdeCompletionItem {
                        label,
                        kind,
                        detail,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Computes scope-checked workspace rename edits at UTF-16 `(line, character)`.
pub fn rename_at(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
    new_name: &str,
) -> Result<BTreeMap<String, Vec<IdeTextEdit>>, DiagnosticBag> {
    let Some((server, uri)) = open_memory_lsp(files, file) else {
        return Err(DiagnosticBag::new().with(Diagnostic::error(
            DiagnosticCode::from_static("E03005"),
            Span::new(file, 1, 1, ByteRange::new(0, 0)),
            "failed to open virtual workspace",
        )));
    };
    let val = server
        .query_rename(&uri, line, character, new_name)
        .map_err(|(_, msg)| {
            DiagnosticBag::new().with(Diagnostic::error(
                DiagnosticCode::from_static("E02104"),
                Span::new(file, line + 1, character + 1, ByteRange::new(0, 0)),
                msg,
            ))
        })?;
    Ok(parse_changes_map(val.get("changes")))
}

/// Computes quick-fix code actions overlapping the given UTF-16 range.
#[must_use]
pub fn code_actions_at(
    files: &BTreeMap<String, String>,
    file: &str,
    start_line: usize,
    start_character: usize,
    end_line: usize,
    end_character: usize,
) -> Vec<IdeCodeAction> {
    let Some((server, uri)) = open_memory_lsp(files, file) else {
        return Vec::new();
    };
    let val = server.query_code_actions(&uri, start_line, start_character, end_line, end_character);
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let title = item.get("title").and_then(JsonValue::as_str)?.to_owned();
                    let kind = item
                        .get("kind")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("quickfix")
                        .to_owned();
                    let edits = parse_changes_map(item.get("edit").and_then(|e| e.get("changes")));
                    Some(IdeCodeAction { title, kind, edits })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Inlay type hint returned by [`inlay_hints_at`] (Emet ADR 0080).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeInlayHint {
    /// Zero-based line and UTF-16 character where the hint is drawn.
    pub position: IdePosition,
    /// `:: ` and the type, cut to 40 characters with `…` when longer.
    pub label: String,
    /// The label before cutting, present only when the label was cut.
    pub tooltip: Option<String>,
}

/// Computes inlay type hints for local binders whose position lies in the given
/// UTF-16 range, both ends included (Emet ADR 0080).
#[must_use]
pub fn inlay_hints_at(
    files: &BTreeMap<String, String>,
    file: &str,
    start_line: usize,
    start_character: usize,
    end_line: usize,
    end_character: usize,
) -> Vec<IdeInlayHint> {
    let Some((server, uri)) = open_memory_lsp(files, file) else {
        return Vec::new();
    };
    let val = server.query_inlay_hints(&uri, start_line, start_character, end_line, end_character);
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let position = parse_pos(item.get("position")?)?;
                    let label = item.get("label").and_then(JsonValue::as_str)?.to_owned();
                    let tooltip = item
                        .get("tooltip")
                        .and_then(JsonValue::as_str)
                        .map(str::to_owned);
                    Some(IdeInlayHint {
                        position,
                        label,
                        tooltip,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn strip_mem_prefix(uri: &str) -> String {
    uri.strip_prefix("mem:///")
        .or_else(|| uri.strip_prefix("file://"))
        .unwrap_or(uri)
        .to_owned()
}

fn parse_pos(val: &JsonValue) -> Option<IdePosition> {
    let line = usize::try_from(val.get("line")?.as_u64()?).ok()?;
    let character = usize::try_from(val.get("character")?.as_u64()?).ok()?;
    Some(IdePosition { line, character })
}

fn parse_range(val: &JsonValue) -> Option<IdeRange> {
    Some(IdeRange {
        start: parse_pos(val.get("start")?)?,
        end: parse_pos(val.get("end")?)?,
    })
}

fn parse_location(val: &JsonValue) -> Option<IdeLocation> {
    let uri = val.get("uri").and_then(JsonValue::as_str)?;
    let range = parse_range(val.get("range")?)?;
    Some(IdeLocation {
        file: strip_mem_prefix(uri),
        range,
    })
}

fn parse_annotation_value_json(val: &JsonValue) -> Option<AnnotationValue> {
    match val {
        JsonValue::Null => Some(AnnotationValue::Unit),
        JsonValue::Bool(b) => Some(AnnotationValue::Bool(*b)),
        JsonValue::Number(raw) => BigInt::from_decimal(raw).ok().map(AnnotationValue::Int),
        JsonValue::String(s) => Some(AnnotationValue::String(s.clone())),
        JsonValue::Array(xs) => xs
            .iter()
            .map(parse_annotation_value_json)
            .collect::<Option<Vec<_>>>()
            .map(AnnotationValue::List),
        JsonValue::Object(_) => {
            if let Some(s) = val.get("$int").and_then(JsonValue::as_str) {
                return BigInt::from_decimal(s).ok().map(AnnotationValue::Int);
            }
            if let Some(s) = val.get("$rat").and_then(JsonValue::as_str) {
                if let Some((num_s, den_s)) = s.split_once('/') {
                    let num = BigInt::from_decimal(num_s.trim()).ok()?;
                    let den = BigNat::from_decimal(den_s.trim()).ok()?;
                    return BigRat::new(num, den).ok().map(AnnotationValue::Rat);
                }
                if let Some(rest) = s.strip_prefix('-') {
                    return BigRat::from_literal(rest)
                        .ok()
                        .map(|r| AnnotationValue::Rat(r.negate()));
                }
                return BigRat::from_literal(s).ok().map(AnnotationValue::Rat);
            }
            if let Some(s) = val.get("$char").and_then(JsonValue::as_str) {
                let mut chars = s.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    return Some(AnnotationValue::Char(c));
                }
                return None;
            }
            if let Some(s) = val.get("$symbol").and_then(JsonValue::as_str) {
                return Some(AnnotationValue::Symbol(s.to_owned()));
            }
            if let Some(s) = val.get("$ident").and_then(JsonValue::as_str) {
                return Some(AnnotationValue::Ident(s.to_owned()));
            }
            if let Some(arr) = val.get("$tuple").and_then(JsonValue::as_array) {
                return arr
                    .iter()
                    .map(parse_annotation_value_json)
                    .collect::<Option<Vec<_>>>()
                    .map(AnnotationValue::Tuple);
            }
            None
        }
    }
}

fn parse_annotation_info(val: &JsonValue) -> Option<AnnotationInfo> {
    let name = val.get("name").and_then(JsonValue::as_str)?.to_owned();
    let args = val
        .get("args")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let key = match a.get("key") {
                        None | Some(JsonValue::Null) => None,
                        Some(v) => Some(v.as_str()?.to_owned()),
                    };
                    let key_quoted = a
                        .get("key_quoted")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false);
                    let value = parse_annotation_value_json(a.get("value")?)?;
                    Some(AnnotationArg {
                        key,
                        key_quoted,
                        value,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(AnnotationInfo { name, args })
}

fn parse_doc_symbol(val: &JsonValue) -> Option<IdeDocumentSymbol> {
    let name = val.get("name").and_then(JsonValue::as_str)?.to_owned();
    let detail = val
        .get("detail")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let kind = val
        .get("kind")
        .and_then(JsonValue::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let range = parse_range(val.get("range")?)?;
    let selection_range = parse_range(val.get("selectionRange")?)?;
    let children = val
        .get("children")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().filter_map(parse_doc_symbol).collect())
        .unwrap_or_default();
    let annotations = val
        .get("annotations")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().filter_map(parse_annotation_info).collect())
        .unwrap_or_default();
    Some(IdeDocumentSymbol {
        name,
        detail,
        kind,
        range,
        selection_range,
        children,
        annotations,
    })
}

fn parse_changes_map(changes: Option<&JsonValue>) -> BTreeMap<String, Vec<IdeTextEdit>> {
    let mut out = BTreeMap::new();
    let Some(JsonValue::Object(entries)) = changes else {
        return out;
    };
    for (uri, edits_val) in entries {
        if let Some(arr) = edits_val.as_array() {
            let edits: Vec<IdeTextEdit> = arr
                .iter()
                .filter_map(|e| {
                    let range = parse_range(e.get("range")?)?;
                    let new_text = e.get("newText").and_then(JsonValue::as_str)?.to_owned();
                    Some(IdeTextEdit { range, new_text })
                })
                .collect();
            out.insert(strip_mem_prefix(uri), edits);
        }
    }
    out
}
