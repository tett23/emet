//! `emet`: a Haskell-like functional programming language implemented in Rust.

pub mod cbor;
pub mod check;
mod comparison;
pub mod compiler;
pub mod containers;
pub mod cst;
pub mod diagnostic;
pub mod effects;
pub mod embed;
pub mod eval;
pub mod explain;
pub mod ffi;
mod ffi_record;
pub mod fixed_int;
pub mod floating;
pub mod fmt;
pub mod haskell_import;
pub mod help;
#[cfg(test)]
mod inductive;
mod inlay;
mod instances;
pub mod ir_counts;
pub mod json;
pub mod lint;
pub mod lsp;
pub mod manifest;
pub mod module;
pub mod numeric;
mod packed;
pub mod parser_backend;
pub mod pattern;
pub mod peg_json;
pub mod profiler;
mod ratio;
pub mod reparse;
pub mod repl;
pub mod runtime;
pub mod scope;
mod standard_classes;
pub mod stdlib;
pub mod syntax;
pub mod testing;
pub mod timings;
mod type_table;
pub mod typesys;
pub mod vfs;

use std::io::Write;

use crate::explain::{DiagnosticRegistry, run_explain};

/// Returns the crate version string.
#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub(crate) const GLOBAL_HELP: &str = "\
emet - A Haskell-like functional programming language

Usage:
  emet [OPTIONS] <SUBCOMMAND> [ARGS]

Options:
  -h, --help       Print help information
  -V, --version    Print version information
  -q, --quiet      Suppress non-diagnostic output
  -v, --verbose    Show additional diagnostic details

Subcommands:
  build            Compile Emet sources via mCore/mSSA/Wasm or emetc
  check            Check whether Emet sources compile without emitting artifacts
  test             Run tests, doctests, golden tests, or inspect test timings
  repl             Start an interactive evaluation session
  lint             Run static lint checks
  fmt              Format Emet source files losslessly
  lsp              Start the Language Server Protocol server
  explain          List diagnostic codes or explain specific codes
  help             Print help for emet or a subcommand

AI Help:
  emet help [<SUBCOMMAND>...] --ai    Output machine-readable JSON help for AI agents
";

pub(crate) const EXPLAIN_HELP: &str = "\
List diagnostic codes or explain specific codes

Usage:
  emet explain [<CODE>...]

Arguments:
  <CODE>...    One or more diagnostic codes (e.g. E01001)

Options:
  -h, --help   Print help information
";

pub(crate) const HELP_HELP: &str = "\
Print help for emet or a subcommand

Usage:
  emet help [<SUBCOMMAND>...] [--human | --ai]

Arguments:
  [SUBCOMMAND]...  Target subcommand path (e.g. `test timings` or `build`)

Options:
      --human      Output human-readable help text (default)
      --ai         Output machine-readable JSON for AI agents
  -h, --help       Print help information
";

/// Runs the `emet` CLI with explicit argument slice and output streams.
///
/// Returns the process exit code (`0` success, `1` diagnostic/runtime error,
/// `2` CLI usage or invalid code error).
pub fn run_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        match arg {
            "-h" | "--help" => {
                let _ = stdout.write_all(GLOBAL_HELP.as_bytes());
                let _ = stdout.flush();
                return 0;
            }
            "-V" | "--version" => {
                let _ = writeln!(stdout, "emet {}", version());
                let _ = stdout.flush();
                return 0;
            }
            "-q" | "--quiet" | "-v" | "--verbose" => {
                idx += 1;
            }
            opt if opt.starts_with('-') => {
                let _ = writeln!(stderr, "error: unknown option '{opt}'");
                let _ = stderr.flush();
                return 2;
            }
            subcommand => {
                return dispatch_subcommand(subcommand, &args[idx + 1..], stdout, stderr);
            }
        }
    }

    let _ = stdout.write_all(GLOBAL_HELP.as_bytes());
    let _ = stdout.flush();
    0
}

fn dispatch_subcommand(
    subcommand: &str,
    rest: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    match subcommand {
        "build" => crate::compiler::run_build_cli(rest, stdout, stderr),
        "check" => crate::compiler::run_check_cli(rest, stdout, stderr),
        "test" => crate::testing::run_test_cli(rest, stdout, stderr),
        "repl" => crate::repl::run_repl_cli(rest, stdout, stderr),
        "lint" => crate::lint::run_lint_cli(rest, stdout, stderr),
        "fmt" => crate::fmt::run_fmt_cli(rest, stdout, stderr),
        "lsp" => crate::lsp::run_lsp_cli(rest, stdout, stderr),
        "explain" => run_explain_cli(rest, stdout, stderr),
        "help" => crate::help::run_help_cli(rest, stdout, stderr),
        other => {
            let _ = writeln!(stderr, "error: unknown subcommand '{other}'");
            let _ = stderr.flush();
            2
        }
    }
}

fn run_explain_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let mut codes = Vec::new();
    let mut after_double_dash = false;

    for arg in args {
        if !after_double_dash {
            match arg.as_str() {
                "--" => {
                    after_double_dash = true;
                    continue;
                }
                "-h" | "--help" => {
                    let _ = stdout.write_all(EXPLAIN_HELP.as_bytes());
                    let _ = stdout.flush();
                    return 0;
                }
                opt if opt.starts_with('-') => {
                    let _ = writeln!(stderr, "error: unknown option '{opt}' for 'explain'");
                    let _ = stderr.flush();
                    return 2;
                }
                _ => {}
            }
        }
        codes.push(arg.clone());
    }

    let outcome = run_explain(DiagnosticRegistry::builtin(), &codes);
    if !outcome.stdout.is_empty() {
        let _ = stdout.write_all(outcome.stdout.as_bytes());
        let _ = stdout.flush();
    }
    if !outcome.stderr.is_empty() {
        let _ = stderr.write_all(outcome.stderr.as_bytes());
        let _ = stderr.flush();
    }
    outcome.exit_code
}

#[cfg(test)]
mod tests {
    use super::version;

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }
}
