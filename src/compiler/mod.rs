//! Compiler pipeline (`mCore` -> `mcore-ir` -> `mimoid`, plus `mSSA` VM)
//! and `emet build` CLI driver (ADR 0006, ADR 0016, ADR 0017, ADR 0023, ADR 0025).

pub(crate) mod backend_support;
mod byte_text_lowering;
mod compare_lowering;
mod exact_int;
mod float_lowering;
pub mod mcore;
pub mod mcore_ir;
pub mod mssa;
mod spec_plan;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::diagnostic::{
    ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, OutputFormat, SourceMap, Span,
    format_diagnostics,
};
use crate::embed::HostModuleSpec;
use crate::eval::{AssumeMode, EvalConfig, EvalResult, Value};
use crate::manifest::{EmetManifest, find_manifest_root};
use crate::module::{
    ImportItems, ModuleId, PackageOrigin, ProjectResolution, resolve_project_with_provider,
};
use crate::profiler::{
    CompilePipelineProfile, ProfileMode, ProfileTimer, measure_opt_us, parse_profile_flag,
    write_profile_stderr,
};
use crate::syntax::{Decl, Module, VisibilitySpec, parse_module, validate_source_bytes};
pub use crate::typesys::CompileBoundary;
use crate::typesys::{
    ResolvedClassSites, check_module_for_lowering, check_module_for_lowering_with_boundary,
    check_project_modules_with_provider_overlay_host_options_and_profile,
};
use crate::vfs::{OsSourceProvider, SourceProvider};

use mcore::{
    CoreProgram, LoweredPackage, OptimizationStats, PackageModuleInput,
    lower_module_to_mcore_for_lowering, lower_modules_to_mcore_for_lowering,
    lower_modules_to_mcore_with_haskell, mangle_module_symbol, optimize_mcore,
};
use mcore_ir::{
    McoreIrArtifacts, emit_mcore_ir_artifacts, emit_mcore_ir_from_lowered,
    emit_mcore_ir_from_lowered_with_host, lower_core_to_mcore_ir_with_haskell,
};
use mssa::{SsaProgram, exec_ssa_program, lower_mcore_to_mssa};

pub const CHECK_HELP: &str = "\
Check whether Emet sources compile without emitting artifacts

Usage:
  emet check [OPTIONS] [<PATH>]

Arguments:
  <PATH>    Entry .emet file or project directory (defaults to current directory)

Options:
      --target <TRIPLE>  Target triple to validate against
      --emit <KIND>      Emit kind to validate against (auto, wasm, mcore-ir, exe, obj, staticlib, sharedlib)
      --stdlib           Validate under stdlib self-definition boundary
      --no-opt           Skip mCore optimization passes
      --format <FMT>     Diagnostic output format: human or json
  -h, --help             Print help information
";

pub const BUILD_HELP: &str = "\
Build Emet sources to WebAssembly, native binaries, mcore-ir (MCOR), or library artifacts

Usage:
  emet build [<INPUT.emet>] [OPTIONS]

Options:
  -o <OUTPUT>            Write compiled output to <OUTPUT> (use `-` for stdout)
      --emit <KIND>      Output artifact kind: auto, wasm, mcore-ir, exe, obj, staticlib, or sharedlib (default: auto)
      --target <TRIPLE>  Target triple (wasm32-unknown-unknown, wasm32-wasip1, wasm32-wasip2, aarch64-apple-darwin, aarch64-unknown-linux-gnu, x86_64-unknown-linux-gnu, x86_64-unknown-linux-musl, x86_64-pc-windows-gnu, x86_64-pc-windows-msvc)
      --release          Enable optimizations (default)
      --no-opt           Disable mCore optimizations
      --no-tail-call     Disable WebAssembly return_call tail-call emission
      --concurrency <MODE>
                         Runtime concurrency mode: single-thread or multi-thread (default: single-thread)
      --wasm-compiler    Use WASI compiler mode when delegating to emetc
      --emetc <PATH>     Override compiler driver binary path
      --emetc-mcore-ir   Pass MCOR binary via stdin when invoking --emetc
      --mimoid <PATH>    Override built-in mimoid crate with external mimoid binary (or MIMOID env var)
      --link-mcor <PATH> Statically link additional .mcor binary module(s) before compilation (repeatable)
      --dump-mcore       Print mCore IR to stderr
      --dump-mssa        Print mSSA IR to stderr
      --stats            Print optimization statistics to stderr
      --profile          Print compile pipeline profile table to stderr
      --profile-json     Print compile pipeline profile as single-line JSON to stderr
      --format <FMT>     Diagnostic output format: human or json
      --stdlib           Compile a standard library module in self-definition mode
  -h, --help             Print help information
";

/// Output artifact kind for `emet build`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmitKind {
    #[default]
    Auto,
    Wasm,
    McoreIr,
    Exe,
    Obj,
    StaticLib,
    SharedLib,
}

impl EmitKind {
    /// Parses an `--emit` flag value (`auto`, `wasm`, `mcore-ir`, `exe`, `obj`, `staticlib`, `sharedlib`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "auto" => Ok(Self::Auto),
            "wasm" => Ok(Self::Wasm),
            "mcore-ir" => Ok(Self::McoreIr),
            "exe" => Ok(Self::Exe),
            "obj" => Ok(Self::Obj),
            "staticlib" | "static-lib" | "static_lib" => Ok(Self::StaticLib),
            "sharedlib" | "shared-lib" | "shared_lib" => Ok(Self::SharedLib),
            other => Err(format!(
                "unsupported emit kind `{other}` (expected auto, wasm, mcore-ir, exe, obj, staticlib, or sharedlib)"
            )),
        }
    }

    #[must_use]
    pub const fn to_mimoid(self) -> mimoid::EmitKind {
        match self {
            Self::Auto | Self::Wasm | Self::McoreIr => mimoid::EmitKind::Auto,
            Self::Exe => mimoid::EmitKind::Exe,
            Self::Obj => mimoid::EmitKind::Obj,
            Self::StaticLib => mimoid::EmitKind::StaticLib,
            Self::SharedLib => mimoid::EmitKind::SharedLib,
        }
    }
}

/// Supported compilation target triples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TargetTriple {
    #[default]
    Wasm32UnknownUnknown,
    Wasm32WasiP1,
    Wasm32WasiP2,
    Aarch64AppleDarwin,
    Aarch64UnknownLinuxGnu,
    X86_64UnknownLinuxGnu,
    X86_64UnknownLinuxMusl,
    X86_64PcWindowsGnu,
    X86_64PcWindowsMsvc,
}

impl TargetTriple {
    /// Parses a target triple string (also accepting `"wasm32"` shorthand).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "wasm32" | "wasm32-unknown-unknown" => Ok(Self::Wasm32UnknownUnknown),
            "wasm32-wasip1" => Ok(Self::Wasm32WasiP1),
            "wasm32-wasip2" => Ok(Self::Wasm32WasiP2),
            "aarch64-apple-darwin" => Ok(Self::Aarch64AppleDarwin),
            "aarch64-unknown-linux-gnu" => Ok(Self::Aarch64UnknownLinuxGnu),
            "x86_64-unknown-linux-gnu" => Ok(Self::X86_64UnknownLinuxGnu),
            "x86_64-unknown-linux-musl" => Ok(Self::X86_64UnknownLinuxMusl),
            "x86_64-pc-windows-gnu" => Ok(Self::X86_64PcWindowsGnu),
            "x86_64-pc-windows-msvc" => Ok(Self::X86_64PcWindowsMsvc),
            other => Err(format!("unsupported target triple `{other}`")),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wasm32UnknownUnknown => "wasm32-unknown-unknown",
            Self::Wasm32WasiP1 => "wasm32-wasip1",
            Self::Wasm32WasiP2 => "wasm32-wasip2",
            Self::Aarch64AppleDarwin => "aarch64-apple-darwin",
            Self::Aarch64UnknownLinuxGnu => "aarch64-unknown-linux-gnu",
            Self::X86_64UnknownLinuxGnu => "x86_64-unknown-linux-gnu",
            Self::X86_64UnknownLinuxMusl => "x86_64-unknown-linux-musl",
            Self::X86_64PcWindowsGnu => "x86_64-pc-windows-gnu",
            Self::X86_64PcWindowsMsvc => "x86_64-pc-windows-msvc",
        }
    }

    #[must_use]
    pub const fn to_mimoid(self) -> mimoid::TargetTriple {
        match self {
            Self::Wasm32UnknownUnknown => mimoid::TargetTriple::Wasm32UnknownUnknown,
            Self::Wasm32WasiP1 => mimoid::TargetTriple::Wasm32Wasip1,
            Self::Wasm32WasiP2 => mimoid::TargetTriple::Wasm32Wasip2,
            Self::Aarch64AppleDarwin => mimoid::TargetTriple::Aarch64AppleDarwin,
            Self::Aarch64UnknownLinuxGnu => mimoid::TargetTriple::Aarch64UnknownLinuxGnu,
            Self::X86_64UnknownLinuxGnu => mimoid::TargetTriple::X86_64UnknownLinuxGnu,
            Self::X86_64UnknownLinuxMusl => mimoid::TargetTriple::X86_64UnknownLinuxMusl,
            Self::X86_64PcWindowsGnu => mimoid::TargetTriple::X86_64PcWindowsGnu,
            Self::X86_64PcWindowsMsvc => mimoid::TargetTriple::X86_64PcWindowsMsvc,
        }
    }

    #[must_use]
    pub const fn is_wasm(self) -> bool {
        matches!(
            self,
            Self::Wasm32UnknownUnknown | Self::Wasm32WasiP1 | Self::Wasm32WasiP2
        )
    }

    #[must_use]
    pub const fn is_windows(self) -> bool {
        matches!(self, Self::X86_64PcWindowsGnu | Self::X86_64PcWindowsMsvc)
    }

    #[must_use]
    pub const fn default_extension(self) -> &'static str {
        match self {
            Self::Wasm32UnknownUnknown | Self::Wasm32WasiP1 | Self::Wasm32WasiP2 => "wasm",
            Self::X86_64PcWindowsGnu | Self::X86_64PcWindowsMsvc => "obj",
            _ => "o",
        }
    }

    /// Returns the default output file extension (empty string for native executables).
    #[must_use]
    pub const fn default_extension_for(self, emit: EmitKind) -> &'static str {
        if matches!(emit, EmitKind::McoreIr) {
            return "mcore";
        }
        if self.is_wasm() {
            return "wasm";
        }
        match emit {
            EmitKind::Auto | EmitKind::Exe | EmitKind::Wasm => {
                if self.is_windows() {
                    "exe"
                } else {
                    ""
                }
            }
            EmitKind::Obj => {
                if self.is_windows() {
                    "obj"
                } else {
                    "o"
                }
            }
            EmitKind::StaticLib => match self {
                Self::X86_64PcWindowsMsvc => "lib",
                _ => "a",
            },
            EmitKind::SharedLib => match self {
                Self::Aarch64AppleDarwin => "dylib",
                Self::X86_64PcWindowsGnu | Self::X86_64PcWindowsMsvc => "dll",
                _ => "so",
            },
            EmitKind::McoreIr => "mcore",
        }
    }

    /// Returns `true` for Wasm targets supported directly without `--emit exe`/`obj`/etc.
    #[must_use]
    pub const fn supports_builtin_wasm(self) -> bool {
        self.is_wasm()
    }
}

const CODE_UNSUPPORTED_BUILTIN_TARGET: DiagnosticCode = DiagnosticCode::from_static("E09009");

fn validate_target_emit(target: TargetTriple, emit: EmitKind) -> Result<(), DiagnosticBag> {
    if emit == EmitKind::Wasm && !target.is_wasm() {
        return Err(DiagnosticBag::new().with(Diagnostic::error(
            CODE_UNSUPPORTED_BUILTIN_TARGET,
            Span::new("<cli>", 1, 1, ByteRange::new(0, 0)),
            format!(
                "native target `{}` cannot be compiled with `--emit wasm`; omit `--emit` or use `--emit exe|obj|staticlib|sharedlib|mcore-ir`",
                target.as_str()
            ),
        )));
    }
    if target == TargetTriple::Wasm32WasiP2
        && matches!(emit, EmitKind::StaticLib | EmitKind::SharedLib)
    {
        return Err(DiagnosticBag::new().with(Diagnostic::error(
            CODE_UNSUPPORTED_BUILTIN_TARGET,
            Span::new("<cli>", 1, 1, ByteRange::new(0, 0)),
            "target `wasm32-wasip2` does not support `--emit staticlib` or `--emit sharedlib`",
        )));
    }
    Ok(())
}

pub(crate) fn map_mimoid_error(err: mimoid::CompileError) -> DiagnosticBag {
    let code = match err.kind {
        mimoid::CompileErrorKind::Unsupported => CODE_UNSUPPORTED_BUILTIN_TARGET,
        mimoid::CompileErrorKind::UnhandledEffect => DiagnosticCode::from_static("E04001"),
        mimoid::CompileErrorKind::Decode => DiagnosticCode::from_static("E09005"),
        mimoid::CompileErrorKind::Validation
        | mimoid::CompileErrorKind::Lowering
        | mimoid::CompileErrorKind::Backend => DiagnosticCode::from_static("E09008"),
    };
    DiagnosticBag::new().with(Diagnostic::error(
        code,
        Span::new("<mimoid>", 1, 1, ByteRange::new(0, 0)),
        err.message,
    ))
}

pub(crate) fn compile_mcore_bytes_with_mimoid(
    mcor_bytes: &[u8],
    opts: &mimoid::CompileOptions,
) -> Result<mimoid::CompileOutput, DiagnosticBag> {
    mimoid::compile_mcore_binary(mcor_bytes, opts).map_err(map_mimoid_error)
}

/// Statically links multiple `MCOR` binary modules and compiles them via `mimoid`.
pub fn link_mcore_binaries_with_mimoid(
    binaries: &[&[u8]],
    opts: &mimoid::CompileOptions,
) -> Result<mimoid::CompileOutput, DiagnosticBag> {
    mimoid::compile_mcore_binaries(binaries, opts).map_err(map_mimoid_error)
}

fn mimoid_options_from_build_config(cfg: &BuildConfig) -> mimoid::CompileOptions {
    mimoid::CompileOptions {
        tail_call_mode: if cfg.tail_call {
            mimoid::TailCallMode::ReturnCall
        } else {
            mimoid::TailCallMode::PlainCall
        },
        optimize: cfg.optimize,
        target: cfg.target.to_mimoid(),
        emit: cfg.emit.to_mimoid(),
        emit_ir_dumps: cfg.dump_mcore || cfg.dump_mssa,
        enable_profiling: cfg.profile || cfg.profile_json,
        concurrency: cfg.concurrency,
        ..mimoid::CompileOptions::default()
    }
}

fn mimoid_options_for_entry(
    cfg: &BuildConfig,
    module: &mcore_ir::FrontendCoreModule,
) -> mimoid::CompileOptions {
    let mut opts = mimoid_options_from_build_config(cfg);
    if cfg.target == TargetTriple::Wasm32WasiP1
        && matches!(cfg.emit, EmitKind::Auto | EmitKind::Exe | EmitKind::Wasm)
        && backend_support::entry_uses_only_wasi_host_effects(module)
    {
        opts.rt_host_effects = mimoid::RtHostEffects::Wasi;
    }
    opts
}

/// Configuration for compiler lowering and `emet build`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildConfig {
    pub target: TargetTriple,
    pub emit: EmitKind,
    pub optimize: bool,
    pub tail_call: bool,
    pub concurrency: mimoid::ConcurrencyMode,
    pub wasm_compiler: bool,
    pub emetc_path: Option<PathBuf>,
    pub emetc_mcore_ir: bool,
    pub mimoid_path: Option<PathBuf>,
    pub link_mcors: Vec<PathBuf>,
    pub dump_mcore: bool,
    pub dump_mssa: bool,
    pub stats: bool,
    pub profile: bool,
    pub profile_json: bool,
    pub format: OutputFormat,
    pub assume_mode: AssumeMode,
    pub boundary: CompileBoundary,
}

/// The end that a program adds to the text of an integer that `main` returns. `None` when
/// the output `emit` for `target` is not a program that prints the value of `main`.
pub(crate) fn printed_end(target: TargetTriple, emit: EmitKind) -> Option<&'static str> {
    let is_library = match emit {
        EmitKind::Exe => false,
        EmitKind::Obj | EmitKind::StaticLib | EmitKind::SharedLib => true,
        EmitKind::Auto | EmitKind::Wasm | EmitKind::McoreIr => matches!(
            target,
            TargetTriple::Wasm32UnknownUnknown | TargetTriple::Wasm32WasiP2
        ),
    };
    // On wasm32-wasip1, mimoid ends a number with a newline, but not a text.
    match target {
        _ if is_library => None,
        TargetTriple::Wasm32WasiP1 => Some("\n"),
        _ => Some(""),
    }
}

impl BuildConfig {
    fn printed_end(&self) -> Option<&'static str> {
        printed_end(self.target, self.emit)
    }
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            target: TargetTriple::Wasm32UnknownUnknown,
            emit: EmitKind::Auto,
            optimize: true,
            tail_call: true,
            concurrency: mimoid::ConcurrencyMode::SingleThread,
            wasm_compiler: false,
            emetc_path: None,
            emetc_mcore_ir: false,
            mimoid_path: None,
            link_mcors: Vec::new(),
            dump_mcore: false,
            dump_mssa: false,
            stats: false,
            profile: false,
            profile_json: false,
            format: OutputFormat::Human,
            assume_mode: AssumeMode::Check,
            boundary: CompileBoundary::Standard,
        }
    }
}

/// Compiled IRs and Wasm binary produced from an Emet module.
#[derive(Debug, Clone)]
pub struct CompiledArtifacts {
    pub core: CoreProgram,
    pub ssa: SsaProgram,
    pub wasm: Vec<u8>,
    pub stats: OptimizationStats,
}

/// Lowers a parsed [`Module`] through `mCore` -> `mcore-ir` -> `mimoid` (plus `mSSA` when pure).
pub fn compile_module_to_artifacts(
    file: &str,
    source: &str,
    module: &Module,
    config: &BuildConfig,
) -> Result<CompiledArtifacts, DiagnosticBag> {
    validate_target_emit(config.target, config.emit)?;
    let mut bag = DiagnosticBag::new();
    let sites = check_module_for_lowering_with_boundary(
        file,
        source,
        module,
        &mut bag,
        None,
        &config.boundary,
    );
    if bag.has_errors(false) {
        return Err(bag);
    }

    let mut lowered = lower_module_to_mcore_for_lowering(module, Some(sites))?;
    mcore_ir::render_single_file_origins(&mut lowered, file, source);
    compile_lowered_to_artifacts(lowered, config)
}

/// Resolves, checks, and compiles an `emet.toml` package to `mCore` -> `mcore-ir` -> `mimoid` (plus `mSSA` when pure).
pub fn compile_package_to_artifacts(
    project_root: &Path,
    config: &BuildConfig,
) -> Result<CompiledArtifacts, DiagnosticBag> {
    validate_target_emit(config.target, config.emit)?;
    let (lowered, _) = lower_package_to_mcore_with_sources(project_root).map_err(|(bag, _)| bag)?;
    compile_lowered_to_artifacts(lowered, config)
}

fn compile_lowered_to_artifacts(
    mut lowered: LoweredPackage,
    config: &BuildConfig,
) -> Result<CompiledArtifacts, DiagnosticBag> {
    let stats = if config.optimize {
        optimize_mcore(&mut lowered.program)
    } else {
        OptimizationStats::default()
    };
    let mut frontend = lower_core_to_mcore_ir_with_haskell(
        &lowered.program,
        &lowered.func_constraints,
        &[],
        lowered.exports(config.printed_end()),
        Some(&lowered.compiled_haskell),
    )?;
    backend_support::check_backend_support(&mut frontend, &lowered.references)?;
    let mcor_bytes = frontend.to_binary_bytes()?;
    let mimoid_out =
        compile_mcore_bytes_with_mimoid(&mcor_bytes, &mimoid_options_for_entry(config, &frontend))?;
    let core = lowered.program;
    let ssa = lower_mcore_to_mssa(&core).unwrap_or_else(|_| SsaProgram {
        funcs: Vec::new(),
        ctors: core.ctors.clone(),
        perceus_stats: Default::default(),
    });
    Ok(CompiledArtifacts {
        core,
        ssa,
        wasm: mimoid_out.artifact,
        stats,
    })
}

/// Parses, type-checks, compiles to `mCore` -> `mSSA`, and executes
/// `fn_name` in the deterministic `mSSA` VM for differential testing.
pub fn compile_and_run_compiled(
    file: &str,
    source: &str,
    fn_name: &str,
    args: Vec<Value>,
    eval_cfg: &EvalConfig,
    build_cfg: &BuildConfig,
) -> Result<EvalResult, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let Some(module) = parse_module(file, source, &mut bag) else {
        return Err(bag);
    };
    let mut cfg = build_cfg.clone();
    cfg.assume_mode = eval_cfg.assume_mode;
    let sites = check_module_for_lowering(file, source, &module, &mut bag, None);
    if bag.has_errors(false) {
        return Err(bag);
    }
    let mut core = lower_module_to_mcore_for_lowering(&module, Some(sites))?.program;
    if cfg.optimize {
        let _ = optimize_mcore(&mut core);
    }
    let ssa = lower_mcore_to_mssa(&core)?;
    exec_ssa_program(&ssa, fn_name, args, eval_cfg)
}

fn derive_stdlib_module_name(path: &Path) -> String {
    let raw = crate::vfs::display_path_slashes(path);
    let mod_name = if let Some((_, after)) = raw.rsplit_once("/stdlib/") {
        after
            .strip_suffix(".emet")
            .unwrap_or(after)
            .replace('/', ".")
    } else if let Some(after) = raw.strip_prefix("stdlib/") {
        after
            .strip_suffix(".emet")
            .unwrap_or(after)
            .replace('/', ".")
    } else {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned()
    };
    crate::stdlib::normalize_module_name(&mod_name).to_owned()
}

fn parse_emit_flag(
    args: &[String],
    idx: usize,
    cfg: &mut BuildConfig,
    stderr: &mut dyn Write,
) -> Result<usize, i32> {
    let Some(val) = args.get(idx + 1) else {
        let _ = writeln!(
            stderr,
            "error: `--emit` requires `auto`, `wasm`, `mcore-ir`, `exe`, `obj`, `staticlib`, or `sharedlib`"
        );
        return Err(2);
    };
    match EmitKind::parse(val) {
        Ok(kind) => {
            cfg.emit = kind;
            Ok(idx + 2)
        }
        Err(msg) => {
            let _ = writeln!(stderr, "error: {msg}");
            Err(2)
        }
    }
}

fn parse_target_flag(
    args: &[String],
    idx: usize,
    cfg: &mut BuildConfig,
    stderr: &mut dyn Write,
) -> Result<usize, i32> {
    let Some(val) = args.get(idx + 1) else {
        let _ = writeln!(stderr, "error: `--target` requires a target triple");
        return Err(2);
    };
    match TargetTriple::parse(val) {
        Ok(t) => {
            cfg.target = t;
            Ok(idx + 2)
        }
        Err(msg) => {
            let _ = writeln!(stderr, "error: {msg}");
            Err(2)
        }
    }
}

fn parse_format_flag(
    args: &[String],
    idx: usize,
    cfg: &mut BuildConfig,
    stderr: &mut dyn Write,
) -> Result<usize, i32> {
    let Some(val) = args.get(idx + 1) else {
        let _ = writeln!(stderr, "error: `--format` requires `human` or `json`");
        return Err(2);
    };
    match val.as_str() {
        "human" => {
            cfg.format = OutputFormat::Human;
            Ok(idx + 2)
        }
        "json" => {
            cfg.format = OutputFormat::Json;
            Ok(idx + 2)
        }
        other => {
            let _ = writeln!(stderr, "error: unsupported format `{other}`");
            Err(2)
        }
    }
}

/// Entry point for `emet check` (ADR 0101).
pub(crate) fn run_check_cli(
    args: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let mut input_path: Option<PathBuf> = None;
    let mut cfg = BuildConfig::default();
    let mut stdlib_mode = false;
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
                    let _ = stdout.write_all(CHECK_HELP.as_bytes());
                    let _ = stdout.flush();
                    return 0;
                }
                "--emit" => match parse_emit_flag(args, idx, &mut cfg, stderr) {
                    Ok(next) => {
                        idx = next;
                        continue;
                    }
                    Err(code) => return code,
                },
                "--target" => match parse_target_flag(args, idx, &mut cfg, stderr) {
                    Ok(next) => {
                        idx = next;
                        continue;
                    }
                    Err(code) => return code,
                },
                "--stdlib" => {
                    stdlib_mode = true;
                    idx += 1;
                    continue;
                }
                "--no-opt" => {
                    cfg.optimize = false;
                    idx += 1;
                    continue;
                }
                "--format" => match parse_format_flag(args, idx, &mut cfg, stderr) {
                    Ok(next) => {
                        idx = next;
                        continue;
                    }
                    Err(code) => return code,
                },
                opt if opt.starts_with('-') => {
                    let _ = writeln!(stderr, "error: unknown option `{opt}` for `check`");
                    let _ = stderr.flush();
                    return 2;
                }
                _ => {}
            }
        }
        if input_path.is_some() {
            let _ = writeln!(stderr, "error: unexpected extra input `{arg}` for `check`");
            let _ = stderr.flush();
            return 2;
        }
        input_path = Some(PathBuf::from(arg));
        idx += 1;
    }

    if cfg.emit != EmitKind::McoreIr
        && let Err(err_bag) = validate_target_emit(cfg.target, cfg.emit)
    {
        let sm = SourceMap::new();
        let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        let _ = stderr.flush();
        return 1;
    }

    let (resolved_input, project_root) = match resolve_build_input(input_path.as_deref()) {
        Ok(pair) => pair,
        Err(msg) => {
            let _ = writeln!(stderr, "error: {msg}");
            let _ = stderr.flush();
            return 2;
        }
    };
    if stdlib_mode {
        cfg.boundary = CompileBoundary::StdlibSelf {
            self_module: derive_stdlib_module_name(&resolved_input),
        };
    }

    let result = if let Some(root) = &project_root {
        build_package_mcore_ir_profiled(root, &cfg, false, stderr, None)
    } else {
        build_single_file_mcore_ir_profiled(&resolved_input, &cfg, false, stderr, None)
    };
    let _ = stderr.flush();
    match result {
        Ok(_) => 0,
        Err(code) => code,
    }
}

/// Entry point for `emet build`.
pub fn run_build_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let mut input_path: Option<PathBuf> = None;
    let mut output_path: Option<PathBuf> = None;
    let mut cfg = BuildConfig::default();
    let mut stdlib_mode = false;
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
                    let _ = stdout.write_all(BUILD_HELP.as_bytes());
                    let _ = stdout.flush();
                    return 0;
                }
                "-o" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `-o` requires an output path");
                        return 2;
                    };
                    output_path = Some(PathBuf::from(val));
                    idx += 2;
                    continue;
                }
                "--emit" => match parse_emit_flag(args, idx, &mut cfg, stderr) {
                    Ok(next) => {
                        idx = next;
                        continue;
                    }
                    Err(code) => return code,
                },
                "--target" => match parse_target_flag(args, idx, &mut cfg, stderr) {
                    Ok(next) => {
                        idx = next;
                        continue;
                    }
                    Err(code) => return code,
                },
                "--release" => {
                    cfg.optimize = true;
                    idx += 1;
                    continue;
                }
                "--no-opt" => {
                    cfg.optimize = false;
                    idx += 1;
                    continue;
                }
                "--no-tail-call" => {
                    cfg.tail_call = false;
                    idx += 1;
                    continue;
                }
                "--concurrency" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(
                            stderr,
                            "error: `--concurrency` requires `single-thread` or `multi-thread`"
                        );
                        return 2;
                    };
                    match val.as_str() {
                        "single-thread" | "single_thread" => {
                            cfg.concurrency = mimoid::ConcurrencyMode::SingleThread;
                        }
                        "multi-thread" | "multi_thread" => {
                            cfg.concurrency = mimoid::ConcurrencyMode::MultiThread;
                        }
                        other => {
                            let _ = writeln!(
                                stderr,
                                "error: unsupported concurrency mode `{other}` (expected single-thread or multi-thread)"
                            );
                            return 2;
                        }
                    }
                    idx += 2;
                    continue;
                }
                "--wasm-compiler" => {
                    cfg.wasm_compiler = true;
                    idx += 1;
                    continue;
                }
                "--emetc" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--emetc` requires a path");
                        return 2;
                    };
                    cfg.emetc_path = Some(PathBuf::from(val));
                    idx += 2;
                    continue;
                }
                "--emetc-mcore-ir" => {
                    cfg.emetc_mcore_ir = true;
                    idx += 1;
                    continue;
                }
                "--mimoid" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--mimoid` requires a path");
                        return 2;
                    };
                    cfg.mimoid_path = Some(PathBuf::from(val));
                    idx += 2;
                    continue;
                }
                "--link-mcor" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--link-mcor` requires a path");
                        return 2;
                    };
                    cfg.link_mcors.push(PathBuf::from(val));
                    idx += 2;
                    continue;
                }
                "--dump-mcore" => {
                    cfg.dump_mcore = true;
                    idx += 1;
                    continue;
                }
                "--dump-mssa" => {
                    cfg.dump_mssa = true;
                    idx += 1;
                    continue;
                }
                "--stats" => {
                    cfg.stats = true;
                    idx += 1;
                    continue;
                }
                opt if parse_profile_flag(opt, &mut cfg.profile, &mut cfg.profile_json) => {
                    idx += 1;
                    continue;
                }
                "--format" => match parse_format_flag(args, idx, &mut cfg, stderr) {
                    Ok(next) => {
                        idx = next;
                        continue;
                    }
                    Err(code) => return code,
                },
                "--stdlib" => {
                    stdlib_mode = true;
                    idx += 1;
                    continue;
                }
                opt if opt.starts_with('-') => {
                    let _ = writeln!(stderr, "error: unknown option `{opt}` for `build`");
                    return 2;
                }
                _ => {}
            }
        }
        if input_path.is_some() {
            let _ = writeln!(stderr, "error: unexpected extra input `{arg}` for `build`");
            return 2;
        }
        input_path = Some(PathBuf::from(arg));
        idx += 1;
    }

    let only_link_mcors =
        input_path.is_none() && !cfg.link_mcors.is_empty() && resolve_build_input(None).is_err();

    let (resolved_input, project_root) = if only_link_mcors {
        (cfg.link_mcors[0].clone(), None)
    } else {
        match resolve_build_input(input_path.as_deref()) {
            Ok(pair) => pair,
            Err(msg) => {
                let _ = writeln!(stderr, "error: {msg}");
                return 2;
            }
        }
    };
    if stdlib_mode {
        cfg.boundary = CompileBoundary::StdlibSelf {
            self_module: derive_stdlib_module_name(&resolved_input),
        };
    }

    let default_ext = cfg.target.default_extension_for(cfg.emit);
    let write_stdout = output_path.as_deref() == Some(Path::new("-"));
    let resolved_output = output_path.unwrap_or_else(|| resolved_input.with_extension(default_ext));

    let mut extra_mcor_bytes: Vec<Vec<u8>> = Vec::with_capacity(cfg.link_mcors.len());
    for mcor_path in &cfg.link_mcors {
        match fs::read(mcor_path) {
            Ok(bytes) => extra_mcor_bytes.push(bytes),
            Err(err) => {
                let _ = writeln!(
                    stderr,
                    "error: failed to read `{}`: {err}",
                    mcor_path.display()
                );
                return 2;
            }
        }
    }

    // Resolve optional external compiler driver override (`--mimoid` / `MIMOID` or `--emetc` / `EMETC`).
    let mut mimoid_driver: Option<PathBuf> = None;
    if cfg.emit != EmitKind::McoreIr {
        if let Some(m) = cfg
            .mimoid_path
            .clone()
            .or_else(|| std::env::var_os("MIMOID").map(PathBuf::from))
        {
            mimoid_driver = Some(m);
        } else if let Some(emetc) = cfg
            .emetc_path
            .clone()
            .or_else(|| std::env::var_os("EMETC").map(PathBuf::from))
        {
            let is_mimoid_bin = emetc.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n == "mimoid" || n.starts_with("mimoid.") || n.starts_with("mimoid-")
            });
            if cfg.emetc_mcore_ir || is_mimoid_bin {
                mimoid_driver = Some(emetc);
            } else {
                return invoke_external_emetc(
                    &emetc,
                    &resolved_input,
                    &resolved_output,
                    &cfg,
                    stdout,
                    stderr,
                );
            }
        }
    }

    if mimoid_driver.is_none()
        && cfg.emit != EmitKind::McoreIr
        && let Err(err_bag) = validate_target_emit(cfg.target, cfg.emit)
    {
        let sm = SourceMap::new();
        let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        return 2;
    }

    let profile_mode = ProfileMode::from_flags(cfg.profile, cfg.profile_json);
    let total_timer = profile_mode.is_enabled().then(ProfileTimer::start);
    let mut pipe_prof = profile_mode
        .is_enabled()
        .then(CompilePipelineProfile::default);

    let for_target = cfg.emit != EmitKind::McoreIr;
    let ir_art = if only_link_mcors {
        None
    } else if let Some(root) = &project_root {
        match build_package_mcore_ir_profiled(root, &cfg, for_target, stderr, pipe_prof.as_mut()) {
            Ok(a) => Some(a),
            Err(code) => return code,
        }
    } else {
        match build_single_file_mcore_ir_profiled(
            &resolved_input,
            &cfg,
            for_target,
            stderr,
            pipe_prof.as_mut(),
        ) {
            Ok(a) => Some(a),
            Err(code) => return code,
        }
    };

    let mut all_mcor_slices: Vec<&[u8]> = Vec::new();
    if let Some(ref art) = ir_art {
        all_mcor_slices.push(art.binary.as_slice());
    }
    for bytes in &extra_mcor_bytes {
        all_mcor_slices.push(bytes.as_slice());
    }

    if let Some(driver) = mimoid_driver {
        let driver_input = if extra_mcor_bytes.is_empty() {
            ir_art.as_ref().expect("ir_art present").binary.clone()
        } else {
            match mimoid::link_mcore_binaries(&all_mcor_slices).map_err(map_mimoid_error) {
                Ok(merged) => merged,
                Err(err_bag) => {
                    let sm = SourceMap::new();
                    let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
                    let _ = stderr.write_all(rendered.as_bytes());
                    return 1;
                }
            }
        };
        let code = invoke_mimoid_mcore_ir(
            &driver,
            &driver_input,
            &resolved_output,
            &cfg,
            stdout,
            stderr,
        );
        if code == 0
            && let (Some(t), Some(mut prof)) = (total_timer, pipe_prof)
        {
            prof.frontend_timings_us.total_us = t.elapsed_us();
            write_profile_stderr(profile_mode, &prof, stderr);
        }
        return code;
    }

    if cfg.emit == EmitKind::McoreIr {
        if let Some(ref art) = ir_art
            && extra_mcor_bytes.is_empty()
        {
            let ssa_opt = if cfg.dump_mssa && mcore::has_effects(&art.core) {
                let _ = writeln!(
                    stderr,
                    "note: `--dump-mssa` cannot show a program with `handle` or `perform` for \
                     `--emit mcore-ir`; use `--emit exe` or `--emit wasm` to see the mSSA of mimoid"
                );
                None
            } else if cfg.dump_mssa {
                let sm = SourceMap::new();
                match lower_mcore_to_mssa(&art.core) {
                    Ok(s) => Some(s),
                    Err(err_bag) => {
                        let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
                        let _ = stderr.write_all(rendered.as_bytes());
                        return 1;
                    }
                }
            } else {
                None
            };

            if cfg.dump_mcore {
                let _ = stderr.write_all(mcore::dump_mcore(&art.core).as_bytes());
            }
            if cfg.dump_mssa
                && let Some(ssa) = &ssa_opt
            {
                let _ = stderr.write_all(mssa::dump_mssa(ssa).as_bytes());
            }
            if cfg.stats {
                let _ = stderr.write_all(format_stats(&art.stats).as_bytes());
            }
            let code = write_build_output(
                &resolved_output,
                write_stdout,
                false,
                &art.binary,
                stdout,
                stderr,
            );
            if code == 0
                && let (Some(t), Some(mut prof)) = (total_timer, pipe_prof)
            {
                prof.frontend_timings_us.total_us = t.elapsed_us();
                write_profile_stderr(profile_mode, &prof, stderr);
            }
            return code;
        }

        let merged = match mimoid::link_mcore_binaries(&all_mcor_slices).map_err(map_mimoid_error) {
            Ok(bytes) => bytes,
            Err(err_bag) => {
                let sm = SourceMap::new();
                let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
                let _ = stderr.write_all(rendered.as_bytes());
                return 1;
            }
        };
        let code = write_build_output(
            &resolved_output,
            write_stdout,
            false,
            &merged,
            stdout,
            stderr,
        );
        if code == 0
            && let (Some(t), Some(mut prof)) = (total_timer, pipe_prof)
        {
            prof.frontend_ir.mcor_bytes = merged.len();
            prof.frontend_timings_us.total_us = t.elapsed_us();
            write_profile_stderr(profile_mode, &prof, stderr);
        }
        return code;
    }

    let mimoid_res = measure_opt_us(
        pipe_prof
            .as_mut()
            .map(|p| &mut p.frontend_timings_us.backend_total_us),
        || {
            if extra_mcor_bytes.is_empty() {
                let art = ir_art.as_ref().expect("ir_art present");
                compile_mcore_bytes_with_mimoid(
                    &art.binary,
                    &mimoid_options_for_entry(&cfg, &art.frontend),
                )
            } else if cfg.target == TargetTriple::Wasm32WasiP1
                && matches!(cfg.emit, EmitKind::Auto | EmitKind::Exe | EmitKind::Wasm)
            {
                let linked =
                    mimoid::link_mcore_binaries(&all_mcor_slices).map_err(map_mimoid_error)?;
                let module = mcore_ir::FrontendCoreModule::from_binary_bytes(&linked)?;
                compile_mcore_bytes_with_mimoid(&linked, &mimoid_options_for_entry(&cfg, &module))
            } else {
                link_mcore_binaries_with_mimoid(
                    &all_mcor_slices,
                    &mimoid_options_from_build_config(&cfg),
                )
            }
        },
    );

    let mimoid_out = match mimoid_res {
        Ok(out) => out,
        Err(err_bag) => {
            let sm = SourceMap::new();
            let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
            let _ = stderr.write_all(rendered.as_bytes());
            let has_unsupported = err_bag
                .resolve()
                .iter()
                .any(|d| d.code() == CODE_UNSUPPORTED_BUILTIN_TARGET);
            return if has_unsupported { 2 } else { 1 };
        }
    };

    if cfg.dump_mcore {
        let _ = writeln!(stderr, "; mCore IR");
        let _ = stderr.write_all(mimoid_out.mcore_ir.as_bytes());
    }
    if cfg.dump_mssa {
        let _ = writeln!(stderr, "; mSSA IR");
        let _ = stderr.write_all(mimoid_out.mssa_ir.as_bytes());
    }
    if cfg.stats {
        let _ = stderr.write_all(format_mimoid_stats(&mimoid_out.stats).as_bytes());
    }

    let executable =
        cfg.emit == EmitKind::Exe || (cfg.emit == EmitKind::Auto && !cfg.target.is_wasm());
    let code = write_build_output(
        &resolved_output,
        write_stdout,
        executable,
        &mimoid_out.artifact,
        stdout,
        stderr,
    );
    if code == 0
        && let (Some(t), Some(mut prof)) = (total_timer, pipe_prof)
    {
        if ir_art.is_none() {
            prof.frontend_ir.mcor_bytes = all_mcor_slices.iter().map(|s| s.len()).sum();
        }
        prof.mimoid = mimoid_out.profile;
        prof.frontend_timings_us.total_us = t.elapsed_us();
        write_profile_stderr(profile_mode, &prof, stderr);
    }
    code
}

fn format_mimoid_stats(stats: &mimoid::OptimizationStats) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "; stats: dicts={} handlers_tail={} handlers_cont={} inlined={} loops={} tail_calls={} rc_drops={}",
        stats.dicts_eliminated,
        stats.tail_resumptive_handlers,
        stats.general_cont_handlers,
        stats.inlined_calls,
        stats.loops_lowered,
        stats.tail_calls_emitted,
        stats.rc_drops_emitted
    );
    s
}

fn format_stats(stats: &OptimizationStats) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "; stats: passes={} dead_lets={} promoted_thunks={} folded={} tail_calls={}",
        stats.passes_run,
        stats.eliminated_dead_lets,
        stats.promoted_thunks,
        stats.folded_constants,
        stats.tail_calls_marked
    );
    s
}

fn write_build_output(
    resolved_output: &Path,
    write_stdout: bool,
    executable: bool,
    output_bytes: &[u8],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    if write_stdout {
        if let Err(err) = stdout.write_all(output_bytes).and_then(|()| stdout.flush()) {
            let _ = writeln!(stderr, "error: failed to write output to stdout: {err}");
            return 2;
        }
    } else {
        if let Some(parent) = resolved_output.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(err) = fs::write(resolved_output, output_bytes) {
            let _ = writeln!(
                stderr,
                "error: failed to write `{}`: {err}",
                resolved_output.display()
            );
            return 2;
        }
        #[cfg(unix)]
        if executable {
            use std::os::unix::fs::PermissionsExt;
            let result = fs::metadata(resolved_output).and_then(|meta| {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                fs::set_permissions(resolved_output, perms)
            });
            if let Err(err) = result {
                let _ = writeln!(
                    stderr,
                    "error: failed to set executable permission on `{}`: {err}",
                    resolved_output.display()
                );
                return 2;
            }
        }
        #[cfg(not(unix))]
        let _ = executable;
    }
    let _ = stderr.flush();
    0
}

fn parse_single_build_file_profiled(
    resolved_input: &Path,
    cfg: &BuildConfig,
    stderr: &mut dyn Write,
    mut profile: Option<&mut CompilePipelineProfile>,
) -> Result<(String, String, SourceMap, Module), i32> {
    let file_label = crate::vfs::display_path_slashes(resolved_input);
    let mut bag = DiagnosticBag::new();
    let source = {
        let timer = profile.as_ref().map(|_| ProfileTimer::start());
        let bytes = fs::read(resolved_input).map_err(|err| {
            let _ = writeln!(
                stderr,
                "error: failed to read `{}`: {err}",
                resolved_input.display()
            );
            2
        })?;
        let Some(source) = validate_source_bytes(&file_label, &bytes, &mut bag) else {
            let sm = SourceMap::new();
            let rendered = format_diagnostics(&bag, &sm, cfg.format, false);
            let _ = stderr.write_all(rendered.as_bytes());
            return Err(1);
        };
        if let (Some(t), Some(p)) = (timer, profile.as_deref_mut()) {
            p.frontend_timings_us.read_and_validate_us = p
                .frontend_timings_us
                .read_and_validate_us
                .saturating_add(t.elapsed_us());
        }
        source
    };
    let sm = SourceMap::new().with(&file_label, &source);
    let module = {
        let timer = profile.as_ref().map(|_| ProfileTimer::start());
        let Some(module) = parse_module(&file_label, &source, &mut bag) else {
            let rendered = format_diagnostics(&bag, &sm, cfg.format, false);
            let _ = stderr.write_all(rendered.as_bytes());
            return Err(1);
        };
        if let (Some(t), Some(p)) = (timer, profile) {
            p.frontend_timings_us.parse_us = p
                .frontend_timings_us
                .parse_us
                .saturating_add(t.elapsed_us());
        }
        module
    };
    Ok((file_label, source, sm, module))
}

/// Rejects the functions that a native or Wasm target cannot run. `emet check` and an
/// `mcore-ir` output have no target (Emet ADR 0157).
fn check_build_target(art: &mut McoreIrArtifacts, for_target: bool) -> Result<(), DiagnosticBag> {
    if for_target && backend_support::check_backend_support(&mut art.frontend, &art.references)? {
        art.binary = art.frontend.to_binary_bytes()?;
    }
    Ok(())
}

fn build_single_file_mcore_ir_profiled(
    resolved_input: &Path,
    cfg: &BuildConfig,
    for_target: bool,
    stderr: &mut dyn Write,
    mut profile: Option<&mut CompilePipelineProfile>,
) -> Result<McoreIrArtifacts, i32> {
    let (file_label, source, sm, module) =
        parse_single_build_file_profiled(resolved_input, cfg, stderr, profile.as_deref_mut())?;
    let Some(prof) = profile else {
        let built = emit_mcore_ir_artifacts(&file_label, &source, &module, cfg)
            .and_then(|mut art| check_build_target(&mut art, for_target).map(|()| art));
        return built.map_err(|err_bag| {
            let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
            let _ = stderr.write_all(rendered.as_bytes());
            1
        });
    };

    let mut bag = DiagnosticBag::new();
    let tc_timer = ProfileTimer::start();
    let sites = check_module_for_lowering_with_boundary(
        &file_label,
        &source,
        &module,
        &mut bag,
        Some(&mut prof.frontend_timings_us.typecheck),
        &cfg.boundary,
    );
    prof.frontend_timings_us.typecheck_us = tc_timer.elapsed_us();
    if bag.has_errors(false) {
        let rendered = format_diagnostics(&bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        return Err(1);
    }

    let decls_count = module.decls.len();
    let lower_timer = ProfileTimer::start();
    let mut lowered =
        lower_module_to_mcore_for_lowering(&module, Some(sites)).map_err(|err_bag| {
            let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
            let _ = stderr.write_all(rendered.as_bytes());
            1
        })?;
    mcore_ir::render_single_file_origins(&mut lowered, &file_label, &source);
    let stats = if cfg.optimize {
        optimize_mcore(&mut lowered.program)
    } else {
        OptimizationStats::default()
    };
    prof.frontend_timings_us.mcore_lower_and_opt_us = lower_timer.elapsed_us();

    let encode_timer = ProfileTimer::start();
    let frontend = mcore_ir::lower_core_to_mcore_ir_with_haskell(
        &lowered.program,
        &lowered.func_constraints,
        &[],
        lowered.exports(cfg.printed_end()),
        None,
    )
    .map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })?;
    let binary = frontend.to_binary_bytes().map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })?;
    prof.frontend_timings_us.mcore_ir_encode_us = encode_timer.elapsed_us();

    prof.frontend_ir.modules_count = 1;
    prof.frontend_ir.decls_count = decls_count;
    prof.frontend_ir.mcore_funcs = lowered.program.funcs.len();
    prof.frontend_ir.mcore_ctors = lowered.program.ctors.len();
    prof.frontend_ir.mcor_bytes = binary.len();
    prof.frontend_ir.optimization_stats = stats;

    let mut art = McoreIrArtifacts {
        core: lowered.program,
        stats,
        frontend,
        binary,
        references: lowered.references,
    };
    check_build_target(&mut art, for_target).map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })?;
    Ok(art)
}

fn lower_package_to_mcore_with_sources(
    project_root: &Path,
) -> Result<(LoweredPackage, SourceMap), (DiagnosticBag, SourceMap)> {
    lower_package_to_mcore_with_provider(project_root, &OsSourceProvider::new())
}

pub(crate) fn lower_package_to_mcore_with_provider(
    project_root: &Path,
    provider: &dyn SourceProvider,
) -> Result<(LoweredPackage, SourceMap), (DiagnosticBag, SourceMap)> {
    let res = resolve_project_with_provider(project_root, provider);
    if res.diagnostics.has_errors(false) || res.topological_order.is_none() {
        return Err((res.diagnostics, res.sources));
    }

    let checked = check_project_modules_with_provider_overlay_host_options_and_profile(
        project_root,
        &BTreeMap::new(),
        provider,
        &[],
        false,
        None,
        None,
    );
    if checked.bag.has_errors(false) {
        return Err((checked.bag, res.sources));
    }
    let parsed_modules = checked
        .parsed
        .into_iter()
        .filter(|(id, _)| {
            !matches!(
                id.package,
                PackageOrigin::Std | PackageOrigin::HsStd | PackageOrigin::Host
            )
        })
        .map(|(id, (_, _, module))| (id, module))
        .collect();
    let lowered = lower_parsed_modules_with_res_and_haskell(
        &res,
        &parsed_modules,
        &checked.resolved_class_sites,
        Some(&checked.compiled_haskell),
    )
    .map_err(|bag| (bag, res.sources.clone()))?;
    Ok((lowered, res.sources))
}

pub(crate) fn lower_parsed_modules_with_res_and_haskell(
    res: &ProjectResolution,
    parsed_modules: &BTreeMap<ModuleId, Module>,
    resolved_class_sites: &BTreeMap<String, ResolvedClassSites>,
    compiled_haskell: Option<&crate::haskell_import::CompiledHaskellBundle>,
) -> Result<LoweredPackage, DiagnosticBag> {
    let order = res.topological_order.as_deref().unwrap_or(&[]);
    let mut pub_fn_names: BTreeMap<ModuleId, BTreeSet<String>> = BTreeMap::new();
    for mod_id in order {
        if let Some(m) = parsed_modules.get(mod_id) {
            let mut pub_names = BTreeSet::new();
            for decl in &m.decls {
                if let Decl::TypeSig { vis, name, .. } = &decl.node
                    && *vis != VisibilitySpec::Private
                {
                    pub_names.insert(name.clone());
                }
            }
            pub_fn_names.insert(mod_id.clone(), pub_names);
        }
    }

    let mut inputs: Vec<PackageModuleInput<'_>> = Vec::new();
    for mod_id in order {
        let Some(module) = parsed_modules.get(mod_id) else {
            continue;
        };
        let is_entry = *mod_id == res.entry_module;
        let (imported_symbols, qualified_aliases) =
            collect_module_import_bindings(mod_id, res, &pub_fn_names, compiled_haskell)?;
        inputs.push(PackageModuleInput {
            module_id: mod_id.to_string(),
            is_entry,
            module,
            imported_symbols,
            qualified_aliases,
        });
    }

    let mut lowered = match compiled_haskell {
        Some(bundle) => lower_modules_to_mcore_with_haskell(
            &inputs,
            Some(resolved_class_sites.clone()),
            Some(bundle),
        ),
        None => lower_modules_to_mcore_for_lowering(&inputs, Some(resolved_class_sites.clone())),
    }?;
    // Each cycle origin names its file and position (Emet ADR 0135).
    let locate = |module_id: &str| {
        let (_, file) = res
            .module_files
            .iter()
            .find(|(id, _)| id.to_string() == module_id)?;
        let source = res.sources.get(file)?;
        Some((file.clone(), source.to_owned()))
    };
    crate::compiler::mcore::render_cyclic_origins(&mut lowered.program, &locate);
    crate::compiler::mcore::locate_std_references(&mut lowered.references, &locate);
    Ok(lowered)
}

pub(crate) fn emit_mcore_ir_from_project_modules_with_haskell(
    res: &ProjectResolution,
    parsed_modules: &BTreeMap<ModuleId, Module>,
    resolved_class_sites: &BTreeMap<String, ResolvedClassSites>,
    host_modules: &[HostModuleSpec],
    compiled_haskell: Option<&crate::haskell_import::CompiledHaskellBundle>,
    optimize: bool,
) -> Result<Vec<u8>, DiagnosticBag> {
    let lowered = lower_parsed_modules_with_res_and_haskell(
        res,
        parsed_modules,
        resolved_class_sites,
        compiled_haskell,
    )?;
    let cfg = BuildConfig {
        optimize,
        ..BuildConfig::default()
    };
    emit_mcore_ir_from_lowered_with_host(lowered, &cfg, host_modules).map(|a| a.binary)
}

pub(crate) fn emit_package_mcore_ir_with_provider(
    project_root: &Path,
    provider: &dyn SourceProvider,
    host_modules: &[HostModuleSpec],
    optimize: bool,
) -> Result<Vec<u8>, DiagnosticBag> {
    let (lowered, _) =
        lower_package_to_mcore_with_provider(project_root, provider).map_err(|(bag, _)| bag)?;
    let cfg = BuildConfig {
        optimize,
        ..BuildConfig::default()
    };
    emit_mcore_ir_from_lowered_with_host(lowered, &cfg, host_modules).map(|a| a.binary)
}

fn build_package_mcore_ir_profiled(
    project_root: &Path,
    cfg: &BuildConfig,
    for_target: bool,
    stderr: &mut dyn Write,
    profile: Option<&mut CompilePipelineProfile>,
) -> Result<McoreIrArtifacts, i32> {
    let Some(prof) = profile else {
        let (lowered, sources) =
            lower_package_to_mcore_with_sources(project_root).map_err(|(err_bag, sources)| {
                let rendered = format_diagnostics(&err_bag, &sources, cfg.format, false);
                let _ = stderr.write_all(rendered.as_bytes());
                1
            })?;
        let built = emit_mcore_ir_from_lowered(lowered, cfg)
            .and_then(|mut art| check_build_target(&mut art, for_target).map(|()| art));
        return built.map_err(|err_bag| {
            let rendered = format_diagnostics(&err_bag, &sources, cfg.format, false);
            let _ = stderr.write_all(rendered.as_bytes());
            1
        });
    };

    let provider = OsSourceProvider::new();
    let res_timer = ProfileTimer::start();
    let res = resolve_project_with_provider(project_root, &provider);
    prof.frontend_timings_us.module_resolve_us = res_timer.elapsed_us();
    if res.diagnostics.has_errors(false) || res.topological_order.is_none() {
        let rendered = format_diagnostics(&res.diagnostics, &res.sources, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        return Err(1);
    }

    let tc_timer = ProfileTimer::start();
    let checked = check_project_modules_with_provider_overlay_host_options_and_profile(
        project_root,
        &BTreeMap::new(),
        &provider,
        &[],
        false,
        None,
        Some(&mut prof.frontend_timings_us.typecheck),
    );
    prof.frontend_timings_us.typecheck_us = tc_timer.elapsed_us();
    if checked.bag.has_errors(false) {
        let rendered =
            format_diagnostics(&checked.bag, &checked.resolution.sources, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        return Err(1);
    }

    let mut parsed_modules: BTreeMap<ModuleId, Module> = BTreeMap::new();
    let mut decls_count = 0usize;
    for (mod_id, (_, _, m)) in checked.parsed {
        if !matches!(
            mod_id.package,
            PackageOrigin::Std | PackageOrigin::HsStd | PackageOrigin::Host
        ) {
            decls_count += m.decls.len();
            parsed_modules.insert(mod_id, m);
        }
    }
    let modules_count = parsed_modules.len();

    let lower_timer = ProfileTimer::start();
    let mut lowered = lower_parsed_modules_with_res_and_haskell(
        &checked.resolution,
        &parsed_modules,
        &checked.resolved_class_sites,
        Some(&checked.compiled_haskell),
    )
    .map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &checked.resolution.sources, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })?;
    let stats = if cfg.optimize {
        optimize_mcore(&mut lowered.program)
    } else {
        OptimizationStats::default()
    };
    prof.frontend_timings_us.mcore_lower_and_opt_us = lower_timer.elapsed_us();

    let encode_timer = ProfileTimer::start();
    let frontend = mcore_ir::lower_core_to_mcore_ir_with_haskell(
        &lowered.program,
        &lowered.func_constraints,
        &[],
        lowered.exports(cfg.printed_end()),
        Some(&lowered.compiled_haskell),
    )
    .map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &checked.resolution.sources, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })?;
    let binary = frontend.to_binary_bytes().map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &checked.resolution.sources, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })?;
    prof.frontend_timings_us.mcore_ir_encode_us = encode_timer.elapsed_us();

    prof.frontend_ir.modules_count = modules_count;
    prof.frontend_ir.decls_count = decls_count;
    prof.frontend_ir.mcore_funcs = lowered.program.funcs.len();
    prof.frontend_ir.mcore_ctors = lowered.program.ctors.len();
    prof.frontend_ir.mcor_bytes = binary.len();
    prof.frontend_ir.optimization_stats = stats;

    let mut art = McoreIrArtifacts {
        core: lowered.program,
        stats,
        frontend,
        binary,
        references: lowered.references,
    };
    check_build_target(&mut art, for_target).map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &checked.resolution.sources, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })?;
    Ok(art)
}

type ModuleImportBindings = (BTreeMap<String, String>, BTreeMap<String, String>);

fn collect_module_import_bindings(
    mod_id: &ModuleId,
    res: &ProjectResolution,
    pub_fn_names: &BTreeMap<ModuleId, BTreeSet<String>>,
    compiled_haskell: Option<&crate::haskell_import::CompiledHaskellBundle>,
) -> Result<ModuleImportBindings, DiagnosticBag> {
    let mut imported_symbols = BTreeMap::new();
    let mut qualified_aliases = BTreeMap::new();
    let Some(imports) = res.module_imports.get(mod_id) else {
        return Ok((imported_symbols, qualified_aliases));
    };

    for imp in imports {
        if matches!(imp.items, ImportItems::Empty) {
            continue;
        }
        let Some(dep_id) = imp
            .resolved_module
            .clone()
            .or_else(|| resolve_import_target_id(mod_id, &imp.path.segments, res))
        else {
            continue;
        };
        if matches!(dep_id.package, PackageOrigin::Std | PackageOrigin::Host) {
            continue;
        }
        if let PackageOrigin::Dependency(dep_name) = &dep_id.package
            && let Some(bundle) = compiled_haskell
            && bundle.deps.contains_key(dep_name)
        {
            let target_mods = bundle.resolve_dep_modules(dep_name, &dep_id.segments);
            register_haskell_import_bindings_modules(
                &target_mods,
                &imp.items,
                imp.relative_path.is_none(),
                &mut imported_symbols,
                &mut qualified_aliases,
            )?;
            continue;
        }
        if dep_id.package == PackageOrigin::HsStd
            && let Some(hs_dep) =
                compiled_haskell.and_then(|b| b.hs_std_modules.get(&dep_id.segments.join(".")))
        {
            register_haskell_import_bindings_modules(
                &[hs_dep],
                &imp.items,
                imp.relative_path.is_none(),
                &mut imported_symbols,
                &mut qualified_aliases,
            )?;
            continue;
        }
        let dep_is_entry = dep_id == res.entry_module;
        let dep_id_str = dep_id.to_string();
        if imp.relative_path.is_none()
            && let Some(last_seg) = dep_id.segments.last()
        {
            qualified_aliases.insert(last_seg.clone(), dep_id_str.clone());
            let mut chars = last_seg.chars();
            if let Some(first) = chars.next() {
                let cap = format!("{}{}", first.to_ascii_uppercase(), chars.as_str());
                qualified_aliases.insert(cap, dep_id_str.clone());
            }
            qualified_aliases.insert(dep_id.segments.join("::"), dep_id_str.clone());
        }

        let Some(pub_fns) = pub_fn_names.get(&dep_id) else {
            continue;
        };
        match &imp.items {
            ImportItems::Empty => {}
            ImportItems::Named(names) => {
                for (sym, _) in names {
                    if pub_fns.contains(sym) {
                        imported_symbols.insert(
                            sym.clone(),
                            mangle_module_symbol(&dep_id_str, dep_is_entry, sym),
                        );
                    }
                }
            }
            ImportItems::Module | ImportItems::All => {
                for sym in pub_fns {
                    imported_symbols.insert(
                        sym.clone(),
                        mangle_module_symbol(&dep_id_str, dep_is_entry, sym),
                    );
                }
            }
        }
    }

    Ok((imported_symbols, qualified_aliases))
}

fn register_haskell_import_bindings_modules(
    hs_deps: &[&crate::haskell_import::CompiledHaskellDep],
    items: &ImportItems,
    allow_qualified: bool,
    imported_symbols: &mut BTreeMap<String, String>,
    qualified_aliases: &mut BTreeMap<String, String>,
) -> Result<(), DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    for hs_dep in hs_deps {
        if allow_qualified {
            let key = &hs_dep.dep_name;
            let (aliases, opt_last) = hs_dep.qualified_aliases_for();
            for alias in aliases {
                qualified_aliases.insert(alias, key.clone());
            }
            if let Some(last_seg) = opt_last {
                qualified_aliases
                    .entry(last_seg)
                    .or_insert_with(|| key.clone());
            }
        }
        match items {
            ImportItems::Empty => {}
            ImportItems::Named(names) => {
                for data in &hs_dep.data_types {
                    let is_named = |name: &str| names.iter().any(|(n, _)| n == name);
                    for ctor in &data.constructors {
                        if is_named(&data.name) || is_named(&ctor.name) {
                            imported_symbols
                                .entry(ctor.name.clone())
                                .or_insert_with(|| ctor.hs_ctor_name.clone());
                        }
                    }
                }
                for (sym, _) in names {
                    if let Some(exp) = hs_dep.exports.iter().find(|e| e.name == *sym) {
                        imported_symbols
                            .entry(sym.clone())
                            .or_insert_with(|| exp.wrapper_symbol.clone());
                    }
                }
            }
            ImportItems::Module | ImportItems::All => {
                // `import h` brings the constructors only through `import h::{..}`.
                if matches!(items, ImportItems::All) {
                    for ctor in hs_dep.data_types.iter().flat_map(|d| &d.constructors) {
                        imported_symbols
                            .entry(ctor.name.clone())
                            .or_insert_with(|| ctor.hs_ctor_name.clone());
                    }
                }
                for exp in &hs_dep.exports {
                    imported_symbols
                        .entry(exp.name.clone())
                        .or_insert_with(|| exp.wrapper_symbol.clone());
                }
            }
        }
    }
    if let ImportItems::Named(names) = items {
        for (sym, item_span) in names {
            if let Some((mod_name, reason)) =
                crate::haskell_import::CompiledHaskellBundle::find_ineligible_named_export(
                    hs_deps, sym,
                )
            {
                bag.push(reason.annotate(Diagnostic::error(
                    DiagnosticCode::from_static("E03006"),
                    item_span.clone(),
                    format!(
                        "Haskell symbol `{sym}` from `{mod_name}` cannot cross the Emet boundary: {reason}"
                    ),
                )));
            }
        }
    }
    if bag.has_errors(false) {
        Err(bag)
    } else {
        Ok(())
    }
}

fn resolve_import_target_id(
    current_mod: &ModuleId,
    segments: &[String],
    res: &ProjectResolution,
) -> Option<ModuleId> {
    let (first, rest) = segments.split_first()?;
    let id = match first.as_str() {
        "package" => ModuleId::new(current_mod.package.clone(), rest.to_vec()),
        "self" => {
            let mut segs = current_mod.segments.clone();
            segs.extend(rest.iter().cloned());
            ModuleId::new(current_mod.package.clone(), segs)
        }
        "super" => {
            let mut segs = current_mod.segments.clone();
            let mut idx = 0usize;
            while idx < segments.len() && segments[idx] == "super" {
                segs.pop()?;
                idx += 1;
            }
            segs.extend(segments[idx..].iter().cloned());
            ModuleId::new(current_mod.package.clone(), segs)
        }
        "std" => ModuleId::new(PackageOrigin::Std, rest.to_vec()),
        "hs" => {
            let hs_match = crate::haskell_import::resolve_hs_std_segments(rest)?;
            ModuleId::new(PackageOrigin::HsStd, hs_match.module_segments)
        }
        other if res.manifest.dependencies.contains_key(other) => {
            ModuleId::new(PackageOrigin::Dependency(other.to_owned()), rest.to_vec())
        }
        _ => {
            let mut segs = current_mod.segments.clone();
            segs.extend(segments.iter().cloned());
            ModuleId::new(current_mod.package.clone(), segs)
        }
    };
    Some(id)
}

fn resolve_project_dir_input(start_dir: &Path) -> Result<(PathBuf, Option<PathBuf>), String> {
    let root = find_manifest_root(start_dir).map_err(|bag| {
        bag.resolve().first().map_or_else(
            || "missing emet.toml".to_owned(),
            |d| d.message().to_owned(),
        )
    })?;
    let manifest = EmetManifest::load_from_dir(&root).map_err(|bag| {
        bag.resolve().first().map_or_else(
            || "invalid emet.toml".to_owned(),
            |d| d.message().to_owned(),
        )
    })?;
    let entry = manifest
        .package
        .entry
        .unwrap_or_else(|| "src/main.emet".to_owned());
    let candidate = root.join(&entry);
    if candidate.exists() {
        Ok((candidate, Some(root)))
    } else {
        Err(format!(
            "entry file `{}` does not exist",
            candidate.display()
        ))
    }
}

fn resolve_build_input(explicit: Option<&Path>) -> Result<(PathBuf, Option<PathBuf>), String> {
    if let Some(path) = explicit {
        if !path.exists() {
            return Err(format!("input file `{}` does not exist", path.display()));
        }
        if path.is_dir() {
            return resolve_project_dir_input(path);
        }
        let search_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let project_root = find_manifest_root(search_dir).ok().filter(|root| {
            let abs_root = crate::vfs::canonicalize_normalized(root)
                .unwrap_or_else(|_| crate::vfs::normalize_fs_path(root));
            let abs_path = crate::vfs::canonicalize_normalized(path)
                .unwrap_or_else(|_| crate::vfs::normalize_fs_path(path));
            abs_path.starts_with(&abs_root)
        });
        return Ok((path.to_path_buf(), project_root));
    }
    let cwd = std::env::current_dir().map_err(|e| format!("cannot read working directory: {e}"))?;
    resolve_project_dir_input(&cwd)
}

fn invoke_mimoid_mcore_ir(
    driver: &Path,
    mcor_bytes: &[u8],
    output: &Path,
    cfg: &BuildConfig,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    if !driver.exists() {
        let _ = writeln!(
            stderr,
            "error: external `mimoid` driver `{}` not found",
            driver.display()
        );
        return 2;
    }
    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    let mut cmd = Command::new(driver);
    cmd.arg("compile")
        .arg("-")
        .arg("--input-format")
        .arg("mcore-ir")
        .arg("-o")
        .arg(output)
        .arg("--target")
        .arg(cfg.target.as_str());
    if !cfg.emit.to_mimoid().is_library() && cfg.emit != EmitKind::Obj {
        if let Some(ext) = output.extension().and_then(|e| e.to_str())
            && matches!(ext, "o" | "obj")
        {
            cmd.arg("--emit").arg("obj");
        }
    } else {
        let emit_str = match cfg.emit {
            EmitKind::Obj => "obj",
            EmitKind::StaticLib => "staticlib",
            EmitKind::SharedLib => "sharedlib",
            _ => "auto",
        };
        cmd.arg("--emit").arg(emit_str);
    }
    if !cfg.optimize {
        cmd.arg("--no-opt");
    }
    if !cfg.tail_call {
        cmd.arg("--no-tail-call");
    }
    if cfg.dump_mcore {
        cmd.arg("--dump-mcore");
    }
    if cfg.dump_mssa {
        cmd.arg("--dump-mssa");
    }
    if cfg.stats {
        cmd.arg("--stats");
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let _ = writeln!(
                stderr,
                "error: failed to execute `mimoid` at `{}`: {err}",
                driver.display()
            );
            return 2;
        }
    };
    if let Some(mut stdin_pipe) = child.stdin.take()
        && let Err(err) = stdin_pipe.write_all(mcor_bytes)
    {
        let _ = writeln!(stderr, "error: failed to write MCOR to `mimoid`: {err}");
        return 1;
    }
    match child.wait_with_output() {
        Ok(out) => {
            let _ = stdout.write_all(&out.stdout);
            let _ = stderr.write_all(&out.stderr);
            out.status.code().unwrap_or(1)
        }
        Err(err) => {
            let _ = writeln!(
                stderr,
                "error: failed waiting for `mimoid` at `{}`: {err}",
                driver.display()
            );
            2
        }
    }
}

fn invoke_external_emetc(
    emetc: &Path,
    input: &Path,
    output: &Path,
    cfg: &BuildConfig,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    if !emetc.exists() {
        let _ = writeln!(
            stderr,
            "error: external `emetc` driver `{}` not found (build `tett23/mimoid` `emetc` or omit `--emetc` to use built-in compiler)",
            emetc.display()
        );
        return 2;
    }
    let mut cmd = Command::new(emetc);
    cmd.arg(input).arg("-o").arg(output);
    cmd.arg("--target").arg(cfg.target.as_str());
    if !cfg.optimize {
        cmd.arg("--no-opt");
    }
    if !cfg.tail_call {
        cmd.arg("--no-tail-call");
    }
    if cfg.wasm_compiler {
        cmd.arg("--wasm-compiler");
    }
    if cfg.dump_mcore {
        cmd.arg("--dump-mcore");
    }
    if cfg.dump_mssa {
        cmd.arg("--dump-mssa");
    }
    if cfg.stats {
        cmd.arg("--stats");
    }
    match cmd.output() {
        Ok(out) => {
            let _ = stdout.write_all(&out.stdout);
            let _ = stderr.write_all(&out.stderr);
            out.status.code().unwrap_or(1)
        }
        Err(err) => {
            let _ = writeln!(
                stderr,
                "error: failed to execute `emetc` at `{}`: {err}",
                emetc.display()
            );
            2
        }
    }
}
