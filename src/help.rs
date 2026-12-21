//! Structured `--ai` JSON help and nested subcommand help resolution (ADR 0107).

use std::io::Write;

use crate::json::{JsonValue, render_json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpOutputMode {
    Human,
    Ai,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpArgs {
    pub subcommands: Vec<String>,
    pub mode: HelpOutputMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpAiDocument {
    pub schema_version: &'static str,
    pub command: String,
    pub path: Vec<String>,
    pub about: Option<String>,
    pub usage: String,
    pub args: Vec<HelpAiArg>,
    pub options: Vec<HelpAiOption>,
    pub subcommands: Vec<HelpAiSubcommand>,
    pub examples: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpAiArg {
    pub name: String,
    pub value_name: Option<String>,
    pub required: bool,
    pub multiple: bool,
    pub help: Option<String>,
    pub possible_values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpAiOption {
    pub long: Option<String>,
    pub short: Option<String>,
    pub value_name: Option<String>,
    pub required: bool,
    pub takes_value: bool,
    pub help: Option<String>,
    pub possible_values: Vec<String>,
    pub env: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpAiSubcommand {
    pub name: String,
    pub about: Option<String>,
}

impl HelpAiDocument {
    /// Converts this document into an RFC 8259 [`JsonValue::Object`].
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                "schema_version".to_owned(),
                JsonValue::String(self.schema_version.to_owned()),
            ),
            (
                "command".to_owned(),
                JsonValue::String(self.command.clone()),
            ),
            ("path".to_owned(), str_array(&self.path)),
            ("about".to_owned(), opt_str(self.about.as_deref())),
            ("usage".to_owned(), JsonValue::String(self.usage.clone())),
            (
                "args".to_owned(),
                JsonValue::Array(self.args.iter().map(HelpAiArg::to_json).collect()),
            ),
            (
                "options".to_owned(),
                JsonValue::Array(self.options.iter().map(HelpAiOption::to_json).collect()),
            ),
            (
                "subcommands".to_owned(),
                JsonValue::Array(
                    self.subcommands
                        .iter()
                        .map(HelpAiSubcommand::to_json)
                        .collect(),
                ),
            ),
            ("examples".to_owned(), str_array(&self.examples)),
        ])
    }
}

impl HelpAiArg {
    fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            ("name".to_owned(), JsonValue::String(self.name.clone())),
            ("value_name".to_owned(), opt_str(self.value_name.as_deref())),
            ("required".to_owned(), JsonValue::Bool(self.required)),
            ("multiple".to_owned(), JsonValue::Bool(self.multiple)),
            ("help".to_owned(), opt_str(self.help.as_deref())),
            (
                "possible_values".to_owned(),
                str_array(&self.possible_values),
            ),
        ])
    }
}

impl HelpAiOption {
    fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            ("long".to_owned(), opt_str(self.long.as_deref())),
            ("short".to_owned(), opt_str(self.short.as_deref())),
            ("value_name".to_owned(), opt_str(self.value_name.as_deref())),
            ("required".to_owned(), JsonValue::Bool(self.required)),
            ("takes_value".to_owned(), JsonValue::Bool(self.takes_value)),
            ("help".to_owned(), opt_str(self.help.as_deref())),
            (
                "possible_values".to_owned(),
                str_array(&self.possible_values),
            ),
            ("env".to_owned(), opt_str(self.env.as_deref())),
        ])
    }
}

impl HelpAiSubcommand {
    fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            ("name".to_owned(), JsonValue::String(self.name.clone())),
            ("about".to_owned(), opt_str(self.about.as_deref())),
        ])
    }
}

fn opt_str(val: Option<&str>) -> JsonValue {
    match val {
        Some(s) => JsonValue::String(s.to_owned()),
        None => JsonValue::Null,
    }
}

fn str_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

#[derive(Clone, Copy)]
struct ArgSpec {
    name: &'static str,
    value_name: Option<&'static str>,
    required: bool,
    multiple: bool,
    help: &'static str,
    possible_values: &'static [&'static str],
}

#[derive(Clone, Copy)]
struct OptSpec {
    long: Option<&'static str>,
    short: Option<&'static str>,
    value_name: Option<&'static str>,
    required: bool,
    takes_value: bool,
    help: &'static str,
    possible_values: &'static [&'static str],
    env: Option<&'static str>,
}

struct CommandSpec {
    name: &'static str,
    about: &'static str,
    usage: &'static str,
    human_help: &'static str,
    args: &'static [ArgSpec],
    options: &'static [OptSpec],
    subcommands: &'static [CommandSpec],
    examples: &'static [&'static str],
}

impl CommandSpec {
    fn to_ai_document(&self, path: &[&str]) -> HelpAiDocument {
        HelpAiDocument {
            schema_version: "1",
            command: self.name.to_owned(),
            path: path.iter().map(|s| (*s).to_owned()).collect(),
            about: Some(self.about.to_owned()),
            usage: self.usage.to_owned(),
            args: self
                .args
                .iter()
                .map(|a| HelpAiArg {
                    name: a.name.to_owned(),
                    value_name: a.value_name.map(str::to_owned),
                    required: a.required,
                    multiple: a.multiple,
                    help: Some(a.help.to_owned()),
                    possible_values: a.possible_values.iter().map(|v| (*v).to_owned()).collect(),
                })
                .collect(),
            options: self
                .options
                .iter()
                .map(|o| HelpAiOption {
                    long: o.long.map(str::to_owned),
                    short: o.short.map(str::to_owned),
                    value_name: o.value_name.map(str::to_owned),
                    required: o.required,
                    takes_value: o.takes_value,
                    help: Some(o.help.to_owned()),
                    possible_values: o.possible_values.iter().map(|v| (*v).to_owned()).collect(),
                    env: o.env.map(str::to_owned),
                })
                .collect(),
            subcommands: self
                .subcommands
                .iter()
                .map(|s| HelpAiSubcommand {
                    name: s.name.to_owned(),
                    about: Some(s.about.to_owned()),
                })
                .collect(),
            examples: self.examples.iter().map(|e| (*e).to_owned()).collect(),
        }
    }
}

const fn flag(long: &'static str, short: Option<&'static str>, help: &'static str) -> OptSpec {
    OptSpec {
        long: Some(long),
        short,
        value_name: None,
        required: false,
        takes_value: false,
        help,
        possible_values: &[],
        env: None,
    }
}

const fn opt(
    long: Option<&'static str>,
    short: Option<&'static str>,
    value_name: &'static str,
    help: &'static str,
    possible_values: &'static [&'static str],
    env: Option<&'static str>,
) -> OptSpec {
    OptSpec {
        long,
        short,
        value_name: Some(value_name),
        required: false,
        takes_value: true,
        help,
        possible_values,
        env,
    }
}

const ROOT_OPTIONS: &[OptSpec] = &[
    flag("help", Some("h"), "Print help information"),
    flag("version", Some("V"), "Print version information"),
    flag("quiet", Some("q"), "Suppress non-diagnostic output"),
    flag("verbose", Some("v"), "Show additional diagnostic details"),
];

const BUILD_ARGS: &[ArgSpec] = &[ArgSpec {
    name: "INPUT.emet",
    value_name: Some("INPUT.emet"),
    required: false,
    multiple: false,
    help: "Entry .emet source file (defaults to emet.toml project)",
    possible_values: &[],
}];

const BUILD_OPTIONS: &[OptSpec] = &[
    opt(
        None,
        Some("o"),
        "OUTPUT",
        "Write compiled output to <OUTPUT> (use `-` for stdout)",
        &[],
        None,
    ),
    opt(
        Some("emit"),
        None,
        "KIND",
        "Output artifact kind: auto, wasm, mcore-ir, exe, obj, staticlib, or sharedlib (default: auto)",
        &[
            "auto",
            "wasm",
            "mcore-ir",
            "exe",
            "obj",
            "staticlib",
            "sharedlib",
        ],
        None,
    ),
    opt(
        Some("target"),
        None,
        "TRIPLE",
        "Target triple",
        &[
            "wasm32-unknown-unknown",
            "wasm32-wasip1",
            "wasm32-wasip2",
            "aarch64-apple-darwin",
            "aarch64-unknown-linux-gnu",
            "x86_64-unknown-linux-gnu",
            "x86_64-unknown-linux-musl",
            "x86_64-pc-windows-gnu",
            "x86_64-pc-windows-msvc",
        ],
        None,
    ),
    flag("release", None, "Enable optimizations (default)"),
    flag("no-opt", None, "Disable mCore optimizations"),
    flag(
        "no-tail-call",
        None,
        "Disable WebAssembly return_call tail-call emission",
    ),
    opt(
        Some("concurrency"),
        None,
        "MODE",
        "Runtime concurrency mode: single-thread or multi-thread (default: single-thread)",
        &["single-thread", "multi-thread"],
        None,
    ),
    flag(
        "wasm-compiler",
        None,
        "Use WASI compiler mode when delegating to emetc",
    ),
    opt(
        Some("emetc"),
        None,
        "PATH",
        "Override compiler driver binary path",
        &[],
        None,
    ),
    flag(
        "emetc-mcore-ir",
        None,
        "Pass MCOR binary via stdin when invoking --emetc",
    ),
    opt(
        Some("mimoid"),
        None,
        "PATH",
        "Override built-in mimoid crate with external mimoid binary (or MIMOID env var)",
        &[],
        Some("MIMOID"),
    ),
    opt(
        Some("link-mcor"),
        None,
        "PATH",
        "Statically link additional .mcor binary module(s) before compilation (repeatable)",
        &[],
        None,
    ),
    flag("dump-mcore", None, "Print mCore IR to stderr"),
    flag("dump-mssa", None, "Print mSSA IR to stderr"),
    flag("stats", None, "Print optimization statistics to stderr"),
    flag(
        "profile",
        None,
        "Print compile pipeline profile table to stderr",
    ),
    flag(
        "profile-json",
        None,
        "Print compile pipeline profile as single-line JSON to stderr",
    ),
    opt(
        Some("format"),
        None,
        "FMT",
        "Diagnostic output format: human or json",
        &["human", "json"],
        None,
    ),
    flag(
        "stdlib",
        None,
        "Compile a standard library module in self-definition mode",
    ),
];

const CHECK_ARGS: &[ArgSpec] = &[ArgSpec {
    name: "PATH",
    value_name: Some("PATH"),
    required: false,
    multiple: false,
    help: "Entry .emet file or project directory (defaults to current directory)",
    possible_values: &[],
}];

const CHECK_OPTIONS: &[OptSpec] = &[
    opt(
        Some("target"),
        None,
        "TRIPLE",
        "Target triple to validate against",
        &[],
        None,
    ),
    opt(
        Some("emit"),
        None,
        "KIND",
        "Emit kind to validate against (auto, wasm, mcore-ir, exe, obj, staticlib, sharedlib)",
        &[
            "auto",
            "wasm",
            "mcore-ir",
            "exe",
            "obj",
            "staticlib",
            "sharedlib",
        ],
        None,
    ),
    flag(
        "stdlib",
        None,
        "Validate under stdlib self-definition boundary",
    ),
    flag("no-opt", None, "Skip mCore optimization passes"),
    opt(
        Some("format"),
        None,
        "FMT",
        "Diagnostic output format: human or json",
        &["human", "json"],
        None,
    ),
];

const TEST_ARGS: &[ArgSpec] = &[ArgSpec {
    name: "PATH",
    value_name: Some("PATH"),
    required: false,
    multiple: true,
    help: "Test files or directories to run",
    possible_values: &[],
}];

const TEST_OPTIONS: &[OptSpec] = &[
    opt(
        Some("pattern"),
        Some("p"),
        "PATTERN",
        "Filter tests by substring or glob pattern (repeatable, AND-combined)",
        &[],
        Some("EMET_TEST_PATTERN"),
    ),
    opt(
        Some("jobs"),
        Some("j"),
        "N",
        "Number of parallel worker threads",
        &[],
        None,
    ),
    opt(
        Some("seed"),
        None,
        "SEED",
        "Root PRNG seed for deterministic property tests",
        &[],
        None,
    ),
    opt(
        Some("falsify-replay"),
        None,
        "SEED",
        "Replay a falsify counterexample using the recorded seed",
        &[],
        None,
    ),
    opt(
        Some("timeout"),
        None,
        "MS",
        "Per-test timeout in milliseconds",
        &[],
        None,
    ),
    opt(
        Some("timings-file"),
        None,
        "PATH",
        "Path to binary test timings cache (default: target/emet/test-timings.bin)",
        &[],
        None,
    ),
    flag(
        "no-history",
        None,
        "Disable reading and writing test timings history",
    ),
    flag(
        "timings-read-only",
        None,
        "Read timings for LPT scheduling without updating cache",
    ),
    flag("accept", None, "Update golden files with actual output"),
    flag(
        "no-create",
        None,
        "Fail when a golden baseline file is missing",
    ),
    opt(
        Some("size-cutoff"),
        None,
        "N",
        "Maximum bytes printed in golden diff (default: 8192)",
        &[],
        None,
    ),
    opt(
        Some("delete-output"),
        None,
        "MODE",
        "Delete golden output file: never, onpass, always",
        &["never", "onpass", "always"],
        None,
    ),
    flag("list", None, "List matching test_ids without running tests"),
    flag("profile", None, "Print test run profile table to stderr"),
    flag(
        "profile-json",
        None,
        "Print test run profile as single-line JSON to stderr",
    ),
    opt(
        Some("format"),
        None,
        "FMT",
        "Output format: human (default), json or ai (failures and summary as JSON Lines)",
        &["human", "json", "ai"],
        None,
    ),
];

const TEST_TIMINGS_OPTIONS: &[OptSpec] = &[
    opt(
        Some("timings-file"),
        None,
        "PATH",
        "Path to binary test timings cache (default: target/emet/test-timings.bin)",
        &[],
        None,
    ),
    opt(
        Some("format"),
        None,
        "FMT",
        "Output format: human or json",
        &["human", "json"],
        None,
    ),
];

const TEST_SUBCOMMANDS: &[CommandSpec] = &[CommandSpec {
    name: "timings",
    about: "Inspect binary test-timings cache (`target/emet/test-timings.bin`)",
    usage: "emet test timings [OPTIONS]",
    human_help: crate::testing::TEST_TIMINGS_HELP,
    args: &[],
    options: TEST_TIMINGS_OPTIONS,
    subcommands: &[],
    examples: &["emet test timings --format json"],
}];

const REPL_OPTIONS: &[OptSpec] = &[
    opt(
        Some("import-root"),
        None,
        "DIR",
        "Root directory for module imports",
        &[],
        None,
    ),
    opt(
        Some("allow-effect"),
        None,
        "EFFECT",
        "Allow a host or test effect in this session (repeatable)",
        &[],
        None,
    ),
    flag(
        "profile",
        None,
        "Print accumulated evaluation profile table to stderr on exit",
    ),
    flag(
        "profile-json",
        None,
        "Print accumulated evaluation profile as single-line JSON to stderr on exit",
    ),
];

const LINT_ARGS: &[ArgSpec] = &[ArgSpec {
    name: "PATH",
    value_name: Some("PATH"),
    required: false,
    multiple: true,
    help: "Files or directories to lint (defaults to current directory)",
    possible_values: &[],
}];

const LINT_OPTIONS: &[OptSpec] = &[
    opt(
        Some("deny"),
        None,
        "warnings",
        "Treat lint warnings as errors (exit code 1)",
        &["warnings"],
        None,
    ),
    flag("no-notices", None, "Suppress notice and info diagnostics"),
    flag("profile", None, "Print lint phase profile table to stderr"),
    flag(
        "profile-json",
        None,
        "Print lint phase profile as single-line JSON to stderr",
    ),
    opt(
        Some("format"),
        None,
        "FMT",
        "Diagnostic output format: human or json",
        &["human", "json"],
        None,
    ),
];

const FMT_ARGS: &[ArgSpec] = &[ArgSpec {
    name: "PATH",
    value_name: Some("PATH"),
    required: false,
    multiple: true,
    help: "Files, directories, or `-` for stdin (defaults to current directory)",
    possible_values: &[],
}];

const FMT_OPTIONS: &[OptSpec] = &[
    flag(
        "check",
        None,
        "Check whether files are already formatted without modifying them",
    ),
    flag(
        "profile",
        None,
        "Print formatter phase profile table to stderr",
    ),
    flag(
        "profile-json",
        None,
        "Print formatter phase profile as single-line JSON to stderr",
    ),
];

const LSP_OPTIONS: &[OptSpec] = &[
    flag(
        "stdio",
        None,
        "Communicate over stdin/stdout using JSON-RPC 2.0 (default)",
    ),
    flag(
        "profile",
        None,
        "Print cumulative LSP session profile table to stderr on exit",
    ),
    flag(
        "profile-json",
        None,
        "Print cumulative LSP session profile as single-line JSON to stderr on exit",
    ),
];

const EXPLAIN_ARGS: &[ArgSpec] = &[ArgSpec {
    name: "CODE",
    value_name: Some("CODE"),
    required: false,
    multiple: true,
    help: "One or more diagnostic codes (e.g. E01001)",
    possible_values: &[],
}];

const HELP_ARGS: &[ArgSpec] = &[ArgSpec {
    name: "SUBCOMMAND",
    value_name: Some("SUBCOMMAND"),
    required: false,
    multiple: true,
    help: "Target subcommand path (e.g. `test timings` or `build`)",
    possible_values: &[],
}];

const HELP_OPTIONS: &[OptSpec] = &[
    flag("human", None, "Output human-readable help text (default)"),
    flag("ai", None, "Output machine-readable JSON for AI agents"),
    flag("help", Some("h"), "Print help information"),
];

const TOP_LEVEL_SUBCOMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "build",
        about: "Compile Emet sources via mCore/mSSA/Wasm or emetc",
        usage: "emet build [<INPUT.emet>] [OPTIONS]",
        human_help: crate::compiler::BUILD_HELP,
        args: BUILD_ARGS,
        options: BUILD_OPTIONS,
        subcommands: &[],
        examples: &["emet build src/Main.emet --emit wasm"],
    },
    CommandSpec {
        name: "check",
        about: "Check whether Emet sources compile without emitting artifacts",
        usage: "emet check [OPTIONS] [<PATH>]",
        human_help: crate::compiler::CHECK_HELP,
        args: CHECK_ARGS,
        options: CHECK_OPTIONS,
        subcommands: &[],
        examples: &["emet check --format json"],
    },
    CommandSpec {
        name: "test",
        about: "Run tests, doctests, golden tests, or inspect test timings",
        usage: "emet test [<PATH>...] [OPTIONS]",
        human_help: crate::testing::TEST_HELP,
        args: TEST_ARGS,
        options: TEST_OPTIONS,
        subcommands: TEST_SUBCOMMANDS,
        examples: &["emet test --format ai", "emet test timings --format json"],
    },
    CommandSpec {
        name: "repl",
        about: "Start an interactive evaluation session",
        usage: "emet repl [OPTIONS]",
        human_help: crate::repl::REPL_HELP,
        args: &[],
        options: REPL_OPTIONS,
        subcommands: &[],
        examples: &["emet repl --import-root src"],
    },
    CommandSpec {
        name: "lint",
        about: "Run static lint checks",
        usage: "emet lint [OPTIONS] [<PATH>...]",
        human_help: crate::lint::LINT_HELP,
        args: LINT_ARGS,
        options: LINT_OPTIONS,
        subcommands: &[],
        examples: &["emet lint --deny warnings --format json"],
    },
    CommandSpec {
        name: "fmt",
        about: "Format Emet source files losslessly",
        usage: "emet fmt [OPTIONS] [<PATH>...]",
        human_help: crate::fmt::FMT_HELP,
        args: FMT_ARGS,
        options: FMT_OPTIONS,
        subcommands: &[],
        examples: &["emet fmt --check"],
    },
    CommandSpec {
        name: "lsp",
        about: "Start the Language Server Protocol server",
        usage: "emet lsp [OPTIONS]",
        human_help: crate::lsp::LSP_HELP,
        args: &[],
        options: LSP_OPTIONS,
        subcommands: &[],
        examples: &["emet lsp --stdio"],
    },
    CommandSpec {
        name: "explain",
        about: "List diagnostic codes or explain specific codes",
        usage: "emet explain [<CODE>...]",
        human_help: crate::EXPLAIN_HELP,
        args: EXPLAIN_ARGS,
        options: &[],
        subcommands: &[],
        examples: &["emet explain E01001"],
    },
    CommandSpec {
        name: "help",
        about: "Print help for emet or a subcommand",
        usage: "emet help [<SUBCOMMAND>...] [--human | --ai]",
        human_help: crate::HELP_HELP,
        args: HELP_ARGS,
        options: HELP_OPTIONS,
        subcommands: &[],
        examples: &["emet help --ai", "emet help test timings --ai"],
    },
];

const ROOT_COMMAND: CommandSpec = CommandSpec {
    name: "emet",
    about: "emet - A Haskell-like functional programming language",
    usage: "emet [OPTIONS] <SUBCOMMAND> [ARGS]",
    human_help: crate::GLOBAL_HELP,
    args: &[],
    options: ROOT_OPTIONS,
    subcommands: TOP_LEVEL_SUBCOMMANDS,
    examples: &["emet help --ai", "emet test --format ai"],
};

enum ParseOutcome {
    ShowHelpFlag,
    Args(HelpArgs),
}

fn parse_help_args(args: &[String]) -> Result<ParseOutcome, String> {
    let mut subcommands = Vec::new();
    let mut saw_human = false;
    let mut saw_ai = false;
    let mut saw_help_flag = false;

    for arg in args {
        match arg.as_str() {
            "--human" => saw_human = true,
            "--ai" => saw_ai = true,
            "-h" | "--help" => saw_help_flag = true,
            opt if opt.starts_with('-') => {
                return Err(format!("error: unknown option '{opt}' for 'help'"));
            }
            _ => subcommands.push(arg.clone()),
        }
    }

    if saw_human && saw_ai {
        return Err("error: '--human' and '--ai' cannot be used together".to_owned());
    }
    if saw_help_flag {
        return Ok(ParseOutcome::ShowHelpFlag);
    }

    let mode = if saw_ai {
        HelpOutputMode::Ai
    } else {
        HelpOutputMode::Human
    };
    Ok(ParseOutcome::Args(HelpArgs { subcommands, mode }))
}

fn resolve_command<'a>(subcommands: &[String]) -> Result<(&'a CommandSpec, Vec<&'a str>), String> {
    let mut current = &ROOT_COMMAND;
    let mut path = vec![ROOT_COMMAND.name];

    for segment in subcommands {
        let Some(next) = current.subcommands.iter().find(|c| c.name == segment) else {
            if current.name == ROOT_COMMAND.name {
                return Err(format!("error: unknown subcommand '{segment}'"));
            }
            return Err(format!(
                "error: unknown subcommand '{segment}' for '{}'",
                path.join(" ")
            ));
        };
        current = next;
        path.push(next.name);
    }

    Ok((current, path))
}

/// Entry point for `emet help [<SUBCOMMAND>...] [--human | --ai]`.
pub fn run_help_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let parsed = match parse_help_args(args) {
        Ok(ParseOutcome::ShowHelpFlag) => {
            let _ = stdout.write_all(crate::HELP_HELP.as_bytes());
            let _ = stdout.flush();
            return 0;
        }
        Ok(ParseOutcome::Args(parsed)) => parsed,
        Err(msg) => {
            let _ = writeln!(stderr, "{msg}");
            let _ = stderr.flush();
            return 2;
        }
    };

    let (spec, path) = match resolve_command(&parsed.subcommands) {
        Ok(resolved) => resolved,
        Err(msg) => {
            let _ = writeln!(stderr, "{msg}");
            let _ = stderr.flush();
            return 2;
        }
    };

    match parsed.mode {
        HelpOutputMode::Human => {
            let _ = stdout.write_all(spec.human_help.as_bytes());
            let _ = stdout.flush();
        }
        HelpOutputMode::Ai => {
            let doc = spec.to_ai_document(&path);
            let json = render_json(&doc.to_json());
            let _ = writeln!(stdout, "{json}");
            let _ = stdout.flush();
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verify_spec_matches_human_help(spec: &CommandSpec) {
        for opt in spec.options {
            if let Some(long) = opt.long {
                let needle = format!("--{long}");
                assert!(
                    spec.human_help.contains(&needle),
                    "command `{}` human_help missing option `{needle}`",
                    spec.name
                );
            }
            if let Some(short) = opt.short {
                let needle = format!("-{short}");
                assert!(
                    spec.human_help.contains(&needle),
                    "command `{}` human_help missing short option `{needle}`",
                    spec.name
                );
            }
        }
        for sub in spec.subcommands {
            assert!(
                spec.human_help.contains(sub.name),
                "command `{}` human_help missing subcommand `{}`",
                spec.name,
                sub.name
            );
            verify_spec_matches_human_help(sub);
        }
    }

    #[test]
    fn metadata_tree_matches_human_help_constants() {
        verify_spec_matches_human_help(&ROOT_COMMAND);
    }
}
