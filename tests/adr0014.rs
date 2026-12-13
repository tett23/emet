use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use emet::json::parse_json;
use emet::testing::{
    Gen, Range, StateCommand, TestConfig, TestEffectClass, TestOutcomeKind, TestOutputFormat,
    TestTree, check_state_machine_parallel, check_state_machine_sequential,
    extract_doctests_from_cst, run_emet_tests, run_test_tree, source_to_cst,
};
use emet::timings::{DEFAULT_UNKNOWN_DURATION_US, TestOutcome, TimingsStore};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = env::temp_dir().join(format!(
        "emet_adr0014_{label}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn adr0014_i1_timeout_aborts_hung_test_promptly_and_preserves_other_reports() {
    let observed_cancel = Arc::new(AtomicBool::new(false));
    let cancel_flag = Arc::clone(&observed_cancel);

    let suite = TestTree::group(
        "suite",
        vec![
            TestTree::single_test(
                "fast_before",
                TestEffectClass::PureDeterministic,
                |_| Ok(()),
            ),
            TestTree::single_test(
                "hung_sleep",
                TestEffectClass::PureDeterministic,
                move |_| {
                    std::thread::sleep(Duration::from_millis(5_000));
                    Ok(())
                },
            ),
            TestTree::single_test(
                "hung_cooperative",
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    let start = Instant::now();
                    while start.elapsed() < Duration::from_millis(5_000) {
                        if ctx.is_cancelled() {
                            cancel_flag.store(true, Ordering::Release);
                            return Err("cancelled by runner".to_owned());
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Ok(())
                },
            ),
            TestTree::single_test("fast_after", TestEffectClass::PureDeterministic, |_| Ok(())),
            TestTree::after(
                emet::testing::DependencyType::AllSucceed,
                emet::testing::AfterScope::Pattern("suite/hung_sleep".to_owned()),
                TestTree::single_test(
                    "dep_skipped",
                    TestEffectClass::PureDeterministic,
                    |_| Ok(()),
                ),
            ),
            TestTree::after(
                emet::testing::DependencyType::AllFinish,
                emet::testing::AfterScope::Pattern("suite/hung_sleep".to_owned()),
                TestTree::single_test("dep_runs", TestEffectClass::PureDeterministic, |_| Ok(())),
            ),
        ],
    );

    let cfg = TestConfig {
        jobs: 2,
        seed: 7,
        no_history: true,
        timeout_ms: Some(50),
        ..TestConfig::default()
    };

    let started = Instant::now();
    let report = run_test_tree(&suite, &cfg).expect("runner finishes promptly");
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_millis(1_500),
        "runner waited too long on 5000ms hung tests with timeout_ms=50: elapsed={elapsed:?}"
    );

    // Allow cooperative thread one scheduler tick after timeout to observe cancellation flag.
    std::thread::sleep(Duration::from_millis(30));
    assert!(
        observed_cancel.load(Ordering::Acquire),
        "timed-out cooperative test must observe cancellation flag"
    );

    let ids: Vec<(&str, TestOutcomeKind)> = report
        .results
        .iter()
        .map(|r| (r.test_id.as_str(), r.outcome))
        .collect();
    assert_eq!(
        ids,
        vec![
            ("suite/fast_before", TestOutcomeKind::Pass),
            ("suite/hung_sleep", TestOutcomeKind::Timeout),
            ("suite/hung_cooperative", TestOutcomeKind::Timeout),
            ("suite/fast_after", TestOutcomeKind::Pass),
            ("suite/dep_skipped", TestOutcomeKind::Skipped),
            ("suite/dep_runs", TestOutcomeKind::Pass),
        ],
        "deterministic tree-order reporting must be preserved across timeouts"
    );
    assert_eq!(report.passed_count(), 3);
    assert_eq!(report.failed_count(), 2);
    assert_eq!(report.skipped_count(), 1);
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn adr0014_i2_parallel_state_machine_detects_output_mismatch_even_when_ok() {
    #[derive(Clone, Debug)]
    enum CounterCmd {
        Inc(i64),
        Get,
    }

    let cmds = vec![
        StateCommand::with_model(
            "inc",
            |s: &i64| *s < 100,
            Gen::int(Range::linear(1, 5)).map(|k| CounterCmd::Inc(*k)),
            |s: &i64, cmd: &CounterCmd| match cmd {
                CounterCmd::Inc(k) => (s + k, s + k),
                CounterCmd::Get => (*s, *s),
            },
            |real: &Mutex<i64>, cmd: &CounterCmd| match cmd {
                CounterCmd::Inc(k) => {
                    let mut g = real.lock().unwrap();
                    *g += *k;
                    // Bug: returns Ok(wrong_val) instead of *g!
                    Ok(*g + 999)
                }
                CounterCmd::Get => Ok(*real.lock().unwrap()),
            },
        ),
        StateCommand::with_model(
            "get",
            |_: &i64| true,
            Gen::constant(CounterCmd::Get),
            |s: &i64, _| (*s, *s),
            |real: &Mutex<i64>, _| Ok(*real.lock().unwrap()),
        ),
    ];

    let err = check_state_machine_parallel(10, 77, 0i64, &cmds, || Mutex::new(0i64))
        .expect_err("Ok(wrong_val) must not produce a false-positive pass");
    assert!(
        err.contains("mismatch") || err.contains("linearizable") || err.contains("interleaving"),
        "expected output mismatch counterexample, got: {err}"
    );
}

#[test]
fn adr0014_i3_cst_doctest_extraction_and_empty_suite_json_metadata() {
    let dir = unique_temp_dir("i3_cst_empty_json");
    let empty_dir = dir.join("empty_pkg");
    fs::create_dir_all(&empty_dir).expect("create empty_pkg");

    let cfg = TestConfig {
        seed: 77,
        jobs: 4,
        no_history: true,
        format: TestOutputFormat::Json,
        ..TestConfig::default()
    };
    let outcome = run_emet_tests(std::slice::from_ref(&empty_dir), &cfg);
    assert_eq!(outcome.exit_code, 0);
    let parsed = parse_json(&outcome.stdout).expect("valid JSON output on empty suite");
    assert_eq!(parsed.get("seed").and_then(|v| v.as_u64()), Some(77));
    assert_eq!(parsed.get("jobs").and_then(|v| v.as_u64()), Some(4));
    assert_eq!(parsed.get("passed").and_then(|v| v.as_u64()), Some(0));
    assert_eq!(parsed.get("failed").and_then(|v| v.as_u64()), Some(0));
    assert_eq!(parsed.get("skipped").and_then(|v| v.as_u64()), Some(0));
    assert_eq!(
        parsed
            .get("results")
            .and_then(|v| v.as_array())
            .map(<[_]>::len),
        Some(0)
    );

    // Also verify via CLI binary (`emet test <empty_dir> --seed 77 -j 4 --format json`).
    let bin = env!("CARGO_BIN_EXE_emet");
    let cli_out = Command::new(bin)
        .args([
            "test",
            empty_dir.to_str().unwrap(),
            "--seed",
            "77",
            "-j",
            "4",
            "--format",
            "json",
            "--no-history",
        ])
        .current_dir(&dir)
        .output()
        .expect("run emet test on empty dir");
    assert_eq!(cli_out.status.code(), Some(0));
    let cli_stdout = String::from_utf8_lossy(&cli_out.stdout);
    let cli_json = parse_json(&cli_stdout).expect("CLI empty JSON must parse");
    assert_eq!(cli_json.get("seed").and_then(|v| v.as_u64()), Some(77));
    assert_eq!(cli_json.get("jobs").and_then(|v| v.as_u64()), Some(4));

    // Verify CST extraction path and span attachment.
    let doc_file = dir.join("cst_doc.emet");
    let doc_src = "\
-- | Doubles an integer.
-- >>> doubleIt 6
-- 12
doubleIt :: Int -> Int
doubleIt x = x * 2
";
    fs::write(&doc_file, doc_src).expect("write cst_doc.emet");
    let cst = source_to_cst(doc_src);
    let cases = extract_doctests_from_cst(doc_file.to_str().unwrap(), doc_src, &cst);
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].line, 2);
    assert_eq!(cases[0].column, 1);
    assert!(cases[0].range.end > cases[0].range.start);
    assert_eq!(cases[0].input_expr, "doubleIt 6");
    assert_eq!(cases[0].expected_lines, vec!["12".to_owned()]);

    // Verify emet_bridge uses extract_doctests_from_cst rather than extract_doctests_from_source.
    let bridge_src = fs::read_to_string(repo_root().join("src/testing/emet_bridge.rs"))
        .expect("read emet_bridge.rs");
    assert!(
        bridge_src.contains("extract_doctests_from_cst"),
        "emet_bridge.rs must extract doctests via extract_doctests_from_cst"
    );
    assert!(
        !bridge_src.contains("extract_doctests_from_source"),
        "emet_bridge.rs must not bypass CST with extract_doctests_from_source"
    );

    let doc_run = run_emet_tests(
        &[doc_file],
        &TestConfig {
            seed: 77,
            jobs: 4,
            no_history: true,
            format: TestOutputFormat::Json,
            ..TestConfig::default()
        },
    );
    assert_eq!(doc_run.exit_code, 0, "stderr: {}", doc_run.stderr);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0014_i4_rust_toolchain_toml_and_tla_timeout_invariants_align() {
    let root = repo_root();
    let toolchain_path = root.join("rust-toolchain.toml");
    assert!(
        toolchain_path.is_file(),
        "rust-toolchain.toml must exist at repository root"
    );
    let tc = fs::read_to_string(&toolchain_path).expect("read rust-toolchain.toml");
    assert!(
        tc.contains("channel = \"1.") && !tc.contains("\"stable\"") && !tc.contains("\"nightly\""),
        "rust-toolchain.toml must pin an explicit stable release version: {tc}"
    );
    assert!(
        tc.contains("rustfmt") && tc.contains("clippy"),
        "rust-toolchain.toml must include rustfmt and clippy components: {tc}"
    );
    assert!(
        tc.contains("profile = \"minimal\""),
        "rust-toolchain.toml must set profile = \"minimal\": {tc}"
    );

    let tla_src = fs::read_to_string(root.join("formal/TestScheduler.tla"))
        .expect("read formal/TestScheduler.tla");
    let cfg_src = fs::read_to_string(root.join("formal/TestScheduler.cfg"))
        .expect("read formal/TestScheduler.cfg");

    assert!(
        tla_src.contains("Timeout("),
        "TestScheduler.tla must define Timeout transition"
    );
    assert!(
        tla_src.contains("TimingsSafeOnTimeout"),
        "TestScheduler.tla must define TimingsSafeOnTimeout invariant"
    );
    assert!(
        tla_src.contains("TimeoutTerminates"),
        "TestScheduler.tla must define TimeoutTerminates property"
    );
    assert!(
        cfg_src.contains("INVARIANT TimingsSafeOnTimeout"),
        "TestScheduler.cfg must check TimingsSafeOnTimeout"
    );
    assert!(
        cfg_src.contains("TimeoutTerminates"),
        "TestScheduler.cfg must check TimeoutTerminates"
    );

    let model_tla = root.join("formal/TestTimeoutAndModel.tla");
    let model_cfg = root.join("formal/TestTimeoutAndModel.cfg");
    let combined_tla = if model_tla.is_file() {
        assert!(
            model_cfg.is_file(),
            "formal/TestTimeoutAndModel.cfg must accompany formal/TestTimeoutAndModel.tla"
        );
        fs::read_to_string(&model_tla).expect("read TestTimeoutAndModel.tla")
    } else {
        tla_src.clone()
    };
    assert!(
        combined_tla.contains("ModelOutput") || combined_tla.contains("OutputMatch"),
        "TLA+ spec must encode parallel state-machine output matching invariant"
    );
}

#[test]
fn adr0014_a1_timeout_does_not_skew_ema_duration_history() {
    let dir = unique_temp_dir("a1_ema_timeout");
    let timings_path = dir.join("timings.bin");

    let mut store = TimingsStore::new();
    store.record_outcome("suite/known_slow", 10_000, TestOutcome::Pass, 1_700_000_000);
    store.save(&timings_path).expect("save baseline timings");

    let tree = TestTree::group(
        "suite",
        vec![
            TestTree::single_test("known_slow", TestEffectClass::PureDeterministic, |_| {
                std::thread::sleep(Duration::from_millis(2_000));
                Ok(())
            }),
            TestTree::single_test(
                "brand_new_timeout",
                TestEffectClass::PureDeterministic,
                |_| {
                    std::thread::sleep(Duration::from_millis(2_000));
                    Ok(())
                },
            ),
            TestTree::single_test("quick_pass", TestEffectClass::PureDeterministic, |_| Ok(())),
        ],
    );

    let report = run_test_tree(
        &tree,
        &TestConfig {
            jobs: 3,
            timings_file: timings_path.clone(),
            no_history: false,
            timings_read_only: false,
            timeout_ms: Some(40),
            ..TestConfig::default()
        },
    )
    .expect("run completes");
    assert_eq!(report.results[0].outcome, TestOutcomeKind::Timeout);
    assert_eq!(report.results[1].outcome, TestOutcomeKind::Timeout);
    assert_eq!(report.results[2].outcome, TestOutcomeKind::Pass);

    let reloaded = TimingsStore::load(&timings_path).expect("reload updated timings");
    let rec_slow = reloaded.get("suite/known_slow").expect("known_slow record");
    assert_eq!(rec_slow.last_outcome, TestOutcome::Timeout);
    assert_eq!(
        rec_slow.ema_duration_us, 10_000,
        "Timeout must never skew existing ema_duration_us"
    );
    assert_eq!(rec_slow.sample_count, 1);

    let rec_new = reloaded
        .get("suite/brand_new_timeout")
        .expect("brand_new_timeout record");
    assert_eq!(rec_new.last_outcome, TestOutcome::Timeout);
    assert_eq!(rec_new.sample_count, 0);
    assert_eq!(rec_new.ema_duration_us, 0);
    assert_ne!(
        reloaded.estimate_duration_us("unseen/other"),
        rec_new.last_duration_us
    );
    assert_eq!(
        reloaded.estimate_duration_us("unseen/other"),
        DEFAULT_UNKNOWN_DURATION_US
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0014_a2_cst_doctest_empty_json_and_parallel_state_machine_regression() {
    let dir = unique_temp_dir("a2_regression");

    // 1. Failing doctest run through run_emet_tests (CST path) emits rich file:line + diff.
    let bad_doc = dir.join("bad_cst_doc.emet");
    let bad_src = "\
-- | Line comment ignores \"-- >>> fake\" inside string
notDoc :: String
notDoc = \"-- >>> 1 + 1\"

-- >>> addOne 4
-- 99
addOne :: Int -> Int
addOne n = n + 1
";
    fs::write(&bad_doc, bad_src).expect("write bad_cst_doc.emet");
    let cst = source_to_cst(bad_src);
    let cases = extract_doctests_from_cst(bad_doc.to_str().unwrap(), bad_src, &cst);
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].line, 5);

    let bad_outcome = run_emet_tests(
        &[bad_doc],
        &TestConfig {
            seed: 9,
            jobs: 2,
            no_history: true,
            ..TestConfig::default()
        },
    );
    assert_eq!(bad_outcome.exit_code, 1);
    assert!(
        bad_outcome.stdout.contains("bad_cst_doc.emet:5:"),
        "expected CST line 5 in failure output: {}",
        bad_outcome.stdout
    );

    // 2. Empty suite JSON with arbitrary seed & jobs.
    let empty_dir = dir.join("empty_sub");
    fs::create_dir_all(&empty_dir).expect("create empty_sub");
    let empty_outcome = run_emet_tests(
        &[empty_dir],
        &TestConfig {
            seed: 2026,
            jobs: 6,
            no_history: true,
            format: TestOutputFormat::Json,
            ..TestConfig::default()
        },
    );
    let empty_json = parse_json(&empty_outcome.stdout).expect("parse empty json");
    assert_eq!(empty_json.get("seed").and_then(|v| v.as_u64()), Some(2026));
    assert_eq!(empty_json.get("jobs").and_then(|v| v.as_u64()), Some(6));

    // 3. Parallel state machine passes when output matches model, and catches subtle branch mismatch.
    #[derive(Clone, Debug)]
    enum StackCmd {
        Push(i64),
        Pop,
    }
    let valid_cmds = vec![
        StateCommand::with_model(
            "push",
            |_: &Vec<i64>| true,
            Gen::int(Range::linear(1, 50)).map(|v| StackCmd::Push(*v)),
            |s: &Vec<i64>, cmd: &StackCmd| {
                let mut next = s.clone();
                if let StackCmd::Push(v) = cmd {
                    next.push(*v);
                }
                (next, None)
            },
            |real: &Mutex<Vec<i64>>, cmd: &StackCmd| {
                let mut g = real.lock().unwrap();
                if let StackCmd::Push(v) = cmd {
                    g.push(*v);
                }
                Ok(None)
            },
        ),
        StateCommand::with_model(
            "pop",
            |_: &Vec<i64>| true,
            Gen::constant(StackCmd::Pop),
            |s: &Vec<i64>, _| {
                let mut next = s.clone();
                let popped = next.pop();
                (next, popped)
            },
            |real: &Mutex<Vec<i64>>, _| Ok(real.lock().unwrap().pop()),
        ),
    ];
    assert!(
        check_state_machine_sequential(15, 55, Vec::new(), &valid_cmds, || Mutex::new(Vec::new()))
            .is_ok()
    );
    assert!(
        check_state_machine_parallel(15, 55, Vec::new(), &valid_cmds, || Mutex::new(Vec::new()))
            .is_ok()
    );

    // Subtle bug: Pop always returns Some(-1) instead of actual popped element.
    let buggy_cmds = vec![
        valid_cmds[0].clone(),
        StateCommand::with_model(
            "pop",
            |_: &Vec<i64>| true,
            Gen::constant(StackCmd::Pop),
            |s: &Vec<i64>, _| {
                let mut next = s.clone();
                let popped = next.pop();
                (next, popped)
            },
            |real: &Mutex<Vec<i64>>, _| {
                let _ = real.lock().unwrap().pop();
                Ok(Some(-1))
            },
        ),
    ];
    assert!(
        check_state_machine_parallel(15, 55, Vec::new(), &buggy_cmds, || Mutex::new(Vec::new()))
            .is_err(),
        "parallel state machine must reject buggy Pop returning wrong value"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0014_a3_toolchain_pinning_and_extended_tla_formal_correspondence() {
    let root = repo_root();
    let tc =
        fs::read_to_string(root.join("rust-toolchain.toml")).expect("read rust-toolchain.toml");
    let channel_line = tc
        .lines()
        .find(|l| l.trim_start().starts_with("channel"))
        .expect("channel line in rust-toolchain.toml");
    let pinned_ver = channel_line
        .split('=')
        .nth(1)
        .unwrap()
        .trim()
        .trim_matches('"');

    let rustc_out = Command::new("rustc")
        .arg("--version")
        .output()
        .expect("run rustc --version");
    assert!(rustc_out.status.success());
    let rustc_str = String::from_utf8_lossy(&rustc_out.stdout);
    assert!(
        rustc_str.contains(pinned_ver),
        "local rustc `{rustc_str}` must match pinned `{pinned_ver}`"
    );

    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    assert!(ci_yml.contains("cargo fmt --check"));
    assert!(ci_yml.contains("cargo clippy --all-targets --locked -- -D warnings"));
    for test_command in [
        "cargo test --locked --lib --bins --examples --benches",
        "sh scripts/ci/native-test-targets.sh run ${{ matrix.shard }}",
        "sh scripts/ci/native-test-targets.sh run wasi-core",
        "sh scripts/ci/native-test-targets.sh run wasi-regressions",
        "sh scripts/ci/validate-budgets.sh .budget-tools/bin/budget-check",
    ] {
        let step = format!("run: {test_command}");
        assert!(
            ci_yml.lines().any(|line| {
                let line = line.trim();
                line.strip_prefix("- ").unwrap_or(line) == step
            }),
            "missing CI command `{test_command}`"
        );
    }

    let formal_doc = fs::read_to_string(root.join("docs/research/formal-verification-models.md"))
        .expect("read formal-verification-models.md");
    assert!(formal_doc.contains("TimingsSafeOnTimeout"));
    assert!(formal_doc.contains("TimeoutTerminates"));
    assert!(formal_doc.contains("src/testing/state_machine.rs"));
    assert!(formal_doc.contains("0014-test-runner-timeout-ci-pinning-and-formal-guards.md"));
}
