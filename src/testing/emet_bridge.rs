//! Bridge between `.emet` source modules / `emet.toml` projects and the
//! unified `TestTree` runner (ADR 0008).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::check::check_module;
use crate::diagnostic::{
    ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, OutputFormat, SourceMap, Span,
    format_diagnostics, should_use_color_for_stderr,
};
use crate::eval::{
    EvalConfig, FrozenVal, Value, eval_doctest_expr, eval_module_binding_frozen,
    invoke_frozen_callable, show_frozen_val,
};
use crate::manifest::{EmetManifest, find_manifest_root};
use crate::numeric::{BigInt, BigNat};
use crate::runtime::RuntimeHostHandler;
use crate::syntax::{Module, parse_module};
use crate::testing::doc::{extract_doctests_from_cst, format_doctest_failure, source_to_cst};
use crate::testing::golden::{GoldenOptions, check_golden_bytes};
use crate::testing::prop::{Gen, PropOutcome, Range, check_prop};
use crate::testing::runner::{TestConfig, TestOutputFormat, TestReport, run_test_tree};
use crate::testing::sandbox::DeterministicSandbox;
use crate::testing::tree::{AfterScope, DependencyType, ResourceSpec, TestEffectClass, TestTree};
use crate::typesys::test_tree_binding_names;

/// Outcome of running `emet test` across one or more `.emet` paths or a project.
#[derive(Debug, Clone)]
pub struct EmetTestRunOutcome {
    pub report: Option<TestReport>,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

/// Discovers `.emet` files, compiles and typechecks them, builds a unified
/// [`TestTree`] (covering `TestTree` declarations and `-- >>>` doctests), and
/// runs them via [`run_test_tree`].
#[must_use]
pub fn run_emet_tests(paths: &[PathBuf], config: &TestConfig) -> EmetTestRunOutcome {
    let mut effective_cfg = config.clone();
    let mut doctests_enabled = true;
    let mut sources = SourceMap::new();
    let mut compile_bag = DiagnosticBag::new();

    let discovery_base = paths.first().cloned().unwrap_or_else(|| PathBuf::from("."));
    if let Ok(root) = find_manifest_root(&discovery_base)
        && let Ok(manifest) = EmetManifest::load_from_dir(&root)
    {
        doctests_enabled = manifest.test.doctests;
        if effective_cfg.timeout_ms.is_none() {
            effective_cfg.timeout_ms = manifest.test.timeout_ms;
        }
    }

    let files = match collect_emet_files(paths) {
        Ok(f) => f,
        Err(err_diag) => {
            compile_bag.push(*err_diag);
            let rendered = format_diagnostics(
                &compile_bag,
                &sources,
                OutputFormat::Human,
                should_use_color_for_stderr(),
            );
            return EmetTestRunOutcome {
                report: None,
                stdout: String::new(),
                stderr: rendered,
                exit_code: 2,
            };
        }
    };

    if files.is_empty() {
        let report = TestReport {
            seed: effective_cfg.seed,
            jobs: effective_cfg.jobs,
            results: Vec::new(),
        };
        let stdout = if effective_cfg.format == TestOutputFormat::Json {
            report.render(TestOutputFormat::Json)
        } else {
            "No tests found.\n".to_owned()
        };
        return EmetTestRunOutcome {
            report: Some(report),
            stdout,
            stderr: String::new(),
            exit_code: 0,
        };
    }

    let mut file_trees = Vec::new();
    for file_path in &files {
        let display_path = file_path.display().to_string();
        let src = match fs::read_to_string(file_path) {
            Ok(s) => s,
            Err(err) => {
                compile_bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E03006"),
                    Span::new(&display_path, 1, 1, ByteRange::new(0, 0)),
                    format!("failed to read `{display_path}`: {err}"),
                ));
                continue;
            }
        };
        sources.insert(&display_path, &src);

        let Some(module) = parse_module(&display_path, &src, &mut compile_bag) else {
            continue;
        };
        check_module(&display_path, &src, &module, &mut compile_bag);
        if compile_bag.has_errors(false) {
            continue;
        }

        let arc_mod = Arc::new(module);
        let arc_src = Arc::new(src);
        let mut children = Vec::new();

        let eval_cfg = EvalConfig {
            seed: effective_cfg.seed,
            ..EvalConfig::default()
        };
        for binding in test_tree_binding_names(&arc_mod) {
            match eval_module_binding_frozen(&arc_mod, &binding, &eval_cfg) {
                Ok(frozen) => {
                    match lower_frozen_tree(Arc::clone(&arc_mod), &frozen, &effective_cfg.golden) {
                        Ok(t) => children.push(t),
                        Err(msg) => {
                            compile_bag.push(Diagnostic::error(
                                DiagnosticCode::from_static("E08001"),
                                Span::new(&display_path, 1, 1, ByteRange::new(0, 0)),
                                format!("failed to construct TestTree `{binding}`: {msg}"),
                            ));
                        }
                    }
                }
                Err(d) => compile_bag.push(d),
            }
        }

        if doctests_enabled {
            let cst = source_to_cst(&arc_src);
            let doc_cases = extract_doctests_from_cst(&display_path, &arc_src, &cst);
            if !doc_cases.is_empty() {
                let doc_trees: Vec<TestTree> = doc_cases
                    .into_iter()
                    .map(|case| {
                        let m = Arc::clone(&arc_mod);
                        let s = Arc::clone(&arc_src);
                        let label = format!("line_{}", case.line);
                        TestTree::single_test(
                            label,
                            TestEffectClass::PureDeterministic,
                            move |ctx| {
                                let cfg = EvalConfig {
                                    seed: ctx.seed,
                                    ..EvalConfig::default()
                                };
                                let actual = match eval_doctest_expr(&m, &case.input_expr, &cfg) {
                                    Ok(out) => out,
                                    Err(bag) => {
                                        let diag_txt = format_diagnostics(
                                            &bag,
                                            &SourceMap::new(),
                                            OutputFormat::Human,
                                            false,
                                        );
                                        return Err(format_doctest_failure(
                                            &case,
                                            &s,
                                            diag_txt.trim(),
                                            false,
                                        ));
                                    }
                                };
                                let expected = case.expected_lines.join("\n");
                                if actual == expected {
                                    Ok(())
                                } else {
                                    Err(format_doctest_failure(&case, &s, &actual, false))
                                }
                            },
                        )
                    })
                    .collect();
                children.push(TestTree::group("doctest", doc_trees));
            }
        }

        if !children.is_empty() {
            if children.len() == 1 {
                file_trees.push(children.pop().expect("len 1"));
            } else {
                let stem = file_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("module")
                    .to_owned();
                file_trees.push(TestTree::group(stem, children));
            }
        }
    }

    if compile_bag.has_errors(false) {
        let diag_fmt = match effective_cfg.format {
            TestOutputFormat::Human => OutputFormat::Human,
            TestOutputFormat::Json => OutputFormat::Json,
        };
        let rendered = format_diagnostics(
            &compile_bag,
            &sources,
            diag_fmt,
            effective_cfg.format == TestOutputFormat::Human && should_use_color_for_stderr(),
        );
        return EmetTestRunOutcome {
            report: None,
            stdout: String::new(),
            stderr: rendered,
            exit_code: 1,
        };
    }

    let root_tree = if file_trees.len() == 1 {
        file_trees.pop().expect("len 1")
    } else {
        TestTree::group("", file_trees)
    };

    match run_test_tree(&root_tree, &effective_cfg) {
        Ok(report) => {
            let stdout = if effective_cfg.list_only {
                let mut out = String::new();
                for res in &report.results {
                    out.push_str(&res.test_id);
                    out.push('\n');
                }
                out
            } else {
                report.render(effective_cfg.format)
            };
            let exit_code = if effective_cfg.list_only {
                0
            } else {
                report.exit_code()
            };
            EmetTestRunOutcome {
                report: Some(report),
                stdout,
                stderr: String::new(),
                exit_code,
            }
        }
        Err(bag) => {
            let rendered = format_diagnostics(
                &bag,
                &sources,
                OutputFormat::Human,
                should_use_color_for_stderr(),
            );
            EmetTestRunOutcome {
                report: None,
                stdout: String::new(),
                stderr: rendered,
                exit_code: 1,
            }
        }
    }
}

fn collect_emet_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, Box<Diagnostic>> {
    let mut out = BTreeSet::new();
    if paths.is_empty() {
        walk_emet_dir(Path::new("."), &mut out)?;
    } else {
        for p in paths {
            if !p.exists() {
                return Err(Box::new(Diagnostic::error(
                    DiagnosticCode::from_static("E03006"),
                    Span::new(p.display().to_string(), 1, 1, ByteRange::new(0, 0)),
                    format!("test path `{}` does not exist", p.display()),
                )));
            }
            if p.is_file() {
                out.insert(p.clone());
            } else if p.is_dir() {
                walk_emet_dir(p, &mut out)?;
            }
        }
    }
    Ok(out.into_iter().collect())
}

fn walk_emet_dir(dir: &Path, out: &mut BTreeSet<PathBuf>) -> Result<(), Box<Diagnostic>> {
    let entries = fs::read_dir(dir).map_err(|err| {
        Box::new(Diagnostic::error(
            DiagnosticCode::from_static("E03006"),
            Span::new(dir.display().to_string(), 1, 1, ByteRange::new(0, 0)),
            format!("failed to read directory `{}`: {err}", dir.display()),
        ))
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            Box::new(Diagnostic::error(
                DiagnosticCode::from_static("E03006"),
                Span::new(dir.display().to_string(), 1, 1, ByteRange::new(0, 0)),
                format!("failed to read directory entry: {err}"),
            ))
        })?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_dir() {
            if matches!(name_str.as_ref(), "target" | ".git") {
                continue;
            }
            walk_emet_dir(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "emet") {
            out.insert(path);
        }
    }
    Ok(())
}

fn lower_frozen_tree(
    module: Arc<Module>,
    val: &FrozenVal,
    golden_opts: &GoldenOptions,
) -> Result<TestTree, String> {
    let FrozenVal::Data {
        type_name,
        ctor_name,
        fields,
        ..
    } = val
    else {
        return Err("expected TestTree value".to_owned());
    };
    if type_name != "TestTree" {
        return Err(format!("expected TestTree, found `{type_name}`"));
    }

    match (ctor_name.as_str(), fields.as_slice()) {
        ("Group", [FrozenVal::String(name), FrozenVal::List(children)]) => {
            let mut lowered = Vec::with_capacity(children.len());
            for child in children {
                lowered.push(lower_frozen_tree(Arc::clone(&module), child, golden_opts)?);
            }
            Ok(TestTree::group(name.clone(), lowered))
        }
        ("SingleTest", [FrozenVal::String(name), FrozenVal::String(kind), body_fn]) => {
            let effect_class = if kind == "host" {
                TestEffectClass::HostEffects
            } else {
                TestEffectClass::PureDeterministic
            };
            let body = body_fn.clone();
            let m = Arc::clone(&module);
            Ok(TestTree::single_test(
                name.clone(),
                effect_class,
                move |ctx| {
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        ..EvalConfig::default()
                    };
                    let host_owned = (ctx.effect_class == TestEffectClass::HostEffects)
                        .then(RuntimeHostHandler::new);
                    let host_ref = host_owned
                        .as_ref()
                        .map(|h| h as &dyn crate::eval::HostEffectHandler);
                    invoke_frozen_callable(&m, &body, vec![FrozenVal::Unit], &cfg, host_ref)
                        .map(|_| ())
                        .map_err(|d| d.message().to_owned())
                },
            ))
        }
        ("Before", [setup_fn, tree_fn]) => {
            let m_acq = Arc::clone(&module);
            let m_build = Arc::clone(&module);
            let setup = setup_fn.clone();
            let tree_builder = tree_fn.clone();
            let gopts = golden_opts.clone();
            let spec = ResourceSpec::try_new(
                move || {
                    let (val, _) = invoke_frozen_callable(
                        &m_acq,
                        &setup,
                        vec![FrozenVal::Unit],
                        &EvalConfig::default(),
                        None,
                    )
                    .map_err(|d| d.message().to_owned())?;
                    Ok(val)
                },
                |_| {},
            );
            Ok(TestTree::with_resource(
                spec,
                move |res: &FrozenVal| match invoke_frozen_callable(
                    &m_build,
                    &tree_builder,
                    vec![res.clone()],
                    &EvalConfig::default(),
                    None,
                ) {
                    Ok((sub_tree_val, _)) => {
                        lower_frozen_tree(Arc::clone(&m_build), &sub_tree_val, &gopts)
                            .unwrap_or_else(|e| {
                                TestTree::single_test(
                                    "before_error",
                                    TestEffectClass::PureDeterministic,
                                    move |_| Err(e.clone()),
                                )
                            })
                    }
                    Err(d) => {
                        let msg = d.message().to_owned();
                        TestTree::single_test(
                            "before_error",
                            TestEffectClass::PureDeterministic,
                            move |_| Err(msg.clone()),
                        )
                    }
                },
            ))
        }
        ("Around", [wrap_fn, body_fn]) => {
            let m = Arc::clone(&module);
            let wrap = wrap_fn.clone();
            let body = body_fn.clone();
            Ok(TestTree::single_test(
                "around",
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        ..EvalConfig::default()
                    };
                    invoke_frozen_callable(&m, &wrap, vec![body.clone()], &cfg, None)
                        .map(|_| ())
                        .map_err(|d| d.message().to_owned())
                },
            ))
        }
        ("WithResource", [acq_fn, rel_fn, tree_fn]) => {
            let m_acq = Arc::clone(&module);
            let m_rel = Arc::clone(&module);
            let m_build = Arc::clone(&module);
            let acq = acq_fn.clone();
            let rel = rel_fn.clone();
            let tb = tree_fn.clone();
            let gopts = golden_opts.clone();
            let spec = ResourceSpec::try_new(
                move || {
                    invoke_frozen_callable(
                        &m_acq,
                        &acq,
                        vec![FrozenVal::Unit],
                        &EvalConfig::default(),
                        None,
                    )
                    .map(|(v, _)| v)
                    .map_err(|d| d.message().to_owned())
                },
                move |res: &FrozenVal| {
                    let _ = invoke_frozen_callable(
                        &m_rel,
                        &rel,
                        vec![res.clone()],
                        &EvalConfig::default(),
                        None,
                    );
                },
            );
            Ok(TestTree::with_resource(
                spec,
                move |res: &FrozenVal| match invoke_frozen_callable(
                    &m_build,
                    &tb,
                    vec![res.clone()],
                    &EvalConfig::default(),
                    None,
                ) {
                    Ok((sub, _)) => lower_frozen_tree(Arc::clone(&m_build), &sub, &gopts)
                        .unwrap_or_else(|e| {
                            TestTree::single_test(
                                "resource_error",
                                TestEffectClass::PureDeterministic,
                                move |_| Err(e.clone()),
                            )
                        }),
                    Err(d) => {
                        let msg = d.message().to_owned();
                        TestTree::single_test(
                            "resource_error",
                            TestEffectClass::PureDeterministic,
                            move |_| Err(msg.clone()),
                        )
                    }
                },
            ))
        }
        (
            "After",
            [
                FrozenVal::Data { ctor_name: dc, .. },
                FrozenVal::String(pat),
                inner,
            ],
        ) => {
            let dep_type = if dc == "AllSucceed" {
                DependencyType::AllSucceed
            } else {
                DependencyType::AllFinish
            };
            let sub = lower_frozen_tree(module, inner, golden_opts)?;
            Ok(TestTree::after(
                dep_type,
                AfterScope::Pattern(pat.clone()),
                sub,
            ))
        }
        ("Prop", [count_v, FrozenVal::String(name), gen_val, prop_fn]) => {
            let count = frozen_to_u64(count_v)? as usize;
            let generator = frozen_to_gen(Arc::clone(&module), gen_val)?;
            let m = Arc::clone(&module);
            let prop = prop_fn.clone();
            Ok(TestTree::single_test(
                name.clone(),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        ..EvalConfig::default()
                    };
                    let outcome = check_prop(count, ctx.seed, &generator, |sample| {
                        invoke_frozen_callable(&m, &prop, vec![sample.clone()], &cfg, None)
                            .map(|_| ())
                            .map_err(|d| d.message().to_owned())
                    });
                    match outcome {
                        PropOutcome::Passed { .. } => Ok(()),
                        PropOutcome::Falsified {
                            tests_run,
                            shrink_steps,
                            initial_value,
                            shrunk_value,
                            failure_message,
                        } => Err(format!(
                            "falsified after {tests_run} test(s) and {shrink_steps} shrink(s):\n  initial: {}\n  minimal: {}\n  reason:  {failure_message}",
                            show_frozen_val(&initial_value),
                            show_frozen_val(&shrunk_value),
                        )),
                    }
                },
            ))
        }
        (
            "Exhaustive",
            [
                depth_v,
                FrozenVal::String(name),
                FrozenVal::List(tiers),
                prop_fn,
            ],
        ) => {
            let depth = frozen_to_u64(depth_v)? as usize;
            let m = Arc::clone(&module);
            let tiers_owned = tiers.clone();
            let prop = prop_fn.clone();
            Ok(TestTree::single_test(
                name.clone(),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        ..EvalConfig::default()
                    };
                    for tier in tiers_owned.iter().take(depth.saturating_add(1)) {
                        let FrozenVal::List(items) = tier else {
                            return Err("malformed tier in exhaustive test".to_owned());
                        };
                        for item in items {
                            if let Err(diag) =
                                invoke_frozen_callable(&m, &prop, vec![item.clone()], &cfg, None)
                            {
                                return Err(format!(
                                    "exhaustive counterexample `{}`: {}",
                                    show_frozen_val(item),
                                    diag.message()
                                ));
                            }
                        }
                    }
                    Ok(())
                },
            ))
        }
        (
            "GoldenFile",
            [
                FrozenVal::String(name),
                FrozenVal::String(ref_p),
                FrozenVal::String(out_p),
                action,
            ],
        ) => {
            let m = Arc::clone(&module);
            let act = action.clone();
            let ref_path = PathBuf::from(ref_p);
            let out_path = PathBuf::from(out_p);
            let gopts = golden_opts.clone();
            let gname = name.clone();
            Ok(TestTree::single_test(
                name.clone(),
                TestEffectClass::HostEffects,
                move |ctx| {
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        ..EvalConfig::default()
                    };
                    let host = RuntimeHostHandler::new();
                    invoke_frozen_callable(&m, &act, vec![FrozenVal::Unit], &cfg, Some(&host))
                        .map_err(|d| d.message().to_owned())?;
                    let actual_bytes = fs::read(&out_path).map_err(|e| {
                        format!("failed to read golden output `{}`: {e}", out_path.display())
                    })?;
                    check_golden_bytes(&gname, &ref_path, Some(&out_path), &actual_bytes, &gopts)
                },
            ))
        }
        ("GoldenString", [FrozenVal::String(name), FrozenVal::String(ref_p), action]) => {
            let m = Arc::clone(&module);
            let act = action.clone();
            let ref_path_str = ref_p.clone();
            let gname = name.clone();
            Ok(TestTree::single_test(
                name.clone(),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    use crate::eval::HostEffectHandler as _;
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        ..EvalConfig::default()
                    };
                    let (val, _) =
                        invoke_frozen_callable(&m, &act, vec![FrozenVal::Unit], &cfg, None)
                            .map_err(|d| d.message().to_owned())?;
                    let FrozenVal::String(actual_str) = val else {
                        return Err("goldenVsString action must return String".to_owned());
                    };
                    let sandbox = DeterministicSandbox::new(ctx.seed);
                    let expected = sandbox
                        .handle_host_effect(
                            "File",
                            "read",
                            &[Value::String(ref_path_str.clone())],
                        )
                        .map_err(|_| {
                            format!(
                                "[E08003] goldenVsString `{gname}` cannot access host path `{ref_path_str}` in PureDeterministic mode; use `goldenVsFile` for host filesystem golden tests"
                            )
                        })?;
                    let Value::String(expected_str) = expected else {
                        return Err("[E08003] invalid virtual golden payload".to_owned());
                    };
                    if expected_str == actual_str {
                        Ok(())
                    } else {
                        Err(format!(
                            "[E08003] golden mismatch for `{gname}` ({ref_path_str})"
                        ))
                    }
                },
            ))
        }
        (
            "GoldenStringDiff",
            [
                FrozenVal::String(name),
                FrozenVal::String(ref_p),
                diff_fn,
                action,
            ],
        ) => {
            let m = Arc::clone(&module);
            let act = action.clone();
            let df = diff_fn.clone();
            let ref_path_str = ref_p.clone();
            let gname = name.clone();
            Ok(TestTree::single_test(
                name.clone(),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    use crate::eval::HostEffectHandler as _;
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        ..EvalConfig::default()
                    };
                    let (val, _) =
                        invoke_frozen_callable(&m, &act, vec![FrozenVal::Unit], &cfg, None)
                            .map_err(|d| d.message().to_owned())?;
                    let FrozenVal::String(actual_str) = val else {
                        return Err("goldenVsStringDiff action must return String".to_owned());
                    };
                    let sandbox = DeterministicSandbox::new(ctx.seed);
                    let expected = sandbox
                        .handle_host_effect(
                            "File",
                            "read",
                            &[Value::String(ref_path_str.clone())],
                        )
                        .map_err(|_| {
                            format!(
                                "[E08003] goldenVsStringDiff `{gname}` cannot access host path `{ref_path_str}` in PureDeterministic mode; use `goldenVsFile` for host filesystem golden tests"
                            )
                        })?;
                    let Value::String(expected_str) = expected else {
                        return Err("[E08003] invalid virtual golden payload".to_owned());
                    };
                    if expected_str == actual_str {
                        Ok(())
                    } else {
                        let base_err =
                            format!("[E08003] golden mismatch for `{gname}` ({ref_path_str})");
                        if let Ok((FrozenVal::String(custom), _)) = invoke_frozen_callable(
                            &m,
                            &df,
                            vec![
                                FrozenVal::String(expected_str),
                                FrozenVal::String(actual_str),
                            ],
                            &cfg,
                            None,
                        ) {
                            return Err(format!("{base_err}\n{custom}"));
                        }
                        Err(base_err)
                    }
                },
            ))
        }
        ("DocFile", [FrozenVal::String(path)]) => {
            let path_owned = path.clone();
            let fallback_mod = Arc::clone(&module);
            Ok(TestTree::single_test(
                format!("doctest:{path_owned}"),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    use crate::eval::HostEffectHandler as _;
                    let sandbox = DeterministicSandbox::new(ctx.seed);
                    let content = sandbox
                        .handle_host_effect("File", "read", &[Value::String(path_owned.clone())])
                        .map_err(|_| {
                            format!(
                                "[E08004] doctestFile cannot read host path `{path_owned}` in PureDeterministic mode"
                            )
                        })?;
                    let Value::String(src) = content else {
                        return Err("[E08004] invalid virtual doctest payload".to_owned());
                    };
                    let cst = source_to_cst(&src);
                    let cases = extract_doctests_from_cst(&path_owned, &src, &cst);
                    let mut parse_bag = DiagnosticBag::new();
                    let parsed_mod = parse_module(&path_owned, &src, &mut parse_bag)
                        .map(Arc::new)
                        .unwrap_or_else(|| Arc::clone(&fallback_mod));
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        ..EvalConfig::default()
                    };
                    for case in cases {
                        match eval_doctest_expr(&parsed_mod, &case.input_expr, &cfg) {
                            Ok(actual) if actual == case.expected_lines.join("\n") => {}
                            Ok(actual) => {
                                return Err(format_doctest_failure(&case, &src, &actual, false));
                            }
                            Err(bag) => {
                                let txt = format_diagnostics(
                                    &bag,
                                    &SourceMap::new(),
                                    OutputFormat::Human,
                                    false,
                                );
                                return Err(format_doctest_failure(&case, &src, txt.trim(), false));
                            }
                        }
                    }
                    Ok(())
                },
            ))
        }
        (
            "StateMachine",
            [
                FrozenVal::Bool(is_parallel),
                FrozenVal::String(name),
                init,
                FrozenVal::List(cmds),
            ],
        ) => {
            let m = Arc::clone(&module);
            let init_val = init.clone();
            let cmds_owned = cmds.clone();
            let parallel_flag = *is_parallel;
            Ok(TestTree::single_test(
                name.clone(),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    run_frozen_state_machine(&m, parallel_flag, ctx.seed, &init_val, &cmds_owned)
                },
            ))
        }
        _ => Err(format!("unsupported TestTree constructor `{ctor_name}`")),
    }
}

fn run_frozen_state_machine(
    module: &Module,
    is_parallel: bool,
    seed: u64,
    init: &FrozenVal,
    cmds: &[FrozenVal],
) -> Result<(), String> {
    let trials = if is_parallel { 10 } else { 20 };
    let cfg = EvalConfig {
        seed,
        ..EvalConfig::default()
    };
    for trial in 0..trials {
        let mut state = init.clone();
        let mut cur_seed = crate::testing::sandbox::splitmix64(seed ^ (trial as u64 + 1));
        for step in 0..5 {
            cur_seed = crate::testing::sandbox::splitmix64(cur_seed);
            let mut eligible = Vec::new();
            for c in cmds {
                if let FrozenVal::Data { fields, .. } = c
                    && fields.len() == 5
                {
                    let (ok_val, _) =
                        invoke_frozen_callable(module, &fields[1], vec![state.clone()], &cfg, None)
                            .map_err(|d| d.message().to_owned())?;
                    if matches!(ok_val, FrozenVal::Bool(true)) {
                        eligible.push(fields);
                    }
                }
            }
            if eligible.is_empty() {
                break;
            }
            let chosen = eligible[(cur_seed as usize) % eligible.len()];
            let generator = frozen_to_gen(Arc::new(module.clone()), &chosen[2])?;
            let sample = generator.run(step * 20, cur_seed).value;
            let (next_state, _) = invoke_frozen_callable(
                module,
                &chosen[3],
                vec![state.clone(), sample.clone()],
                &cfg,
                None,
            )
            .map_err(|d| d.message().to_owned())?;
            let (exec_ok, _) = invoke_frozen_callable(module, &chosen[4], vec![sample], &cfg, None)
                .map_err(|d| d.message().to_owned())?;
            if !matches!(exec_ok, FrozenVal::Bool(true)) {
                return Err(format!(
                    "state machine command `{}` failed",
                    show_frozen_val(&chosen[0])
                ));
            }
            state = next_state;
        }
    }
    Ok(())
}

fn frozen_to_range(val: &FrozenVal) -> Result<Range, String> {
    let FrozenVal::Data {
        ctor_name, fields, ..
    } = val
    else {
        return Err("expected Range value".to_owned());
    };
    if fields.len() != 3 {
        return Err("malformed Range value".to_owned());
    }
    let o = frozen_to_i64(&fields[0])?;
    let lo = frozen_to_i64(&fields[1])?;
    let hi = frozen_to_i64(&fields[2])?;
    Ok(match ctor_name.as_str() {
        "Constant" => Range::constant(o),
        "ConstantFrom" => Range::constant_from(o, lo, hi),
        "Linear" => Range::linear(lo, hi),
        _ => Range::linear_from(o, lo, hi),
    })
}

fn frozen_to_gen(module: Arc<Module>, val: &FrozenVal) -> Result<Gen<FrozenVal>, String> {
    let FrozenVal::Data {
        ctor_name, fields, ..
    } = val
    else {
        return Err("expected Gen value".to_owned());
    };
    match (ctor_name.as_str(), fields.as_slice()) {
        ("Int", [r]) => {
            let range = frozen_to_range(r)?;
            Ok(Gen::int(range).map(|v| FrozenVal::Int(BigInt::from_i64(*v))))
        }
        ("Nat", [r]) => {
            let range = frozen_to_range(r)?;
            Ok(Gen::nat(range).map(|v| FrozenVal::Nat(BigNat::from_u64(*v))))
        }
        ("Bool", []) => Ok(Gen::bool().map(|v| FrozenVal::Bool(*v))),
        ("Char", [FrozenVal::Char(lo), FrozenVal::Char(hi)]) => {
            Ok(Gen::char(*lo, *hi).map(|v| FrozenVal::Char(*v)))
        }
        ("String", [r, cg]) => {
            let range = frozen_to_range(r)?;
            let char_gen = frozen_to_gen(module, cg)?.map(|fv| match fv {
                FrozenVal::Char(c) => *c,
                _ => 'a',
            });
            Ok(Gen::string(range, char_gen).map(|s| FrozenVal::String(s.clone())))
        }
        ("List", [r, g]) => {
            let range = frozen_to_range(r)?;
            let inner = frozen_to_gen(module, g)?;
            Ok(Gen::list(range, inner).map(|xs| FrozenVal::List(xs.clone())))
        }
        ("Maybe", [g]) => {
            let inner = frozen_to_gen(module, g)?;
            Ok(Gen::maybe(inner).map(|opt| match opt {
                Some(v) => FrozenVal::Data {
                    type_name: "Maybe".to_owned(),
                    ctor_name: "Just".to_owned(),
                    type_module: None,
                    fields: vec![v.clone()],
                    field_names: None,
                },
                None => FrozenVal::Data {
                    type_name: "Maybe".to_owned(),
                    ctor_name: "Nothing".to_owned(),
                    type_module: None,
                    fields: Vec::new(),
                    field_names: None,
                },
            }))
        }
        ("Either", [ga, gb]) => {
            let gen_a = frozen_to_gen(Arc::clone(&module), ga)?;
            let gen_b = frozen_to_gen(module, gb)?;
            Ok(Gen::bool().bind(move |is_right| {
                if *is_right {
                    gen_b.clone().map(|b| FrozenVal::Data {
                        type_name: "Either".to_owned(),
                        ctor_name: "Right".to_owned(),
                        type_module: None,
                        fields: vec![b.clone()],
                        field_names: None,
                    })
                } else {
                    gen_a.clone().map(|a| FrozenVal::Data {
                        type_name: "Either".to_owned(),
                        ctor_name: "Left".to_owned(),
                        type_module: None,
                        fields: vec![a.clone()],
                        field_names: None,
                    })
                }
            }))
        }
        ("Tuple", [ga, gb]) => {
            let gen_a = frozen_to_gen(Arc::clone(&module), ga)?;
            let gen_b = frozen_to_gen(module, gb)?;
            Ok(Gen::tuple(gen_a, gen_b).map(|(a, b)| FrozenVal::Tuple(vec![a.clone(), b.clone()])))
        }
        ("Constant", [x]) => Ok(Gen::constant(x.clone())),
        ("Element", [FrozenVal::List(xs)]) => {
            if xs.is_empty() {
                Err("Test.Prop.element requires non-empty list".to_owned())
            } else {
                Ok(Gen::element(xs.clone()))
            }
        }
        ("Choose", [lo_v, hi_v]) => {
            let lo = frozen_to_i64(lo_v)?;
            let hi = frozen_to_i64(hi_v)?;
            Ok(Gen::choose(lo, hi).map(|v| FrozenVal::Int(BigInt::from_i64(*v))))
        }
        ("Map", [f, inner]) => {
            let f_owned = f.clone();
            let m = Arc::clone(&module);
            let inner_gen = frozen_to_gen(module, inner)?;
            Ok(inner_gen.map(move |v| {
                invoke_frozen_callable(&m, &f_owned, vec![v.clone()], &EvalConfig::default(), None)
                    .map_or(FrozenVal::Unit, |(out, _)| out)
            }))
        }
        ("Bind", [inner, f]) => {
            let f_owned = f.clone();
            let m = Arc::clone(&module);
            let inner_gen = frozen_to_gen(Arc::clone(&module), inner)?;
            Ok(inner_gen.bind(move |v| {
                match invoke_frozen_callable(
                    &m,
                    &f_owned,
                    vec![v.clone()],
                    &EvalConfig::default(),
                    None,
                ) {
                    Ok((next_g, _)) => frozen_to_gen(Arc::clone(&m), &next_g)
                        .unwrap_or_else(|_| Gen::constant(FrozenVal::Unit)),
                    Err(_) => Gen::constant(FrozenVal::Unit),
                }
            }))
        }
        ("Filter", [p, inner]) => {
            let p_owned = p.clone();
            let m = Arc::clone(&module);
            let inner_gen = frozen_to_gen(module, inner)?;
            Ok(inner_gen.filter(move |v| {
                invoke_frozen_callable(&m, &p_owned, vec![v.clone()], &EvalConfig::default(), None)
                    .is_ok_and(|(res, _)| matches!(res, FrozenVal::Bool(true)))
            }))
        }
        _ => Err(format!("unsupported Gen constructor `{ctor_name}`")),
    }
}

fn frozen_to_i64(val: &FrozenVal) -> Result<i64, String> {
    match val {
        FrozenVal::Nat(n) => n
            .to_u64()
            .and_then(|v| i64::try_from(v).ok())
            .ok_or_else(|| "integer out of i64 range".to_owned()),
        FrozenVal::Int(i) => {
            let mag = i
                .magnitude()
                .to_u64()
                .and_then(|v| i64::try_from(v).ok())
                .ok_or_else(|| "integer out of i64 range".to_owned())?;
            Ok(if i.is_neg() { -mag } else { mag })
        }
        _ => Err("expected integer value".to_owned()),
    }
}

fn frozen_to_u64(val: &FrozenVal) -> Result<u64, String> {
    match val {
        FrozenVal::Nat(n) => n.to_u64().ok_or_else(|| "Nat out of u64 range".to_owned()),
        FrozenVal::Int(i) if !i.is_neg() => i
            .magnitude()
            .to_u64()
            .ok_or_else(|| "Int out of u64 range".to_owned()),
        _ => Err("expected non-negative integer".to_owned()),
    }
}
