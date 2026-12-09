//! Compiler pipeline (`mCore` -> `mSSA` -> WebAssembly + deterministic VM)
//! and `emet build` CLI driver (ADR 0006).

pub mod mcore;
pub mod mcore_ir;
pub mod mssa;
pub mod wasm;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::check::check_module;
use crate::diagnostic::{
    ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, OutputFormat, SourceMap, Span,
    format_diagnostics,
};
use crate::eval::{AssumeMode, EvalConfig, EvalResult, Value};
use crate::manifest::{EmetManifest, find_manifest_root};
use crate::module::{
    ImportItems, ModuleId, PackageOrigin, ProjectResolution, resolve_project_with_provider,
};
use crate::syntax::{Decl, Module, VisibilitySpec, parse_module, validate_source_bytes};
use crate::typesys::check_project_with_provider;
use crate::vfs::{OsSourceProvider, SourceProvider};

use mcore::{
    CoreProgram, LoweredPackage, OptimizationStats, PackageModuleInput, dump_mcore,
    lower_module_to_mcore, lower_modules_to_mcore, mangle_module_symbol, optimize_mcore,
};
use mcore_ir::{McoreIrArtifacts, emit_mcore_ir_artifacts, emit_mcore_ir_from_lowered};
use mssa::{SsaProgram, dump_mssa, exec_ssa_program, lower_mcore_to_mssa};
use wasm::{TailCallMode, WasmFlavor, emit_wasm};

pub const BUILD_HELP: &str = "\
Build Emet sources to WebAssembly, mcore-ir v1 (MCOR), or target artifacts

Usage:
  emet build [<INPUT.emet>] [OPTIONS]

Options:
  -o <OUTPUT>            Write compiled output to <OUTPUT> (use `-` for stdout)
      --emit <KIND>      Output artifact kind: auto, wasm, or mcore-ir (default: auto)
      --target <TRIPLE>  Target triple (wasm32-unknown-unknown, wasm32-wasip1, wasm32-wasip2, aarch64-apple-darwin, aarch64-unknown-linux-gnu, x86_64-unknown-linux-gnu, x86_64-unknown-linux-musl)
      --release          Enable optimizations (default)
      --no-opt           Disable mCore optimizations
      --no-tail-call     Disable WebAssembly return_call tail-call emission
      --wasm-compiler    Use WASI compiler mode when delegating to emetc
      --emetc <PATH>     Override compiler driver binary path
      --emetc-mcore-ir   Pass MCOR v1 binary via stdin when invoking --emetc
      --mimoid <PATH>    Compile via mimoid backend using MCOR v1 binary (or MIMOID env var)
      --dump-mcore       Print mCore IR to stderr
      --dump-mssa        Print mSSA IR to stderr
      --stats            Print optimization statistics to stderr
      --format <FMT>     Diagnostic output format: human or json
  -h, --help             Print help information
";

/// Output artifact kind for `emet build`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmitKind {
    #[default]
    Auto,
    Wasm,
    McoreIr,
}

impl EmitKind {
    /// Parses an `--emit` flag value (`auto`, `wasm`, or `mcore-ir`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "auto" => Ok(Self::Auto),
            "wasm" => Ok(Self::Wasm),
            "mcore-ir" => Ok(Self::McoreIr),
            other => Err(format!(
                "unsupported emit kind `{other}` (expected auto, wasm, or mcore-ir)"
            )),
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
        }
    }

    #[must_use]
    pub const fn wasm_flavor(self) -> WasmFlavor {
        match self {
            Self::Wasm32UnknownUnknown => WasmFlavor::UnknownUnknown,
            Self::Wasm32WasiP1 => WasmFlavor::WasiP1,
            Self::Wasm32WasiP2 => WasmFlavor::ComponentCore,
            _ => WasmFlavor::UnknownUnknown,
        }
    }

    #[must_use]
    pub const fn default_extension(self) -> &'static str {
        match self {
            Self::Wasm32UnknownUnknown | Self::Wasm32WasiP1 | Self::Wasm32WasiP2 => "wasm",
            _ => "o",
        }
    }

    /// Returns `true` if the built-in compiler backend can emit binaries directly.
    #[must_use]
    pub const fn supports_builtin_wasm(self) -> bool {
        matches!(self, Self::Wasm32UnknownUnknown | Self::Wasm32WasiP1)
    }
}

const CODE_UNSUPPORTED_BUILTIN_TARGET: DiagnosticCode = DiagnosticCode::from_static("E09009");

fn validate_builtin_target(target: TargetTriple) -> Result<(), DiagnosticBag> {
    if target.supports_builtin_wasm() {
        return Ok(());
    }
    let msg = match target {
        TargetTriple::Wasm32WasiP2 => {
            "target `wasm32-wasip2` component-model emission is not supported by the built-in WebAssembly backend; use `--mimoid`, `--emetc`, or `--emit mcore-ir`".to_owned()
        }
        TargetTriple::Aarch64AppleDarwin
        | TargetTriple::Aarch64UnknownLinuxGnu
        | TargetTriple::X86_64UnknownLinuxGnu
        | TargetTriple::X86_64UnknownLinuxMusl => format!(
            "native target `{}` is not supported by the built-in WebAssembly backend; use `--mimoid`, `--emetc`, or `--emit mcore-ir`",
            target.as_str()
        ),
        TargetTriple::Wasm32UnknownUnknown | TargetTriple::Wasm32WasiP1 => unreachable!(),
    };
    Err(DiagnosticBag::new().with(Diagnostic::error(
        CODE_UNSUPPORTED_BUILTIN_TARGET,
        Span::new("<cli>", 1, 1, ByteRange::new(0, 0)),
        msg,
    )))
}

/// Configuration for compiler lowering and `emet build`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildConfig {
    pub target: TargetTriple,
    pub emit: EmitKind,
    pub optimize: bool,
    pub tail_call: bool,
    pub wasm_compiler: bool,
    pub emetc_path: Option<PathBuf>,
    pub emetc_mcore_ir: bool,
    pub mimoid_path: Option<PathBuf>,
    pub dump_mcore: bool,
    pub dump_mssa: bool,
    pub stats: bool,
    pub format: OutputFormat,
    pub assume_mode: AssumeMode,
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            target: TargetTriple::Wasm32UnknownUnknown,
            emit: EmitKind::Auto,
            optimize: true,
            tail_call: true,
            wasm_compiler: false,
            emetc_path: None,
            emetc_mcore_ir: false,
            mimoid_path: None,
            dump_mcore: false,
            dump_mssa: false,
            stats: false,
            format: OutputFormat::Human,
            assume_mode: AssumeMode::Check,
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

/// Lowers a parsed [`Module`] through `mCore` -> `mSSA` -> WebAssembly binary.
pub fn compile_module_to_artifacts(
    file: &str,
    source: &str,
    module: &Module,
    config: &BuildConfig,
) -> Result<CompiledArtifacts, DiagnosticBag> {
    validate_builtin_target(config.target)?;
    let mut bag = DiagnosticBag::new();
    check_module(file, source, module, &mut bag);
    if bag.has_errors(false) {
        return Err(bag);
    }

    let core = lower_module_to_mcore(module)?;
    compile_core_to_artifacts(core, config)
}

/// Resolves, checks, and compiles an `emet.toml` package to `mCore` -> `mSSA` -> WebAssembly.
pub fn compile_package_to_artifacts(
    project_root: &Path,
    config: &BuildConfig,
) -> Result<CompiledArtifacts, DiagnosticBag> {
    validate_builtin_target(config.target)?;
    let (lowered, _) = lower_package_to_mcore_with_sources(project_root).map_err(|(bag, _)| bag)?;
    compile_core_to_artifacts(lowered.program, config)
}

fn compile_core_to_artifacts(
    mut core: CoreProgram,
    config: &BuildConfig,
) -> Result<CompiledArtifacts, DiagnosticBag> {
    validate_builtin_target(config.target)?;
    let stats = if config.optimize {
        optimize_mcore(&mut core)
    } else {
        OptimizationStats::default()
    };
    let ssa = lower_mcore_to_mssa(&core)?;
    let tail_mode = if config.tail_call {
        TailCallMode::ReturnCall
    } else {
        TailCallMode::PlainCall
    };
    let wasm = emit_wasm(&ssa, tail_mode, config.target.wasm_flavor())?;
    Ok(CompiledArtifacts {
        core,
        ssa,
        wasm,
        stats,
    })
}

/// Parses, type-checks, compiles to `mCore` -> `mSSA` -> Wasm, and executes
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
    let artifacts = compile_module_to_artifacts(file, source, &module, &cfg)?;
    exec_ssa_program(&artifacts.ssa, fn_name, args, eval_cfg)
}

/// Entry point for `emet build`.
pub fn run_build_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let mut input_path: Option<PathBuf> = None;
    let mut output_path: Option<PathBuf> = None;
    let mut cfg = BuildConfig::default();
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
                "--emit" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(
                            stderr,
                            "error: `--emit` requires `auto`, `wasm`, or `mcore-ir`"
                        );
                        return 2;
                    };
                    match EmitKind::parse(val) {
                        Ok(kind) => cfg.emit = kind,
                        Err(msg) => {
                            let _ = writeln!(stderr, "error: {msg}");
                            return 2;
                        }
                    }
                    idx += 2;
                    continue;
                }
                "--target" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--target` requires a target triple");
                        return 2;
                    };
                    match TargetTriple::parse(val) {
                        Ok(t) => cfg.target = t,
                        Err(msg) => {
                            let _ = writeln!(stderr, "error: {msg}");
                            return 2;
                        }
                    }
                    idx += 2;
                    continue;
                }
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

    let (resolved_input, project_root) = match resolve_build_input(input_path.as_deref()) {
        Ok(pair) => pair,
        Err(msg) => {
            let _ = writeln!(stderr, "error: {msg}");
            return 2;
        }
    };

    let default_ext = if cfg.emit == EmitKind::McoreIr {
        "mcore"
    } else {
        cfg.target.default_extension()
    };
    let write_stdout = output_path.as_deref() == Some(Path::new("-"));
    let resolved_output = output_path.unwrap_or_else(|| resolved_input.with_extension(default_ext));

    // Resolve external compiler driver (`--mimoid` / `MIMOID` or `--emetc` / `EMETC`).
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

    if cfg.emit == EmitKind::McoreIr || mimoid_driver.is_some() {
        let ir_art = if let Some(root) = &project_root {
            match build_package_mcore_ir(root, &cfg, stderr) {
                Ok(a) => a,
                Err(code) => return code,
            }
        } else {
            match build_single_file_mcore_ir(&resolved_input, &cfg, stderr) {
                Ok(a) => a,
                Err(code) => return code,
            }
        };

        if let Some(driver) = mimoid_driver {
            return invoke_mimoid_mcore_ir(
                &driver,
                &ir_art.binary,
                &resolved_output,
                &cfg,
                stdout,
                stderr,
            );
        }

        let ssa_opt = if cfg.dump_mssa {
            let sm = SourceMap::new();
            match lower_mcore_to_mssa(&ir_art.core) {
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
            let _ = stderr.write_all(dump_mcore(&ir_art.core).as_bytes());
        }
        if cfg.dump_mssa
            && let Some(ssa) = &ssa_opt
        {
            let _ = stderr.write_all(dump_mssa(ssa).as_bytes());
        }
        if cfg.stats {
            let _ = stderr.write_all(format_stats(&ir_art.stats).as_bytes());
        }
        return write_build_output(
            &resolved_output,
            write_stdout,
            &ir_art.binary,
            stdout,
            stderr,
        );
    }

    if let Err(err_bag) = validate_builtin_target(cfg.target) {
        let sm = SourceMap::new();
        let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        return 2;
    }

    let artifacts = if let Some(root) = &project_root {
        match build_package_wasm(root, &cfg, stderr) {
            Ok(a) => a,
            Err(code) => return code,
        }
    } else {
        match build_single_file_wasm(&resolved_input, &cfg, stderr) {
            Ok(a) => a,
            Err(code) => return code,
        }
    };

    if cfg.dump_mcore {
        let _ = stderr.write_all(dump_mcore(&artifacts.core).as_bytes());
    }
    if cfg.dump_mssa {
        let _ = stderr.write_all(dump_mssa(&artifacts.ssa).as_bytes());
    }
    if cfg.stats {
        let _ = stderr.write_all(format_stats(&artifacts.stats).as_bytes());
    }

    write_build_output(
        &resolved_output,
        write_stdout,
        &artifacts.wasm,
        stdout,
        stderr,
    )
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
    }
    let _ = stderr.flush();
    0
}

fn parse_single_build_file(
    resolved_input: &Path,
    cfg: &BuildConfig,
    stderr: &mut dyn Write,
) -> Result<(String, String, SourceMap, Module), i32> {
    let bytes = fs::read(resolved_input).map_err(|err| {
        let _ = writeln!(
            stderr,
            "error: failed to read `{}`: {err}",
            resolved_input.display()
        );
        2
    })?;
    let file_label = resolved_input.to_string_lossy().into_owned();
    let mut bag = DiagnosticBag::new();
    let Some(source) = validate_source_bytes(&file_label, &bytes, &mut bag) else {
        let sm = SourceMap::new();
        let rendered = format_diagnostics(&bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        return Err(1);
    };
    let sm = SourceMap::new().with(&file_label, &source);
    let Some(module) = parse_module(&file_label, &source, &mut bag) else {
        let rendered = format_diagnostics(&bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        return Err(1);
    };
    Ok((file_label, source, sm, module))
}

fn build_single_file_wasm(
    resolved_input: &Path,
    cfg: &BuildConfig,
    stderr: &mut dyn Write,
) -> Result<CompiledArtifacts, i32> {
    let (file_label, source, sm, module) = parse_single_build_file(resolved_input, cfg, stderr)?;
    compile_module_to_artifacts(&file_label, &source, &module, cfg).map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })
}

fn build_single_file_mcore_ir(
    resolved_input: &Path,
    cfg: &BuildConfig,
    stderr: &mut dyn Write,
) -> Result<McoreIrArtifacts, i32> {
    let (file_label, source, sm, module) = parse_single_build_file(resolved_input, cfg, stderr)?;
    emit_mcore_ir_artifacts(&file_label, &source, &module, cfg).map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })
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

    let check_bag = check_project_with_provider(project_root, provider);
    if check_bag.has_errors(false) {
        return Err((check_bag, res.sources));
    }

    let order = res.topological_order.as_deref().unwrap_or(&[]);
    let mut parsed_modules: BTreeMap<ModuleId, Module> = BTreeMap::new();
    let mut parse_bag = DiagnosticBag::new();

    for mod_id in order {
        if matches!(mod_id.package, PackageOrigin::Std | PackageOrigin::Host) {
            continue;
        }
        let Some(file_label) = res.module_files.get(mod_id) else {
            continue;
        };
        let Some(src) = res.sources.get(file_label) else {
            continue;
        };
        if let Some(m) = parse_module(file_label, src, &mut parse_bag) {
            parsed_modules.insert(mod_id.clone(), m);
        }
    }
    if parse_bag.has_errors(false) {
        return Err((parse_bag, res.sources));
    }

    let lowered = lower_parsed_modules_with_res(&res, &parsed_modules)
        .map_err(|err_bag| (err_bag, res.sources.clone()))?;
    Ok((lowered, res.sources))
}

pub(crate) fn lower_parsed_modules_with_res(
    res: &ProjectResolution,
    parsed_modules: &BTreeMap<ModuleId, Module>,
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
            collect_module_import_bindings(mod_id, res, &pub_fn_names);
        inputs.push(PackageModuleInput {
            module_id: mod_id.to_string(),
            is_entry,
            module,
            imported_symbols,
            qualified_aliases,
        });
    }

    lower_modules_to_mcore(&inputs)
}

pub(crate) fn emit_mcore_ir_from_project_modules(
    res: &ProjectResolution,
    parsed_modules: &BTreeMap<ModuleId, Module>,
    optimize: bool,
) -> Result<Vec<u8>, DiagnosticBag> {
    let lowered = lower_parsed_modules_with_res(res, parsed_modules)?;
    let cfg = BuildConfig {
        optimize,
        ..BuildConfig::default()
    };
    emit_mcore_ir_from_lowered(lowered, &cfg).map(|a| a.binary)
}

fn build_package_wasm(
    project_root: &Path,
    cfg: &BuildConfig,
    stderr: &mut dyn Write,
) -> Result<CompiledArtifacts, i32> {
    let (lowered, sources) =
        lower_package_to_mcore_with_sources(project_root).map_err(|(err_bag, sources)| {
            let rendered = format_diagnostics(&err_bag, &sources, cfg.format, false);
            let _ = stderr.write_all(rendered.as_bytes());
            1
        })?;
    compile_core_to_artifacts(lowered.program, cfg).map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &sources, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })
}

pub(crate) fn emit_package_mcore_ir_with_provider(
    project_root: &Path,
    provider: &dyn SourceProvider,
    optimize: bool,
) -> Result<Vec<u8>, DiagnosticBag> {
    let (lowered, _) =
        lower_package_to_mcore_with_provider(project_root, provider).map_err(|(bag, _)| bag)?;
    let cfg = BuildConfig {
        optimize,
        ..BuildConfig::default()
    };
    emit_mcore_ir_from_lowered(lowered, &cfg).map(|a| a.binary)
}

fn build_package_mcore_ir(
    project_root: &Path,
    cfg: &BuildConfig,
    stderr: &mut dyn Write,
) -> Result<McoreIrArtifacts, i32> {
    let (lowered, sources) =
        lower_package_to_mcore_with_sources(project_root).map_err(|(err_bag, sources)| {
            let rendered = format_diagnostics(&err_bag, &sources, cfg.format, false);
            let _ = stderr.write_all(rendered.as_bytes());
            1
        })?;
    emit_mcore_ir_from_lowered(lowered, cfg).map_err(|err_bag| {
        let rendered = format_diagnostics(&err_bag, &sources, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        1
    })
}

fn collect_module_import_bindings(
    mod_id: &ModuleId,
    res: &ProjectResolution,
    pub_fn_names: &BTreeMap<ModuleId, BTreeSet<String>>,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut imported_symbols = BTreeMap::new();
    let mut qualified_aliases = BTreeMap::new();
    let Some(imports) = res.module_imports.get(mod_id) else {
        return (imported_symbols, qualified_aliases);
    };

    for imp in imports {
        let Some(dep_id) = resolve_import_target_id(mod_id, &imp.path.segments, res) else {
            continue;
        };
        if matches!(dep_id.package, PackageOrigin::Std | PackageOrigin::Host) {
            continue;
        }
        let dep_is_entry = dep_id == res.entry_module;
        let dep_id_str = dep_id.to_string();
        if let Some(last_seg) = dep_id.segments.last() {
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

    (imported_symbols, qualified_aliases)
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

fn resolve_build_input(explicit: Option<&Path>) -> Result<(PathBuf, Option<PathBuf>), String> {
    if let Some(path) = explicit {
        if !path.exists() {
            return Err(format!("input file `{}` does not exist", path.display()));
        }
        let search_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let project_root = find_manifest_root(search_dir).ok().filter(|root| {
            let abs_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
            let abs_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            abs_path.starts_with(&abs_root)
        });
        return Ok((path.to_path_buf(), project_root));
    }
    let cwd = std::env::current_dir().map_err(|e| format!("cannot read working directory: {e}"))?;
    let root = find_manifest_root(&cwd).map_err(|bag| {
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
    if output.extension().and_then(|e| e.to_str()) == Some("o") {
        cmd.arg("--emit").arg("obj");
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
