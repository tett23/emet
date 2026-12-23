//! Bridge between `.emet` source modules / `emet.toml` projects and the
//! unified `TestTree` runner (ADR 0008).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::diagnostic::{
    ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, OutputFormat, SourceLineIndex, SourceMap,
    Span, format_diagnostics, should_use_color_for_stderr,
};
use crate::eval::{
    EvalConfig, EvalUnit, FrozenVal, TestTreeSites, Value, clear_unit_program, eval_unit_doctest,
    eval_unit_test_tree, invoke_unit_callable, invoke_unit_test_tree, show_frozen_val,
    take_haskell_failure,
};
use crate::manifest::{EmetManifest, find_manifest_root};
use crate::numeric::{BigInt, BigNat};
use crate::profiler::{
    EvalProfile, ProfileMode, ProfileTimer, TestCaseProfileEntry, TestRunProfile, measure_opt_us,
    write_profile_stderr,
};
use crate::runtime::RuntimeHostHandler;
use crate::syntax::{Decl, parse_module};
use crate::testing::doc::{extract_doctests_from_cst, format_doctest_failure, source_to_cst};
use crate::testing::golden::{GoldenOptions, check_golden_bytes};
use crate::testing::project::{TestFile, load_test_files};
use crate::testing::prop::{Gen, PropOutcome, Range, check_prop_with_failure};
use crate::testing::runner::{
    TestConfig, TestOutputFormat, TestReport, run_test_tree_with_metadata,
};
use crate::testing::sandbox::DeterministicSandbox;
use crate::testing::tree::{
    AfterScope, DependencyType, ResourceSpec, TestEffectClass, TestFailure, TestMetadata,
    TestResult, TestTree,
};
use crate::typesys::{ResolvedClassSites, test_tree_binding_names};

/// Outcome of running `emet test` across one or more `.emet` paths or a project.
#[derive(Debug, Clone)]
pub struct EmetTestRunOutcome {
    pub report: Option<TestReport>,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

struct TestSource {
    path: String,
    text: Arc<String>,
    lines: SourceLineIndex,
    quiet_stdout: bool,
    metadata: Arc<TestMetadata>,
}

impl TestSource {
    fn span(&self, range: ByteRange) -> Span {
        self.lines
            .span(&self.path, &self.text, range.start, range.end)
    }

    fn failure(&self, diagnostic: Diagnostic) -> Box<TestFailure> {
        let evidence = diagnostic.test_evidence();
        let location = evidence
            .and_then(|item| item.range)
            .map(|range| self.span(range));
        let assertion = evidence.and_then(|item| item.assertion.clone());
        let code = assertion.is_none().then(|| diagnostic.code());
        let (expected, actual) = assertion.unzip();
        Box::new(TestFailure {
            message: failure_text(&diagnostic),
            cause: None,
            location,
            code,
            expected,
            actual,
            counterexample: None,
        })
    }

    fn host_handler(&self) -> RuntimeHostHandler {
        let host = RuntimeHostHandler::new();
        if self.quiet_stdout {
            host.without_stdout()
        } else {
            host
        }
    }
}

fn is_haskell_failure(diagnostic: &Diagnostic) -> bool {
    diagnostic.code().as_str() == "E08007"
}

/// The message of a test that failed with `diagnostic`.
fn failure_text(diagnostic: &Diagnostic) -> String {
    match diagnostic.help() {
        Some(help) if is_haskell_failure(diagnostic) => {
            format!("E08007: {}\nhelp: {help}", diagnostic.message())
        }
        _ => diagnostic.message().to_owned(),
    }
}

/// Runs `body`, whose generators and state models hide failed evaluations, and fails if it
/// evaluated a Haskell name.
fn failing_on_haskell(body: impl FnOnce() -> TestResult) -> TestResult {
    let _ = take_haskell_failure();
    let result = body();
    match take_haskell_failure() {
        Some(diagnostic) => Err(Box::new(TestFailure {
            message: failure_text(&diagnostic),
            code: Some(diagnostic.code()),
            ..TestFailure::default()
        })),
        None => result,
    }
}

fn package_relative_path(path: &Path) -> String {
    let canonical = crate::vfs::canonicalize_normalized(path)
        .unwrap_or_else(|_| crate::vfs::normalize_fs_path(path));
    let root = find_manifest_root(path).ok().or_else(|| {
        std::env::current_dir()
            .ok()
            .map(|p| crate::vfs::normalize_fs_path(&p))
    });
    let relative = root
        .as_deref()
        .and_then(|dir| canonical.strip_prefix(dir).ok())
        .or_else(|| (!path.is_absolute()).then_some(path))
        .or_else(|| path.file_name().map(Path::new))
        .unwrap_or(path);
    crate::vfs::display_path_slashes(relative)
}

/// Discovers `.emet` files, compiles and typechecks them, builds a unified
/// [`TestTree`] (covering `TestTree` declarations and `-- >>>` doctests), and
/// runs them via [`run_test_tree`].
#[must_use]
pub fn run_emet_tests(paths: &[PathBuf], config: &TestConfig) -> EmetTestRunOutcome {
    let profile_mode = ProfileMode::from_flags(config.profile, config.profile_json);
    let total_timer = profile_mode.is_enabled().then(ProfileTimer::start);
    let mut test_prof = profile_mode.is_enabled().then(|| TestRunProfile {
        list_only: config.list_only,
        ..TestRunProfile::default()
    });
    let eval_acc: Option<Arc<Mutex<EvalProfile>>> = profile_mode
        .is_enabled()
        .then(|| Arc::new(Mutex::new(EvalProfile::default())));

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

    let files = match measure_opt_us(test_prof.as_mut().map(|p| &mut p.discovery_us), || {
        collect_emet_files(paths)
    }) {
        Ok(f) => without_repeated_files(f),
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

    if let Some(p) = test_prof.as_mut() {
        p.files_count = files.len();
    }

    if files.is_empty() {
        let report = TestReport {
            seed: effective_cfg.seed,
            jobs: effective_cfg.jobs,
            results: Vec::new(),
        };
        let stdout = match effective_cfg.format {
            TestOutputFormat::Human => "No tests found.\n".to_owned(),
            format => report.render(format),
        };
        let mut stderr_buf = Vec::new();
        if let (Some(t), Some(mut p)) = (total_timer, test_prof) {
            p.total_us = t.elapsed_us();
            p.eval = eval_acc.and_then(|m| m.lock().ok().map(|g| g.clone()));
            write_profile_stderr(profile_mode, &p, &mut stderr_buf);
        }
        return EmetTestRunOutcome {
            report: Some(report),
            stdout,
            stderr: String::from_utf8(stderr_buf).unwrap_or_default(),
            exit_code: 0,
        };
    }

    let metadata = Arc::new(TestMetadata::default());
    let mut file_trees = Vec::new();
    let test_files = load_test_files(&files, &mut sources, &mut compile_bag, test_prof.as_mut());
    for TestFile { path, source, unit } in test_files {
        let display_path = crate::vfs::display_path_slashes(&path);
        let arc_src = Arc::new(source);
        let test_source = Arc::new(TestSource {
            path: package_relative_path(&path),
            text: Arc::clone(&arc_src),
            lines: SourceLineIndex::new(&arc_src),
            quiet_stdout: effective_cfg.format == TestOutputFormat::Ai,
            metadata: Arc::clone(&metadata),
        });
        let mut children = Vec::new();

        let tree_timer = test_prof.as_ref().map(|_| ProfileTimer::start());
        let eval_cfg = EvalConfig {
            seed: effective_cfg.seed,
            enable_profiling: profile_mode.is_enabled(),
            ..EvalConfig::default()
        };
        for binding in test_tree_binding_names(&unit.entry) {
            let binding_range = unit
                .entry
                .decls
                .iter()
                .find_map(|decl| match &decl.node {
                    Decl::FunEq(eq) if eq.name == binding => Some(decl.span),
                    _ => None,
                })
                .unwrap_or(ByteRange::new(0, 0));
            match eval_unit_test_tree(&unit, &binding, &eval_cfg) {
                Ok(((frozen, sites), stats)) => {
                    if let (Some(acc), Some(ep)) = (&eval_acc, &stats.profile)
                        && let Ok(mut g) = acc.lock()
                    {
                        g.merge_from(ep);
                    }
                    match lower_frozen_tree(
                        Arc::clone(&unit),
                        &frozen,
                        &sites,
                        &effective_cfg.golden,
                        eval_acc.as_ref(),
                        &test_source,
                        binding_range,
                    ) {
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
                Err(d) if is_haskell_failure(&d) => {
                    let position = test_source.span(binding_range);
                    let span = Span {
                        file: display_path.clone(),
                        ..position
                    };
                    let mut located = Diagnostic::error(d.code(), span, d.message());
                    if let Some(help) = d.help() {
                        located = located.with_help(help);
                    }
                    compile_bag.push(located);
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
                        let m = Arc::clone(&unit);
                        let s = Arc::clone(&arc_src);
                        let doc_eval_acc = eval_acc.clone();
                        let label = format!("line_{}", case.line);
                        let location =
                            Span::new(&test_source.path, case.line, case.column, case.range);
                        let tree = metadata.single_test(
                            label,
                            TestEffectClass::PureDeterministic,
                            move |ctx| {
                                let cfg = EvalConfig {
                                    seed: ctx.seed,
                                    enable_profiling: doc_eval_acc.is_some(),
                                    ..EvalConfig::default()
                                };
                                let actual = match eval_unit_doctest(&m, &case.input_expr, &cfg) {
                                    Ok((out, stats)) => {
                                        if let (Some(acc), Some(ep)) =
                                            (&doc_eval_acc, &stats.profile)
                                            && let Ok(mut g) = acc.lock()
                                        {
                                            g.merge_from(ep);
                                        }
                                        out
                                    }
                                    Err(bag) => {
                                        let diag_txt = format_diagnostics(
                                            &bag,
                                            &SourceMap::new(),
                                            OutputFormat::Human,
                                            false,
                                        );
                                        return Err(Box::new(TestFailure {
                                            message: format_doctest_failure(
                                                &case,
                                                &s,
                                                diag_txt.trim(),
                                                false,
                                            ),
                                            code: bag.resolve().first().map(Diagnostic::code),
                                            ..TestFailure::default()
                                        }));
                                    }
                                };
                                let expected = case.expected_lines.join("\n");
                                if actual == expected {
                                    Ok(())
                                } else {
                                    Err(Box::new(TestFailure {
                                        message: format_doctest_failure(&case, &s, &actual, false),
                                        code: Some(DiagnosticCode::from_static("E08004")),
                                        expected: Some(expected),
                                        actual: Some(actual),
                                        ..TestFailure::default()
                                    }))
                                }
                            },
                        );
                        metadata.register(tree, location)
                    })
                    .collect();
                children.push(TestTree::group("doctest", doc_trees));
            }
        }
        if let (Some(t), Some(p)) = (tree_timer, test_prof.as_mut()) {
            p.tree_build_us = p.tree_build_us.saturating_add(t.elapsed_us());
        }

        if !children.is_empty() {
            if children.len() == 1 {
                file_trees.push(children.pop().expect("len 1"));
            } else {
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("module")
                    .to_owned();
                file_trees.push(TestTree::group(stem, children));
            }
        }
    }

    clear_unit_program();

    if compile_bag.has_errors(false) {
        let diag_fmt = match effective_cfg.format {
            TestOutputFormat::Human | TestOutputFormat::Ai => OutputFormat::Human,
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

    let exec_res = measure_opt_us(test_prof.as_mut().map(|p| &mut p.execution_us), || {
        run_test_tree_with_metadata(&root_tree, &effective_cfg, Some(&metadata))
    });
    clear_unit_program();
    match exec_res {
        Ok((report, locations)) => {
            let stdout = if effective_cfg.list_only {
                let mut out = String::new();
                for res in &report.results {
                    out.push_str(&res.test_id);
                    out.push('\n');
                }
                out
            } else if effective_cfg.format == TestOutputFormat::Ai {
                report.render_ai(&locations, &metadata.take_failures())
            } else {
                report.render(effective_cfg.format)
            };
            let exit_code = if effective_cfg.list_only {
                0
            } else {
                report.exit_code()
            };
            let mut stderr_buf = Vec::new();
            if let (Some(t), Some(mut p)) = (total_timer, test_prof) {
                p.cases_count = report.results.len();
                p.passed_count = report.passed_count();
                p.failed_count = report.failed_count();
                p.skipped_count = report.skipped_count();
                p.case_timings = report
                    .results
                    .iter()
                    .map(|r| TestCaseProfileEntry {
                        test_id: r.test_id.clone(),
                        outcome: r.outcome.as_str().to_owned(),
                        duration_us: r.duration_us,
                    })
                    .collect();
                p.total_us = t.elapsed_us();
                p.eval = eval_acc.and_then(|m| m.lock().ok().map(|g| g.clone()));
                write_profile_stderr(profile_mode, &p, &mut stderr_buf);
            }
            EmetTestRunOutcome {
                report: Some(report),
                stdout,
                stderr: String::from_utf8(stderr_buf).unwrap_or_default(),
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
                    Span::new(
                        crate::vfs::display_path_slashes(p),
                        1,
                        1,
                        ByteRange::new(0, 0),
                    ),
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

/// Drops the later ones of paths that name the same file.
fn without_repeated_files(files: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    files
        .into_iter()
        .filter(|file| {
            seen.insert(crate::vfs::canonicalize_normalized(file).unwrap_or_else(|_| file.clone()))
        })
        .collect()
}

fn walk_emet_dir(dir: &Path, out: &mut BTreeSet<PathBuf>) -> Result<(), Box<Diagnostic>> {
    let entries = fs::read_dir(dir).map_err(|err| {
        Box::new(Diagnostic::error(
            DiagnosticCode::from_static("E03006"),
            Span::new(
                crate::vfs::display_path_slashes(dir),
                1,
                1,
                ByteRange::new(0, 0),
            ),
            format!("failed to read directory `{}`: {err}", dir.display()),
        ))
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            Box::new(Diagnostic::error(
                DiagnosticCode::from_static("E03006"),
                Span::new(
                    crate::vfs::display_path_slashes(dir),
                    1,
                    1,
                    ByteRange::new(0, 0),
                ),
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

fn merge_eval_stats(acc: Option<&Arc<Mutex<EvalProfile>>>, stats: &crate::eval::EvalStats) {
    if let (Some(acc), Some(ep)) = (acc, &stats.profile)
        && let Ok(mut g) = acc.lock()
    {
        g.merge_from(ep);
    }
}

fn lower_frozen_tree(
    unit: Arc<EvalUnit>,
    val: &FrozenVal,
    sites: &TestTreeSites,
    golden_opts: &GoldenOptions,
    eval_acc: Option<&Arc<Mutex<EvalProfile>>>,
    test_source: &Arc<TestSource>,
    binding_range: ByteRange,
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

    let range = sites.registration.unwrap_or(binding_range);
    let registration = test_source.span(range);
    let result = match (ctor_name.as_str(), fields.as_slice()) {
        ("Group", [FrozenVal::String(name), FrozenVal::List(children)]) => {
            let mut lowered = Vec::with_capacity(children.len());
            let fallback = TestTreeSites::default();
            for (index, child) in children.iter().enumerate() {
                lowered.push(lower_frozen_tree(
                    Arc::clone(&unit),
                    child,
                    sites.children.get(index).unwrap_or(&fallback),
                    golden_opts,
                    eval_acc,
                    test_source,
                    range,
                )?);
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
            let m = Arc::clone(&unit);
            let acc = eval_acc.cloned();
            let source = Arc::clone(test_source);
            Ok(test_source
                .metadata
                .single_test(name.clone(), effect_class, move |ctx| {
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        enable_profiling: acc.is_some(),
                        ..EvalConfig::default()
                    };
                    let host_owned = (ctx.effect_class == TestEffectClass::HostEffects)
                        .then(|| source.host_handler());
                    let host_ref = host_owned
                        .as_ref()
                        .map(|h| h as &dyn crate::eval::HostEffectHandler);
                    let (_, stats) =
                        invoke_unit_callable(&m, &body, vec![FrozenVal::Unit], &cfg, host_ref)
                            .map_err(|diagnostic| source.failure(diagnostic))?;
                    merge_eval_stats(acc.as_ref(), &stats);
                    Ok(())
                }))
        }
        ("Before", [setup_fn, tree_fn]) => {
            let m_acq = Arc::clone(&unit);
            let m_build = Arc::clone(&unit);
            let setup = setup_fn.clone();
            let tree_builder = tree_fn.clone();
            let gopts = golden_opts.clone();
            let acc_acq = eval_acc.cloned();
            let acc_build = eval_acc.cloned();
            let source = Arc::clone(test_source);
            let spec = ResourceSpec::try_new(
                move || {
                    let cfg = EvalConfig {
                        enable_profiling: acc_acq.is_some(),
                        ..EvalConfig::default()
                    };
                    let (val, stats) =
                        invoke_unit_callable(&m_acq, &setup, vec![FrozenVal::Unit], &cfg, None)
                            .map_err(|d| failure_text(&d))?;
                    merge_eval_stats(acc_acq.as_ref(), &stats);
                    Ok(val)
                },
                |_| {},
            );
            Ok(TestTree::with_resource(spec, move |res: &FrozenVal| {
                let cfg = EvalConfig {
                    enable_profiling: acc_build.is_some(),
                    ..EvalConfig::default()
                };
                match invoke_unit_test_tree(&m_build, &tree_builder, vec![res.clone()], &cfg) {
                    Ok(((sub_tree_val, sites), stats)) => {
                        merge_eval_stats(acc_build.as_ref(), &stats);
                        lower_frozen_tree(
                            Arc::clone(&m_build),
                            &sub_tree_val,
                            &sites,
                            &gopts,
                            acc_build.as_ref(),
                            &source,
                            range,
                        )
                        .unwrap_or_else(|e| {
                            TestTree::single_test(
                                "before_error",
                                TestEffectClass::PureDeterministic,
                                move |_| Err(e.clone()),
                            )
                        })
                    }
                    Err(d) => {
                        let msg = failure_text(&d);
                        TestTree::single_test(
                            "before_error",
                            TestEffectClass::PureDeterministic,
                            move |_| Err(msg.clone()),
                        )
                    }
                }
            }))
        }
        ("Around", [wrap_fn, body_fn]) => {
            let m = Arc::clone(&unit);
            let wrap = wrap_fn.clone();
            let body = body_fn.clone();
            let acc = eval_acc.cloned();
            let source = Arc::clone(test_source);
            Ok(test_source.metadata.single_test(
                "around",
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        enable_profiling: acc.is_some(),
                        ..EvalConfig::default()
                    };
                    let (_, stats) =
                        invoke_unit_callable(&m, &wrap, vec![body.clone()], &cfg, None)
                            .map_err(|diagnostic| source.failure(diagnostic))?;
                    merge_eval_stats(acc.as_ref(), &stats);
                    Ok(())
                },
            ))
        }
        ("WithResource", [acq_fn, rel_fn, tree_fn]) => {
            let m_acq = Arc::clone(&unit);
            let m_rel = Arc::clone(&unit);
            let m_build = Arc::clone(&unit);
            let acq = acq_fn.clone();
            let rel = rel_fn.clone();
            let tb = tree_fn.clone();
            let gopts = golden_opts.clone();
            let acc_acq = eval_acc.cloned();
            let acc_rel = eval_acc.cloned();
            let acc_build = eval_acc.cloned();
            let source = Arc::clone(test_source);
            let spec = ResourceSpec::try_new(
                move || {
                    let cfg = EvalConfig {
                        enable_profiling: acc_acq.is_some(),
                        ..EvalConfig::default()
                    };
                    let (v, stats) =
                        invoke_unit_callable(&m_acq, &acq, vec![FrozenVal::Unit], &cfg, None)
                            .map_err(|d| failure_text(&d))?;
                    merge_eval_stats(acc_acq.as_ref(), &stats);
                    Ok(v)
                },
                move |res: &FrozenVal| {
                    let cfg = EvalConfig {
                        enable_profiling: acc_rel.is_some(),
                        ..EvalConfig::default()
                    };
                    if let Ok((_, stats)) =
                        invoke_unit_callable(&m_rel, &rel, vec![res.clone()], &cfg, None)
                    {
                        merge_eval_stats(acc_rel.as_ref(), &stats);
                    }
                },
            );
            Ok(TestTree::with_resource(spec, move |res: &FrozenVal| {
                let cfg = EvalConfig {
                    enable_profiling: acc_build.is_some(),
                    ..EvalConfig::default()
                };
                match invoke_unit_test_tree(&m_build, &tb, vec![res.clone()], &cfg) {
                    Ok(((sub, sites), stats)) => {
                        merge_eval_stats(acc_build.as_ref(), &stats);
                        lower_frozen_tree(
                            Arc::clone(&m_build),
                            &sub,
                            &sites,
                            &gopts,
                            acc_build.as_ref(),
                            &source,
                            range,
                        )
                        .unwrap_or_else(|e| {
                            TestTree::single_test(
                                "resource_error",
                                TestEffectClass::PureDeterministic,
                                move |_| Err(e.clone()),
                            )
                        })
                    }
                    Err(d) => {
                        let msg = failure_text(&d);
                        TestTree::single_test(
                            "resource_error",
                            TestEffectClass::PureDeterministic,
                            move |_| Err(msg.clone()),
                        )
                    }
                }
            }))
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
            let fallback = TestTreeSites::default();
            let sub = lower_frozen_tree(
                unit,
                inner,
                sites.children.first().unwrap_or(&fallback),
                golden_opts,
                eval_acc,
                test_source,
                range,
            )?;
            Ok(TestTree::after(
                dep_type,
                AfterScope::Pattern(pat.clone()),
                sub,
            ))
        }
        (
            "AfterAwk",
            [
                FrozenVal::Data { ctor_name: dc, .. },
                FrozenVal::String(expr),
                inner,
            ],
        ) => {
            let dep_type = if dc == "AllSucceed" {
                DependencyType::AllSucceed
            } else {
                DependencyType::AllFinish
            };
            let fallback = TestTreeSites::default();
            let sub = lower_frozen_tree(
                unit,
                inner,
                sites.children.first().unwrap_or(&fallback),
                golden_opts,
                eval_acc,
                test_source,
                range,
            )?;
            Ok(TestTree::after(
                dep_type,
                AfterScope::AwkExpr(expr.clone()),
                sub,
            ))
        }
        ("DependentGroup", [FrozenVal::String(name), FrozenVal::List(children)]) => {
            let mut lowered = Vec::with_capacity(children.len());
            let fallback = TestTreeSites::default();
            for (index, child) in children.iter().enumerate() {
                lowered.push(lower_frozen_tree(
                    Arc::clone(&unit),
                    child,
                    sites.children.get(index).unwrap_or(&fallback),
                    golden_opts,
                    eval_acc,
                    test_source,
                    range,
                )?);
            }
            Ok(TestTree::dependent_test_group(name.clone(), lowered))
        }
        ("InOrderGroup", [FrozenVal::String(name), FrozenVal::List(children)]) => {
            let mut lowered = Vec::with_capacity(children.len());
            let fallback = TestTreeSites::default();
            for (index, child) in children.iter().enumerate() {
                lowered.push(lower_frozen_tree(
                    Arc::clone(&unit),
                    child,
                    sites.children.get(index).unwrap_or(&fallback),
                    golden_opts,
                    eval_acc,
                    test_source,
                    range,
                )?);
            }
            Ok(TestTree::in_order_test_group(name.clone(), lowered))
        }
        ("LocalOption", [FrozenVal::String(key), val, inner]) => {
            let fallback = TestTreeSites::default();
            let sub = lower_frozen_tree(
                unit,
                inner,
                sites.children.first().unwrap_or(&fallback),
                golden_opts,
                eval_acc,
                test_source,
                range,
            )?;
            let opt = match key.as_str() {
                "PropTests" => crate::testing::tree::TestOption::PropTests(
                    frozen_to_u64(val).unwrap_or(100) as usize,
                ),
                "MaxRatio" => crate::testing::tree::TestOption::MaxRatio(
                    frozen_to_u64(val).unwrap_or(10) as usize,
                ),
                "Seed" => {
                    crate::testing::tree::TestOption::Seed(Some(frozen_to_u64(val).unwrap_or(1)))
                }
                "TimeoutMs" => crate::testing::tree::TestOption::TimeoutMs(Some(
                    frozen_to_u64(val).unwrap_or(1000),
                )),
                "GoldenAccept" => crate::testing::tree::TestOption::GoldenAccept(matches!(
                    val,
                    FrozenVal::Bool(true)
                )),
                "GoldenNoCreate" => crate::testing::tree::TestOption::GoldenNoCreate(matches!(
                    val,
                    FrozenVal::Bool(true)
                )),
                other => {
                    crate::testing::tree::TestOption::Custom(other.to_owned(), show_frozen_val(val))
                }
            };
            Ok(TestTree::local_option(opt, sub))
        }
        ("Prop", [count_v, FrozenVal::String(name), gen_val, prop_fn]) => {
            let default_count = frozen_to_u64(count_v)? as usize;
            let generator = frozen_to_gen(Arc::clone(&unit), gen_val)?;
            let m = Arc::clone(&unit);
            let prop = prop_fn.clone();
            let acc = eval_acc.cloned();
            let source = Arc::clone(test_source);
            Ok(test_source.metadata.single_test(
                name.clone(),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    failing_on_haskell(|| {
                    let count = ctx.options.prop_tests.unwrap_or(default_count);
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        enable_profiling: acc.is_some(),
                        ..EvalConfig::default()
                    };
                    let outcome = check_prop_with_failure(
                        count,
                        ctx.seed,
                        &generator,
                        |sample| -> TestResult {
                            let (_, stats) =
                                invoke_unit_callable(&m, &prop, vec![sample.clone()], &cfg, None)
                                    .map_err(|diagnostic| source.failure(diagnostic))?;
                            merge_eval_stats(acc.as_ref(), &stats);
                            Ok(())
                        },
                    );
                    match outcome {
                        PropOutcome::Passed { .. } => Ok(()),
                        PropOutcome::Falsified {
                            tests_run,
                            shrink_steps,
                            initial_value,
                            shrunk_value,
                            failure_message: mut failure,
                        } => {
                            let counterexample = show_frozen_val(&shrunk_value);
                            let cause = std::mem::take(&mut failure.message);
                            failure.message = format!(
                                "falsified after {tests_run} test(s) and {shrink_steps} shrink(s) (--falsify-replay {}):\n  initial: {}\n  minimal: {counterexample}\n  reason:  {cause}",
                                ctx.seed,
                                show_frozen_val(&initial_value),
                            );
                            failure.cause = Some(cause);
                            failure.counterexample = Some(counterexample);
                            Err(failure)
                        }
                    }
                    })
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
            let m = Arc::clone(&unit);
            let tiers_owned = tiers.clone();
            let prop = prop_fn.clone();
            let acc = eval_acc.cloned();
            let source = Arc::clone(test_source);
            Ok(test_source.metadata.single_test(
                name.clone(),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        enable_profiling: acc.is_some(),
                        ..EvalConfig::default()
                    };
                    for tier in tiers_owned.iter().take(depth.saturating_add(1)) {
                        let FrozenVal::List(items) = tier else {
                            return Err("malformed tier in exhaustive test".to_owned().into());
                        };
                        for item in items {
                            match invoke_unit_callable(&m, &prop, vec![item.clone()], &cfg, None) {
                                Ok((_, stats)) => merge_eval_stats(acc.as_ref(), &stats),
                                Err(diag) => {
                                    let mut failure = source.failure(diag);
                                    let counterexample = show_frozen_val(item);
                                    let cause = std::mem::take(&mut failure.message);
                                    failure.message = format!(
                                        "exhaustive counterexample `{counterexample}`: {cause}"
                                    );
                                    failure.cause = Some(cause);
                                    failure.counterexample = Some(counterexample);
                                    return Err(failure);
                                }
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
            let m = Arc::clone(&unit);
            let act = action.clone();
            let ref_path = PathBuf::from(ref_p);
            let out_path = PathBuf::from(out_p);
            let gopts = golden_opts.clone();
            let gname = name.clone();
            let acc = eval_acc.cloned();
            let source = Arc::clone(test_source);
            Ok(TestTree::single_test(
                name.clone(),
                TestEffectClass::HostEffects,
                move |ctx| {
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        enable_profiling: acc.is_some(),
                        ..EvalConfig::default()
                    };
                    let host = source.host_handler();
                    let (_, stats) =
                        invoke_unit_callable(&m, &act, vec![FrozenVal::Unit], &cfg, Some(&host))
                            .map_err(|d| failure_text(&d))?;
                    merge_eval_stats(acc.as_ref(), &stats);
                    let actual_bytes = fs::read(&out_path).map_err(|e| {
                        format!("failed to read golden output `{}`: {e}", out_path.display())
                    })?;
                    let mut effective_gopts = gopts.clone();
                    if let Some(a) = ctx.options.golden_accept {
                        effective_gopts.accept = a;
                    }
                    if let Some(nc) = ctx.options.golden_no_create {
                        effective_gopts.no_create = nc;
                    }
                    check_golden_bytes(
                        &gname,
                        &ref_path,
                        Some(&out_path),
                        &actual_bytes,
                        &effective_gopts,
                    )
                },
            ))
        }
        ("GoldenString", [FrozenVal::String(name), FrozenVal::String(ref_p), action]) => {
            let m = Arc::clone(&unit);
            let act = action.clone();
            let ref_path_str = ref_p.clone();
            let gname = name.clone();
            let acc = eval_acc.cloned();
            Ok(TestTree::single_test(
                name.clone(),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    use crate::eval::HostEffectHandler as _;
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        enable_profiling: acc.is_some(),
                        ..EvalConfig::default()
                    };
                    let (val, stats) =
                        invoke_unit_callable(&m, &act, vec![FrozenVal::Unit], &cfg, None)
                            .map_err(|d| failure_text(&d))?;
                    merge_eval_stats(acc.as_ref(), &stats);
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
            let m = Arc::clone(&unit);
            let act = action.clone();
            let df = diff_fn.clone();
            let ref_path_str = ref_p.clone();
            let gname = name.clone();
            let acc = eval_acc.cloned();
            Ok(TestTree::single_test(
                name.clone(),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    use crate::eval::HostEffectHandler as _;
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        enable_profiling: acc.is_some(),
                        ..EvalConfig::default()
                    };
                    let (val, stats) =
                        invoke_unit_callable(&m, &act, vec![FrozenVal::Unit], &cfg, None)
                            .map_err(|d| failure_text(&d))?;
                    merge_eval_stats(acc.as_ref(), &stats);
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
                        if let Ok((FrozenVal::String(custom), _)) = invoke_unit_callable(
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
            let fallback_mod = Arc::clone(&unit.entry);
            let acc = eval_acc.cloned();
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
                        .map_or_else(|| Arc::clone(&fallback_mod), Arc::new);
                    let unit = Arc::new(EvalUnit::standalone(
                        parsed_mod,
                        ResolvedClassSites::default(),
                    ));
                    let cfg = EvalConfig {
                        seed: ctx.seed,
                        enable_profiling: acc.is_some(),
                        ..EvalConfig::default()
                    };
                    for case in cases {
                        match eval_unit_doctest(&unit, &case.input_expr, &cfg) {
                            Ok((actual, stats)) => {
                                merge_eval_stats(acc.as_ref(), &stats);
                                if actual != case.expected_lines.join("\n") {
                                    return Err(format_doctest_failure(
                                        &case, &src, &actual, false,
                                    ));
                                }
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
            let m = Arc::clone(&unit);
            let init_val = init.clone();
            let cmds_owned = cmds.clone();
            let parallel_flag = *is_parallel;
            Ok(TestTree::single_test(
                name.clone(),
                TestEffectClass::PureDeterministic,
                move |ctx| {
                    failing_on_haskell(|| {
                        run_frozen_state_machine(
                            &m,
                            parallel_flag,
                            ctx.seed,
                            &init_val,
                            &cmds_owned,
                        )
                        .map_err(Into::into)
                    })
                    .map_err(|failure| failure.message)
                },
            ))
        }
        _ => Err(format!("unsupported TestTree constructor `{ctor_name}`")),
    };
    result.map(|tree| test_source.metadata.register(tree, registration))
}

#[derive(Clone, Debug)]
struct EqFrozenVal(FrozenVal);

impl PartialEq for EqFrozenVal {
    fn eq(&self, other: &Self) -> bool {
        show_frozen_val(&self.0) == show_frozen_val(&other.0)
    }
}

fn run_frozen_state_machine(
    unit: &Arc<EvalUnit>,
    is_parallel: bool,
    seed: u64,
    init: &FrozenVal,
    cmds: &[FrozenVal],
) -> Result<(), String> {
    use crate::testing::state_machine::{
        StateCommand, check_state_machine_parallel, check_state_machine_sequential,
    };
    let mut specs: Vec<StateCommand<EqFrozenVal, FrozenVal, (), bool>> = Vec::new();
    for c in cmds {
        let FrozenVal::Data { fields, .. } = c else {
            continue;
        };
        if fields.len() != 5 {
            continue;
        }
        let cname = show_frozen_val(&fields[0]);
        let req_fn = fields[1].clone();
        let gen_val = fields[2].clone();
        let upd_fn = fields[3].clone();
        let exec_fn = fields[4].clone();

        let generator = frozen_to_gen(Arc::clone(unit), &gen_val)?;
        let m_req = Arc::clone(unit);
        let m_upd = Arc::clone(unit);
        let m_exec = Arc::clone(unit);
        let cfg = EvalConfig {
            seed,
            ..EvalConfig::default()
        };
        let cfg_req = cfg.clone();
        let cfg_upd = cfg.clone();
        let cfg_exec = cfg;

        let cmd = StateCommand::with_model(
            cname,
            move |state: &EqFrozenVal| {
                invoke_unit_callable(&m_req, &req_fn, vec![state.0.clone()], &cfg_req, None)
                    .is_ok_and(|(v, _)| matches!(v, FrozenVal::Bool(true)))
            },
            generator,
            move |state: &EqFrozenVal, arg: &FrozenVal| {
                let next_s = invoke_unit_callable(
                    &m_upd,
                    &upd_fn,
                    vec![state.0.clone(), arg.clone()],
                    &cfg_upd,
                    None,
                )
                .map_or_else(|_| state.0.clone(), |(s, _)| s);
                (EqFrozenVal(next_s), true)
            },
            move |_real: &(), arg: &FrozenVal| {
                let (ok, _) =
                    invoke_unit_callable(&m_exec, &exec_fn, vec![arg.clone()], &cfg_exec, None)
                        .map_err(|d| failure_text(&d))?;
                Ok(matches!(ok, FrozenVal::Bool(true)))
            },
        );
        specs.push(cmd);
    }

    if specs.is_empty() {
        return Ok(());
    }

    let init_eq = EqFrozenVal(init.clone());
    if is_parallel {
        check_state_machine_parallel(10, seed, init_eq, &specs, || ())
    } else {
        check_state_machine_sequential(20, seed, init_eq, &specs, || ())
    }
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
        "ConstantFrom" | "WithOrigin" | "Towards" => Range::with_origin(o, lo, hi),
        "Uniform" => Range::uniform(lo, hi),
        "Inclusive" => Range::inclusive(lo, hi),
        "Smallest" => Range::smallest(lo, hi),
        "SkewedBy" => Range::skewed_by(o.max(1) as u32, lo, lo, hi),
        "FromWordN" => Range::from_word_n(o.clamp(1, 64) as u8, lo, hi),
        "Linear" => Range::linear(lo, hi),
        _ => Range::linear_from(o, lo, hi),
    })
}

fn frozen_to_gen(unit: Arc<EvalUnit>, val: &FrozenVal) -> Result<Gen<FrozenVal>, String> {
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
            let char_gen = frozen_to_gen(unit, cg)?.map(|fv| match fv {
                FrozenVal::Char(c) => *c,
                _ => 'a',
            });
            Ok(Gen::string(range, char_gen).map(|s| FrozenVal::String(s.clone())))
        }
        ("List", [r, g]) => {
            let range = frozen_to_range(r)?;
            let inner = frozen_to_gen(unit, g)?;
            Ok(Gen::list(range, inner).map(|xs| FrozenVal::List(xs.clone())))
        }
        ("Maybe", [g]) => {
            let inner = frozen_to_gen(unit, g)?;
            Ok(Gen::maybe(inner).map(|opt| match opt {
                Some(v) => FrozenVal::Data {
                    type_name: "Maybe".to_owned(),
                    ctor_name: "Just".to_owned(),
                    type_module: None,
                    fields: vec![v.clone()].into(),
                    field_names: None,
                },
                None => FrozenVal::Data {
                    type_name: "Maybe".to_owned(),
                    ctor_name: "Nothing".to_owned(),
                    type_module: None,
                    fields: Vec::new().into(),
                    field_names: None,
                },
            }))
        }
        ("Either", [ga, gb]) => {
            let gen_a = frozen_to_gen(Arc::clone(&unit), ga)?;
            let gen_b = frozen_to_gen(unit, gb)?;
            Ok(Gen::bool().bind(move |is_right| {
                if *is_right {
                    gen_b.clone().map(|b| FrozenVal::Data {
                        type_name: "Either".to_owned(),
                        ctor_name: "Right".to_owned(),
                        type_module: None,
                        fields: vec![b.clone()].into(),
                        field_names: None,
                    })
                } else {
                    gen_a.clone().map(|a| FrozenVal::Data {
                        type_name: "Either".to_owned(),
                        ctor_name: "Left".to_owned(),
                        type_module: None,
                        fields: vec![a.clone()].into(),
                        field_names: None,
                    })
                }
            }))
        }
        ("Tuple", [ga, gb]) => {
            let gen_a = frozen_to_gen(Arc::clone(&unit), ga)?;
            let gen_b = frozen_to_gen(unit, gb)?;
            Ok(Gen::tuple(gen_a, gen_b)
                .map(|(a, b)| FrozenVal::Tuple(vec![a.clone(), b.clone()].into())))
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
            let m = Arc::clone(&unit);
            let inner_gen = frozen_to_gen(unit, inner)?;
            Ok(inner_gen.map(move |v| {
                invoke_unit_callable(&m, &f_owned, vec![v.clone()], &EvalConfig::default(), None)
                    .map_or(FrozenVal::Unit, |(out, _)| out)
            }))
        }
        ("Bind", [inner, f]) => {
            let f_owned = f.clone();
            let m = Arc::clone(&unit);
            let inner_gen = frozen_to_gen(Arc::clone(&unit), inner)?;
            Ok(inner_gen.bind(move |v| {
                match invoke_unit_callable(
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
            let m = Arc::clone(&unit);
            let inner_gen = frozen_to_gen(unit, inner)?;
            Ok(inner_gen.filter(move |v| {
                invoke_unit_callable(&m, &p_owned, vec![v.clone()], &EvalConfig::default(), None)
                    .is_ok_and(|(res, _)| matches!(res, FrozenVal::Bool(true)))
            }))
        }
        ("Branch", [cond_g, on_t, on_f]) => {
            let cg = frozen_to_gen(Arc::clone(&unit), cond_g)?
                .map(|v| matches!(v, FrozenVal::Bool(true)));
            let tg = frozen_to_gen(Arc::clone(&unit), on_t)?;
            let fg = frozen_to_gen(unit, on_f)?;
            Ok(Gen::branch(cg, tg, fg))
        }
        ("Perturb", [key_v, inner]) => {
            let key = frozen_to_u64(key_v)?;
            let inner_gen = frozen_to_gen(unit, inner)?;
            Ok(inner_gen.perturb(key))
        }
        ("BindIntegral", [inner, f]) => {
            let f_owned = f.clone();
            let m = Arc::clone(&unit);
            let inner_gen = frozen_to_gen(Arc::clone(&unit), inner)?;
            Ok(inner_gen.bind(move |v| {
                let key = frozen_to_i64(v).map_or(0, |n| ((n << 1) ^ (n >> 63)) as u64);
                match invoke_unit_callable(
                    &m,
                    &f_owned,
                    vec![v.clone()],
                    &EvalConfig::default(),
                    None,
                ) {
                    Ok((next_g, _)) => frozen_to_gen(Arc::clone(&m), &next_g)
                        .map(|g| g.perturb(key))
                        .unwrap_or_else(|_| Gen::constant(FrozenVal::Unit)),
                    Err(_) => Gen::constant(FrozenVal::Unit),
                }
            }))
        }
        ("Fun", [cod_g]) => {
            let cod = frozen_to_gen(unit, cod_g)?;
            Ok(
                Gen::<crate::testing::prop::ConcreteFun<i64, FrozenVal>>::fun(cod).map(|cf| {
                    let entries: Vec<FrozenVal> = cf
                        .table
                        .values()
                        .map(|(k, v)| {
                            FrozenVal::Tuple(
                                vec![FrozenVal::Int(BigInt::from_i64(*k)), v.clone()].into(),
                            )
                        })
                        .collect();
                    FrozenVal::Data {
                        type_name: "Fun".to_owned(),
                        ctor_name: "Fun".to_owned(),
                        type_module: None,
                        fields: vec![FrozenVal::List(entries), cf.default.clone()].into(),
                        field_names: None,
                    }
                }),
            )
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
