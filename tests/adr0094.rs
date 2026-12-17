use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use emet::testing::runner::{
    CHUNK_MAX_TESTS, CHUNK_TARGET_US, MICRO_TEST_THRESHOLD_US, plan_initial_chunks,
};
use emet::testing::{
    AfterScope, DependencyType, ResourceHandle, ResourceSpec, TestConfig, TestEffectClass,
    TestOption, TestOutcomeKind, TestTree, run_test_tree,
};
use emet::timings::{TestOutcome, TimingsStore};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0094_{label}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn save_timings(path: &Path, entries: &[(&str, u64)]) {
    let mut store = TimingsStore::new();
    for &(id, dur_us) in entries {
        store.record_outcome(id, dur_us, TestOutcome::Pass, 1_700_000_000);
    }
    store.save(path).expect("save test timings");
}

#[test]
fn adr0094_i1_micro_test_chunking_bounds_and_isolation() {
    assert_eq!(MICRO_TEST_THRESHOLD_US, 1_000);
    assert_eq!(CHUNK_TARGET_US, 5_000);
    assert_eq!(CHUNK_MAX_TESTS, 32);

    let dir = unique_temp_dir("i1_chunking");

    // 1. Empty TestTree with a resource releases unconsumed resource cleanly and plans 0 chunks.
    {
        let released = Arc::new(AtomicUsize::new(0));
        let rel_clone = Arc::clone(&released);
        let empty_tree = TestTree::with_resource(
            ResourceSpec::new(
                || 42usize,
                move |_| {
                    rel_clone.fetch_add(1, Ordering::SeqCst);
                },
            ),
            |_: &usize| TestTree::group("empty", vec![]),
        );
        let cfg = TestConfig {
            no_history: true,
            ..TestConfig::default()
        };
        let (ids, chunks) = plan_initial_chunks(&empty_tree, &cfg).expect("plan empty tree");
        assert!(ids.is_empty());
        assert!(chunks.is_empty());
        let report = run_test_tree(&empty_tree, &cfg).expect("run empty tree");
        assert!(report.results.is_empty());
        assert_eq!(released.load(Ordering::SeqCst), 1);
    }

    // 2. 33 pure micro-tests at 100 us each -> 32-test chunk (3200 us) + 1-test chunk (100 us),
    //    and all 33 execute.
    {
        let timings_path = dir.join("timings_33.bin");
        let mut entries = Vec::new();
        let mut leaves = Vec::new();
        let executed = Arc::new(AtomicUsize::new(0));
        for i in 0..33 {
            let name = format!("t_{i:02}");
            let full_id = format!("micro33/{name}");
            entries.push((full_id, 100u64));
            let exec = Arc::clone(&executed);
            leaves.push(TestTree::single_test(
                name,
                TestEffectClass::PureDeterministic,
                move |_| {
                    exec.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            ));
        }
        let borrowed: Vec<(&str, u64)> = entries.iter().map(|(s, d)| (s.as_str(), *d)).collect();
        save_timings(&timings_path, &borrowed);

        let tree = TestTree::group("micro33", leaves);
        let cfg = TestConfig {
            jobs: 2,
            no_history: false,
            timings_read_only: true,
            timings_file: timings_path,
            ..TestConfig::default()
        };
        let (ids, chunks) = plan_initial_chunks(&tree, &cfg).expect("plan 33 micro tests");
        assert_eq!(ids.len(), 33);
        assert_eq!(chunks.len(), 2, "33 tests must split into 32 + 1 chunks");
        assert_eq!(chunks[0].indices.len(), 32);
        assert_eq!(chunks[0].estimated_us, 3_200);
        assert_eq!(chunks[1].indices.len(), 1);
        assert_eq!(chunks[1].estimated_us, 100);

        let report = run_test_tree(&tree, &cfg).expect("run 33 micro tests");
        assert_eq!(executed.load(Ordering::SeqCst), 33);
        assert_eq!(report.passed_count(), 33);
    }

    // 3. Threshold 999 vs 1000 us, 5000 us target cap, After deps, HostEffects,
    //    distinct resource scopes, lazy scopes, and timeout_ms boundaries.
    {
        let timings_path = dir.join("timings_boundaries.bin");
        save_timings(
            &timings_path,
            &[
                ("bounds/micro_999", 999),
                ("bounds/micro_998", 998),
                ("bounds/cap_900_a", 900),
                ("bounds/cap_900_b", 900),
                ("bounds/cap_900_c", 900),
                ("bounds/cap_900_d", 900),
                ("bounds/cap_900_e", 900),
                ("bounds/cap_900_f", 900),
                ("bounds/non_micro_1000", 1_000),
                ("bounds/after_target", 100),
                ("bounds/after_waiter", 100),
                ("bounds/host_effect", 100),
                ("bounds/res_a/a1", 100),
                ("bounds/res_a/a2", 100),
                ("bounds/res_b/b1", 100),
                ("bounds/lazy_a/la1", 100),
                ("bounds/lazy_a/la2", 100),
                ("bounds/lazy_b/lb1", 100),
                ("bounds/timeout_500/to1", 100),
                ("bounds/timeout_500/to2", 100),
                ("bounds/timeout_900/to3", 100),
            ],
        );

        fn mk_pure(name: &str) -> TestTree {
            TestTree::single_test(name, TestEffectClass::PureDeterministic, |_| Ok(()))
        }

        let tree = TestTree::group(
            "bounds",
            vec![
                mk_pure("micro_999"),
                mk_pure("micro_998"),
                mk_pure("cap_900_a"),
                mk_pure("cap_900_b"),
                mk_pure("cap_900_c"),
                mk_pure("cap_900_d"),
                mk_pure("cap_900_e"),
                mk_pure("cap_900_f"),
                mk_pure("non_micro_1000"),
                mk_pure("after_target"),
                TestTree::after(
                    DependencyType::AllSucceed,
                    AfterScope::Pattern("bounds/after_target".to_owned()),
                    mk_pure("after_waiter"),
                ),
                TestTree::single_test("host_effect", TestEffectClass::HostEffects, |_| Ok(())),
                TestTree::with_resource(ResourceSpec::new(|| 1usize, |_| {}), |_: &usize| {
                    TestTree::group("res_a", vec![mk_pure("a1"), mk_pure("a2")])
                }),
                TestTree::with_resource(ResourceSpec::new(|| 2usize, |_| {}), |_: &usize| {
                    TestTree::group("res_b", vec![mk_pure("b1")])
                }),
                TestTree::with_resource_lazy(
                    ResourceSpec::new(|| 3usize, |_| {}),
                    |_: ResourceHandle<usize>| {
                        TestTree::group("lazy_a", vec![mk_pure("la1"), mk_pure("la2")])
                    },
                ),
                TestTree::with_resource_lazy(
                    ResourceSpec::new(|| 4usize, |_| {}),
                    |_: ResourceHandle<usize>| TestTree::group("lazy_b", vec![mk_pure("lb1")]),
                ),
                TestTree::local_option(
                    TestOption::TimeoutMs(Some(500)),
                    TestTree::group("timeout_500", vec![mk_pure("to1"), mk_pure("to2")]),
                ),
                TestTree::local_option(
                    TestOption::TimeoutMs(Some(900)),
                    TestTree::group("timeout_900", vec![mk_pure("to3")]),
                ),
            ],
        );

        let cfg = TestConfig {
            jobs: 4,
            no_history: false,
            timings_read_only: true,
            timings_file: timings_path,
            ..TestConfig::default()
        };
        let (ids, chunks) = plan_initial_chunks(&tree, &cfg).expect("plan boundary suite");

        let chunk_ids: Vec<Vec<&str>> = chunks
            .iter()
            .map(|c| c.indices.iter().map(|&i| ids[i].as_str()).collect())
            .collect();

        // Check invariants on every planned chunk.
        let mut seen_indices = BTreeSet::new();
        for c in &chunks {
            assert!(!c.indices.is_empty());
            assert!(c.indices.len() <= CHUNK_MAX_TESTS);
            if c.indices.len() > 1 {
                assert!(c.estimated_us <= CHUNK_TARGET_US);
            }
            for &idx in &c.indices {
                assert!(seen_indices.insert(idx), "duplicate index {idx} in chunks");
            }
        }
        // `after_waiter` has an unresolved dependency so only 20 tests are initially ready.
        assert_eq!(seen_indices.len(), 20);
        assert!(
            !seen_indices.contains(
                &ids.iter()
                    .position(|id| id == "bounds/after_waiter")
                    .expect("after_waiter exists")
            )
        );

        // Standalone chunks for non_micro_1000, after_target, host_effect, res_b/b1, lazy_b/lb1, timeout_900/to3.
        for solo in [
            "bounds/non_micro_1000",
            "bounds/after_target",
            "bounds/host_effect",
            "bounds/res_b/b1",
            "bounds/lazy_b/lb1",
            "bounds/timeout_900/to3",
        ] {
            assert!(
                chunk_ids.iter().any(|c| c == &vec![solo]),
                "expected `{solo}` to be in a standalone chunk, got: {chunk_ids:?}"
            );
        }

        // Default-bucket micro tests: 999 + 998 + 900 + 900 + 900 = 4697 <= 5000,
        // and the remaining three 900 us tests form a 2700 us chunk.
        assert!(
            chunk_ids.iter().any(|c| c
                == &vec![
                    "bounds/micro_999",
                    "bounds/micro_998",
                    "bounds/cap_900_a",
                    "bounds/cap_900_b",
                    "bounds/cap_900_c",
                ]),
            "expected greedy LPT 5000 us chunk, got: {chunk_ids:?}"
        );
        assert!(
            chunk_ids
                .iter()
                .any(|c| c == &vec!["bounds/cap_900_d", "bounds/cap_900_e", "bounds/cap_900_f",]),
            "expected overflow 2700 us chunk, got: {chunk_ids:?}"
        );

        // Same resource / lazy / timeout scopes merge cleanly within their own bucket.
        assert!(
            chunk_ids
                .iter()
                .any(|c| c == &vec!["bounds/res_a/a1", "bounds/res_a/a2"]),
            "expected res_a tests to merge, got: {chunk_ids:?}"
        );
        assert!(
            chunk_ids
                .iter()
                .any(|c| c == &vec!["bounds/lazy_a/la1", "bounds/lazy_a/la2"]),
            "expected lazy_a tests to merge, got: {chunk_ids:?}"
        );
        assert!(
            chunk_ids
                .iter()
                .any(|c| c == &vec!["bounds/timeout_500/to1", "bounds/timeout_500/to2"]),
            "expected timeout_500 tests to merge, got: {chunk_ids:?}"
        );
    }

    // 4. Failure, panic, and timeout isolation within a single chunk:
    //    subsequent tests in the same chunk must still execute and record results.
    {
        let timings_path = dir.join("timings_isolation.bin");
        save_timings(
            &timings_path,
            &[
                ("iso/01_fail", 400),
                ("iso/02_panic", 300),
                ("iso/03_timeout", 200),
                ("iso/04_pass", 100),
            ],
        );

        let ran_after = Arc::new(AtomicUsize::new(0));
        let ran_after_clone = Arc::clone(&ran_after);
        let tree = TestTree::group(
            "iso",
            vec![
                TestTree::single_test("01_fail", TestEffectClass::PureDeterministic, |_| {
                    Err("explicit failure".to_owned())
                }),
                TestTree::single_test("02_panic", TestEffectClass::PureDeterministic, |_| {
                    panic!("panic inside chunk");
                }),
                TestTree::single_test("03_timeout", TestEffectClass::PureDeterministic, |_| {
                    std::thread::sleep(Duration::from_millis(80));
                    Ok(())
                }),
                TestTree::single_test("04_pass", TestEffectClass::PureDeterministic, move |_| {
                    ran_after_clone.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            ],
        );

        let cfg = TestConfig {
            jobs: 1,
            timeout_ms: Some(20),
            no_history: false,
            timings_read_only: true,
            timings_file: timings_path,
            ..TestConfig::default()
        };
        let (ids, chunks) = plan_initial_chunks(&tree, &cfg).expect("plan isolation chunk");
        assert_eq!(ids.len(), 4);
        assert_eq!(chunks.len(), 1, "all 4 micro tests must be in one chunk");

        let report = run_test_tree(&tree, &cfg).expect("runner completes despite panic/timeout");
        assert_eq!(ran_after.load(Ordering::SeqCst), 1);
        assert_eq!(report.results.len(), 4);
        assert_eq!(report.results[0].outcome, TestOutcomeKind::Fail);
        assert_eq!(report.results[1].outcome, TestOutcomeKind::Fail);
        assert_eq!(report.results[2].outcome, TestOutcomeKind::Timeout);
        assert_eq!(report.results[3].outcome, TestOutcomeKind::Pass);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0094_i2_work_stealing_completes_all_tests_once() {
    let dir = unique_temp_dir("i2_stealing");
    let timings_path = dir.join("timings_steal.bin");

    // Create a skewed suite: 1 heavy test (estimated 50_000 us) + 96 micro-tests (800 us each,
    // packed into 16 chunks of 6 tests = 4_800 us each) + 1 After-dependent test.
    let mut entries = vec![("steal/heavy".to_owned(), 50_000u64)];
    for i in 0..96 {
        entries.push((format!("steal/m_{i:03}"), 800u64));
    }
    entries.push(("steal/after_heavy".to_owned(), 100u64));
    let borrowed: Vec<(&str, u64)> = entries.iter().map(|(s, d)| (s.as_str(), *d)).collect();
    save_timings(&timings_path, &borrowed);

    let build_suite = || {
        let counters = Arc::new((0..98).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>());
        let threads = Arc::new(Mutex::new(HashSet::<std::thread::ThreadId>::new()));

        let mut children = Vec::new();
        {
            let counters = Arc::clone(&counters);
            let threads = Arc::clone(&threads);
            children.push(TestTree::single_test(
                "heavy",
                TestEffectClass::PureDeterministic,
                move |_| {
                    counters[0].fetch_add(1, Ordering::SeqCst);
                    threads.lock().unwrap().insert(std::thread::current().id());
                    std::thread::sleep(Duration::from_millis(15));
                    Ok(())
                },
            ));
        }

        for i in 0..96 {
            let counters = Arc::clone(&counters);
            let threads = Arc::clone(&threads);
            let slot = i + 1;
            children.push(TestTree::single_test(
                format!("m_{i:03}"),
                TestEffectClass::PureDeterministic,
                move |_| {
                    counters[slot].fetch_add(1, Ordering::SeqCst);
                    threads.lock().unwrap().insert(std::thread::current().id());
                    // Yield / tiny sleep on one item per chunk to encourage work-stealing.
                    if i % 6 == 0 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Ok(())
                },
            ));
        }

        {
            let counters = Arc::clone(&counters);
            let threads = Arc::clone(&threads);
            children.push(TestTree::after(
                DependencyType::AllSucceed,
                AfterScope::Pattern("steal/heavy".to_owned()),
                TestTree::single_test(
                    "after_heavy",
                    TestEffectClass::PureDeterministic,
                    move |_| {
                        counters[97].fetch_add(1, Ordering::SeqCst);
                        threads.lock().unwrap().insert(std::thread::current().id());
                        Ok(())
                    },
                ),
            ));
        }

        (TestTree::group("steal", children), counters, threads)
    };

    let mut baseline_ids: Option<Vec<String>> = None;
    let mut baseline_outcomes: Option<Vec<TestOutcomeKind>> = None;

    for jobs in [1usize, 2, 4, 8] {
        let (tree, counters, threads) = build_suite();
        let cfg = TestConfig {
            jobs,
            seed: 94,
            no_history: false,
            timings_read_only: true,
            timings_file: timings_path.clone(),
            ..TestConfig::default()
        };

        let report = run_test_tree(&tree, &cfg).expect("stealing run succeeds");
        assert_eq!(report.results.len(), 98);
        assert_eq!(report.passed_count(), 98);

        for (idx, count) in counters.iter().enumerate() {
            assert_eq!(
                count.load(Ordering::SeqCst),
                1,
                "jobs={jobs}: test index {idx} must execute exactly once"
            );
        }

        if jobs >= 2 {
            assert!(
                threads.lock().unwrap().len() >= 2,
                "jobs={jobs}: expected multiple worker threads to participate"
            );
        }

        let ids: Vec<String> = report.results.iter().map(|r| r.test_id.clone()).collect();
        let outcomes: Vec<TestOutcomeKind> = report.results.iter().map(|r| r.outcome).collect();
        match (&baseline_ids, &baseline_outcomes) {
            (None, None) => {
                baseline_ids = Some(ids);
                baseline_outcomes = Some(outcomes);
            }
            (Some(base_ids), Some(base_outcomes)) => {
                assert_eq!(&ids, base_ids, "jobs={jobs} must preserve TestTree order");
                assert_eq!(&outcomes, base_outcomes, "jobs={jobs} must match outcomes");
            }
            _ => unreachable!(),
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adr0094_a1_tla_work_stealing_and_docs_aligned() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));

    assert_eq!(MICRO_TEST_THRESHOLD_US, 1_000);
    assert_eq!(CHUNK_TARGET_US, 5_000);
    assert_eq!(CHUNK_MAX_TESTS, 32);

    let tla_src =
        fs::read_to_string(root.join("formal/TestScheduler.tla")).expect("read TestScheduler.tla");
    let cfg_src =
        fs::read_to_string(root.join("formal/TestScheduler.cfg")).expect("read TestScheduler.cfg");

    for token in [
        "queues",
        "Steal(",
        "exec_count",
        "DisjointQueuesAndRunning",
        "NoLostOrDuplicateTests",
        "NoLostTests",
        "TimeoutTerminates",
        "1000",
        "5000",
        "32",
    ] {
        assert!(
            tla_src.contains(token),
            "formal/TestScheduler.tla must define/contain `{token}`"
        );
    }

    for token in [
        "INVARIANT DisjointQueuesAndRunning",
        "INVARIANT NoLostOrDuplicateTests",
        "INVARIANT NoLostTests",
        "INVARIANT TimingsSafeOnTimeout",
        "PROPERTY TimeoutTerminates",
    ] {
        assert!(
            cfg_src.contains(token),
            "formal/TestScheduler.cfg must check `{token}`"
        );
    }

    let spec_src = fs::read_to_string(root.join("docs/specifications.md"))
        .expect("read docs/specifications.md");
    assert!(
        !spec_src.contains("微小テスト結合閾値やワークスティーリングの詳細不変条件は実装を進めて実測を確認した段階で確定する"),
        "docs/specifications.md must replace pending chunking/work-stealing note with finalized values"
    );
    for token in [
        "1_000",
        "5_000",
        "32",
        "DisjointQueuesAndRunning",
        "NoLostOrDuplicateTests",
        "TimeoutTerminates",
    ] {
        assert!(
            spec_src.contains(token),
            "docs/specifications.md must document `{token}`"
        );
    }

    let roadmap_src =
        fs::read_to_string(root.join("docs/roadmap.md")).expect("read docs/roadmap.md");
    assert!(
        !roadmap_src.contains("テスト自動分割パラメータとワークスティーリングの不変条件"),
        "docs/roadmap.md must remove finalized chunking/work-stealing item from undecided list"
    );

    let adr_src = fs::read_to_string(
        root.join("docs/adr/0094-test-runner-chunking-and-work-stealing-bounds.md"),
    )
    .expect("read ADR 0094");
    assert!(
        adr_src.lines().any(|l| l == "Status: accepted"),
        "ADR 0094 status must be updated to `Status: accepted`"
    );
}
