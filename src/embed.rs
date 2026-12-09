//! Embeddable library facade (`emet::embed`), host extension registry,
//! pure IDE query API (ADR 0024), and `mimoid` AOT compilation API (ADR 0025).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use crate::compiler::mcore_ir::compile_source_to_mcore_ir;
use crate::compiler::{
    BuildConfig as IrBuildConfig, TargetTriple, compile_mcore_bytes_with_mimoid,
    emit_mcore_ir_from_project_modules, emit_package_mcore_ir_with_provider, map_mimoid_error,
};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::eval::{
    EvalConfig, EvalOutcome, EvalResult, HostEffectHandler, ImportedEvalModule, Value,
    eval_modules_with_host,
};
use crate::fmt::format_source;
use crate::json::JsonValue;
use crate::lint::lint_project_with_provider as lint_project_provider_impl;
use crate::lsp::LspServer;
use crate::manifest::EmetManifest;
use crate::module::{ImportItems, ModuleId, PackageOrigin, ProjectResolution};
use crate::syntax::{Decl, Module, TypeExpr, VisibilitySpec};
use crate::typesys::{
    check_project_modules_with_provider_overlay_and_host, format_scheme_for_hover,
};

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
}

/// Public export metadata reported by [`LoadedProgram::exports`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportInfo {
    pub name: String,
    pub signature: String,
    pub arity: usize,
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

    /// Loads, resolves, and statically typechecks an `emet.toml` project via `provider`.
    pub fn load_project(
        &self,
        root_dir: &Path,
        provider: &dyn SourceProvider,
    ) -> Result<LoadedProgram, DiagnosticBag> {
        let checked = check_project_modules_with_provider_overlay_and_host(
            root_dir,
            &BTreeMap::new(),
            provider,
            &self.host_modules,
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

        // Compute modules reachable from `entry_id` through non-empty imports only,
        // ensuring empty imports (`import M ()`) neither expose symbols nor leak transitively.
        let mut reachable_non_empty: BTreeSet<ModuleId> = BTreeSet::new();
        let mut active_host_names: BTreeSet<String> = BTreeSet::new();
        let mut seen_empty_host_names: BTreeSet<String> = BTreeSet::new();
        let mut work: Vec<ModuleId> = vec![entry_id.clone()];
        while let Some(cur) = work.pop() {
            if let Some(imports) = res.module_imports.get(&cur) {
                for imp in imports {
                    if let Some(target_id) = res.resolve_import_target(&cur, imp, &host_names) {
                        if matches!(imp.items, ImportItems::Empty) {
                            if target_id.package == PackageOrigin::Host {
                                seen_empty_host_names.insert(target_id.segments.join("::"));
                            }
                            continue;
                        }
                        if target_id.package == PackageOrigin::Host {
                            active_host_names.insert(target_id.segments.join("::"));
                        } else if reachable_non_empty.insert(target_id.clone()) {
                            work.push(target_id);
                        }
                    }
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
            imported.push(ImportedEvalModule {
                module_key: mod_id.to_string(),
                aliases,
                module: m.clone(),
                import_all: entry_import_all.contains(mod_id),
                import_named: entry_import_named.get(mod_id).cloned(),
                export_unqualified: false,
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

        let mut exports = Vec::new();
        let entry_art = checked.artifacts.get(&entry_id);
        let mut arity_map: BTreeMap<String, usize> = BTreeMap::new();
        for decl in &entry_module.decls {
            if let Decl::FunEq(eq) = &decl.node {
                arity_map.entry(eq.name.clone()).or_insert(eq.params.len());
            }
        }
        for decl in &entry_module.decls {
            if let Decl::TypeSig { vis, name, ty, .. } = &decl.node
                && *vis != VisibilitySpec::Private
            {
                let signature = entry_art
                    .and_then(|a| a.top_level_schemes.get(name))
                    .map_or_else(
                        || format_type_expr_fallback(&ty.node),
                        format_scheme_for_hover,
                    );
                let arity = arity_map
                    .get(name)
                    .copied()
                    .unwrap_or_else(|| count_type_arrows(&ty.node));
                exports.push(ExportInfo {
                    name: name.clone(),
                    signature,
                    arity,
                });
            }
        }

        Ok(LoadedProgram {
            manifest: res.manifest.clone(),
            resolution: res,
            parsed_modules,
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
            emit_ir_dumps: false,
        };
        let out = compile_mcore_bytes_with_mimoid(&linked_mcor, &mimoid_opts)?;
        Ok(CompiledProgramArtifact {
            target: opts.target,
            artifact: out.artifact,
            wasm: out.wasm,
            mcore_ir: linked_mcor,
            abi: out.abi,
        })
    }
}

/// Checked, ready-to-execute multi-module Emet program loaded by [`EmbedEngine`].
#[derive(Clone)]
pub struct LoadedProgram {
    manifest: EmetManifest,
    resolution: ProjectResolution,
    parsed_modules: BTreeMap<ModuleId, Module>,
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
        eval_modules_with_host(
            &self.entry_module,
            &self.imported,
            &self.host_modules,
            fn_name,
            args,
            config,
            host_ref,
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
            &self.host_modules,
            optimize,
        )
    }

    /// Compiles this loaded multi-module program in memory using the embedded `mimoid` backend.
    pub fn compile(
        &self,
        opts: &EmbedCompileOptions,
    ) -> Result<CompiledProgramArtifact, DiagnosticBag> {
        let mcor_bytes = self.emit_mcore_ir_v2(opts.optimize)?;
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
            emit_ir_dumps: false,
        };
        let out = compile_mcore_bytes_with_mimoid(&mcor_bytes, &mimoid_opts)?;
        Ok(CompiledProgramArtifact {
            target: opts.target,
            artifact: out.artifact,
            wasm: out.wasm,
            mcore_ir: mcor_bytes,
            abi: out.abi,
        })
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
    Some(IdeDocumentSymbol {
        name,
        detail,
        kind,
        range,
        selection_range,
        children,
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
