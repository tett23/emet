//! Integrated Emet testing library, parallel LPT/DAG test runner,
//! and `emet test` / `emet test timings` CLI entry points (ADR 0008).

pub mod doc;
pub mod emet_bridge;
pub mod exhaustive;
pub mod golden;
mod project;
pub mod prop;
pub mod runner;
pub mod sandbox;
pub mod state_machine;
pub mod tree;

use std::io::Write;
use std::path::PathBuf;

pub use doc::{
    DoctestCase, extract_doctests_from_cst, extract_doctests_from_source, format_doctest_failure,
    format_structured_diff, source_to_cst,
};
pub use emet_bridge::{EmetTestRunOutcome, run_emet_tests};
pub use exhaustive::{
    Tiers, concat_tiers, cons0, cons1, cons2, cons3, cons4, cons5, counter_example, delay, fails,
    holds, tiers_bool, tiers_int, tiers_list, tiers_nat, tiers_pair,
};
pub use golden::{DeleteOutput, GoldenOptions, check_golden_bytes};
pub use prop::{Gen, PropOutcome, Range, Rose, check_prop};
pub use runner::{
    AiReporter, CHUNK_MAX_TESTS, CHUNK_TARGET_US, HumanReporter, Ingredient, JsonReporter,
    MICRO_TEST_THRESHOLD_US, TestCaseResult, TestChunk, TestConfig, TestOutcomeKind,
    TestOutputFormat, TestReport, TestReporter, plan_initial_chunks, run_test_tree,
};
pub use sandbox::{DeterministicSandbox, TestRng, derive_test_seed, splitmix64};
pub use state_machine::{
    StateCommand, check_state_machine_parallel, check_state_machine_sequential,
};
pub use tree::{
    AfterRequirement, AfterScope, DependencyType, FlattenedSuite, FlattenedTest, IsTest, OptionSet,
    PatternFilter, ResourceHandle, ResourceSpec, ResourceState, TestContext, TestEffectClass,
    TestOption, TestTree, flatten_test_tree, flatten_test_tree_with_options,
};

use crate::diagnostic::OutputFormat;
use crate::timings::{TIMINGS_DEFAULT_PATH, TimingsStore};

pub const TEST_HELP: &str = "\
Run unit, BDD, property, exhaustive, golden, and doctest suites in parallel

Usage:
  emet test [<PATH>...] [OPTIONS]
  emet test timings [--timings-file <PATH>] [--format human|json]

Options:
  -p, --pattern <PATTERN>     Filter tests by substring or glob pattern (repeatable, AND-combined)
  -j, --jobs <N>              Number of parallel worker threads
      --seed <SEED>           Root PRNG seed for deterministic property tests
      --falsify-replay <SEED> Replay a falsify counterexample using the recorded seed
      --timeout <MS>          Per-test timeout in milliseconds
      --timings-file <PATH>   Path to binary test timings cache (default: target/emet/test-timings.bin)
      --no-history            Disable reading and writing test timings history
      --timings-read-only     Read timings for LPT scheduling without updating cache
      --accept                Update golden files with actual output
      --no-create             Fail when a golden baseline file is missing
      --size-cutoff <N>       Maximum bytes printed in golden diff (default: 8192)
      --delete-output <MODE>  Delete golden output file: never, onpass, always
      --list                  List matching test_ids without running tests
      --profile               Print test run profile table to stderr
      --profile-json          Print test run profile as single-line JSON to stderr
      --format <FMT>  Output format: human (default), json or ai (failures and summary as JSON Lines)
  -h, --help                  Print help information

Subcommands:
  timings                     Inspect binary test-timings cache (`target/emet/test-timings.bin`)
";

pub const TEST_TIMINGS_HELP: &str = "\
Inspect binary test-timings cache (`target/emet/test-timings.bin`)

Usage:
  emet test timings [OPTIONS]

Options:
      --timings-file <PATH>   Path to binary test timings cache (default: target/emet/test-timings.bin)
      --format <FMT>          Output format: human or json
  -h, --help                  Print help information
";

/// Entry point for `emet test ...` and `emet test timings ...` CLI subcommands.
pub fn run_test_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    if args.first().is_some_and(|a| a == "timings") {
        return run_test_timings_cli(&args[1..], stdout, stderr);
    }

    let mut paths = Vec::new();
    let mut cfg = TestConfig {
        options: OptionSet::from_env(),
        ..TestConfig::default()
    };
    if let Some(s) = cfg.options.seed() {
        cfg.seed = s;
    }
    if let Some(t) = cfg.options.timeout_ms() {
        cfg.timeout_ms = Some(t);
    }
    if cfg.options.golden_accept() {
        cfg.golden.accept = true;
    }
    if cfg.options.golden_no_create() {
        cfg.golden.no_create = true;
    }
    if let Ok(env_pat) = std::env::var("EMET_TEST_PATTERN")
        && !env_pat.trim().is_empty()
        && let Ok(pat) = PatternFilter::parse(&env_pat)
    {
        cfg.patterns.push(pat);
    }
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
                    let _ = stdout.write_all(TEST_HELP.as_bytes());
                    let _ = stdout.flush();
                    return 0;
                }
                "-p" | "--pattern" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `{arg}` requires a pattern argument");
                        return 2;
                    };
                    match PatternFilter::parse(val) {
                        Ok(pat) => cfg.patterns.push(pat),
                        Err(d) => {
                            let _ = writeln!(stderr, "error[{}]: {}", d.code(), d.message());
                            return 2;
                        }
                    }
                    idx += 2;
                    continue;
                }
                "-j" | "--jobs" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `{arg}` requires an integer argument");
                        return 2;
                    };
                    let Ok(n) = val.parse::<usize>() else {
                        let _ = writeln!(stderr, "error: invalid `--jobs` value `{val}`");
                        return 2;
                    };
                    if n == 0 {
                        let _ = writeln!(stderr, "error[E08006]: `--jobs` must be at least 1");
                        return 2;
                    }
                    cfg.jobs = n;
                    idx += 2;
                    continue;
                }
                "--seed" | "--falsify-replay" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `{arg}` requires an integer argument");
                        return 2;
                    };
                    let Ok(s) = val.parse::<u64>() else {
                        let _ = writeln!(stderr, "error: invalid `{arg}` value `{val}`");
                        return 2;
                    };
                    cfg.seed = s;
                    cfg.options.apply(TestOption::Seed(Some(s)));
                    idx += 2;
                    continue;
                }
                "--timeout" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--timeout` requires milliseconds");
                        return 2;
                    };
                    let Ok(ms) = val.parse::<u64>() else {
                        let _ = writeln!(stderr, "error: invalid `--timeout` value `{val}`");
                        return 2;
                    };
                    cfg.timeout_ms = Some(ms);
                    cfg.options.apply(TestOption::TimeoutMs(Some(ms)));
                    idx += 2;
                    continue;
                }
                "--timings-file" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--timings-file` requires a path");
                        return 2;
                    };
                    cfg.timings_file = PathBuf::from(val);
                    idx += 2;
                    continue;
                }
                "--no-history" => {
                    cfg.no_history = true;
                    idx += 1;
                    continue;
                }
                "--timings-read-only" => {
                    cfg.timings_read_only = true;
                    idx += 1;
                    continue;
                }
                "--accept" => {
                    cfg.golden.accept = true;
                    idx += 1;
                    continue;
                }
                "--no-create" => {
                    cfg.golden.no_create = true;
                    idx += 1;
                    continue;
                }
                "--size-cutoff" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--size-cutoff` requires an integer");
                        return 2;
                    };
                    let Ok(n) = val.parse::<usize>() else {
                        let _ = writeln!(stderr, "error: invalid `--size-cutoff` value `{val}`");
                        return 2;
                    };
                    cfg.golden.size_cutoff = n;
                    idx += 2;
                    continue;
                }
                "--delete-output" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ = writeln!(stderr, "error: `--delete-output` requires a mode");
                        return 2;
                    };
                    match DeleteOutput::parse(val) {
                        Ok(mode) => cfg.golden.delete_output = mode,
                        Err(msg) => {
                            let _ = writeln!(stderr, "error[E08006]: {msg}");
                            return 2;
                        }
                    }
                    idx += 2;
                    continue;
                }
                "--list" => {
                    cfg.list_only = true;
                    idx += 1;
                    continue;
                }
                opt if crate::profiler::parse_profile_flag(
                    opt,
                    &mut cfg.profile,
                    &mut cfg.profile_json,
                ) =>
                {
                    idx += 1;
                    continue;
                }
                "--format" => {
                    let Some(val) = args.get(idx + 1) else {
                        let _ =
                            writeln!(stderr, "error: `--format` requires `human`, `json` or `ai`");
                        return 2;
                    };
                    match TestOutputFormat::parse(val) {
                        Ok(fmt) => cfg.format = fmt,
                        Err(msg) => {
                            let _ = writeln!(stderr, "error[E08006]: {msg}");
                            return 2;
                        }
                    }
                    idx += 2;
                    continue;
                }
                opt if opt.starts_with('-') => {
                    let _ = writeln!(stderr, "error: unknown option `{opt}` for `test`");
                    return 2;
                }
                _ => {}
            }
        }
        paths.push(PathBuf::from(arg));
        idx += 1;
    }

    if cfg.list_only && cfg.format == TestOutputFormat::Ai {
        let _ = writeln!(
            stderr,
            "error[E08006]: `--list` cannot be combined with `--format ai`"
        );
        return 2;
    }

    let outcome = run_emet_tests(&paths, &cfg);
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

fn run_test_timings_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let mut timings_file = PathBuf::from(TIMINGS_DEFAULT_PATH);
    let mut format = OutputFormat::Human;
    let mut idx = 0usize;

    while idx < args.len() {
        let arg = args[idx].as_str();
        match arg {
            "-h" | "--help" => {
                let _ = stdout.write_all(TEST_TIMINGS_HELP.as_bytes());
                let _ = stdout.flush();
                return 0;
            }
            "--timings-file" => {
                let Some(val) = args.get(idx + 1) else {
                    let _ = writeln!(stderr, "error: `--timings-file` requires a path");
                    return 2;
                };
                timings_file = PathBuf::from(val);
                idx += 2;
            }
            "--format" => {
                let Some(val) = args.get(idx + 1) else {
                    let _ = writeln!(stderr, "error: `--format` requires `human` or `json`");
                    return 2;
                };
                match val.as_str() {
                    "human" => format = OutputFormat::Human,
                    "json" => format = OutputFormat::Json,
                    _ => {
                        let _ = writeln!(
                            stderr,
                            "error[E08006]: invalid `--format` value `{val}` (expected `human` or `json`)"
                        );
                        return 2;
                    }
                }
                idx += 2;
            }
            opt if opt.starts_with('-') => {
                let _ = writeln!(stderr, "error: unknown option `{opt}` for `test timings`");
                return 2;
            }
            extra => {
                let _ = writeln!(
                    stderr,
                    "error: unexpected argument `{extra}` for `test timings`"
                );
                return 2;
            }
        }
    }

    match TimingsStore::load(&timings_file) {
        Ok(store) => {
            let rendered = match format {
                OutputFormat::Human => store.format_human(),
                OutputFormat::Json => store.format_json(),
            };
            let _ = stdout.write_all(rendered.as_bytes());
            let _ = stdout.flush();
            0
        }
        Err(diag) => {
            let _ = writeln!(stderr, "error[{}]: {}", diag.code(), diag.message());
            let _ = stderr.flush();
            1
        }
    }
}
