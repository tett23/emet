//! Embeddable library facade (`emet::embed`), host extension registry,
//! pure IDE query API (ADR 0024), and `mimoid` AOT compilation API (ADR 0025).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use crate::compiler::mcore::{
    CoreAltTag, CoreExpr, CoreFunc, CoreProgram, LoweredPackage, OptimizationStats, Purity,
    mangle_module_symbol, optimize_mcore,
};
use crate::compiler::mcore_ir::{compile_source_to_mcore_ir, lower_core_to_mcore_ir_with_haskell};
use crate::compiler::{
    BuildConfig as IrBuildConfig, TargetTriple, compile_mcore_bytes_with_mimoid,
    emit_mcore_ir_from_project_modules_with_haskell, emit_package_mcore_ir_with_provider,
    lower_parsed_modules_with_res_and_haskell, map_mimoid_error,
};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::effects::{BUILTIN_HOST_OPS, BUILTIN_TEST_OPS, is_protected_host_effect};
use crate::eval::{
    DEFAULT_STEP_LIMIT, EvalConfig, EvalOutcome, EvalResult, HostEffectHandler, ImportedEvalModule,
    KeptProgram, ResolvedEvalImport, Value, eval_modules_with_host_and_entry,
};
use crate::ffi::parse_rat_str;
use crate::fmt::format_source;
use crate::json::JsonValue;
use crate::lint::lint_project_with_provider_and_host_options as lint_project_provider_impl;
use crate::lsp::LspServer;
use crate::manifest::EmetManifest;
use crate::module::{ImportItems, ModuleId, PackageOrigin, ProjectResolution};
use crate::numeric::{BigInt, StepLimit};
use crate::profiler::{CompilePipelineProfile, ProfileTimer};
use crate::syntax::{
    Annotation, CtorKind, DataCtor, Decl, EqBody, Expr, FunEq, GuardCond,
    ImportItems as SyntaxImportItems, ImportTarget, Module, Pattern, Spanned, TypeExpr, TypeParam,
    VisibilitySpec, WhereItem, parse_module_recover,
};
use crate::typesys::{
    DeclaredTy, DeclaredTypes, EffRow, ResolvedClassSites, RowTail, Ty, TypeCheckArtifacts,
    check_project_modules_with_provider_overlay_and_host,
    check_project_modules_with_provider_overlay_host_options_profile_and_parallel,
    format_scheme_for_hover,
};

use crate::vfs::normalize_mem_relative;

pub use crate::syntax::{AnnotationArg, AnnotationValue};
pub use crate::vfs::{MemorySourceProvider, OsSourceProvider, SourceProvider};
pub use mimoid::{
    AbiCtorSig, AbiFuncSig, AbiManifest, ConcurrencyMode, HostDispatchMode, MeteringMode,
    ResourceLimits, TrapMode, ValType as MimoidValType,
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

/// Static constraints enforced on the reachable compilation closure (ADR 0095).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompileConstraints {
    pub forbid_effects: bool,
    pub forbid_host_imports: bool,
    pub forbid_recursion: bool,
    pub forbid_lazy: bool,
}

impl CompileConstraints {
    /// Returns `true` when at least one compilation constraint is active.
    #[must_use]
    pub const fn any_enabled(self) -> bool {
        self.forbid_effects || self.forbid_host_imports || self.forbid_recursion || self.forbid_lazy
    }
}

/// Options controlling embedded compilation of a [`LoadedProgram`] via `mimoid` (ADR 0025).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedCompileOptions {
    pub target: TargetTriple,
    pub emit: EmbedEmitKind,
    pub optimize: bool,
    pub tail_call: bool,
    pub concurrency: ConcurrencyMode,
    pub limits: ResourceLimits,
    pub host_import_module: String,
    pub host_dispatch: HostDispatchMode,
    pub symbol_prefix: Option<String>,
    pub enable_profiling: bool,
    pub entry_exports: Option<Vec<String>>,
    pub constraints: CompileConstraints,
}

impl Default for EmbedCompileOptions {
    fn default() -> Self {
        Self {
            target: TargetTriple::Wasm32UnknownUnknown,
            emit: EmbedEmitKind::Auto,
            optimize: true,
            tail_call: true,
            concurrency: ConcurrencyMode::SingleThread,
            limits: ResourceLimits::default(),
            host_import_module: "golem_host".to_owned(),
            host_dispatch: HostDispatchMode::ContextTable,
            symbol_prefix: None,
            enable_profiling: false,
            entry_exports: None,
            constraints: CompileConstraints::default(),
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
        /// The module that declares the type (Emet ADR 0184), as in [`DataTypeInfo::module`].
        /// `None` for the types of the language, the host and Haskell, and for a type that
        /// was not resolved.
        origin: Option<String>,
    },
    QualCon {
        /// The qualifier that the source writes.
        module: Vec<String>,
        name: String,
        args: Vec<TypeStruct>,
        /// The module that declares the type, as in [`TypeStruct::Con`].
        origin: Option<String>,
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

/// A `data` or `newtype` declaration that is not `private`, in the package of the entry
/// (Emet ADR 0184).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataTypeInfo {
    pub name: String,
    /// The identifier of the module, which the values of the type also have.
    pub module: String,
    /// The file with the declaration, as the host named it.
    pub file: String,
    pub visibility: String,
    pub declaration_line: usize,
    pub params: Vec<String>,
    pub constructors: Vec<ConstructorInfo>,
}

/// A constructor of a [`DataTypeInfo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstructorInfo {
    pub name: String,
    pub fields: Vec<ConstructorFieldInfo>,
    /// The type of the values that the constructor makes.
    pub result: TypeStruct,
}

/// A field of a [`ConstructorInfo`]. Only the field of a record has a name and a visibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstructorFieldInfo {
    pub name: Option<String>,
    pub visibility: Option<String>,
    pub ty: TypeStruct,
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
        self.load_project_with_parallel_parse(root_dir, provider, true)
    }

    /// Loads, resolves, and statically typechecks an `emet.toml` project via `provider`,
    /// with explicit control over parallel multi-module parsing (ADR 0098).
    pub fn load_project_with_parallel_parse(
        &self,
        root_dir: &Path,
        provider: &dyn SourceProvider,
        parallel_parse: bool,
    ) -> Result<LoadedProgram, DiagnosticBag> {
        let checked = check_project_modules_with_provider_overlay_host_options_profile_and_parallel(
            root_dir,
            &BTreeMap::new(),
            provider,
            &self.host_modules,
            self.eval_config.closure_only,
            self.eval_config.allowed_effects.as_ref(),
            None,
            parallel_parse,
            &[],
        );
        if checked.bag.has_errors(false) || checked.resolution.topological_order.is_none() {
            return Err(checked.bag);
        }

        let types = DeclaredTypes::new(&checked, &self.host_modules);
        let data_types = data_types_of(&types);
        let entry = &checked.resolution.entry_module;
        let exports = checked
            .parsed
            .get(entry)
            .map(|(file, source, module)| {
                let artifacts = checked.artifacts.get(entry);
                extract_exports_from_module(file, source, module, artifacts, Some((&types, entry)))
            })
            .unwrap_or_default();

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
                } else if !matches!(dep_id.package, PackageOrigin::Std | PackageOrigin::HsStd)
                    && reachable_non_empty.insert(dep_id.clone())
                {
                    work.push(dep_id.clone());
                }
            }
        }

        let mut imported = Vec::new();
        for mod_id in order {
            if *mod_id == entry_id
                || matches!(
                    mod_id.package,
                    PackageOrigin::Std | PackageOrigin::HsStd | PackageOrigin::Host
                )
                || !reachable_non_empty.contains(mod_id)
            {
                continue;
            }
            let Some(m) = parsed_modules.get(mod_id) else {
                continue;
            };
            imported.push(ImportedEvalModule {
                import_all: entry_import_all.contains(mod_id),
                import_named: entry_import_named.get(mod_id).cloned(),
                ..imported_eval_module(&res, mod_id, m.clone(), &host_names)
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

        Ok(LoadedProgram {
            manifest: res.manifest.clone(),
            resolution: res,
            parsed_modules,
            resolved_class_sites: checked.resolved_class_sites,
            compiled_haskell: checked.compiled_haskell,
            entry_module,
            imported,
            host_modules: active_host_modules,
            host_handler: self.host_handler.clone(),
            eval_config: self.eval_config.clone(),
            exports,
            data_types,
            diagnostics: checked.bag,
            lowered: KeptProgram::default(),
        })
    }

    /// Convenience wrapper that loads an in-memory project map via [`MemorySourceProvider`].
    pub fn load_memory_project(
        &self,
        files: &BTreeMap<String, String>,
    ) -> Result<LoadedProgram, DiagnosticBag> {
        self.load_memory_project_with_parallel_parse(files, true)
    }

    /// Convenience wrapper that loads an in-memory project map via [`MemorySourceProvider`]
    /// with explicit control over parallel multi-module parsing (ADR 0098).
    pub fn load_memory_project_with_parallel_parse(
        &self,
        files: &BTreeMap<String, String>,
        parallel_parse: bool,
    ) -> Result<LoadedProgram, DiagnosticBag> {
        let mem = MemorySourceProvider::from_files(files.clone()).map_err(|msg| {
            DiagnosticBag::new().with(Diagnostic::error(
                DiagnosticCode::from_static("E03005"),
                Span::new("<memory>", 1, 1, ByteRange::new(0, 0)),
                msg,
            ))
        })?;
        let mut program =
            self.load_project_with_parallel_parse(Path::new(""), &mem, parallel_parse)?;
        name_files_as_given(&mut program.data_types, files);
        Ok(program)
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
        let (exports, _, bag) = self.query_declarations(files, file);
        (exports, bag)
    }

    /// Queries the public data types of the package of an in-memory project, with the same
    /// arguments as [`Self::query_exports`] (Emet ADR 0184). The entry is the one of
    /// `emet.toml`, whatever `file` is.
    #[must_use]
    pub fn query_data_types(
        &self,
        files: &BTreeMap<String, String>,
        file: &str,
    ) -> (Vec<DataTypeInfo>, DiagnosticBag) {
        let (_, data_types, bag) = self.query_declarations(files, file);
        (data_types, bag)
    }

    /// The public functions of `file` and the public data types of the package.
    pub(crate) fn query_declarations(
        &self,
        files: &BTreeMap<String, String>,
        file: &str,
    ) -> (Vec<ExportInfo>, Vec<DataTypeInfo>, DiagnosticBag) {
        let Ok(mem) = MemorySourceProvider::from_files(files.clone()) else {
            return (
                Vec::new(),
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
        let types = DeclaredTypes::new(&checked, &self.host_modules);
        let mut data_types = data_types_of(&types);
        name_files_as_given(&mut data_types, files);
        let clean = file.trim_start_matches("./").trim_start_matches('/');
        let is_file = |label: &str| {
            label.trim_start_matches("./").trim_start_matches('/') == clean || label == file
        };
        for (mod_id, (label, src, module)) in &checked.parsed {
            if is_file(label) {
                let art = checked.artifacts.get(mod_id);
                let exports =
                    extract_exports_from_module(label, src, module, art, Some((&types, mod_id)));
                return (exports, data_types, checked.bag);
            }
        }
        if let Some(src) = files.get(file).or_else(|| files.get(clean)) {
            let mut recovered = DiagnosticBag::new();
            let scope = types
                .package_modules()
                .find(|(_, m)| is_file(&m.file))
                .map(|(id, _)| (&types, id));
            let exports = parse_module_recover(file, src, &mut recovered)
                .map(|m| extract_exports_from_module(file, src, &m, None, scope))
                .unwrap_or_default();
            let mut bag = checked.bag;
            bag.extend_bag(recovered);
            return (exports, data_types, bag);
        }
        (Vec::new(), data_types, checked.bag)
    }

    /// Queries public exports from a standalone source buffer using [`Decl::TypeSig`] syntax.
    #[must_use]
    pub fn query_exports_source(
        &self,
        file: &str,
        source: &str,
    ) -> (Vec<ExportInfo>, DiagnosticBag) {
        let (exports, _, bag) = Self::source_declarations(file, source);
        (exports, bag)
    }

    /// The public functions and data types of a source that stands alone, by its syntax.
    pub(crate) fn source_declarations(
        file: &str,
        source: &str,
    ) -> (Vec<ExportInfo>, Vec<DataTypeInfo>, DiagnosticBag) {
        let mut bag = DiagnosticBag::new();
        let Some(module) = parse_module_recover(file, source, &mut bag) else {
            return (Vec::new(), Vec::new(), bag);
        };
        let types = DeclaredTypes::of_source(file, source, &module);
        let entry = ModuleId::root(PackageOrigin::Current);
        let exports =
            extract_exports_from_module(file, source, &module, None, Some((&types, &entry)));
        (exports, data_types_of(&types), bag)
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
            concurrency: opts.concurrency,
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

/// The evaluation input for `module`, with its imports resolved. The entry names that
/// an [`EmbedEngine`] program imports from it are left out.
pub(crate) fn imported_eval_module(
    res: &ProjectResolution,
    mod_id: &ModuleId,
    module: Module,
    host_names: &BTreeSet<String>,
) -> ImportedEvalModule {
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
            if let Some(target_id) = res.resolve_import_target(mod_id, imp, host_names) {
                let syn_items = match &imp.items {
                    ImportItems::Module => SyntaxImportItems::Module,
                    ImportItems::All => SyntaxImportItems::All,
                    ImportItems::Named(list) => {
                        SyntaxImportItems::Named(list.iter().map(|(n, _)| n.clone()).collect())
                    }
                    ImportItems::Empty => SyntaxImportItems::Empty,
                };
                resolved_imports.push(ResolvedEvalImport {
                    target_key: target_id.to_string(),
                    items: syn_items,
                    qualified: imp.relative_path.is_none(),
                });
            }
        }
    }
    ImportedEvalModule {
        module_key: mod_id.to_string(),
        aliases,
        module,
        import_all: false,
        import_named: None,
        export_unqualified: false,
        resolved_imports,
    }
}

/// Checked, ready-to-execute multi-module Emet program loaded by [`EmbedEngine`].
#[derive(Clone)]
pub struct LoadedProgram {
    manifest: EmetManifest,
    resolution: ProjectResolution,
    parsed_modules: BTreeMap<ModuleId, Module>,
    resolved_class_sites: BTreeMap<String, ResolvedClassSites>,
    compiled_haskell: crate::haskell_import::CompiledHaskellBundle,
    entry_module: Module,
    imported: Vec<ImportedEvalModule>,
    host_modules: Vec<HostModuleSpec>,
    host_handler: Option<Arc<dyn HostEffectHandler + Send + Sync>>,
    eval_config: EvalConfig,
    exports: Vec<ExportInfo>,
    data_types: Vec<DataTypeInfo>,
    /// What the check reported, without an error.
    diagnostics: DiagnosticBag,
    lowered: KeptProgram,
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

    /// Returns the public data types of the package of the entry module, which were found when
    /// the program was loaded (Emet ADR 0184).
    #[must_use]
    pub fn data_types(&self) -> &[DataTypeInfo] {
        &self.data_types
    }

    /// Returns the warnings and notices of the check of the program.
    #[must_use]
    pub const fn diagnostics(&self) -> &DiagnosticBag {
        &self.diagnostics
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

    /// Returns the parsed AST modules keyed by [`ModuleId`].
    #[must_use]
    pub const fn parsed_modules(&self) -> &BTreeMap<ModuleId, Module> {
        &self.parsed_modules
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
            Some(&self.lowered),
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
        emit_mcore_ir_from_project_modules_with_haskell(
            &self.resolution,
            &self.parsed_modules,
            &self.resolved_class_sites,
            &self.host_modules,
            Some(&self.compiled_haskell),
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
            concurrency: opts.concurrency,
            ..mimoid::CompileOptions::default()
        };

        let total_timer = opts.enable_profiling.then(ProfileTimer::start);
        let lower_timer = opts.enable_profiling.then(ProfileTimer::start);
        let mut lowered = lower_parsed_modules_with_res_and_haskell(
            &self.resolution,
            &self.parsed_modules,
            &self.resolved_class_sites,
            Some(&self.compiled_haskell),
        )?;

        let entry_file = self
            .resolution
            .module_files
            .get(&self.resolution.entry_module)
            .map_or("src/main.emet", String::as_str);

        let closure_roots = match opts.entry_exports.as_deref() {
            Some(names) => Some(validate_entry_exports(&lowered.program, entry_file, names)?),
            None => None,
        };
        if let Some(roots) = &closure_roots {
            prune_lowered_package(&mut lowered, roots, true);
        }

        if opts.constraints.any_enabled() {
            let check_roots = closure_roots.clone().unwrap_or_else(|| {
                let pub_roots: BTreeSet<String> = lowered
                    .program
                    .funcs
                    .iter()
                    .filter(|f| f.is_pub)
                    .map(|f| f.name.clone())
                    .collect();
                if pub_roots.is_empty() {
                    lowered
                        .program
                        .funcs
                        .iter()
                        .map(|f| f.name.clone())
                        .collect()
                } else {
                    pub_roots
                }
            });
            check_compile_constraints(
                &lowered.program,
                &check_roots,
                &self.resolution,
                &self.parsed_modules,
                &self.host_modules,
                entry_file,
                opts.constraints,
            )?;
        }

        let opt_stats = if opts.optimize {
            let stats = optimize_mcore(&mut lowered.program);
            if let Some(roots) = &closure_roots {
                prune_lowered_package(&mut lowered, roots, true);
            }
            stats
        } else {
            OptimizationStats::default()
        };
        let mcore_lower_and_opt_us = lower_timer.as_ref().map_or(0, ProfileTimer::elapsed_us);

        let encode_timer = opts.enable_profiling.then(ProfileTimer::start);
        let emit = match opts.emit {
            EmbedEmitKind::Auto => crate::compiler::EmitKind::Auto,
            EmbedEmitKind::Exe => crate::compiler::EmitKind::Exe,
            EmbedEmitKind::Obj => crate::compiler::EmitKind::Obj,
            EmbedEmitKind::StaticLib => crate::compiler::EmitKind::StaticLib,
            EmbedEmitKind::SharedLib => crate::compiler::EmitKind::SharedLib,
        };
        let mut frontend = lower_core_to_mcore_ir_with_haskell(
            &lowered.program,
            &lowered.func_constraints,
            &self.host_modules,
            lowered.exports(crate::compiler::printed_end(opts.target, emit)),
            Some(&lowered.compiled_haskell),
        )?;
        crate::compiler::backend_support::check_backend_support(
            &mut frontend,
            &lowered.references,
        )?;
        let mcor_bytes = frontend.to_binary_bytes()?;
        let mcore_ir_encode_us = encode_timer.as_ref().map_or(0, ProfileTimer::elapsed_us);

        let backend_timer = opts.enable_profiling.then(ProfileTimer::start);
        let out = compile_mcore_bytes_with_mimoid(&mcor_bytes, &mimoid_opts)?;
        let backend_total_us = backend_timer.as_ref().map_or(0, ProfileTimer::elapsed_us);

        let profile = total_timer.map(|tt| {
            let mut prof = CompilePipelineProfile::default();
            prof.frontend_timings_us.mcore_lower_and_opt_us = mcore_lower_and_opt_us;
            prof.frontend_timings_us.mcore_ir_encode_us = mcore_ir_encode_us;
            prof.frontend_timings_us.backend_total_us = backend_total_us;
            prof.frontend_timings_us.total_us = tt.elapsed_us();
            prof.frontend_ir.modules_count = self.parsed_modules.len();
            prof.frontend_ir.decls_count =
                self.parsed_modules.values().map(|m| m.decls.len()).sum();
            prof.frontend_ir.mcore_funcs = lowered.program.funcs.len();
            prof.frontend_ir.mcore_ctors = lowered.program.ctors.len();
            prof.frontend_ir.mcor_bytes = mcor_bytes.len();
            prof.frontend_ir.optimization_stats = opt_stats;
            prof.mimoid = out.profile.clone();
            prof
        });

        Ok(CompiledProgramArtifact {
            target: opts.target,
            artifact: out.artifact,
            wasm: out.wasm,
            mcore_ir: mcor_bytes,
            abi: out.abi,
            profile,
        })
    }
}

/// The modules of the program and the one among them that a type is written in.
type TypeScope<'a> = Option<(&'a DeclaredTypes<'a>, &'a ModuleId)>;

/// The identifier of the module that declares the type `name` with the qualifier `quals`.
fn origin_of(scope: TypeScope<'_>, quals: &[String], name: &str) -> Option<String> {
    let (types, module) = scope?;
    types
        .data_module(module, quals, name)
        .map(|id| id.to_string())
}

/// The line of the declaration at `span`.
fn declaration_line(file: &str, src: &str, span: ByteRange) -> usize {
    if src.is_empty() {
        1
    } else {
        Span::from_source(file, src, span.start, span.end).line
    }
}

/// Names the files of `data_types` by the keys of `files`, which may write a path in another
/// way than the project does.
fn name_files_as_given(data_types: &mut [DataTypeInfo], files: &BTreeMap<String, String>) {
    for data_type in data_types {
        if files.contains_key(&data_type.file) {
            continue;
        }
        let given = files.keys().find(|key| {
            normalize_mem_relative(Path::new(key), false).is_ok_and(|path| path == data_type.file)
        });
        if let Some(given) = given {
            data_type.file.clone_from(given);
        }
    }
}

/// The public data types of the package of the entry, by the identifier of the module and
/// then in the order of the declarations.
fn data_types_of(types: &DeclaredTypes<'_>) -> Vec<DataTypeInfo> {
    let modules: BTreeMap<String, _> = types
        .package_modules()
        .map(|(id, module)| (id.to_string(), (id, module)))
        .collect();
    let mut out = Vec::new();
    for (name, (id, module)) in modules {
        for decl in &module.ast.decls {
            if let Decl::Data {
                vis,
                name: type_name,
                params,
                ctors,
                ..
            } = &decl.node
                && *vis != VisibilitySpec::Private
            {
                out.push(DataTypeInfo {
                    name: type_name.clone(),
                    module: name.clone(),
                    file: module.file.to_string(),
                    visibility: vis.to_string(),
                    declaration_line: declaration_line(&module.file, module.source, decl.span),
                    params: params.iter().map(|p| p.name.clone()).collect(),
                    constructors: ctors
                        .iter()
                        .map(|ctor| constructor_info(types, id, type_name, params, &ctor.node))
                        .collect(),
                });
            }
        }
    }
    out
}

fn constructor_info(
    types: &DeclaredTypes<'_>,
    module: &ModuleId,
    type_name: &str,
    params: &[TypeParam],
    ctor: &DataCtor,
) -> ConstructorInfo {
    let (field_types, result) =
        if let Some((fields, result)) = types.constructor(module, type_name, params, &ctor.kind) {
            let fields = fields.iter().map(declared_to_type_struct).collect();
            (fields, declared_to_type_struct(&result))
        } else {
            let scope = Some((types, module));
            let field = |ty: &Spanned<TypeExpr>| type_expr_to_type_struct(&ty.node, scope);
            let result = TypeStruct::Con {
                name: type_name.to_owned(),
                args: params
                    .iter()
                    .map(|p| TypeStruct::Var {
                        name: p.name.clone(),
                    })
                    .collect(),
                origin: Some(module.to_string()),
            };
            match &ctor.kind {
                CtorKind::Positional(tys) => (tys.iter().map(field).collect(), result),
                CtorKind::Record(fields) => {
                    (fields.iter().map(|f| field(&f.node.ty)).collect(), result)
                }
                CtorKind::Gadt(ty) => {
                    let (fields, result, ..) = extract_export_parts_from_type_expr(&ty.node, scope);
                    (fields, result)
                }
            }
        };
    let names: Vec<_> = match &ctor.kind {
        CtorKind::Record(fields) => fields.iter().map(|f| Some(&f.node)).collect(),
        _ => vec![None; field_types.len()],
    };
    ConstructorInfo {
        name: ctor.name.clone(),
        fields: names
            .into_iter()
            .zip(field_types)
            .map(|(field, ty)| ConstructorFieldInfo {
                name: field.map(|f| f.name.clone()),
                visibility: field.map(|f| f.vis.to_string()),
                ty,
            })
            .collect(),
        result,
    }
}

fn declared_to_type_struct(ty: &DeclaredTy) -> TypeStruct {
    let mut out = ty_to_type_struct(&ty.plain);
    adopt_origins(&mut out, &ty_to_type_struct(&ty.declared));
    out
}

/// Gives the type constructors of `ty` the origins of those of `declared`, which is the same
/// type with the names of the modules.
fn adopt_origins(ty: &mut TypeStruct, declared: &TypeStruct) {
    use TypeStruct::{App, Arrow, Con, List, QualCon, Tuple};
    let adopt_all = |types: &mut [TypeStruct], declared: &[TypeStruct]| {
        for (ty, declared) in types.iter_mut().zip(declared) {
            adopt_origins(ty, declared);
        }
    };
    match (ty, declared) {
        (
            Con { args, origin, .. } | QualCon { args, origin, .. },
            Con {
                args: declared_args,
                origin: declared_origin,
                ..
            }
            | QualCon {
                args: declared_args,
                origin: declared_origin,
                ..
            },
        ) => {
            origin.clone_from(declared_origin);
            adopt_all(args, declared_args);
        }
        (List { elem }, List { elem: declared }) => adopt_origins(elem, declared),
        (Tuple { elems }, Tuple { elems: declared }) => adopt_all(elems, declared),
        (
            Arrow { param, ret, .. },
            Arrow {
                param: declared_param,
                ret: declared_ret,
                ..
            },
        ) => {
            adopt_origins(param, declared_param);
            adopt_origins(ret, declared_ret);
        }
        (
            App { head, args },
            App {
                head: declared_head,
                args: declared_args,
            },
        ) => {
            adopt_origins(head, declared_head);
            adopt_all(args, declared_args);
        }
        _ => {}
    }
}

fn extract_exports_from_module(
    file: &str,
    src: &str,
    module: &Module,
    artifacts: Option<&TypeCheckArtifacts>,
    scope: TypeScope<'_>,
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
            let (signature, params, return_type, effects, open_row) = if let Some(scheme) =
                artifacts.and_then(|a| a.top_level_schemes.get(name))
            {
                let (mut params, mut ret, effs, open) = extract_export_parts_from_ty(&scheme.ty);
                if let Some(declared) = scope.and_then(|(types, id)| types.signature(id, &ty.node))
                {
                    let (declared_params, declared_ret, ..) =
                        extract_export_parts_from_ty(&declared);
                    for (param, declared) in params.iter_mut().zip(&declared_params) {
                        adopt_origins(param, declared);
                    }
                    adopt_origins(&mut ret, &declared_ret);
                }
                (format_scheme_for_hover(scheme), params, ret, effs, open)
            } else {
                let (params, ret, effs, open) =
                    extract_export_parts_from_type_expr(&ty.node, scope);
                (format_type_expr_fallback(&ty.node), params, ret, effs, open)
            };
            let arity = arity_map
                .get(name)
                .copied()
                .unwrap_or_else(|| count_type_arrows(&ty.node));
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
                declaration_line: declaration_line(file, src, decl.span),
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
    scope: TypeScope<'_>,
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
                params.push(type_expr_to_type_struct(&param.node, scope));
                if let Some(row) = effect {
                    collect_eff_row_expr_parts(row, &mut effects, &mut open_row);
                }
                ty = &ret.node;
            }
            other => {
                return (
                    params,
                    type_expr_to_type_struct(other, scope),
                    effects,
                    open_row,
                );
            }
        }
    }
}

/// The type constructor `raw`, which may be a [`declared_name`](crate::typesys::declared_name).
fn split_dotted_con(raw: &str, args: Vec<TypeStruct>) -> TypeStruct {
    let (raw, origin) = raw.split_once('@').map_or((raw, None), |(name, module)| {
        (name, Some(module.to_owned()))
    });
    if let Some((prefix, last)) = raw.rsplit_once('.') {
        TypeStruct::QualCon {
            module: prefix.split('.').map(str::to_owned).collect(),
            name: last.to_owned(),
            args,
            origin,
        }
    } else {
        TypeStruct::Con {
            name: raw.to_owned(),
            args,
            origin,
        }
    }
}

fn ty_to_type_struct(ty: &Ty) -> TypeStruct {
    match ty {
        Ty::Unit => TypeStruct::Unit,
        Ty::Nat => TypeStruct::Con {
            name: "Nat".to_owned(),
            args: Vec::new(),
            origin: None,
        },
        Ty::Int => TypeStruct::Con {
            name: "Int".to_owned(),
            args: Vec::new(),
            origin: None,
        },
        Ty::Rat => TypeStruct::Con {
            name: "Rat".to_owned(),
            args: Vec::new(),
            origin: None,
        },
        Ty::Floating(width) => TypeStruct::Con {
            name: width.name().to_owned(),
            args: Vec::new(),
            origin: None,
        },
        Ty::Bool => TypeStruct::Con {
            name: "Bool".to_owned(),
            args: Vec::new(),
            origin: None,
        },
        Ty::Char => TypeStruct::Con {
            name: "Char".to_owned(),
            args: Vec::new(),
            origin: None,
        },
        Ty::String => TypeStruct::Con {
            name: "String".to_owned(),
            args: Vec::new(),
            origin: None,
        },
        Ty::Symbol => TypeStruct::Con {
            name: "Symbol".to_owned(),
            args: Vec::new(),
            origin: None,
        },
        Ty::List(elem) => TypeStruct::List {
            elem: Box::new(ty_to_type_struct(elem)),
        },
        Ty::Maybe(elem) => TypeStruct::Con {
            name: "Maybe".to_owned(),
            args: vec![ty_to_type_struct(elem)],
            origin: None,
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
            origin: None,
        },
        Ty::Lit(_) | Ty::Arith(..) | Ty::Lam { .. } | Ty::Row(_) | Ty::RecordRow(_) => {
            TypeStruct::Con {
                name: ty.to_string(),
                args: Vec::new(),
                origin: None,
            }
        }
        // The quantifier of a `forall` type is erased, as the type checker erases it
        // (Emet ADR 0076).
        Ty::Forall { body, .. } => ty_to_type_struct(body),
        Ty::SynApp { name, args } => TypeStruct::Con {
            name: name.clone(),
            args: args.iter().map(ty_to_type_struct).collect(),
            origin: None,
        },
    }
}

fn type_expr_to_type_struct(ty: &TypeExpr, scope: TypeScope<'_>) -> TypeStruct {
    match ty {
        TypeExpr::Unit => TypeStruct::Unit,
        TypeExpr::Con(name) => TypeStruct::Con {
            name: name.clone(),
            args: Vec::new(),
            origin: origin_of(scope, &[], name),
        },
        TypeExpr::QualifiedCon(segs) => {
            if let Some((last, prefix)) = segs.split_last() {
                if prefix.is_empty() {
                    TypeStruct::Con {
                        name: last.clone(),
                        args: Vec::new(),
                        origin: origin_of(scope, prefix, last),
                    }
                } else {
                    TypeStruct::QualCon {
                        module: prefix.to_vec(),
                        name: last.clone(),
                        args: Vec::new(),
                        origin: origin_of(scope, prefix, last),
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
                .map(|e| type_expr_to_type_struct(&e.node, scope))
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
                param: Box::new(type_expr_to_type_struct(&param.node, scope)),
                ret: Box::new(type_expr_to_type_struct(&ret.node, scope)),
                effects,
                open_row,
            }
        }
        TypeExpr::App(f, a) => {
            let mut args = vec![type_expr_to_type_struct(&a.node, scope)];
            let mut head = &f.node;
            while let TypeExpr::App(inf, ina) = head {
                args.push(type_expr_to_type_struct(&ina.node, scope));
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
                    origin: origin_of(scope, &[], name),
                },
                TypeExpr::QualifiedCon(segs) => {
                    if let Some((last, prefix)) = segs.split_last() {
                        TypeStruct::QualCon {
                            module: prefix.to_vec(),
                            name: last.clone(),
                            args,
                            origin: origin_of(scope, prefix, last),
                        }
                    } else {
                        TypeStruct::App {
                            head: Box::new(type_expr_to_type_struct(head, scope)),
                            args,
                        }
                    }
                }
                other => TypeStruct::App {
                    head: Box::new(type_expr_to_type_struct(other, scope)),
                    args,
                },
            }
        }
        TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Lazy(inner)
        | TypeExpr::Forall { ty: inner, .. }
        | TypeExpr::Refined { base: inner, .. } => type_expr_to_type_struct(&inner.node, scope),
        TypeExpr::IntLit(n) => TypeStruct::Con {
            name: n.to_string(),
            args: Vec::new(),
            origin: None,
        },
        TypeExpr::Lit(l) => TypeStruct::Con {
            name: l.to_string(),
            args: Vec::new(),
            origin: None,
        },
        TypeExpr::Arith { .. } | TypeExpr::RowArg(_) | TypeExpr::Record { .. } => TypeStruct::Con {
            name: format_type_expr_fallback(ty),
            args: Vec::new(),
            origin: None,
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

/// Optional host-module and policy configuration for in-memory IDE queries (ADR 0122).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IdeQueryOptions<'a> {
    pub host_modules: &'a [HostModuleSpec],
    pub closure_only: bool,
    pub allowed_effects: Option<&'a BTreeSet<String>>,
}

/// Runs full static type, effect, and scope lint checks on an in-memory project.
#[must_use]
pub fn lint_project(files: &BTreeMap<String, String>) -> DiagnosticBag {
    lint_project_with_options(files, IdeQueryOptions::default())
}

pub(crate) fn lint_project_with_options(
    files: &BTreeMap<String, String>,
    opts: IdeQueryOptions<'_>,
) -> DiagnosticBag {
    let Ok(mem) = MemorySourceProvider::from_files(files.clone()) else {
        return DiagnosticBag::new().with(Diagnostic::error(
            DiagnosticCode::from_static("E03005"),
            Span::new("<memory>", 1, 1, ByteRange::new(0, 0)),
            "invalid virtual project file path",
        ));
    };
    lint_project_provider_impl(
        Path::new(""),
        &mem,
        opts.host_modules,
        opts.closure_only,
        opts.allowed_effects,
    )
}

fn open_memory_lsp(
    files: &BTreeMap<String, String>,
    file: &str,
    opts: IdeQueryOptions<'_>,
) -> Option<(LspServer, String)> {
    let mem = MemorySourceProvider::from_files(files.clone()).ok()?;
    let mut server = LspServer::with_memory_provider(mem);
    server.set_host_options(opts.host_modules, opts.closure_only, opts.allowed_effects);
    server.open_memory_files(files);
    let clean = file.trim_start_matches("./").trim_start_matches('/');
    Some((server, format!("mem:///{clean}")))
}

/// Returns LSP-compatible UTF-16 delta-encoded semantic tokens for `file`.
#[must_use]
pub fn semantic_tokens(files: &BTreeMap<String, String>, file: &str) -> Vec<u32> {
    semantic_tokens_with_options(files, file, IdeQueryOptions::default())
}

pub(crate) fn semantic_tokens_with_options(
    files: &BTreeMap<String, String>,
    file: &str,
    opts: IdeQueryOptions<'_>,
) -> Vec<u32> {
    let Some((server, uri)) = open_memory_lsp(files, file, opts) else {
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
    document_symbols_with_options(files, file, IdeQueryOptions::default())
}

pub(crate) fn document_symbols_with_options(
    files: &BTreeMap<String, String>,
    file: &str,
    opts: IdeQueryOptions<'_>,
) -> Vec<IdeDocumentSymbol> {
    let Some((server, uri)) = open_memory_lsp(files, file, opts) else {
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
    hover_at_with_options(files, file, line, character, IdeQueryOptions::default())
}

pub(crate) fn hover_at_with_options(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
    opts: IdeQueryOptions<'_>,
) -> Option<IdeHover> {
    let (server, uri) = open_memory_lsp(files, file, opts)?;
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
    definition_at_with_options(files, file, line, character, IdeQueryOptions::default())
}

pub(crate) fn definition_at_with_options(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
    opts: IdeQueryOptions<'_>,
) -> Option<IdeLocation> {
    let (server, uri) = open_memory_lsp(files, file, opts)?;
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
    type_definition_at_with_options(files, file, line, character, IdeQueryOptions::default())
}

pub(crate) fn type_definition_at_with_options(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
    opts: IdeQueryOptions<'_>,
) -> Vec<IdeLocation> {
    let Some((server, uri)) = open_memory_lsp(files, file, opts) else {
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
    references_at_with_options(
        files,
        file,
        line,
        character,
        include_declaration,
        IdeQueryOptions::default(),
    )
}

pub(crate) fn references_at_with_options(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
    include_declaration: bool,
    opts: IdeQueryOptions<'_>,
) -> Vec<IdeLocation> {
    let Some((server, uri)) = open_memory_lsp(files, file, opts) else {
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
    completions_at_with_options(files, file, line, character, IdeQueryOptions::default())
}

pub(crate) fn completions_at_with_options(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
    opts: IdeQueryOptions<'_>,
) -> Vec<IdeCompletionItem> {
    let Some((server, uri)) = open_memory_lsp(files, file, opts) else {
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
    rename_at_with_options(
        files,
        file,
        line,
        character,
        new_name,
        IdeQueryOptions::default(),
    )
}

pub(crate) fn rename_at_with_options(
    files: &BTreeMap<String, String>,
    file: &str,
    line: usize,
    character: usize,
    new_name: &str,
    opts: IdeQueryOptions<'_>,
) -> Result<BTreeMap<String, Vec<IdeTextEdit>>, DiagnosticBag> {
    let Some((server, uri)) = open_memory_lsp(files, file, opts) else {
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
    code_actions_at_with_options(
        files,
        file,
        start_line,
        start_character,
        end_line,
        end_character,
        IdeQueryOptions::default(),
    )
}

pub(crate) fn code_actions_at_with_options(
    files: &BTreeMap<String, String>,
    file: &str,
    start_line: usize,
    start_character: usize,
    end_line: usize,
    end_character: usize,
    opts: IdeQueryOptions<'_>,
) -> Vec<IdeCodeAction> {
    let Some((server, uri)) = open_memory_lsp(files, file, opts) else {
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
    inlay_hints_at_with_options(
        files,
        file,
        start_line,
        start_character,
        end_line,
        end_character,
        IdeQueryOptions::default(),
    )
}

pub(crate) fn inlay_hints_at_with_options(
    files: &BTreeMap<String, String>,
    file: &str,
    start_line: usize,
    start_character: usize,
    end_line: usize,
    end_character: usize,
    opts: IdeQueryOptions<'_>,
) -> Vec<IdeInlayHint> {
    let Some((server, uri)) = open_memory_lsp(files, file, opts) else {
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
    crate::lsp::file_uri_to_path_str(uri).unwrap_or_else(|| uri.to_owned())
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

fn parse_annotation_value_json(val: &JsonValue, meter: &mut StepLimit) -> Option<AnnotationValue> {
    match val {
        JsonValue::Null => Some(AnnotationValue::Unit),
        JsonValue::Bool(b) => Some(AnnotationValue::Bool(*b)),
        JsonValue::Number(raw) => BigInt::from_decimal(raw, meter)
            .ok()
            .map(AnnotationValue::Int),
        JsonValue::String(s) => Some(AnnotationValue::String(s.clone())),
        JsonValue::Array(xs) => xs
            .iter()
            .map(|x| parse_annotation_value_json(x, meter))
            .collect::<Option<Vec<_>>>()
            .map(AnnotationValue::List),
        JsonValue::Object(_) => {
            if let Some(s) = val.get("$int").and_then(JsonValue::as_str) {
                return BigInt::from_decimal(s, meter)
                    .ok()
                    .map(AnnotationValue::Int);
            }
            if let Some(s) = val.get("$rat").and_then(JsonValue::as_str) {
                return parse_rat_str(s, meter).ok().map(AnnotationValue::Rat);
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
                    .map(|x| parse_annotation_value_json(x, meter))
                    .collect::<Option<Vec<_>>>()
                    .map(AnnotationValue::Tuple);
            }
            None
        }
    }
}

fn parse_annotation_info(val: &JsonValue) -> Option<AnnotationInfo> {
    let mut meter = StepLimit::new(DEFAULT_STEP_LIMIT);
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
                    let value = parse_annotation_value_json(a.get("value")?, &mut meter)?;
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

const CODE_INVALID_ENTRY_EXPORTS: DiagnosticCode = DiagnosticCode::from_static("E09010");
const CODE_FORBIDDEN_HOST_IMPORT: DiagnosticCode = DiagnosticCode::from_static("E09011");
const CODE_FORBIDDEN_EFFECT: DiagnosticCode = DiagnosticCode::from_static("E09012");
const CODE_FORBIDDEN_RECURSION: DiagnosticCode = DiagnosticCode::from_static("E09013");
const CODE_FORBIDDEN_LAZY: DiagnosticCode = DiagnosticCode::from_static("E09014");

struct ClosureGraph {
    reachable_funcs: BTreeSet<String>,
    reachable_ctors: BTreeSet<String>,
    parent_caller: BTreeMap<String, String>,
    edges: BTreeMap<String, BTreeSet<String>>,
}

struct FuncOrigin<'a> {
    span: Span,
    sig_ty: Option<&'a TypeExpr>,
    sig_is_lazy: bool,
    eqs: Vec<&'a FunEq>,
    imported_host_fns: BTreeSet<String>,
    imported_host_modules: BTreeMap<String, String>,
}

fn validate_entry_exports(
    program: &CoreProgram,
    entry_file: &str,
    names: &[String],
) -> Result<BTreeSet<String>, DiagnosticBag> {
    let span = Span::new(entry_file, 1, 1, ByteRange::new(0, 0));
    if names.is_empty() {
        return Err(DiagnosticBag::new().with(Diagnostic::error(
            CODE_INVALID_ENTRY_EXPORTS,
            span,
            "`entry_exports` must specify at least one public entry function",
        )));
    }
    let pub_names: BTreeSet<&str> = program
        .funcs
        .iter()
        .filter(|f| f.is_pub)
        .map(|f| f.name.as_str())
        .collect();
    let mut bag = DiagnosticBag::new();
    let mut roots = BTreeSet::new();
    for name in names {
        if pub_names.contains(name.as_str()) {
            roots.insert(name.clone());
        } else {
            bag.push(Diagnostic::error(
                CODE_INVALID_ENTRY_EXPORTS,
                span.clone(),
                format!(
                    "`entry_exports` target `{name}` is not a public function in the entry module"
                ),
            ));
        }
    }
    if bag.has_errors(false) {
        return Err(bag);
    }
    Ok(roots)
}

fn collect_core_expr_refs(
    expr: &CoreExpr,
    defined_funcs: &BTreeSet<&str>,
    bound: &mut BTreeSet<String>,
    funcs: &mut BTreeSet<String>,
    ctors: &mut BTreeSet<String>,
    accessed_fields: &mut BTreeSet<String>,
) {
    match expr {
        CoreExpr::Var(name) => {
            if !bound.contains(name) && defined_funcs.contains(name.as_str()) {
                funcs.insert(name.clone());
            }
        }
        CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => {}
        CoreExpr::Let {
            name, value, body, ..
        }
        | CoreExpr::LetThunk {
            name, value, body, ..
        } => {
            collect_core_expr_refs(value, defined_funcs, bound, funcs, ctors, accessed_fields);
            let inserted = bound.insert(name.clone());
            collect_core_expr_refs(body, defined_funcs, bound, funcs, ctors, accessed_fields);
            if inserted {
                bound.remove(name);
            }
        }
        CoreExpr::LetRec { bindings, body } => {
            let mut added = Vec::new();
            for b in bindings {
                if bound.insert(b.name.clone()) {
                    added.push(b.name.clone());
                }
            }
            for b in bindings {
                collect_core_expr_refs(
                    &b.value,
                    defined_funcs,
                    bound,
                    funcs,
                    ctors,
                    accessed_fields,
                );
            }
            collect_core_expr_refs(body, defined_funcs, bound, funcs, ctors, accessed_fields);
            for name in added {
                bound.remove(&name);
            }
        }
        CoreExpr::Force(inner) | CoreExpr::Resume(inner) => {
            collect_core_expr_refs(inner, defined_funcs, bound, funcs, ctors, accessed_fields);
        }
        CoreExpr::RecordGet { record, .. } | CoreExpr::RecordRest { record, .. } => {
            collect_core_expr_refs(record, defined_funcs, bound, funcs, ctors, accessed_fields);
        }
        CoreExpr::RecordMake { fields } => {
            for (_, field) in fields {
                collect_core_expr_refs(field, defined_funcs, bound, funcs, ctors, accessed_fields);
            }
        }
        CoreExpr::RecordSet { record, value, .. } => {
            collect_core_expr_refs(record, defined_funcs, bound, funcs, ctors, accessed_fields);
            collect_core_expr_refs(value, defined_funcs, bound, funcs, ctors, accessed_fields);
        }
        CoreExpr::FieldGet { target, field, .. } => {
            accessed_fields.insert(field.clone());
            collect_core_expr_refs(target, defined_funcs, bound, funcs, ctors, accessed_fields);
        }
        CoreExpr::Join {
            params, body, cont, ..
        } => {
            let mut added = Vec::new();
            for p in params {
                if bound.insert(p.clone()) {
                    added.push(p.clone());
                }
            }
            collect_core_expr_refs(body, defined_funcs, bound, funcs, ctors, accessed_fields);
            for name in added {
                bound.remove(&name);
            }
            collect_core_expr_refs(cont, defined_funcs, bound, funcs, ctors, accessed_fields);
        }
        CoreExpr::Jump { args, .. } | CoreExpr::Prim { args, .. } => {
            for a in args {
                collect_core_expr_refs(a, defined_funcs, bound, funcs, ctors, accessed_fields);
            }
        }
        CoreExpr::MakeCon {
            ctor_name, fields, ..
        } => {
            ctors.insert(ctor_name.clone());
            for f in fields {
                collect_core_expr_refs(f, defined_funcs, bound, funcs, ctors, accessed_fields);
            }
        }
        CoreExpr::MakeTuple(elems) | CoreExpr::MakeList(elems) => {
            for e in elems {
                collect_core_expr_refs(e, defined_funcs, bound, funcs, ctors, accessed_fields);
            }
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            collect_core_expr_refs(
                scrutinee,
                defined_funcs,
                bound,
                funcs,
                ctors,
                accessed_fields,
            );
            for alt in alts {
                if let CoreAltTag::Ctor { ctor_name, .. } = &alt.pat {
                    ctors.insert(ctor_name.clone());
                }
                let mut added = Vec::new();
                for b in &alt.bindings {
                    if bound.insert(b.clone()) {
                        added.push(b.clone());
                    }
                }
                collect_core_expr_refs(
                    &alt.body,
                    defined_funcs,
                    bound,
                    funcs,
                    ctors,
                    accessed_fields,
                );
                for name in added {
                    bound.remove(&name);
                }
            }
            if let Some(d) = default {
                collect_core_expr_refs(d, defined_funcs, bound, funcs, ctors, accessed_fields);
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_core_expr_refs(cond, defined_funcs, bound, funcs, ctors, accessed_fields);
            collect_core_expr_refs(then_br, defined_funcs, bound, funcs, ctors, accessed_fields);
            collect_core_expr_refs(else_br, defined_funcs, bound, funcs, ctors, accessed_fields);
        }
        CoreExpr::App { func, args, .. } => {
            if defined_funcs.contains(func.as_str()) {
                funcs.insert(func.clone());
            }
            for a in args {
                collect_core_expr_refs(a, defined_funcs, bound, funcs, ctors, accessed_fields);
            }
        }
        CoreExpr::Closure { func, captures } => {
            if defined_funcs.contains(func.as_str()) {
                funcs.insert(func.clone());
            }
            for c in captures {
                collect_core_expr_refs(c, defined_funcs, bound, funcs, ctors, accessed_fields);
            }
        }
        CoreExpr::CallClosure { callee, args, .. } => {
            collect_core_expr_refs(callee, defined_funcs, bound, funcs, ctors, accessed_fields);
            for a in args {
                collect_core_expr_refs(a, defined_funcs, bound, funcs, ctors, accessed_fields);
            }
        }
        CoreExpr::Perform { args, .. } => {
            for a in args {
                collect_core_expr_refs(a, defined_funcs, bound, funcs, ctors, accessed_fields);
            }
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            collect_core_expr_refs(body, defined_funcs, bound, funcs, ctors, accessed_fields);
            for h in handlers {
                let mut added = Vec::new();
                for p in &h.params {
                    if bound.insert(p.clone()) {
                        added.push(p.clone());
                    }
                }
                collect_core_expr_refs(
                    &h.body,
                    defined_funcs,
                    bound,
                    funcs,
                    ctors,
                    accessed_fields,
                );
                for name in added {
                    bound.remove(&name);
                }
            }
            if let Some((var, rb)) = ret {
                let inserted = bound.insert(var.clone());
                collect_core_expr_refs(rb, defined_funcs, bound, funcs, ctors, accessed_fields);
                if inserted {
                    bound.remove(var);
                }
            }
        }
        CoreExpr::Assume { cond, body } => {
            collect_core_expr_refs(cond, defined_funcs, bound, funcs, ctors, accessed_fields);
            collect_core_expr_refs(body, defined_funcs, bound, funcs, ctors, accessed_fields);
        }
    }
}

fn compute_reachable_closure(program: &CoreProgram, roots: &BTreeSet<String>) -> ClosureGraph {
    let defined_funcs: BTreeSet<&str> = program.funcs.iter().map(|f| f.name.as_str()).collect();
    let func_map: BTreeMap<&str, &CoreFunc> =
        program.funcs.iter().map(|f| (f.name.as_str(), f)).collect();

    let mut reachable_funcs = BTreeSet::new();
    let mut reachable_ctors = BTreeSet::new();
    let mut accessed_fields = BTreeSet::new();
    let mut parent_caller = BTreeMap::new();
    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut queue: Vec<String> = Vec::new();

    for root in roots {
        if defined_funcs.contains(root.as_str()) && reachable_funcs.insert(root.clone()) {
            queue.push(root.clone());
        }
    }

    while let Some(name) = queue.pop() {
        let Some(func) = func_map.get(name.as_str()).copied() else {
            continue;
        };
        let mut bound: BTreeSet<String> = func.params.iter().cloned().collect();
        let mut cal_funcs = BTreeSet::new();
        collect_core_expr_refs(
            &func.body,
            &defined_funcs,
            &mut bound,
            &mut cal_funcs,
            &mut reachable_ctors,
            &mut accessed_fields,
        );
        for callee in &cal_funcs {
            if reachable_funcs.insert(callee.clone()) {
                parent_caller.insert(callee.clone(), name.clone());
                queue.push(callee.clone());
            }
        }
        edges.insert(name, cal_funcs);
    }

    // Keep record constructors referenced via `FieldGet` and sibling variants of used ADTs.
    if !accessed_fields.is_empty() {
        for (cname, meta) in &program.ctors {
            if let Some(fields) = &meta.field_names
                && fields.iter().any(|f| accessed_fields.contains(f))
            {
                reachable_ctors.insert(cname.clone());
            }
        }
    }
    let used_types: BTreeSet<String> = reachable_ctors
        .iter()
        .filter_map(|c| program.ctors.get(c).map(|m| m.type_name.clone()))
        .collect();
    for (cname, meta) in &program.ctors {
        if used_types.contains(&meta.type_name) {
            reachable_ctors.insert(cname.clone());
        }
    }

    ClosureGraph {
        reachable_funcs,
        reachable_ctors,
        parent_caller,
        edges,
    }
}

fn prune_lowered_package(
    lowered: &mut LoweredPackage,
    roots: &BTreeSet<String>,
    mark_only_roots_pub: bool,
) {
    let closure = compute_reachable_closure(&lowered.program, roots);
    lowered
        .program
        .funcs
        .retain(|f| closure.reachable_funcs.contains(&f.name));
    if mark_only_roots_pub {
        for f in &mut lowered.program.funcs {
            f.is_pub = roots.contains(&f.name);
        }
    }
    lowered
        .program
        .ctors
        .retain(|cname, _| closure.reachable_ctors.contains(cname));
    lowered
        .func_constraints
        .retain(|fname, _| closure.reachable_funcs.contains(fname));
}

fn inst_type_key(ty: &TypeExpr) -> String {
    match ty {
        TypeExpr::Unit => "Unit".to_owned(),
        TypeExpr::Con(c) => c.clone(),
        TypeExpr::QualifiedCon(segs) => {
            segs.last().cloned().unwrap_or_else(|| "Unknown".to_owned())
        }
        TypeExpr::App(f, _) => inst_type_key(&f.node),
        TypeExpr::Tuple(_) => "Tuple".to_owned(),
        TypeExpr::Lazy(inner) | TypeExpr::EffectAnnotated { ty: inner, .. } => {
            inst_type_key(&inner.node)
        }
        _ => "Unknown".to_owned(),
    }
}

fn collect_module_host_imports(
    module: &Module,
    host_modules: &[HostModuleSpec],
) -> (BTreeSet<String>, BTreeMap<String, String>) {
    let mut imported_fns = BTreeSet::new();
    let mut imported_mods = BTreeMap::new();
    let host_map: BTreeMap<&str, &HostModuleSpec> = host_modules
        .iter()
        .map(|h| (h.module_name.as_str(), h))
        .collect();

    for decl in &module.decls {
        let Decl::Import {
            target: ImportTarget::ModulePath(segs),
            items,
            empty: false,
            ..
        } = &decl.node
        else {
            continue;
        };
        let full = segs.join("::");
        let Some(spec) = host_map.get(full.as_str()).copied() else {
            continue;
        };
        if !matches!(items, SyntaxImportItems::Empty) {
            imported_mods.insert(full.clone(), spec.module_name.clone());
            if let Some(last) = segs.last() {
                imported_mods.insert(last.clone(), spec.module_name.clone());
            }
        }
        match items {
            SyntaxImportItems::All => {
                for f in &spec.functions {
                    imported_fns.insert(f.name.clone());
                }
            }
            SyntaxImportItems::Named(names) => {
                for n in names {
                    if spec.functions.iter().any(|f| f.name == *n) {
                        imported_fns.insert(n.clone());
                    }
                }
            }
            SyntaxImportItems::Module | SyntaxImportItems::Empty => {}
        }
    }
    (imported_fns, imported_mods)
}

fn build_func_origins<'a>(
    resolution: &'a ProjectResolution,
    parsed_modules: &'a BTreeMap<ModuleId, Module>,
    host_modules: &[HostModuleSpec],
) -> BTreeMap<String, FuncOrigin<'a>> {
    let mut origins: BTreeMap<String, FuncOrigin<'a>> = BTreeMap::new();
    for (mod_id, module) in parsed_modules {
        let is_entry = *mod_id == resolution.entry_module;
        let mod_str = mod_id.to_string();
        let file = resolution
            .module_files
            .get(mod_id)
            .map_or("src/main.emet", String::as_str);
        let src = resolution.sources.get(file).unwrap_or("");
        let (imported_host_fns, imported_host_modules) =
            collect_module_host_imports(module, host_modules);

        for decl in &module.decls {
            let span = Span::from_source(file, src, decl.span.start, decl.span.end);
            match &decl.node {
                Decl::TypeSig {
                    name, is_lazy, ty, ..
                } => {
                    let core_name = mangle_module_symbol(&mod_str, is_entry, name);
                    let entry = origins.entry(core_name).or_insert_with(|| FuncOrigin {
                        span: span.clone(),
                        sig_ty: None,
                        sig_is_lazy: false,
                        eqs: Vec::new(),
                        imported_host_fns: imported_host_fns.clone(),
                        imported_host_modules: imported_host_modules.clone(),
                    });
                    entry.sig_ty = Some(&ty.node);
                    entry.sig_is_lazy |= *is_lazy;
                }
                Decl::FunEq(eq) => {
                    let core_name = mangle_module_symbol(&mod_str, is_entry, &eq.name);
                    let entry = origins.entry(core_name).or_insert_with(|| FuncOrigin {
                        span: span.clone(),
                        sig_ty: None,
                        sig_is_lazy: false,
                        eqs: Vec::new(),
                        imported_host_fns: imported_host_fns.clone(),
                        imported_host_modules: imported_host_modules.clone(),
                    });
                    if entry.eqs.is_empty() {
                        // Prefer the first equation span over the type signature span.
                        entry.span = span;
                    }
                    entry.eqs.push(eq);
                }
                Decl::Instance {
                    class_name,
                    args,
                    methods,
                    ..
                } => {
                    let type_key = args
                        .first()
                        .map_or_else(|| "Unknown".to_owned(), |a| inst_type_key(&a.node));
                    for m in methods {
                        let mspan = Span::from_source(file, src, m.span.start, m.span.end);
                        let inst_fn = format!("__inst_{class_name}_{type_key}_{}", m.node.name);
                        let entry = origins.entry(inst_fn).or_insert_with(|| FuncOrigin {
                            span: mspan,
                            sig_ty: None,
                            sig_is_lazy: false,
                            eqs: Vec::new(),
                            imported_host_fns: imported_host_fns.clone(),
                            imported_host_modules: imported_host_modules.clone(),
                        });
                        entry.eqs.push(&m.node);
                    }
                }
                _ => {}
            }
        }
    }
    origins
}

fn resolve_func_origin<'a>(
    name: &str,
    origins: &'a BTreeMap<String, FuncOrigin<'a>>,
) -> Option<&'a FuncOrigin<'a>> {
    let mut cur = name.to_owned();
    for _ in 0..8 {
        if let Some(found) = origins.get(&cur) {
            return Some(found);
        }
        if let Some((base, _)) = cur.rsplit_once("__ev_") {
            cur = base.to_owned();
            continue;
        }
        if let Some((base, _)) = cur.rsplit_once("__mono_") {
            cur = base.to_owned();
            continue;
        }
        if let Some(rest) = cur.strip_prefix("__lambda_")
            && let Some((enclosing, _)) = rest.rsplit_once('_')
        {
            cur = enclosing.to_owned();
            continue;
        }
        if let Some((enclosing, _)) = cur.split_once("__where_") {
            cur = enclosing.to_owned();
            continue;
        }
        break;
    }
    None
}

fn span_for_func(
    name: &str,
    origins: &BTreeMap<String, FuncOrigin<'_>>,
    parent_caller: &BTreeMap<String, String>,
    entry_file: &str,
) -> Span {
    let mut cur = name;
    let mut visited = BTreeSet::new();
    while visited.insert(cur) {
        if let Some(origin) = resolve_func_origin(cur, origins) {
            return origin.span.clone();
        }
        let Some(parent) = parent_caller.get(cur) else {
            break;
        };
        cur = parent.as_str();
    }
    Span::new(entry_file, 1, 1, ByteRange::new(0, 0))
}

fn is_host_effect_perform(effect: Option<&str>, op: &str, host_modules: &[HostModuleSpec]) -> bool {
    if let Some(eff) = effect
        && (is_protected_host_effect(eff)
            || host_modules
                .iter()
                .any(|m| m.effects.iter().any(|e| e.name == eff)))
    {
        return true;
    }
    BUILTIN_HOST_OPS.iter().any(|h| h.op == op)
        || BUILTIN_TEST_OPS.iter().any(|h| h.op == op)
        || host_modules
            .iter()
            .any(|m| m.effects.iter().any(|e| e.ops.iter().any(|o| o.op == op)))
}

fn is_host_fn_name(
    name: &str,
    origin: Option<&FuncOrigin<'_>>,
    host_modules: &[HostModuleSpec],
) -> Option<(String, bool)> {
    if let Some((mod_name, fn_name)) = name.split_once('.').or_else(|| name.split_once("::"))
        && let Some(spec) = host_modules.iter().find(|h| {
            h.module_name == mod_name
                || h.module_name.rsplit("::").next() == Some(mod_name)
                || origin
                    .and_then(|o| o.imported_host_modules.get(mod_name))
                    .is_some_and(|full| *full == h.module_name)
        })
        && let Some(f) = spec.functions.iter().find(|f| f.name == fn_name)
    {
        return Some((
            format!("{}.{}", spec.module_name, f.name),
            f.required_effect.is_some(),
        ));
    }
    if let Some(orig) = origin
        && orig.imported_host_fns.contains(name)
    {
        for spec in host_modules {
            if let Some(f) = spec.functions.iter().find(|f| f.name == name) {
                return Some((
                    format!("{}.{}", spec.module_name, f.name),
                    f.required_effect.is_some(),
                ));
            }
        }
    }
    None
}

fn core_expr_check_host_and_effects(
    expr: &CoreExpr,
    origin: Option<&FuncOrigin<'_>>,
    host_modules: &[HostModuleSpec],
    bound: &mut BTreeSet<String>,
    host_hit: &mut Option<String>,
    effect_hit: &mut Option<String>,
) {
    match expr {
        CoreExpr::Var(name) => {
            if !bound.contains(name)
                && let Some((full_name, req_eff)) = is_host_fn_name(name, origin, host_modules)
            {
                if host_hit.is_none() {
                    *host_hit = Some(format!("calls host function `{full_name}`"));
                }
                if req_eff && effect_hit.is_none() {
                    *effect_hit = Some(format!("calls effectful host function `{full_name}`"));
                }
            }
        }
        CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => {}
        CoreExpr::Let {
            name,
            value,
            body,
            purity,
        } => {
            if *purity >= Purity::ReadOnlyEffect && effect_hit.is_none() {
                *effect_hit = Some(format!("contains impure binding `{name}` ({purity:?})"));
            }
            core_expr_check_host_and_effects(
                value,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            let inserted = bound.insert(name.clone());
            core_expr_check_host_and_effects(
                body,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            if inserted {
                bound.remove(name);
            }
        }
        CoreExpr::LetThunk {
            name, value, body, ..
        } => {
            core_expr_check_host_and_effects(
                value,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            let inserted = bound.insert(name.clone());
            core_expr_check_host_and_effects(
                body,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            if inserted {
                bound.remove(name);
            }
        }
        CoreExpr::LetRec { bindings, body } => {
            let mut added = Vec::new();
            for b in bindings {
                if bound.insert(b.name.clone()) {
                    added.push(b.name.clone());
                }
            }
            for b in bindings {
                core_expr_check_host_and_effects(
                    &b.value,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
            }
            core_expr_check_host_and_effects(
                body,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            for name in added {
                bound.remove(&name);
            }
        }
        CoreExpr::Force(inner) => {
            core_expr_check_host_and_effects(
                inner,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
        }
        CoreExpr::Resume(inner) => {
            if effect_hit.is_none() {
                *effect_hit = Some("uses `resume` inside an effect handler".to_owned());
            }
            core_expr_check_host_and_effects(
                inner,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
        }
        CoreExpr::RecordGet { record, .. } | CoreExpr::RecordRest { record, .. } => {
            core_expr_check_host_and_effects(
                record,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
        }
        CoreExpr::RecordMake { fields } => {
            for (_, field) in fields {
                core_expr_check_host_and_effects(
                    field,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
            }
        }
        CoreExpr::RecordSet { record, value, .. } => {
            core_expr_check_host_and_effects(
                record,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            core_expr_check_host_and_effects(
                value,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
        }
        CoreExpr::FieldGet { target, field, .. } => {
            if let CoreExpr::Var(mod_alias) = target.as_ref()
                && !bound.contains(mod_alias)
                && let Some(full_mod) = origin.and_then(|o| o.imported_host_modules.get(mod_alias))
                && let Some(spec) = host_modules.iter().find(|h| h.module_name == *full_mod)
                && let Some(f) = spec.functions.iter().find(|f| f.name == *field)
            {
                if host_hit.is_none() {
                    *host_hit = Some(format!(
                        "calls host function `{}.{}`",
                        spec.module_name, f.name
                    ));
                }
                if f.required_effect.is_some() && effect_hit.is_none() {
                    *effect_hit = Some(format!(
                        "calls effectful host function `{}.{}`",
                        spec.module_name, f.name
                    ));
                }
            }
            core_expr_check_host_and_effects(
                target,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
        }
        CoreExpr::Join {
            params, body, cont, ..
        } => {
            let mut added = Vec::new();
            for p in params {
                if bound.insert(p.clone()) {
                    added.push(p.clone());
                }
            }
            core_expr_check_host_and_effects(
                body,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            for name in added {
                bound.remove(&name);
            }
            core_expr_check_host_and_effects(
                cont,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
        }
        CoreExpr::Jump { args, .. } | CoreExpr::Prim { args, .. } => {
            for a in args {
                core_expr_check_host_and_effects(
                    a,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
            }
        }
        CoreExpr::MakeCon { fields, .. }
        | CoreExpr::MakeTuple(fields)
        | CoreExpr::MakeList(fields) => {
            for f in fields {
                core_expr_check_host_and_effects(
                    f,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
            }
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            core_expr_check_host_and_effects(
                scrutinee,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            for alt in alts {
                let mut added = Vec::new();
                for b in &alt.bindings {
                    if bound.insert(b.clone()) {
                        added.push(b.clone());
                    }
                }
                core_expr_check_host_and_effects(
                    &alt.body,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
                for name in added {
                    bound.remove(&name);
                }
            }
            if let Some(d) = default {
                core_expr_check_host_and_effects(
                    d,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            core_expr_check_host_and_effects(
                cond,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            core_expr_check_host_and_effects(
                then_br,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            core_expr_check_host_and_effects(
                else_br,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
        }
        CoreExpr::App { func, args, .. }
        | CoreExpr::Closure {
            func,
            captures: args,
        } => {
            if let Some((full_name, req_eff)) = is_host_fn_name(func, origin, host_modules) {
                if host_hit.is_none() {
                    *host_hit = Some(format!("calls host function `{full_name}`"));
                }
                if req_eff && effect_hit.is_none() {
                    *effect_hit = Some(format!("calls effectful host function `{full_name}`"));
                }
            }
            if matches!(
                func.as_str(),
                "ST.newSTRef"
                    | "Mut.newMutRef"
                    | "ST.readSTRef"
                    | "Mut.readMutRef"
                    | "ST.writeSTRef"
                    | "Mut.writeMutRef"
                    | "ST.newSTArray"
                    | "Mut.newMutArray"
                    | "ST.readSTArray"
                    | "Mut.readMutArray"
                    | "ST.writeSTArray"
                    | "Mut.writeMutArray"
                    | "ST.runST"
            ) && effect_hit.is_none()
            {
                *effect_hit = Some(format!("calls mutable effect operation `{func}`"));
            }
            for a in args {
                core_expr_check_host_and_effects(
                    a,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
            }
        }
        CoreExpr::CallClosure { callee, args, .. } => {
            core_expr_check_host_and_effects(
                callee,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            for a in args {
                core_expr_check_host_and_effects(
                    a,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
            }
        }
        CoreExpr::Perform { effect, op, args } => {
            if is_host_effect_perform(effect.as_deref(), op, host_modules) && host_hit.is_none() {
                let eff_label = effect.as_deref().unwrap_or("<host>");
                *host_hit = Some(format!("performs host effect `{eff_label}.{op}`"));
            }
            if effect_hit.is_none() {
                let label = effect
                    .as_deref()
                    .map_or_else(|| op.clone(), |e| format!("{e}.{op}"));
                *effect_hit = Some(format!("performs effect `{label}`"));
            }
            for a in args {
                core_expr_check_host_and_effects(
                    a,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
            }
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            if effect_hit.is_none() {
                *effect_hit = Some("handles algebraic effect via `handle`".to_owned());
            }
            core_expr_check_host_and_effects(
                body,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            for h in handlers {
                let mut added = Vec::new();
                for p in &h.params {
                    if bound.insert(p.clone()) {
                        added.push(p.clone());
                    }
                }
                core_expr_check_host_and_effects(
                    &h.body,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
                for name in added {
                    bound.remove(&name);
                }
            }
            if let Some((var, rb)) = ret {
                let inserted = bound.insert(var.clone());
                core_expr_check_host_and_effects(
                    rb,
                    origin,
                    host_modules,
                    bound,
                    host_hit,
                    effect_hit,
                );
                if inserted {
                    bound.remove(var);
                }
            }
        }
        CoreExpr::Assume { cond, body } => {
            core_expr_check_host_and_effects(
                cond,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
            core_expr_check_host_and_effects(
                body,
                origin,
                host_modules,
                bound,
                host_hit,
                effect_hit,
            );
        }
    }
}

fn core_expr_mentions_var(expr: &CoreExpr, target: &str) -> bool {
    match expr {
        CoreExpr::Var(v) => v == target,
        CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => false,
        CoreExpr::Let {
            name, value, body, ..
        }
        | CoreExpr::LetThunk {
            name, value, body, ..
        } => {
            core_expr_mentions_var(value, target)
                || (name != target && core_expr_mentions_var(body, target))
        }
        CoreExpr::LetRec { bindings, body } => {
            let shadowed = bindings.iter().any(|b| b.name == target);
            !shadowed
                && (bindings
                    .iter()
                    .any(|b| core_expr_mentions_var(&b.value, target))
                    || core_expr_mentions_var(body, target))
        }
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => core_expr_mentions_var(e, target),
        CoreExpr::RecordMake { fields } => fields
            .iter()
            .any(|(_, field)| core_expr_mentions_var(field, target)),
        CoreExpr::RecordSet { record, value, .. } => {
            core_expr_mentions_var(record, target) || core_expr_mentions_var(value, target)
        }
        CoreExpr::Join {
            params, body, cont, ..
        } => {
            (!params.iter().any(|p| p == target) && core_expr_mentions_var(body, target))
                || core_expr_mentions_var(cont, target)
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::Perform { args, .. } => args.iter().any(|a| core_expr_mentions_var(a, target)),
        CoreExpr::App { func, args, .. }
        | CoreExpr::Closure {
            func,
            captures: args,
        } => func == target || args.iter().any(|a| core_expr_mentions_var(a, target)),
        CoreExpr::CallClosure { callee, args, .. } => {
            core_expr_mentions_var(callee, target)
                || args.iter().any(|a| core_expr_mentions_var(a, target))
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            core_expr_mentions_var(cond, target)
                || core_expr_mentions_var(then_br, target)
                || core_expr_mentions_var(else_br, target)
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            core_expr_mentions_var(scrutinee, target)
                || alts.iter().any(|alt| {
                    !alt.bindings.iter().any(|b| b == target)
                        && core_expr_mentions_var(&alt.body, target)
                })
                || default
                    .as_deref()
                    .is_some_and(|d| core_expr_mentions_var(d, target))
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            core_expr_mentions_var(body, target)
                || handlers.iter().any(|h| {
                    !h.params.iter().any(|p| p == target) && core_expr_mentions_var(&h.body, target)
                })
                || ret
                    .as_ref()
                    .is_some_and(|(v, rb)| v != target && core_expr_mentions_var(rb, target))
        }
        CoreExpr::Assume { cond, body } => {
            core_expr_mentions_var(cond, target) || core_expr_mentions_var(body, target)
        }
    }
}

fn find_cyclic_nodes(
    nodes: &[String],
    edges: &BTreeMap<String, BTreeSet<String>>,
) -> BTreeSet<String> {
    struct Tarjan<'a> {
        edges: &'a BTreeMap<String, BTreeSet<String>>,
        index: usize,
        indices: BTreeMap<String, usize>,
        lowlink: BTreeMap<String, usize>,
        stack: Vec<String>,
        on_stack: BTreeSet<String>,
        cyclic: BTreeSet<String>,
    }

    impl<'a> Tarjan<'a> {
        fn strongconnect(&mut self, v: &str) {
            let v_idx = self.index;
            self.index += 1;
            self.indices.insert(v.to_owned(), v_idx);
            self.lowlink.insert(v.to_owned(), v_idx);
            self.stack.push(v.to_owned());
            self.on_stack.insert(v.to_owned());

            if let Some(nbrs) = self.edges.get(v) {
                for w in nbrs {
                    if !self.indices.contains_key(w.as_str()) {
                        self.strongconnect(w);
                        let w_low = self.lowlink[w.as_str()];
                        let v_low = self.lowlink.get_mut(v).expect("v lowlink");
                        *v_low = (*v_low).min(w_low);
                    } else if self.on_stack.contains(w.as_str()) {
                        let w_idx = self.indices[w.as_str()];
                        let v_low = self.lowlink.get_mut(v).expect("v lowlink");
                        *v_low = (*v_low).min(w_idx);
                    }
                }
            }

            if self.lowlink[v] == v_idx {
                let mut scc = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack.remove(&w);
                    let done = w == v;
                    scc.push(w);
                    if done {
                        break;
                    }
                }
                if scc.len() > 1
                    || (scc.len() == 1 && self.edges.get(v).is_some_and(|nbrs| nbrs.contains(v)))
                {
                    self.cyclic.extend(scc);
                }
            }
        }
    }

    let mut state = Tarjan {
        edges,
        index: 0,
        indices: BTreeMap::new(),
        lowlink: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        cyclic: BTreeSet::new(),
    };
    for node in nodes {
        if !state.indices.contains_key(node) {
            state.strongconnect(node);
        }
    }
    state.cyclic
}

fn core_expr_has_cyclic_letrec(expr: &CoreExpr) -> bool {
    match expr {
        CoreExpr::LetRec { bindings, body } => {
            let names: Vec<String> = bindings.iter().map(|b| b.name.clone()).collect();
            let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for b in bindings {
                let mut deps = BTreeSet::new();
                for target in &names {
                    if core_expr_mentions_var(&b.value, target) {
                        deps.insert(target.clone());
                    }
                }
                edges.insert(b.name.clone(), deps);
            }
            if !find_cyclic_nodes(&names, &edges).is_empty() {
                return true;
            }
            bindings
                .iter()
                .any(|b| core_expr_has_cyclic_letrec(&b.value))
                || core_expr_has_cyclic_letrec(body)
        }
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => false,
        CoreExpr::Let { value, body, .. }
        | CoreExpr::LetThunk { value, body, .. }
        | CoreExpr::Assume { cond: value, body } => {
            core_expr_has_cyclic_letrec(value) || core_expr_has_cyclic_letrec(body)
        }
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => core_expr_has_cyclic_letrec(e),
        CoreExpr::RecordMake { fields } => fields
            .iter()
            .any(|(_, field)| core_expr_has_cyclic_letrec(field)),
        CoreExpr::RecordSet { record, value, .. } => {
            core_expr_has_cyclic_letrec(record) || core_expr_has_cyclic_letrec(value)
        }
        CoreExpr::Join { body, cont, .. } => {
            core_expr_has_cyclic_letrec(body) || core_expr_has_cyclic_letrec(cont)
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::App { args, .. }
        | CoreExpr::Closure { captures: args, .. }
        | CoreExpr::Perform { args, .. } => args.iter().any(core_expr_has_cyclic_letrec),
        CoreExpr::CallClosure { callee, args, .. } => {
            core_expr_has_cyclic_letrec(callee) || args.iter().any(core_expr_has_cyclic_letrec)
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            core_expr_has_cyclic_letrec(cond)
                || core_expr_has_cyclic_letrec(then_br)
                || core_expr_has_cyclic_letrec(else_br)
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            core_expr_has_cyclic_letrec(scrutinee)
                || alts.iter().any(|a| core_expr_has_cyclic_letrec(&a.body))
                || default.as_deref().is_some_and(core_expr_has_cyclic_letrec)
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            core_expr_has_cyclic_letrec(body)
                || handlers
                    .iter()
                    .any(|h| core_expr_has_cyclic_letrec(&h.body))
                || ret
                    .as_ref()
                    .is_some_and(|(_, rb)| core_expr_has_cyclic_letrec(rb))
        }
    }
}

fn core_expr_has_lazy_thunk(expr: &CoreExpr) -> bool {
    match expr {
        CoreExpr::Force(_) => true,
        CoreExpr::LetThunk {
            name,
            cycle_mode,
            value,
            body,
        } => {
            cycle_mode.is_blackhole()
                || name.starts_with("_lazy_")
                || core_expr_has_lazy_thunk(value)
                || core_expr_has_lazy_thunk(body)
        }
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => false,
        CoreExpr::Let { value, body, .. } | CoreExpr::Assume { cond: value, body } => {
            core_expr_has_lazy_thunk(value) || core_expr_has_lazy_thunk(body)
        }
        CoreExpr::LetRec { bindings, body } => {
            bindings.iter().any(|b| core_expr_has_lazy_thunk(&b.value))
                || core_expr_has_lazy_thunk(body)
        }
        CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => core_expr_has_lazy_thunk(e),
        CoreExpr::RecordMake { fields } => fields
            .iter()
            .any(|(_, field)| core_expr_has_lazy_thunk(field)),
        CoreExpr::RecordSet { record, value, .. } => {
            core_expr_has_lazy_thunk(record) || core_expr_has_lazy_thunk(value)
        }
        CoreExpr::Join { body, cont, .. } => {
            core_expr_has_lazy_thunk(body) || core_expr_has_lazy_thunk(cont)
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::App { args, .. }
        | CoreExpr::Closure { captures: args, .. }
        | CoreExpr::Perform { args, .. } => args.iter().any(core_expr_has_lazy_thunk),
        CoreExpr::CallClosure { callee, args, .. } => {
            core_expr_has_lazy_thunk(callee) || args.iter().any(core_expr_has_lazy_thunk)
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            core_expr_has_lazy_thunk(cond)
                || core_expr_has_lazy_thunk(then_br)
                || core_expr_has_lazy_thunk(else_br)
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            core_expr_has_lazy_thunk(scrutinee)
                || alts.iter().any(|a| core_expr_has_lazy_thunk(&a.body))
                || default.as_deref().is_some_and(core_expr_has_lazy_thunk)
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            core_expr_has_lazy_thunk(body)
                || handlers.iter().any(|h| core_expr_has_lazy_thunk(&h.body))
                || ret
                    .as_ref()
                    .is_some_and(|(_, rb)| core_expr_has_lazy_thunk(rb))
        }
    }
}

fn type_expr_has_lazy(ty: &TypeExpr) -> bool {
    match ty {
        TypeExpr::Lazy(_) => true,
        TypeExpr::App(a, b) => type_expr_has_lazy(&a.node) || type_expr_has_lazy(&b.node),
        TypeExpr::Tuple(elems) => elems.iter().any(|e| type_expr_has_lazy(&e.node)),
        TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
            type_expr_has_lazy(&param.node) || type_expr_has_lazy(&ret.node)
        }
        TypeExpr::EffectAnnotated { ty, .. }
        | TypeExpr::Constrained { ty, .. }
        | TypeExpr::Forall { ty, .. }
        | TypeExpr::Refined { base: ty, .. } => type_expr_has_lazy(&ty.node),
        TypeExpr::Record { fields, .. } => {
            fields.iter().any(|(_, ty)| type_expr_has_lazy(&ty.node))
        }
        _ => false,
    }
}

fn pattern_has_lazy(pat: &Pattern) -> bool {
    match pat {
        Pattern::Lazy(_) => true,
        Pattern::Tuple(ps) | Pattern::List(ps) | Pattern::Or(ps) => {
            ps.iter().any(|p| pattern_has_lazy(&p.node))
        }
        Pattern::Cons(a, b) => pattern_has_lazy(&a.node) || pattern_has_lazy(&b.node),
        Pattern::Con { args, .. } => args.iter().any(|p| pattern_has_lazy(&p.node)),
        Pattern::Record { fields, .. } | Pattern::AnonRecord { fields, .. } => {
            fields.iter().any(|(_, p)| pattern_has_lazy(&p.node))
        }
        _ => false,
    }
}

fn expr_has_lazy(expr: &Expr) -> bool {
    match expr {
        Expr::Lazy(_) => true,
        Expr::Neg(e) | Expr::FieldAccess { target: e, .. } => expr_has_lazy(&e.node),
        Expr::App(a, b) | Expr::BinOp { lhs: a, rhs: b, .. } => {
            expr_has_lazy(&a.node) || expr_has_lazy(&b.node)
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            expr_has_lazy(&cond.node)
                || expr_has_lazy(&then_br.node)
                || expr_has_lazy(&else_br.node)
        }
        Expr::Tuple(xs) | Expr::List(xs) | Expr::Perform { args: xs, .. } => {
            xs.iter().any(|e| expr_has_lazy(&e.node))
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            fields.iter().any(|(_, e)| expr_has_lazy(&e.node))
        }
        Expr::RecordUpdate { base, ops } => {
            expr_has_lazy(&base.node) || ops.iter().any(|op| expr_has_lazy(&op.value.node))
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            expr_has_lazy(&scrutinee.node)
                || branches
                    .iter()
                    .any(|b| pattern_has_lazy(&b.node.pat.node) || eq_body_has_lazy(&b.node.body))
        }
        Expr::Assume { cond, body } => expr_has_lazy(&cond.node) || expr_has_lazy(&body.node),
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            expr_has_lazy(&body.node)
                || return_clauses.iter().any(|rc| {
                    pattern_has_lazy(&rc.node.pat.node) || expr_has_lazy(&rc.node.body.node)
                })
                || op_clauses.iter().any(|oc| {
                    oc.node.params.iter().any(|p| pattern_has_lazy(&p.node))
                        || expr_has_lazy(&oc.node.body.node)
                })
        }
        Expr::Lambda { params, body } => {
            params.iter().any(|p| pattern_has_lazy(&p.node)) || expr_has_lazy(&body.node)
        }
        _ => false,
    }
}

fn eq_body_has_lazy(body: &EqBody) -> bool {
    match body {
        EqBody::Simple(e) => expr_has_lazy(&e.node),
        EqBody::Guarded(branches) => branches.iter().any(|gb| {
            let cond_lazy = match &gb.node.cond.node {
                GuardCond::Otherwise => false,
                GuardCond::Expr(e) => expr_has_lazy(&e.node),
            };
            cond_lazy || expr_has_lazy(&gb.node.body.node)
        }),
        EqBody::With {
            scrutinee,
            branches,
        } => {
            expr_has_lazy(&scrutinee.node)
                || branches
                    .iter()
                    .any(|b| pattern_has_lazy(&b.node.pat.node) || eq_body_has_lazy(&b.node.body))
        }
    }
}

fn fun_eq_has_lazy(eq: &FunEq) -> bool {
    eq.is_lazy
        || eq.params.iter().any(|p| pattern_has_lazy(&p.node))
        || eq_body_has_lazy(&eq.body)
        || eq.where_clauses.iter().any(|block| {
            block.node.iter().any(|item| match &item.node {
                WhereItem::Sig { is_lazy, ty, .. } => *is_lazy || type_expr_has_lazy(&ty.node),
                WhereItem::Eq(sub_eq) => fun_eq_has_lazy(sub_eq),
            })
        })
}

fn origin_has_lazy(origin: &FuncOrigin<'_>) -> bool {
    origin.sig_is_lazy
        || origin.sig_ty.is_some_and(type_expr_has_lazy)
        || origin.eqs.iter().any(|eq| fun_eq_has_lazy(eq))
}

fn check_compile_constraints(
    program: &CoreProgram,
    roots: &BTreeSet<String>,
    resolution: &ProjectResolution,
    parsed_modules: &BTreeMap<ModuleId, Module>,
    host_modules: &[HostModuleSpec],
    entry_file: &str,
    constraints: CompileConstraints,
) -> Result<(), DiagnosticBag> {
    let closure = compute_reachable_closure(program, roots);
    let origins = build_func_origins(resolution, parsed_modules, host_modules);
    let mut bag = DiagnosticBag::new();
    let mut seen: BTreeSet<(DiagnosticCode, String)> = BTreeSet::new();

    let push_diag = |bag: &mut DiagnosticBag,
                     seen: &mut BTreeSet<(DiagnosticCode, String)>,
                     code: DiagnosticCode,
                     func_name: &str,
                     span: Span,
                     detail: String| {
        if seen.insert((code, func_name.to_owned())) {
            bag.push(Diagnostic::error(code, span, detail));
        }
    };

    let reachable_nodes: Vec<String> = program
        .funcs
        .iter()
        .filter(|f| closure.reachable_funcs.contains(&f.name))
        .map(|f| f.name.clone())
        .collect();
    let cyclic_funcs = if constraints.forbid_recursion {
        find_cyclic_nodes(&reachable_nodes, &closure.edges)
    } else {
        BTreeSet::new()
    };

    for func in &program.funcs {
        if !closure.reachable_funcs.contains(&func.name) {
            continue;
        }
        let origin = resolve_func_origin(&func.name, &origins);
        let span = span_for_func(&func.name, &origins, &closure.parent_caller, entry_file);

        if constraints.forbid_host_imports || constraints.forbid_effects {
            let mut bound: BTreeSet<String> = func.params.iter().cloned().collect();
            let mut host_hit = None;
            let mut effect_hit = None;
            core_expr_check_host_and_effects(
                &func.body,
                origin,
                host_modules,
                &mut bound,
                &mut host_hit,
                &mut effect_hit,
            );
            if constraints.forbid_host_imports
                && let Some(reason) = host_hit
            {
                push_diag(
                    &mut bag,
                    &mut seen,
                    CODE_FORBIDDEN_HOST_IMPORT,
                    &func.name,
                    span.clone(),
                    format!("function `{}` {reason}", func.name),
                );
            }
            if constraints.forbid_effects {
                if effect_hit.is_none() && func.purity >= Purity::ReadOnlyEffect {
                    effect_hit = Some(format!("has impure effect level {:?}", func.purity));
                }
                if let Some(reason) = effect_hit {
                    push_diag(
                        &mut bag,
                        &mut seen,
                        CODE_FORBIDDEN_EFFECT,
                        &func.name,
                        span.clone(),
                        format!("function `{}` {reason}", func.name),
                    );
                }
            }
        }

        if constraints.forbid_recursion
            && (cyclic_funcs.contains(&func.name) || core_expr_has_cyclic_letrec(&func.body))
        {
            push_diag(
                &mut bag,
                &mut seen,
                CODE_FORBIDDEN_RECURSION,
                &func.name,
                span.clone(),
                format!(
                    "function `{}` contains forbidden direct or mutual recursion",
                    func.name
                ),
            );
        }

        if constraints.forbid_lazy
            && (core_expr_has_lazy_thunk(&func.body) || origin.is_some_and(origin_has_lazy))
        {
            push_diag(
                &mut bag,
                &mut seen,
                CODE_FORBIDDEN_LAZY,
                &func.name,
                span,
                format!(
                    "function `{}` uses forbidden `lazy` evaluation or thunk creation",
                    func.name
                ),
            );
        }
    }

    if bag.has_errors(false) {
        return Err(bag);
    }
    Ok(())
}
