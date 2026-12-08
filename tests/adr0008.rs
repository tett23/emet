use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use emet::check::check_module;
use emet::diagnostic::{DiagnosticBag, DiagnosticCode};
use emet::explain::DiagnosticRegistry;
use emet::json::parse_json;
use emet::peg_json::{CstElementType, CstNode, PegPos, PegRange};
use emet::syntax::parse_module;
use emet::testing::{
    AfterScope, DeleteOutput, DependencyType, Gen, GoldenOptions, PropOutcome, Range, ResourceSpec,
    StateCommand, TestConfig as RunnerConfig, TestEffectClass, TestOutcomeKind, TestOutputFormat,
    TestTree, Tiers, check_prop, check_state_machine_parallel, check_state_machine_sequential,
    cons0, cons1, cons2, counter_example, derive_test_seed, extract_doctests_from_cst,
    extract_doctests_from_source, fails, format_doctest_failure, holds, run_test_tree, tiers_bool,
    tiers_int, tiers_nat,
};
use emet::timings::{DEFAULT_UNKNOWN_DURATION_US, TestOutcome, TimingsStore};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0008_{label}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn check_source(file: &str, src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module(file, src, &mut bag) {
        check_module(file, src, &module, &mut bag);
    }
    let resolved = bag.resolve();
    let registry = DiagnosticRegistry::builtin();
    for d in &resolved {
        assert!(
            registry.get(d.code()).is_some(),
            "diagnostic code {} must be registered in DiagnosticRegistry::builtin()",
            d.code()
        );
    }
    bag
}

fn has_code(bag: &DiagnosticBag, code: &'static str) -> bool {
    let target = DiagnosticCode::from_static(code);
    bag.resolve().iter().any(|d| d.code() == target)
}

#[test]
fn adr0008_i1_rejects_raw_host_effects_in_standard_tests_and_isolates_sandbox() {
    // 1. Passing raw `<File>` or `<Net>` effect function directly to `it`, `prop`,
    //    or `exhaustive` must be rejected at compile time with E04001.
    let bad_it_file = "\
import std::Test::Spec

badFileAction :: Unit -> <File> Unit
badFileAction () = perform File.write \"oops.txt\" \"bad\"

tests :: TestTree
tests = it \"raw file fails\" badFileAction
";
    let bag_file = check_source("bad_it_file.emet", bad_it_file);
    assert!(
        bag_file.has_errors(false) && has_code(&bag_file, "E04001"),
        "expected E04001 when passing <File> fn to `it`, got: {:?}",
        bag_file.resolve()
    );

    let bad_it_net = "\
import std::Test::Spec

badNetAction :: Unit -> <Net> Unit
badNetAction () = ignoreNet (perform Net.fetch \"https://example.com\")
  where {
    ignoreNet _ = ()
  }

tests :: TestTree
tests = it \"raw net fails\" badNetAction
";
    let bag_net = check_source("bad_it_net.emet", bad_it_net);
    assert!(
        bag_net.has_errors(false) && has_code(&bag_net, "E04001"),
        "expected E04001 when passing <Net> fn to `it`, got: {:?}",
        bag_net.resolve()
    );

    let bad_prop_file = "\
import std::Test::Prop

badProp :: Int -> <File> Unit
badProp _ = perform File.write \"prop.txt\" \"x\"

tests :: TestTree
tests = prop \"raw file in prop\" (int (linear 0 10)) badProp
";
    let bag_prop = check_source("bad_prop_file.emet", bad_prop_file);
    assert!(
        bag_prop.has_errors(false) && has_code(&bag_prop, "E04001"),
        "expected E04001 when passing <File> fn to `prop`, got: {:?}",
        bag_prop.resolve()
    );

    let bad_exhaustive_net = "\
import std::Test::Prop::Exhaustive

badExh :: Bool -> <Net> Unit
badExh _ = ignoreNet (perform Net.resolve \"localhost\")
  where {
    ignoreNet _ = ()
  }

tests :: TestTree
tests = exhaustive \"raw net in exhaustive\" tiersBool badExh
";
    let bag_exh = check_source("bad_exhaustive_net.emet", bad_exhaustive_net);
    assert!(
        bag_exh.has_errors(false) && has_code(&bag_exh, "E04001"),
        "expected E04001 when passing <Net> fn to `exhaustive`, got: {:?}",
        bag_exh.resolve()
    );

    // 2. Host API `itHost` accepts `<File>` cleanly, and `Test.withSandbox` allows
    //    parallel virtual filesystem / virtual clock tests inside standard `it`
    //    without interfering with each other or touching the real filesystem.
    let dir = unique_temp_dir("i1_sandbox");
    let test_file = dir.join("sandbox_parallel.emet");
    let sandbox_src = "\
import std::Test
import std::Test::Spec
import std::Test::Assert

virtualFileA :: Unit -> <Fail, Trace, File, Clock> Unit
virtualFileA () = checkStep (perform File.write \"shared.txt\" \"alpha\")
  where {
    checkStep _ = assertEqual \"sandbox A reads alpha\" \"alpha\" (perform File.read \"shared.txt\")
  }

virtualFileB :: Unit -> <Fail, Trace, File, Clock> Unit
virtualFileB () = checkStep (perform File.write \"shared.txt\" \"beta\")
  where {
    checkStep _ = assertEqual \"sandbox B reads beta\" \"beta\" (perform File.read \"shared.txt\")
  }

hostSmoke :: Unit -> <Fail, File> Unit
hostSmoke () = assertBool \"host checked\" True

tests :: TestTree
tests = describe \"sandbox\" [
  it \"parallel A\" (withSandbox virtualFileA),
  it \"parallel B\" (withSandbox virtualFileB),
  itHost \"host api allowed\" hostSmoke
]
";
    fs::write(&test_file, sandbox_src).expect("write sandbox_parallel.emet");
    let bag_ok = check_source("sandbox_parallel.emet", sandbox_src);
    assert!(
        !bag_ok.has_errors(false),
        "sandboxed and itHost tests must typecheck cleanly, got: {:?}",
        bag_ok.resolve()
    );

    let bin = env!("CARGO_BIN_EXE_emet");
    let out = Command::new(bin)
        .args([
            "test",
            test_file.to_str().unwrap(),
            "-j",
            "4",
            "--no-history",
        ])
        .current_dir(&dir)
        .output()
        .expect("run emet test");
    assert_eq!(
        out.status.code(),
        Some(0),
        "sandbox parallel tests must pass:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !dir.join("shared.txt").exists(),
        "deterministic sandbox must not write shared.txt to real host directory"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0008_i2_deterministic_order_and_prng_seed_across_threads_and_timings() {
    let dir = unique_temp_dir("i2_determinism");
    let timings_path = dir.join("test-timings.bin");

    type SeqLog = Arc<Mutex<Vec<(String, Vec<i64>)>>>;
    let recorded_j1: SeqLog = Arc::new(Mutex::new(Vec::new()));
    let recorded_j8: SeqLog = Arc::new(Mutex::new(Vec::new()));
    let recorded_hist: SeqLog = Arc::new(Mutex::new(Vec::new()));

    let make_suite = |sink: SeqLog| {
        let mk_leaf = |label: &'static str, delay_ms: u64| {
            let sink = Arc::clone(&sink);
            TestTree::single_test(label, TestEffectClass::PureDeterministic, move |ctx| {
                // Deliberately invert sleep durations across nodes so completion order differs from tree order.
                if delay_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                }
                let mut seq = Vec::new();
                for _ in 0..8 {
                    seq.push(ctx.rng.next_int(-1000, 1000));
                }
                sink.lock().unwrap().push((ctx.test_id.clone(), seq));
                Ok(())
            })
        };

        TestTree::group(
            "suite",
            vec![
                mk_leaf("fast_first", 2),
                TestTree::group(
                    "nested",
                    vec![mk_leaf("slow_second", 18), mk_leaf("mid_third", 8)],
                ),
                mk_leaf("fourth", 1),
            ],
        )
    };

    let cfg_j1 = RunnerConfig {
        jobs: 1,
        seed: 42,
        no_history: true,
        format: TestOutputFormat::Json,
        ..RunnerConfig::default()
    };
    let rep_j1 =
        run_test_tree(&make_suite(Arc::clone(&recorded_j1)), &cfg_j1).expect("j=1 run succeeds");

    let cfg_j8 = RunnerConfig {
        jobs: 8,
        seed: 42,
        no_history: true,
        format: TestOutputFormat::Json,
        ..RunnerConfig::default()
    };
    let rep_j8 =
        run_test_tree(&make_suite(Arc::clone(&recorded_j8)), &cfg_j8).expect("j=8 run succeeds");

    // Populate timings with skewed durations to alter LPT scheduling order.
    let mut store = TimingsStore::new();
    store.record_outcome("suite/fast_first", 50, TestOutcome::Pass, 1_700_000_000);
    store.record_outcome(
        "suite/nested/slow_second",
        90_000,
        TestOutcome::Pass,
        1_700_000_000,
    );
    store.record_outcome(
        "suite/nested/mid_third",
        20_000,
        TestOutcome::Pass,
        1_700_000_000,
    );
    store.record_outcome("suite/fourth", 500_000, TestOutcome::Pass, 1_700_000_000);
    store.save(&timings_path).expect("save skewed timings");

    let cfg_hist = RunnerConfig {
        jobs: 8,
        seed: 42,
        no_history: false,
        timings_read_only: true,
        timings_file: timings_path.clone(),
        format: TestOutputFormat::Json,
        ..RunnerConfig::default()
    };
    let rep_hist = run_test_tree(&make_suite(Arc::clone(&recorded_hist)), &cfg_hist)
        .expect("j=8 with timings succeeds");

    // Tree-order test_ids and rendered reports must be identical regardless of -j and timings.
    let ids_j1: Vec<&str> = rep_j1.results.iter().map(|r| r.test_id.as_str()).collect();
    let ids_j8: Vec<&str> = rep_j8.results.iter().map(|r| r.test_id.as_str()).collect();
    let ids_hist: Vec<&str> = rep_hist
        .results
        .iter()
        .map(|r| r.test_id.as_str())
        .collect();
    assert_eq!(
        ids_j1,
        vec![
            "suite/fast_first",
            "suite/nested/slow_second",
            "suite/nested/mid_third",
            "suite/fourth"
        ]
    );
    assert_eq!(ids_j1, ids_j8);
    assert_eq!(ids_j1, ids_hist);

    // Every test's PRNG sequence must be identical across -j 1, -j 8, and skewed timings.
    let sort_seq = |arc: &SeqLog| {
        let mut v = arc.lock().unwrap().clone();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    };
    assert_eq!(sort_seq(&recorded_j1), sort_seq(&recorded_j8));
    assert_eq!(sort_seq(&recorded_j1), sort_seq(&recorded_hist));

    // Also verify derive_test_seed differs per test_id and matches across calls.
    assert_ne!(
        derive_test_seed(42, "suite/fast_first"),
        derive_test_seed(42, "suite/fourth")
    );
    assert_eq!(
        derive_test_seed(42, "suite/fast_first"),
        derive_test_seed(42, "suite/fast_first")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0008_i3_initial_run_without_timings_and_timings_subcommand_consistency() {
    let dir = unique_temp_dir("i3_timings");
    let test_file = dir.join("sample_suite.emet");
    let src = "\
import std::Test::Spec
import std::Test::Assert

testOne :: Unit -> <Fail> Unit
testOne () = assertEqual \"one\" 2 (1 + 1)

testTwo :: Unit -> <Fail> Unit
testTwo () = assertBool \"two\" True

tests :: TestTree
tests = describe \"i3\" [
  it \"one\" testOne,
  it \"two\" testTwo
]
";
    fs::write(&test_file, src).expect("write sample_suite.emet");

    let default_timings = dir.join("target/emet/test-timings.bin");
    assert!(!default_timings.exists());

    // 1. Initial `emet test` when `target/emet/test-timings.bin` does not exist -> succeeds & creates it.
    let bin = env!("CARGO_BIN_EXE_emet");
    let run1 = Command::new(bin)
        .args(["test", test_file.to_str().unwrap()])
        .current_dir(&dir)
        .output()
        .expect("run initial emet test");
    assert_eq!(
        run1.status.code(),
        Some(0),
        "initial run must succeed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run1.stdout),
        String::from_utf8_lossy(&run1.stderr)
    );
    assert!(
        default_timings.is_file(),
        "initial `emet test` must create target/emet/test-timings.bin"
    );

    // 2. Empty `test-timings.bin` -> `emet test` must still succeed without failing.
    let empty_timings = dir.join("empty-timings.bin");
    fs::write(&empty_timings, b"").expect("write empty timings");
    let run_empty = Command::new(bin)
        .args([
            "test",
            test_file.to_str().unwrap(),
            "--timings-file",
            empty_timings.to_str().unwrap(),
        ])
        .current_dir(&dir)
        .output()
        .expect("run with empty timings");
    assert_eq!(run_empty.status.code(), Some(0));

    // 3. `emet test timings` (human) and `emet test timings --format json` must exactly match
    //    the records inside `target/emet/test-timings.bin`.
    let store = TimingsStore::load(&default_timings).expect("load binary timings");
    let expected_records = store.records();
    assert_eq!(expected_records.len(), 2);

    let timings_human = Command::new(bin)
        .args(["test", "timings"])
        .current_dir(&dir)
        .output()
        .expect("run emet test timings");
    assert_eq!(timings_human.status.code(), Some(0));
    let human_stdout = String::from_utf8_lossy(&timings_human.stdout);
    for rec in &expected_records {
        assert!(
            human_stdout.contains(&rec.test_id),
            "human timings output must include test_id `{}`:\n{human_stdout}",
            rec.test_id
        );
        assert!(human_stdout.contains("pass"));
    }

    let timings_json = Command::new(bin)
        .args(["test", "timings", "--format", "json"])
        .current_dir(&dir)
        .output()
        .expect("run emet test timings --format json");
    assert_eq!(timings_json.status.code(), Some(0));
    let json_stdout = String::from_utf8_lossy(&timings_json.stdout);
    let parsed = parse_json(&json_stdout).expect("timings json output must be valid JSON");
    let arr = parsed.as_array().expect("timings JSON must be an array");
    assert_eq!(arr.len(), expected_records.len());

    for (item, rec) in arr.iter().zip(expected_records.iter()) {
        assert_eq!(
            item.get("test_id").and_then(|v| v.as_str()),
            Some(rec.test_id.as_str())
        );
        assert_eq!(
            item.get("last_duration_us").and_then(|v| v.as_u64()),
            Some(rec.last_duration_us)
        );
        assert_eq!(
            item.get("ema_duration_us").and_then(|v| v.as_u64()),
            Some(rec.ema_duration_us)
        );
        assert_eq!(
            item.get("sample_count").and_then(|v| v.as_u64()),
            Some(u64::from(rec.sample_count))
        );
        assert_eq!(
            item.get("last_outcome").and_then(|v| v.as_str()),
            Some(rec.last_outcome.as_str())
        );
        assert_eq!(
            item.get("updated_at_epoch_s").and_then(|v| v.as_u64()),
            Some(rec.updated_at_epoch_s)
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0008_i4_reports_all_failures_without_stopping_on_first() {
    let executed = Arc::new(AtomicUsize::new(0));
    let exec_1 = Arc::clone(&executed);
    let exec_2 = Arc::clone(&executed);
    let exec_3 = Arc::clone(&executed);

    let suite = TestTree::group(
        "three",
        vec![
            TestTree::single_test(
                "first_fails",
                TestEffectClass::PureDeterministic,
                move |_| {
                    exec_1.fetch_add(1, Ordering::SeqCst);
                    Err("first failure".to_owned())
                },
            ),
            TestTree::single_test(
                "second_passes",
                TestEffectClass::PureDeterministic,
                move |_| {
                    exec_2.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            ),
            TestTree::single_test(
                "third_fails",
                TestEffectClass::PureDeterministic,
                move |_| {
                    exec_3.fetch_add(1, Ordering::SeqCst);
                    Err("third failure".to_owned())
                },
            ),
        ],
    );

    let cfg = RunnerConfig {
        jobs: 2,
        no_history: true,
        ..RunnerConfig::default()
    };
    let report = run_test_tree(&suite, &cfg).expect("runner finishes");
    assert_eq!(
        executed.load(Ordering::SeqCst),
        3,
        "all 3 tests must execute"
    );
    assert_eq!(report.results.len(), 3);
    assert_eq!(report.passed_count(), 1);
    assert_eq!(report.failed_count(), 2);
    assert_eq!(report.exit_code(), 1);

    assert_eq!(report.results[0].test_id, "three/first_fails");
    assert_eq!(report.results[0].outcome, TestOutcomeKind::Fail);
    assert_eq!(report.results[1].test_id, "three/second_passes");
    assert_eq!(report.results[1].outcome, TestOutcomeKind::Pass);
    assert_eq!(report.results[2].test_id, "three/third_fails");
    assert_eq!(report.results[2].outcome, TestOutcomeKind::Fail);

    // Also verify via CLI on an Emet file with 3 tests where 1st and 3rd fail -> exit code 1, all 3 reported.
    let dir = unique_temp_dir("i4_cli");
    let test_file = dir.join("multi_fail.emet");
    let src = "\
import std::Test::Spec
import std::Test::Assert

failOne :: Unit -> <Fail> Unit
failOne () = assertEqual \"first\" 1 2

passTwo :: Unit -> <Fail> Unit
passTwo () = assertEqual \"second\" 4 4

failThree :: Unit -> <Fail> Unit
failThree () = assertBool \"third\" False

tests :: TestTree
tests = describe \"multi\" [
  it \"first\" failOne,
  it \"second\" passTwo,
  it \"third\" failThree
]
";
    fs::write(&test_file, src).expect("write multi_fail.emet");
    let bin = env!("CARGO_BIN_EXE_emet");
    let out = Command::new(bin)
        .args(["test", test_file.to_str().unwrap(), "--no-history"])
        .current_dir(&dir)
        .output()
        .expect("run emet test multi_fail");
    assert_eq!(out.status.code(), Some(1));
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let pos1 = combined.find("multi/first").expect("first reported");
    let pos2 = combined.find("multi/second").expect("second reported");
    let pos3 = combined.find("multi/third").expect("third reported");
    assert!(
        pos1 < pos2 && pos2 < pos3,
        "must report in tree order:\n{combined}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0008_a1_unified_test_tree_runs_all_paradigms_in_parallel() {
    let dir = unique_temp_dir("a1_unified");

    // 1. Test.Prop: integrated rose-tree shrinking + Range (`origin`, `linear`, `linearFrom`, `constant`, `constantFrom`, `bounds`)
    let r_lin = Range::linear(-10, 20);
    assert_eq!(r_lin.origin(), -10);
    assert_eq!(r_lin.bounds(100), (-10, 20));
    let r_lin_from = Range::linear_from(0, -50, 50);
    assert_eq!(r_lin_from.origin(), 0);
    assert_eq!(r_lin_from.bounds(100), (-50, 50));
    let r_const = Range::constant(7);
    assert_eq!(r_const.origin(), 7);
    assert_eq!(r_const.bounds(100), (7, 7));
    let r_const_from = Range::constant_from(5, 1, 9);
    assert_eq!(r_const_from.origin(), 5);
    assert_eq!(r_const_from.bounds(100), (1, 9));

    // Integrated shrinking preserves filter invariant (even integers >= 10) while shrinking toward minimal counterexample!
    let even_ge_10 = Gen::int(Range::linear(0, 100)).filter(|x| *x >= 10 && x % 2 == 0);
    let outcome = check_prop(100, 12345, &even_ge_10, |x| {
        if *x < 20 {
            Ok(())
        } else {
            Err(format!("too big: {x}"))
        }
    });
    match outcome {
        PropOutcome::Falsified {
            shrunk_value,
            shrink_steps,
            ..
        } => {
            assert_eq!(shrunk_value, 20, "must shrink to minimal valid even >= 20");
            assert!(shrink_steps > 0);
        }
        other => panic!("expected falsified with minimal shrunk value 20, got {other:?}"),
    }

    // 2. Test.Prop.Exhaustive: LeanCheck-style `tiers` enumerator
    let pairs: Tiers<(bool, i64)> = cons2(|b, n| (*b, *n), tiers_bool(), tiers_nat());
    assert!(holds(5, &pairs, |(b, n)| *n >= 0 && (*b || !*b)));
    assert!(fails(5, &tiers_int(), |n| *n < 2));
    assert_eq!(counter_example(5, &tiers_int(), |n| *n < 2), Some(2));
    let empty_tier: Tiers<i64> = cons0(42);
    assert!(holds(1, &empty_tier, |n| *n == 42));
    let inc_tier: Tiers<i64> = cons1(|n| n + 1, tiers_nat());
    assert_eq!(counter_example(3, &inc_tier, |n| *n <= 1), Some(2));

    // 3. Test.Prop.StateMachine: sequential & parallel verification
    #[derive(Clone, Debug)]
    enum CounterCmd {
        Inc(i64),
        Dec(i64),
    }
    let cmds = vec![
        StateCommand::new(
            "inc",
            |s: &i64| *s < 100,
            Gen::int(Range::linear(1, 5)).map(|k| CounterCmd::Inc(*k)),
            |s: &i64, cmd: &CounterCmd| match cmd {
                CounterCmd::Inc(k) => *s + *k,
                CounterCmd::Dec(k) => *s - *k,
            },
            |real: &Mutex<i64>, cmd: &CounterCmd| match cmd {
                CounterCmd::Inc(k) => {
                    let mut g = real.lock().unwrap();
                    *g += *k;
                    Ok(*g)
                }
                CounterCmd::Dec(k) => {
                    let mut g = real.lock().unwrap();
                    *g -= *k;
                    Ok(*g)
                }
            },
        ),
        StateCommand::new(
            "dec",
            |s: &i64| *s > 0,
            Gen::int(Range::linear(1, 3)).map(|k| CounterCmd::Dec(*k)),
            |s: &i64, cmd: &CounterCmd| match cmd {
                CounterCmd::Inc(k) => *s + *k,
                CounterCmd::Dec(k) => *s - *k,
            },
            |real: &Mutex<i64>, cmd: &CounterCmd| match cmd {
                CounterCmd::Inc(k) => {
                    let mut g = real.lock().unwrap();
                    *g += *k;
                    Ok(*g)
                }
                CounterCmd::Dec(k) => {
                    let mut g = real.lock().unwrap();
                    *g -= *k;
                    Ok(*g)
                }
            },
        ),
    ];
    assert!(check_state_machine_sequential(20, 99, 0i64, &cmds, || Mutex::new(0i64)).is_ok());
    assert!(check_state_machine_parallel(10, 77, 0i64, &cmds, || Mutex::new(0i64)).is_ok());

    // 4. Test.Golden: binary-safe comparison (LF vs CRLF preserved!), `--accept`, `--no-create`,
    //    `--size-cutoff`, and `--delete-output` (`never`, `onpass`, `always`).
    let golden_file = dir.join("sample.golden");
    let output_file = dir.join("sample.actual");
    // Missing golden with --no-create -> fail
    let res_no_create = emet::testing::check_golden_bytes(
        "golden_no_create",
        &golden_file,
        Some(&output_file),
        b"hello\r\n",
        &GoldenOptions {
            accept: false,
            no_create: true,
            size_cutoff: 1024,
            delete_output: DeleteOutput::Never,
        },
    );
    assert!(res_no_create.is_err());

    // `--accept` writes golden file
    let res_accept = emet::testing::check_golden_bytes(
        "golden_accept",
        &golden_file,
        Some(&output_file),
        b"hello\r\n",
        &GoldenOptions {
            accept: true,
            no_create: false,
            size_cutoff: 1024,
            delete_output: DeleteOutput::OnPass,
        },
    );
    assert!(res_accept.is_ok());
    assert_eq!(fs::read(&golden_file).unwrap(), b"hello\r\n");
    assert!(
        !output_file.exists(),
        "DeleteOutput::OnPass must remove output on pass"
    );

    // Binary CRLF vs LF mismatch must fail!
    let res_crlf_mismatch = emet::testing::check_golden_bytes(
        "golden_crlf",
        &golden_file,
        Some(&output_file),
        b"hello\n",
        &GoldenOptions {
            accept: false,
            no_create: true,
            size_cutoff: 8,
            delete_output: DeleteOutput::Always,
        },
    );
    assert!(res_crlf_mismatch.is_err());
    assert!(
        !output_file.exists(),
        "DeleteOutput::Always must remove output even on fail"
    );

    // 5. Full `.emet` file containing Test.Assert, Test.Spec (describe/it/before/around/shouldBe),
    //    Test.Prop, Test.Prop.Exhaustive, Test.Golden, and Test.Doc (`-- >>>` + `:{`/`:}`)
    //    executed via `emet test` as a single TestTree!
    let e2e_golden = dir.join("greet.golden");
    let e2e_actual = dir.join("greet.actual");
    fs::write(&e2e_golden, "hello emet\n").expect("write greet.golden");

    let hooks_log = Arc::new(Mutex::new(Vec::<String>::new()));
    let h_acq = Arc::clone(&hooks_log);
    let h_rel = Arc::clone(&hooks_log);
    let hook_tree = TestTree::with_resource(
        ResourceSpec::new(
            move || {
                h_acq.lock().unwrap().push("acquire".to_owned());
                42i64
            },
            move |v| {
                h_rel.lock().unwrap().push(format!("release:{v}"));
            },
        ),
        |res: &i64| {
            let v1 = *res;
            let v2 = *res;
            TestTree::group(
                "res_group",
                vec![
                    TestTree::single_test(
                        "uses_res",
                        TestEffectClass::PureDeterministic,
                        move |_| {
                            assert_eq!(v1, 42);
                            Ok(())
                        },
                    ),
                    TestTree::single_test(
                        "also_uses_res",
                        TestEffectClass::PureDeterministic,
                        move |_| {
                            assert_eq!(v2, 42);
                            Ok(())
                        },
                    ),
                ],
            )
        },
    );
    let hook_report = run_test_tree(
        &hook_tree,
        &RunnerConfig {
            jobs: 2,
            no_history: true,
            ..RunnerConfig::default()
        },
    )
    .expect("resource group runs");
    assert_eq!(hook_report.exit_code(), 0);
    assert_eq!(
        *hooks_log.lock().unwrap(),
        vec!["acquire".to_owned(), "release:42".to_owned()]
    );

    let emet_file = dir.join("all_paradigms.emet");
    let valid_emet_src = format!(
        "\
import std::Test
import std::Test::Assert
import std::Test::Spec
import std::Test::Prop
import std::Test::Prop::Exhaustive
import std::Test::Golden

-- | Adds two integers.
-- >>> addTwo 2 3
-- 5
-- >>> :{{
-- addTwo 10
--   20
-- :}}
-- 30
addTwo :: Int -> Int -> Int
addTwo x y = x + y

checkAssert :: Unit -> <Fail> Unit
checkAssert () = assertEqual \"addTwo\" (addTwo 2 3) 5

checkWithBase :: Int -> Unit -> <Fail, Rand, Trace> Unit
checkWithBase base () = shouldBe (addTwo base 1) (base + 1)

makeSetup :: Unit -> <Fail, Rand, Trace> Int
makeSetup () = 10

beforeTree :: Int -> TestTree
beforeTree base = it \"before_hook\" (checkWithBase base)

wrapAround :: (Int -> <Fail, Rand, Trace> Unit) -> <Fail, Rand, Trace> Unit
wrapAround body = body 20

aroundBody :: Int -> <Fail, Rand, Trace> Unit
aroundBody base = shouldBe (addTwo base 1) (base + 1)

checkPropAdd :: Int -> <Fail, Rand, Trace> Unit
checkPropAdd n = shouldBe (addTwo n 0) n

checkExhBool :: Bool -> <Fail, Rand, Trace> Unit
checkExhBool b = assertBool \"double neg\" (not (not b) == b)

checkGoldenFile :: Unit -> <Fail, Rand, Trace, File, Dir, Path> Unit
checkGoldenFile () = perform File.write {:?} \"hello emet\\n\"

tests :: TestTree
tests = describe \"all\" [
  it \"assert\" checkAssert,
  before makeSetup beforeTree,
  around wrapAround aroundBody,
  prop \"prop_id\" (int (linear (-10) 10)) checkPropAdd,
  exhaustive \"exh_bool\" tiersBool checkExhBool,
  goldenVsFile \"golden_greet\" {:?} {:?} checkGoldenFile
]
",
        e2e_actual.to_str().unwrap(),
        e2e_golden.to_str().unwrap(),
        e2e_actual.to_str().unwrap()
    );
    fs::write(&emet_file, valid_emet_src).expect("write all_paradigms.emet");

    let bin = env!("CARGO_BIN_EXE_emet");
    let out = Command::new(bin)
        .args([
            "test",
            emet_file.to_str().unwrap(),
            "-j",
            "4",
            "--seed",
            "7",
            "--no-history",
        ])
        .current_dir(&dir)
        .output()
        .expect("run emet test all_paradigms");
    assert_eq!(
        out.status.code(),
        Some(0),
        "unified TestTree execution must succeed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("all/assert"), "{stdout}");
    assert!(stdout.contains("all/prop_id"), "{stdout}");
    assert!(stdout.contains("all/exh_bool"), "{stdout}");
    assert!(stdout.contains("all/golden_greet"), "{stdout}");
    assert!(stdout.contains("doctest"), "{stdout}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0008_a2_doctest_failure_prints_location_excerpt_and_structured_diff() {
    let dir = unique_temp_dir("a2_doctest");
    let doc_file = dir.join("doc_fail.emet");
    let src = "\
-- | Computes square of an integer.
-- >>> square 4
-- 15
square :: Int -> Int
square n = n * n

-- | Multi-line doctest block.
-- >>> :{
-- square 3 +
--   1
-- :}
-- 10
bumpSquare :: Int -> Int
bumpSquare n = square n + 1
";
    fs::write(&doc_file, src).expect("write doc_fail.emet");

    // 1. Direct extraction + peg-hs CST extraction must both extract the 2 doctest blocks accurately.
    let extracted = extract_doctests_from_source(doc_file.to_str().unwrap(), src);
    assert_eq!(extracted.len(), 2);
    assert_eq!(extracted[0].line, 2);
    assert_eq!(extracted[0].input_expr, "square 4");
    assert_eq!(extracted[0].expected_lines, vec!["15".to_owned()]);
    assert!(!extracted[0].is_multiline);
    assert_eq!(extracted[1].line, 8);
    assert!(extracted[1].is_multiline);
    assert!(extracted[1].input_expr.contains("square 3 +"));
    assert_eq!(extracted[1].expected_lines, vec!["10".to_owned()]);

    // Also test extraction from a peg_json::CstNode tree containing comment tokens.
    let cst = CstNode {
        node_type: CstElementType::Rule,
        kind: "Module".to_owned(),
        label: None,
        range: PegRange {
            start: PegPos {
                offset: 0,
                line: 1,
                column: 1,
            },
            end: PegPos {
                offset: src.len(),
                line: 14,
                column: 28,
            },
        },
        children: vec![
            CstNode {
                node_type: CstElementType::Token,
                kind: "Comment".to_owned(),
                label: None,
                range: PegRange {
                    start: PegPos {
                        offset: 37,
                        line: 2,
                        column: 1,
                    },
                    end: PegPos {
                        offset: 52,
                        line: 2,
                        column: 16,
                    },
                },
                children: Vec::new(),
                text: Some("-- >>> square 4".to_owned()),
            },
            CstNode {
                node_type: CstElementType::Token,
                kind: "Comment".to_owned(),
                label: None,
                range: PegRange {
                    start: PegPos {
                        offset: 53,
                        line: 3,
                        column: 1,
                    },
                    end: PegPos {
                        offset: 58,
                        line: 3,
                        column: 6,
                    },
                },
                children: Vec::new(),
                text: Some("-- 15".to_owned()),
            },
        ],
        text: None,
    };
    let cst_cases = extract_doctests_from_cst(doc_file.to_str().unwrap(), src, &cst);
    assert_eq!(cst_cases.len(), 1);
    assert_eq!(cst_cases[0].line, 2);
    assert_eq!(cst_cases[0].input_expr, "square 4");

    // Verify failure message contains file path, comment line number, source excerpt,
    // input expression, expected output, actual output, and structured diff.
    let rendered = format_doctest_failure(&extracted[0], src, "16", false);
    assert!(rendered.contains("doc_fail.emet"), "{rendered}");
    assert!(rendered.contains(":2:"), "{rendered}");
    assert!(rendered.contains("square :: Int -> Int"), "{rendered}");
    assert!(rendered.contains("square 4"), "{rendered}");
    assert!(rendered.contains("15"), "{rendered}");
    assert!(rendered.contains("16"), "{rendered}");
    assert!(
        rendered.contains("- 15") || rendered.contains("-15"),
        "{rendered}"
    );
    assert!(
        rendered.contains("+ 16") || rendered.contains("+16"),
        "{rendered}"
    );

    // 2. Run via `emet test` CLI and verify rich diagnostic output and exit code 1.
    let bin = env!("CARGO_BIN_EXE_emet");
    let out = Command::new(bin)
        .args(["test", doc_file.to_str().unwrap(), "--no-history"])
        .current_dir(&dir)
        .output()
        .expect("run emet test on failing doctest");
    assert_eq!(out.status.code(), Some(1));
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(combined.contains("doc_fail.emet:2:"), "{combined}");
    assert!(combined.contains("square :: Int -> Int"), "{combined}");
    assert!(combined.contains("square 4"), "{combined}");
    assert!(combined.contains("15"), "{combined}");
    assert!(combined.contains("16"), "{combined}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0008_a3_lpt_scheduling_ema_rules_dag_dependencies_and_cli_options() {
    let dir = unique_temp_dir("a3_lpt");
    let timings_path = dir.join("custom-timings.bin");

    // 1. EMA update rule (`alpha = 0.3`), 4x spike clamp, non-updating EMA on Fail/Timeout,
    //    and unknown test estimate (module median or default).
    let mut store = TimingsStore::new();
    store.record_outcome("modA/heavy", 10_000, TestOutcome::Pass, 1_700_000_000);
    let rec = store.get("modA/heavy").unwrap();
    assert_eq!(rec.ema_duration_us, 10_000);
    assert_eq!(rec.sample_count, 1);

    // Spike of 100_000 (> 4 * 10_000) is clamped to 40_000 -> EMA = 0.3 * 40_000 + 0.7 * 10_000 = 19_000
    store.record_outcome("modA/heavy", 100_000, TestOutcome::Pass, 1_700_000_010);
    let rec2 = store.get("modA/heavy").unwrap();
    assert_eq!(rec2.last_duration_us, 100_000);
    assert_eq!(rec2.ema_duration_us, 19_000);
    assert_eq!(rec2.sample_count, 2);

    // Fail / Timeout must NOT alter ema_duration_us or sample_count.
    store.record_outcome("modA/heavy", 5, TestOutcome::Fail, 1_700_000_020);
    let rec3 = store.get("modA/heavy").unwrap();
    assert_eq!(rec3.last_duration_us, 5);
    assert_eq!(rec3.ema_duration_us, 19_000);
    assert_eq!(rec3.sample_count, 2);
    assert_eq!(rec3.last_outcome, TestOutcome::Fail);

    store.record_outcome("modA/heavy", 5_000_000, TestOutcome::Timeout, 1_700_000_030);
    let rec4 = store.get("modA/heavy").unwrap();
    assert_eq!(rec4.ema_duration_us, 19_000);
    assert_eq!(rec4.sample_count, 2);
    assert_eq!(rec4.last_outcome, TestOutcome::Timeout);

    // Unknown test in `modA` gets module median; unknown test in `modUnseen` gets conservative default.
    store.record_outcome("modA/light", 3_000, TestOutcome::Pass, 1_700_000_040);
    assert_eq!(store.estimate_duration_us("modA/brand_new"), 11_000); // median of [3_000, 19_000] = 11_000
    assert_eq!(
        store.estimate_duration_us("modUnseen/brand_new"),
        DEFAULT_UNKNOWN_DURATION_US
    );

    // 2. Verify LPT dispatch order (`-j 1` dispatches longest EMA first, tie-broken lexicographically).
    let mut lpt_store = TimingsStore::new();
    lpt_store.record_outcome("grp/a_short", 1_000, TestOutcome::Pass, 1_700_000_000);
    lpt_store.record_outcome("grp/b_tie", 50_000, TestOutcome::Pass, 1_700_000_000);
    lpt_store.record_outcome("grp/a_tie", 50_000, TestOutcome::Pass, 1_700_000_000);
    lpt_store.record_outcome("grp/c_longest", 200_000, TestOutcome::Pass, 1_700_000_000);
    lpt_store.save(&timings_path).expect("save lpt store");

    let exec_order = Arc::new(Mutex::new(Vec::<String>::new()));
    let mk = |name: &'static str| {
        let log = Arc::clone(&exec_order);
        TestTree::single_test(name, TestEffectClass::PureDeterministic, move |ctx| {
            log.lock().unwrap().push(ctx.test_id.clone());
            Ok(())
        })
    };
    let lpt_tree = TestTree::group(
        "grp",
        vec![mk("a_short"), mk("b_tie"), mk("a_tie"), mk("c_longest")],
    );
    let rep_lpt = run_test_tree(
        &lpt_tree,
        &RunnerConfig {
            jobs: 1,
            timings_file: timings_path.clone(),
            timings_read_only: true,
            ..RunnerConfig::default()
        },
    )
    .expect("run lpt");
    assert_eq!(rep_lpt.exit_code(), 0);
    assert_eq!(
        *exec_order.lock().unwrap(),
        vec![
            "grp/c_longest".to_owned(),
            "grp/a_tie".to_owned(),
            "grp/b_tie".to_owned(),
            "grp/a_short".to_owned(),
        ],
        "LPT must run longest first, tie-broken lexicographically by test_id"
    );

    // Verify `--timings-read-only` did not overwrite timings_path.
    let reloaded = TimingsStore::load(&timings_path).expect("reload");
    assert_eq!(reloaded.get("grp/c_longest").unwrap().sample_count, 1);

    // 3. Verify `After` dependency ordering (`AllSucceed` skips on failure; `AllFinish` runs anyway)
    //    and DAG cycle detection (`E08002`) before running tests.
    let dep_log = Arc::new(Mutex::new(Vec::<String>::new()));
    let dl1 = Arc::clone(&dep_log);
    let dl2 = Arc::clone(&dep_log);
    let dl3 = Arc::clone(&dep_log);
    let dep_tree = TestTree::group(
        "dag",
        vec![
            TestTree::single_test("prep", TestEffectClass::PureDeterministic, move |_| {
                dl1.lock().unwrap().push("prep".to_owned());
                Err("prep failed".to_owned())
            }),
            TestTree::after(
                DependencyType::AllSucceed,
                AfterScope::Pattern("dag/prep".to_owned()),
                TestTree::single_test("needs_ok", TestEffectClass::PureDeterministic, move |_| {
                    dl2.lock().unwrap().push("needs_ok".to_owned());
                    Ok(())
                }),
            ),
            TestTree::after(
                DependencyType::AllFinish,
                AfterScope::Pattern("dag/prep".to_owned()),
                TestTree::single_test("cleanup", TestEffectClass::PureDeterministic, move |_| {
                    dl3.lock().unwrap().push("cleanup".to_owned());
                    Ok(())
                }),
            ),
        ],
    );
    let dep_rep = run_test_tree(
        &dep_tree,
        &RunnerConfig {
            jobs: 4,
            no_history: true,
            ..RunnerConfig::default()
        },
    )
    .expect("dep tree runs");
    assert_eq!(dep_rep.results[0].outcome, TestOutcomeKind::Fail);
    assert_eq!(dep_rep.results[1].outcome, TestOutcomeKind::Skipped);
    assert_eq!(dep_rep.results[2].outcome, TestOutcomeKind::Pass);
    assert_eq!(
        *dep_log.lock().unwrap(),
        vec!["prep".to_owned(), "cleanup".to_owned()]
    );

    // Cyclic `After` dependency must fail with E08002 before executing any test.
    let cyclic_ran = Arc::new(AtomicUsize::new(0));
    let cr1 = Arc::clone(&cyclic_ran);
    let cr2 = Arc::clone(&cyclic_ran);
    let cyclic_tree = TestTree::group(
        "cyc",
        vec![
            TestTree::after(
                DependencyType::AllFinish,
                AfterScope::Pattern("cyc/b".to_owned()),
                TestTree::single_test("a", TestEffectClass::PureDeterministic, move |_| {
                    cr1.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            ),
            TestTree::after(
                DependencyType::AllFinish,
                AfterScope::Pattern("cyc/a".to_owned()),
                TestTree::single_test("b", TestEffectClass::PureDeterministic, move |_| {
                    cr2.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            ),
        ],
    );
    let cyc_err = run_test_tree(
        &cyclic_tree,
        &RunnerConfig {
            jobs: 2,
            no_history: true,
            ..RunnerConfig::default()
        },
    )
    .expect_err("cyclic After dependency must error");
    assert!(has_code(&cyc_err, "E08002"));
    assert_eq!(cyclic_ran.load(Ordering::SeqCst), 0);

    // 4. Verify CLI `--list`, `-p <PATTERN>`, `--no-history`, and invalid flag exit code 2.
    let cli_file = dir.join("cli_filter.emet");
    fs::write(
        &cli_file,
        "\
import std::Test::Spec
import std::Test::Assert

tA :: Unit -> <Fail> Unit
tA () = assertBool \"a\" True

tB :: Unit -> <Fail> Unit
tB () = assertBool \"b\" True

tests :: TestTree
tests = describe \"filt\" [
  it \"alpha\" tA,
  it \"beta\" tB
]
",
    )
    .expect("write cli_filter.emet");

    let bin = env!("CARGO_BIN_EXE_emet");
    let no_hist_file = dir.join("should-not-exist.bin");
    let list_out = Command::new(bin)
        .args([
            "test",
            cli_file.to_str().unwrap(),
            "-p",
            "alpha",
            "--list",
            "--no-history",
            "--timings-file",
            no_hist_file.to_str().unwrap(),
        ])
        .current_dir(&dir)
        .output()
        .expect("run --list");
    assert_eq!(list_out.status.code(), Some(0));
    let list_str = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_str.contains("filt/alpha"), "{list_str}");
    assert!(!list_str.contains("filt/beta"), "{list_str}");
    assert!(
        !no_hist_file.exists(),
        "--no-history / --list must not create timings file"
    );

    let bad_cli = Command::new(bin)
        .args(["test", "--jobs", "0"])
        .current_dir(&dir)
        .output()
        .expect("run invalid --jobs 0");
    assert_eq!(bad_cli.status.code(), Some(2));

    let _ = fs::remove_dir_all(&dir);
}
