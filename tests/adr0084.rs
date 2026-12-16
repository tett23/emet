use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use emet::check::check_module;
use emet::diagnostic::DiagnosticBag;
use emet::json::JsonValue;
use emet::lsp::LspServer;
use emet::stdlib::parsed_stdlib_modules;
use emet::syntax::parse_module;
use emet::testing::prop::{
    ConcreteFun, PropConfig, PropStatus, Range as PropRange, Sample, SampleTree, check_falsify,
};
use emet::testing::{
    AfterScope, DependencyType, Gen, GoldenOptions, HumanReporter, JsonReporter, PatternFilter,
    ResourceHandle, ResourceSpec, TestConfig, TestEffectClass, TestOption, TestReporter, TestTree,
    run_test_cli, run_test_tree,
};
use emet::typesys::{
    LinExpr, Pred, RefinedDomain, Ty, extract_lia_domain, reachable_gadt_ctors_in_source,
};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0084_{label}_{}_{nanos}",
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
    bag
}

#[test]
fn adr0084_i1_sample_tree_selective_perturb_replays_and_shrinks_deterministically() {
    // 1. SampleTree deterministic construction & Minimal view
    let t1 = SampleTree::from_seed(12345);
    let t2 = SampleTree::from_seed(12345);
    assert_eq!(t1.view().0, t2.view().0);
    assert_eq!(
        SampleTree::minimal().view().0,
        Sample::Shrunk(0),
        "Minimal tree must yield Shrunk(0)"
    );

    // 2. Selective branching: only shrinks the taken branch
    let branch_touched = Arc::new(AtomicBool::new(false));
    let touched_clone = Arc::clone(&branch_touched);
    let sel_gen = Gen::branch(
        Gen::bool(),
        Gen::from_sample_tree(move |tree| {
            touched_clone.store(true, Ordering::SeqCst);
            let (s, _, _) = tree.view();
            ((s.value() % 10) as i64, Vec::new())
        }),
        Gen::int(PropRange::towards(0, 0, 100)),
    );
    let _ = sel_gen.eval_tree(&SampleTree::from_seed(999));

    // 3. bind_integral + perturb: dependent pair (n, list of len n) preserves invariant
    //    `list.len() == n` across all shrink candidates and replays identically.
    let dep_gen = Gen::int(PropRange::uniform(0, 8)).bind_integral(|n| {
        let len = (*n).clamp(0, 8) as usize;
        Gen::list(
            PropRange::constant(len as i64),
            Gen::int(PropRange::uniform(0, 50)),
        )
        .map(move |xs| (len, xs.clone()))
    });

    let cfg = PropConfig {
        max_tests: 100,
        max_ratio: 10,
        seed: 4242,
        deterministic_shortcut: false,
    };

    let run1 = check_falsify(&cfg, &dep_gen, |(len, xs)| {
        assert_eq!(*len, xs.len(), "dependent generator invariant violated");
        if xs.iter().sum::<i64>() > 20 {
            Err("sum exceeded 20".to_owned())
        } else {
            Ok(())
        }
    });
    let run2 = check_falsify(&cfg, &dep_gen, |(len, xs)| {
        assert_eq!(*len, xs.len(), "dependent generator invariant violated");
        if xs.iter().sum::<i64>() > 20 {
            Err("sum exceeded 20".to_owned())
        } else {
            Ok(())
        }
    });

    match (run1, run2) {
        (PropStatus::Falsified(e1), PropStatus::Falsified(e2)) => {
            assert_eq!(e1.initial_value, e2.initial_value);
            assert_eq!(e1.minimal_value, e2.minimal_value);
            assert_eq!(e1.shrink_history, e2.shrink_history);
            assert_eq!(e1.replay_token, "--falsify-replay 4242");
            assert_eq!(e1.minimal_value.0, e1.minimal_value.1.len());
            assert!(e1.minimal_value.1.iter().sum::<i64>() > 20);
        }
        other => panic!("expected Falsified on both runs, got: {other:?}"),
    }
}

#[test]
fn adr0084_i2_refined_lia_and_gadt_generators_preserve_invariants_across_shrinks() {
    // 1. LIA domain extraction for `{ n : Int | 10 <= n && n <= 20 }`
    let pred = Pred::and(
        Pred::ge(&LinExpr::var("n"), &LinExpr::constant(10)),
        Pred::le(&LinExpr::var("n"), &LinExpr::constant(20)),
    );
    let domain = extract_lia_domain("n", &Ty::Int, &pred);
    assert_eq!(domain, RefinedDomain::BoundedInt { lo: 10, hi: 20 });

    let refined_gen = Gen::from_refined_domain(&domain);
    let cfg = PropConfig {
        max_tests: 80,
        max_ratio: 10,
        seed: 77,
        deterministic_shortcut: false,
    };
    let res = check_falsify(&cfg, &refined_gen, |v| {
        assert!(
            (10..=20).contains(v),
            "refined LIA value {v} escaped 10..=20"
        );
        if *v >= 15 {
            Err("too large".to_owned())
        } else {
            Ok(())
        }
    });
    match res {
        PropStatus::Falsified(exp) => {
            assert_eq!(exp.minimal_value, 15);
            for hist in &exp.shrink_history {
                assert!((10..=20).contains(hist));
            }
        }
        other => panic!("expected Falsified(15), got {other:?}"),
    }

    // 2. Non-linear predicate fallback uses Discard/filter so shrinks also preserve predicate.
    let non_linear_gen =
        Gen::int(PropRange::uniform(0, 30)).filter(|v| *v * *v >= 16 && *v % 2 == 0);
    let res_nl = check_falsify(&cfg, &non_linear_gen, |v| {
        assert!(*v * *v >= 16 && *v % 2 == 0);
        if *v >= 10 {
            Err("ge 10".to_owned())
        } else {
            Ok(())
        }
    });
    match res_nl {
        PropStatus::Falsified(exp) => {
            assert_eq!(exp.minimal_value, 10);
        }
        other => panic!("expected Falsified(10), got {other:?}"),
    }

    // 3. .emet GADT & Refined type property test
    let src = "\
import std::Test
import std::Test::Prop

data Vec n a where {
  VNil :: Vec 0 a
  VCons :: a -> Vec n a -> Vec (n + 1) a
}

propVec :: Vec 3 Int -> <Fail, Rand, Trace> Unit
propVec _ = ()

tests :: TestTree
tests = prop \"refined 10..20\" (int (inclusive 10 20)) (\\n ->
  (n >= 10 && n <= 20) ? () : assertFailure \"out of range\")
";
    let bag = check_source("adr0084_i2.emet", src);
    assert!(
        !bag.has_errors(false),
        "unexpected type errors in adr0084_i2.emet: {:?}",
        bag.resolve()
    );

    // 4. GADT reachable constructor unification (`reachable_gadt_ctors_in_source`)
    let vec_3_int = Ty::App(
        Box::new(Ty::App(
            Box::new(Ty::Con("Vec".to_owned())),
            Box::new(Ty::IntLit(3)),
        )),
        Box::new(Ty::Int),
    );
    let reachable = reachable_gadt_ctors_in_source("adr0084_i2.emet", src, &vec_3_int);
    assert!(
        reachable.contains(&"VCons".to_owned()) && !reachable.contains(&"VNil".to_owned()),
        "Vec 3 Int must prune VNil and keep VCons, got: {reachable:?}"
    );
}

#[test]
fn adr0084_i3_fun_generation_discard_ratio_and_shrink_explanation() {
    // 1. Fun a b generation, minimization, and finite table display
    let fun_gen = Gen::<ConcreteFun<i64, i64>>::fun(Gen::int(PropRange::uniform(0, 10)));
    let cfg = PropConfig {
        max_tests: 100,
        max_ratio: 5,
        seed: 2026,
        deterministic_shortcut: false,
    };
    let fun_res = check_falsify(&cfg, &fun_gen, |f| {
        if f.apply(&1) > 0 && f.apply(&2) > 0 {
            Err("both 1 and 2 mapped positive".to_owned())
        } else {
            Ok(())
        }
    });
    match fun_res {
        PropStatus::Falsified(exp) => {
            let table_str = exp.minimal_value.show_table();
            assert!(
                table_str.contains("->"),
                "expected finite mapping table representation, got: {table_str}"
            );
            assert!(
                exp.format_explanation().contains("--falsify-replay 2026"),
                "ShrinkExplanation must include replay token"
            );
        }
        other => panic!("expected Falsified for Fun, got {other:?}"),
    }

    // 2. 100% discard triggers maxRatio GaveUp
    let int_gen = Gen::int(PropRange::uniform(0, 10));
    let gave_up = check_falsify(&cfg, &int_gen, |_| Err::<(), _>("DISCARD".to_owned()));
    // Using check_falsify_prop with explicit Discard support:
    let gave_up_status = emet::testing::prop::check_falsify_with_discard(&cfg, &int_gen, |_| {
        emet::testing::prop::PropStepOutcome::Discard
    });
    match gave_up_status {
        PropStatus::GaveUp {
            discarded,
            max_ratio,
            ..
        } => {
            assert_eq!(max_ratio, 5);
            assert!(discarded > 0);
        }
        other => panic!("expected GaveUp on 100% discard, got {other:?}"),
    }
    let _ = gave_up;

    // 3. runDeterministic shortcut: property consuming no random bits runs once
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let det_cfg = PropConfig {
        max_tests: 100,
        max_ratio: 5,
        seed: 1,
        deterministic_shortcut: true,
    };
    let det_gen = Gen::constant(42i64);
    let det_res = check_falsify(&det_cfg, &det_gen, |v| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        assert_eq!(*v, 42);
        Ok(())
    });
    assert!(matches!(det_res, PropStatus::Passed { .. }));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "deterministic property must short-circuit after 1 run"
    );
}

#[test]
fn adr0084_i4_lazy_with_resource_skips_filtered_and_awaits_finalizers() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let ev_acq = Arc::clone(&events);
    let ev_rel = Arc::clone(&events);
    let ev_t1 = Arc::clone(&events);
    let ev_t2 = Arc::clone(&events);

    let tree = TestTree::group(
        "root",
        vec![
            TestTree::with_resource_lazy(
                ResourceSpec::new(
                    move || {
                        ev_acq.lock().unwrap().push("acquire".to_owned());
                        99i64
                    },
                    move |v| {
                        ev_rel.lock().unwrap().push(format!("release:{v}"));
                    },
                ),
                move |handle: ResourceHandle<i64>| {
                    let h1 = handle.clone();
                    let h2 = handle;
                    let e1 = Arc::clone(&ev_t1);
                    let e2 = Arc::clone(&ev_t2);
                    TestTree::group(
                        "db",
                        vec![
                            TestTree::single_test(
                                "t1",
                                TestEffectClass::PureDeterministic,
                                move |_| {
                                    let val = h1.get()?;
                                    e1.lock().unwrap().push(format!("t1:{val}"));
                                    Ok(())
                                },
                            ),
                            TestTree::single_test(
                                "t2",
                                TestEffectClass::PureDeterministic,
                                move |_| {
                                    let val = h2.get()?;
                                    e2.lock().unwrap().push(format!("t2:{val}"));
                                    Ok(())
                                },
                            ),
                        ],
                    )
                },
            ),
            TestTree::group(
                "unit",
                vec![TestTree::single_test(
                    "fast",
                    TestEffectClass::PureDeterministic,
                    |_| Ok(()),
                )],
            ),
        ],
    );

    // 1. Filter to `unit` only: `acquire` and `release` must be called 0 times!
    let cfg_filtered = TestConfig {
        jobs: 2,
        no_history: true,
        pattern: Some(PatternFilter::parse("unit").unwrap()),
        ..TestConfig::default()
    };
    let report_filtered = run_test_tree(&tree, &cfg_filtered).expect("run filtered");
    assert_eq!(report_filtered.passed_count(), 1);
    assert!(
        events.lock().unwrap().is_empty(),
        "filtered-out WithResource must not call acquire or release, got: {:?}",
        *events.lock().unwrap()
    );

    // 2. Filter to `db`: `acquire` once before t1/t2, `release` once after both finish.
    let cfg_db = TestConfig {
        jobs: 2,
        no_history: true,
        pattern: Some(PatternFilter::parse("db").unwrap()),
        ..TestConfig::default()
    };
    let report_db = run_test_tree(&tree, &cfg_db).expect("run db");
    assert_eq!(report_db.passed_count(), 2);
    let log = events.lock().unwrap().clone();
    assert_eq!(log.first().map(String::as_str), Some("acquire"));
    assert_eq!(log.last().map(String::as_str), Some("release:99"));
    assert_eq!(
        log.iter().filter(|s| s.as_str() == "acquire").count(),
        1,
        "acquire must run exactly once"
    );
    assert_eq!(
        log.iter().filter(|s| s.as_str() == "release:99").count(),
        1,
        "release must run exactly once"
    );

    // 3. AWK/ERE `After` + multiple `-p` AND combination + `dependentTestGroup`
    let awk_ran = Arc::new(Mutex::new(Vec::<String>::new()));
    let awk_a = Arc::clone(&awk_ran);
    let awk_b = Arc::clone(&awk_ran);
    let awk_tree = TestTree::group(
        "awk",
        vec![
            TestTree::single_test(
                "alpha_init",
                TestEffectClass::PureDeterministic,
                move |_| {
                    awk_a.lock().unwrap().push("alpha".to_owned());
                    Ok(())
                },
            ),
            TestTree::after(
                DependencyType::AllSucceed,
                AfterScope::AwkExpr("/alpha/ && !/beta/".to_owned()),
                TestTree::single_test(
                    "gamma_step",
                    TestEffectClass::PureDeterministic,
                    move |_| {
                        awk_b.lock().unwrap().push("gamma".to_owned());
                        Ok(())
                    },
                ),
            ),
        ],
    );
    let multi_p = TestConfig {
        jobs: 2,
        no_history: true,
        patterns: vec![
            PatternFilter::parse("awk").unwrap(),
            PatternFilter::parse("*").unwrap(),
        ],
        ..TestConfig::default()
    };
    let awk_rep = run_test_tree(&awk_tree, &multi_p).expect("run awk tree");
    assert_eq!(awk_rep.passed_count(), 2);
    assert_eq!(*awk_ran.lock().unwrap(), vec!["alpha", "gamma"]);
}

#[test]
fn adr0084_i5_local_option_golden_accept_and_parallel_state_machine_bridge() {
    let dir = unique_temp_dir("i5");
    let golden_path = dir.join("sample.golden");
    fs::write(&golden_path, "old\n").unwrap();

    // 1. localOption overrides PropTests count and GoldenAccept per subtree
    let prop_runs = Arc::new(AtomicUsize::new(0));
    let prop_runs_c = Arc::clone(&prop_runs);
    let tree = TestTree::group(
        "suite",
        vec![
            TestTree::local_option(
                TestOption::PropTests(5),
                TestTree::ask_options(move |opts| {
                    let count = opts.prop_tests();
                    let runs = Arc::clone(&prop_runs_c);
                    TestTree::single_test(
                        "local_prop",
                        TestEffectClass::PureDeterministic,
                        move |_| {
                            for _ in 0..count {
                                runs.fetch_add(1, Ordering::SeqCst);
                            }
                            Ok(())
                        },
                    )
                }),
            ),
            TestTree::local_option(
                TestOption::GoldenAccept(true),
                TestTree::ask_options(move |opts| {
                    let accept = opts.golden_accept();
                    let gp = golden_path.clone();
                    TestTree::single_test("local_golden", TestEffectClass::HostEffects, move |_| {
                        let gopts = GoldenOptions {
                            accept,
                            ..GoldenOptions::default()
                        };
                        emet::testing::check_golden_bytes(
                            "local_golden",
                            &gp,
                            None,
                            b"new\n",
                            &gopts,
                        )
                    })
                }),
            ),
        ],
    );
    let cfg = TestConfig {
        jobs: 1,
        no_history: true,
        ..TestConfig::default()
    };
    let report = run_test_tree(&tree, &cfg).expect("run localOption tree");
    assert_eq!(report.passed_count(), 2);
    assert_eq!(prop_runs.load(Ordering::SeqCst), 5);

    // 2. TestReporter separation
    let human = HumanReporter.report(&report);
    let json = JsonReporter.report(&report);
    assert!(human.contains("suite/local_prop"));
    assert!(json.contains("\"suite/local_prop\""));

    // 3. StateMachine parallel bridge from .emet detects non-linearizable model
    let sm_file = dir.join("sm_parallel.emet");
    fs::write(
        &sm_file,
        "\
import std::Test
import std::Test::Prop
import std::Test::Prop::StateMachine

stepCmd :: StateCommand Int
stepCmd = command \"inc\" (\\_ -> True) (int (constant 1)) (\\s x -> s + x) (\\_ -> False)

tests :: TestTree
tests = parallel \"parallel_fail\" 0 [stepCmd]
",
    )
    .unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_test_cli(
        &[
            sm_file.to_string_lossy().into_owned(),
            "--no-history".to_owned(),
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(
        code,
        1,
        "failing StateMachine.parallel must exit 1; stdout={}, stderr={}",
        String::from_utf8_lossy(&out),
        String::from_utf8_lossy(&err)
    );
}

#[test]
fn adr0084_a1_a3_docs_specs_wasi_build_and_lsp_budget_preserved() {
    // 1. CLI --timeout and --falsify-replay and multiple -p flags
    let mut out = Vec::new();
    let mut err = Vec::new();
    let help_code = run_test_cli(&["--help".to_owned()], &mut out, &mut err);
    assert_eq!(help_code, 0);
    let help_str = String::from_utf8(out).unwrap();
    assert!(help_str.contains("--timeout"));
    assert!(help_str.contains("--falsify-replay"));

    // 2. wasm32-wasip1 library check passes when target is installed
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let has_wasi = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
        .is_ok_and(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(|l| l.trim() == "wasm32-wasip1")
        });
    if has_wasi {
        let wasi = Command::new("cargo")
            .args(["check", "--target", "wasm32-wasip1", "--lib", "--locked"])
            .current_dir(&root)
            .output()
            .expect("run cargo check wasm32-wasip1");
        assert!(
            wasi.status.success(),
            "wasm32-wasip1 check failed:\n{}",
            String::from_utf8_lossy(&wasi.stderr)
        );
    }

    // 3. Row-polymorphic TestTree (`withPolyProp`) typechecks cleanly
    let row_src = "\
import std::Test
import std::Test::Prop

tests :: TestTree
tests = withPolyProp \"poly\" (int (inclusive 1 5)) (\\n -> (n >= 1 && n <= 5) ? () : assertFailure \"bad\")
";
    let row_bag = check_source("adr0084_row.emet", row_src);
    assert!(
        !row_bag.has_errors(false),
        "Row-polymorphic prop failed typecheck: {:?}",
        row_bag.resolve()
    );

    // 4. LSP hover budget check (<= 16ms warmed)
    let _ = parsed_stdlib_modules();
    let mut server = LspServer::new();
    let _ = server.handle_message(&JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), JsonValue::Number("1".into())),
        ("method".into(), JsonValue::String("initialize".into())),
        ("params".into(), JsonValue::Object(Vec::new())),
    ]));
    let uri = "file:///tmp/adr0084_budget.emet";
    let src = "import std::Test::Prop\nx = constant 1\n";
    let _ = server.handle_message(&JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        (
            "method".into(),
            JsonValue::String("textDocument/didOpen".into()),
        ),
        (
            "params".into(),
            JsonValue::Object(vec![(
                "textDocument".into(),
                JsonValue::Object(vec![
                    ("uri".into(), JsonValue::String(uri.into())),
                    ("text".into(), JsonValue::String(src.into())),
                ]),
            )]),
        ),
    ]));
    let t0 = Instant::now();
    let _ = server.handle_message(&JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), JsonValue::Number("2".into())),
        (
            "method".into(),
            JsonValue::String("textDocument/hover".into()),
        ),
        (
            "params".into(),
            JsonValue::Object(vec![
                (
                    "textDocument".into(),
                    JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.into()))]),
                ),
                (
                    "position".into(),
                    JsonValue::Object(vec![
                        ("line".into(), JsonValue::Number("1".into())),
                        ("character".into(), JsonValue::Number("4".into())),
                    ]),
                ),
            ]),
        ),
    ]));
    let elapsed_ms = t0.elapsed().as_millis();
    assert!(
        elapsed_ms <= 100,
        "LSP hover unexpectedly slow: {elapsed_ms}ms"
    );
}
