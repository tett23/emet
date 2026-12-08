//! Compiler pipeline (`mCore` -> `mSSA` -> WebAssembly + deterministic VM)
//! and `emet build` CLI driver (ADR 0006).

pub mod mcore;
pub mod mcore_ir;
pub mod mssa;
pub mod wasm;

use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::check::check_module;
use crate::diagnostic::{DiagnosticBag, OutputFormat, SourceMap, format_diagnostics};
use crate::eval::{AssumeMode, EvalConfig, EvalResult, Value};
use crate::manifest::{EmetManifest, find_manifest_root};
use crate::syntax::{Module, parse_module, validate_source_bytes};

use mcore::{CoreProgram, OptimizationStats, dump_mcore, lower_module_to_mcore, optimize_mcore};
use mcore_ir::emit_mcore_ir_artifacts;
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
    let mut bag = DiagnosticBag::new();
    check_module(file, source, module, &mut bag);
    if bag.has_errors(false) {
        return Err(bag);
    }

    let mut core = lower_module_to_mcore(module)?;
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

    let resolved_input = match resolve_build_input(input_path.as_deref()) {
        Ok(p) => p,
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

    // Optional external `emetc` override (`--emetc` or `EMETC` env var), bypassed when emitting mcore-ir.
    if cfg.emit != EmitKind::McoreIr {
        let emetc_override = cfg
            .emetc_path
            .clone()
            .or_else(|| std::env::var_os("EMETC").map(PathBuf::from));
        if let Some(emetc) = emetc_override {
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

    let bytes = match fs::read(&resolved_input) {
        Ok(b) => b,
        Err(err) => {
            let _ = writeln!(
                stderr,
                "error: failed to read `{}`: {err}",
                resolved_input.display()
            );
            return 2;
        }
    };

    let file_label = resolved_input.to_string_lossy().into_owned();
    let mut bag = DiagnosticBag::new();
    let Some(source) = validate_source_bytes(&file_label, &bytes, &mut bag) else {
        let sm = SourceMap::new();
        let rendered = format_diagnostics(&bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        return 1;
    };

    let sm = SourceMap::new().with(&file_label, &source);
    let Some(module) = parse_module(&file_label, &source, &mut bag) else {
        let rendered = format_diagnostics(&bag, &sm, cfg.format, false);
        let _ = stderr.write_all(rendered.as_bytes());
        return 1;
    };

    let (core, ssa_opt, stats, output_bytes) = if cfg.emit == EmitKind::McoreIr {
        let ir_art = match emit_mcore_ir_artifacts(&file_label, &source, &module, &cfg) {
            Ok(a) => a,
            Err(err_bag) => {
                let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
                let _ = stderr.write_all(rendered.as_bytes());
                return 1;
            }
        };
        let ssa_opt = if cfg.dump_mssa {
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
        (ir_art.core, ssa_opt, ir_art.stats, ir_art.binary)
    } else {
        let artifacts = match compile_module_to_artifacts(&file_label, &source, &module, &cfg) {
            Ok(a) => a,
            Err(err_bag) => {
                let rendered = format_diagnostics(&err_bag, &sm, cfg.format, false);
                let _ = stderr.write_all(rendered.as_bytes());
                return 1;
            }
        };
        (
            artifacts.core,
            Some(artifacts.ssa),
            artifacts.stats,
            artifacts.wasm,
        )
    };

    if cfg.dump_mcore {
        let _ = stderr.write_all(dump_mcore(&core).as_bytes());
    }
    if cfg.dump_mssa
        && let Some(ssa) = &ssa_opt
    {
        let _ = stderr.write_all(dump_mssa(ssa).as_bytes());
    }
    if cfg.stats {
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
        let _ = stderr.write_all(s.as_bytes());
    }

    if write_stdout {
        if let Err(err) = stdout
            .write_all(&output_bytes)
            .and_then(|()| stdout.flush())
        {
            let _ = writeln!(stderr, "error: failed to write output to stdout: {err}");
            return 2;
        }
    } else {
        if let Some(parent) = resolved_output.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(err) = fs::write(&resolved_output, &output_bytes) {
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

fn resolve_build_input(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        if path.exists() {
            return Ok(path.to_path_buf());
        }
        return Err(format!("input file `{}` does not exist", path.display()));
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
        Ok(candidate)
    } else {
        Err(format!(
            "entry file `{}` does not exist",
            candidate.display()
        ))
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
