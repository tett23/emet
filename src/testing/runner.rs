//! Parallel `TestTree` scheduler with DAG dependency checks (`E08002`),
//! weighted LPT ordering, work stealing, `StatusMap`-style deterministic
//! tree-order reporting, and `test-timings.bin` updates (ADR 0008).

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::testing::golden::GoldenOptions;
use crate::testing::sandbox::TestRng;
use crate::testing::tree::{
    DependencyType, FlattenedSuite, FlattenedTest, OptionSet, PatternFilter, TestContext,
    TestFailure, TestMetadata, TestTree, flatten_test_tree_with_options,
};
use crate::timings::{TIMINGS_DEFAULT_PATH, TestOutcome, TimingsStore, current_epoch_secs};

const CODE_CYCLIC_DEP: DiagnosticCode = DiagnosticCode::from_static("E08002");

/// Estimated duration threshold (in microseconds) below which `PureDeterministic`
/// dependency-free tests are eligible for greedy micro-test chunking (ADR 0094).
pub const MICRO_TEST_THRESHOLD_US: u64 = 1_000;

/// Maximum combined estimated duration (in microseconds) of a single [`TestChunk`] (ADR 0094).
pub const CHUNK_TARGET_US: u64 = 5_000;

/// Maximum number of tests combined into a single [`TestChunk`] (ADR 0094).
pub const CHUNK_MAX_TESTS: usize = 32;

/// Execution unit scheduled onto a worker queue and stolen atomically (ADR 0094).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestChunk {
    pub indices: Vec<usize>,
    pub estimated_us: u64,
}

impl TestChunk {
    fn single(idx: usize, estimated_us: u64) -> Self {
        Self {
            indices: vec![idx],
            estimated_us,
        }
    }
}

/// Output format for `emet test`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TestOutputFormat {
    #[default]
    Human,
    Json,
    Ai,
}

impl TestOutputFormat {
    /// Parses `--format human|json|ai`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "human" => Ok(Self::Human),
            "json" => Ok(Self::Json),
            "ai" => Ok(Self::Ai),
            other => Err(format!(
                "invalid `--format` value `{other}` (expected `human`, `json` or `ai`)"
            )),
        }
    }
}

/// Pluggable output reporter (`tasty` `TestReporter`).
pub trait TestReporter: Send + Sync {
    fn name(&self) -> &'static str;
    fn report(&self, report: &TestReport) -> String;
}

/// Human-readable `TestReporter`.
#[derive(Debug, Clone, Copy, Default)]
pub struct HumanReporter;

impl TestReporter for HumanReporter {
    fn name(&self) -> &'static str {
        "human"
    }

    fn report(&self, report: &TestReport) -> String {
        report.render(TestOutputFormat::Human)
    }
}

/// JSON `TestReporter`.
#[derive(Debug, Clone, Copy, Default)]
pub struct JsonReporter;

impl TestReporter for JsonReporter {
    fn name(&self) -> &'static str {
        "json"
    }

    fn report(&self, report: &TestReport) -> String {
        report.render(TestOutputFormat::Json)
    }
}

/// AI JSONL `TestReporter`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AiReporter;

impl TestReporter for AiReporter {
    fn name(&self) -> &'static str {
        "ai"
    }

    fn report(&self, report: &TestReport) -> String {
        report.render(TestOutputFormat::Ai)
    }
}

/// `tasty`-style `Ingredient` separating reporters and test managers.
#[derive(Clone)]
pub enum Ingredient {
    Reporter(Arc<dyn TestReporter>),
    Manager(String),
}

/// Configuration for executing a [`TestTree`].
#[derive(Debug, Clone)]
pub struct TestConfig {
    pub jobs: usize,
    pub seed: u64,
    pub pattern: Option<PatternFilter>,
    pub patterns: Vec<PatternFilter>,
    pub timings_file: PathBuf,
    pub no_history: bool,
    pub timings_read_only: bool,
    pub list_only: bool,
    pub format: TestOutputFormat,
    pub golden: GoldenOptions,
    pub timeout_ms: Option<u64>,
    pub options: OptionSet,
    pub profile: bool,
    pub profile_json: bool,
}

impl Default for TestConfig {
    fn default() -> Self {
        let cpus = thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(4);
        Self {
            jobs: cpus.max(1),
            seed: 1,
            pattern: None,
            patterns: Vec::new(),
            timings_file: PathBuf::from(TIMINGS_DEFAULT_PATH),
            no_history: false,
            timings_read_only: false,
            list_only: false,
            format: TestOutputFormat::Human,
            golden: GoldenOptions::default(),
            timeout_ms: None,
            options: OptionSet::default(),
            profile: false,
            profile_json: false,
        }
    }
}

/// Outcome kind for an individual test case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestOutcomeKind {
    Pass,
    Fail,
    Timeout,
    Skipped,
}

impl TestOutcomeKind {
    /// Canonical lowercase status string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Timeout => "timeout",
            Self::Skipped => "skipped",
        }
    }
}

/// Recorded result for one leaf test in `TestTree` definition order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestCaseResult {
    pub tree_index: usize,
    pub test_id: String,
    pub outcome: TestOutcomeKind,
    pub duration_us: u64,
    pub estimated_us: u64,
    pub message: Option<String>,
}

/// Complete deterministic report produced by [`run_test_tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestReport {
    pub seed: u64,
    pub jobs: usize,
    pub results: Vec<TestCaseResult>,
}

impl TestReport {
    /// Number of passing tests.
    #[must_use]
    pub fn passed_count(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.outcome == TestOutcomeKind::Pass)
            .count()
    }

    /// Number of failing or timed-out tests.
    #[must_use]
    pub fn failed_count(&self) -> usize {
        self.results
            .iter()
            .filter(|r| matches!(r.outcome, TestOutcomeKind::Fail | TestOutcomeKind::Timeout))
            .count()
    }

    /// Number of skipped tests (e.g. failed `AllSucceed` dependency).
    #[must_use]
    pub fn skipped_count(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.outcome == TestOutcomeKind::Skipped)
            .count()
    }

    /// Process exit code (`0` if no failures/timeouts, `1` otherwise).
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        if self.failed_count() == 0 { 0 } else { 1 }
    }

    /// Renders results in exact `TestTree` definition order.
    #[must_use]
    pub fn render(&self, format: TestOutputFormat) -> String {
        match format {
            TestOutputFormat::Human => self.render_human(),
            TestOutputFormat::Json => self.render_json(),
            TestOutputFormat::Ai => self.render_ai(&BTreeMap::new(), &BTreeMap::new()),
        }
    }

    pub(crate) fn render_ai(
        &self,
        locations: &BTreeMap<usize, Span>,
        failures: &BTreeMap<usize, Box<TestFailure>>,
    ) -> String {
        let mut out = String::new();
        let mut fail = 0;
        let mut timeout = 0;
        for result in &self.results {
            match result.outcome {
                TestOutcomeKind::Fail => fail += 1,
                TestOutcomeKind::Timeout => timeout += 1,
                TestOutcomeKind::Pass | TestOutcomeKind::Skipped => continue,
            }
            out.push_str("{\"id\":");
            push_json_str(&mut out, &result.test_id);
            out.push_str(",\"status\":");
            push_json_str(&mut out, result.outcome.as_str());

            let evidence = failures
                .get(&result.tree_index)
                .filter(|_| result.outcome == TestOutcomeKind::Fail);
            if let Some(at) = evidence
                .and_then(|f| f.location.as_ref())
                .or_else(|| locations.get(&result.tree_index))
            {
                out.push_str(",\"at\":[");
                push_json_str(&mut out, &at.file);
                let _ = write!(out, ",{},{}]", at.line, at.column);
            }
            if let Some(code) = evidence.and_then(|f| f.code) {
                out.push_str(",\"code\":");
                push_json_str(&mut out, code.as_str());
            }
            let mut cut = Vec::new();
            let expected = evidence.and_then(|f| f.expected.as_deref());
            let actual = evidence.and_then(|f| f.actual.as_deref());
            let counterexample = evidence.and_then(|f| f.counterexample.as_deref());
            let message = if result.outcome == TestOutcomeKind::Fail
                && expected.is_none()
                && actual.is_none()
            {
                evidence
                    .and_then(|f| f.cause.as_deref())
                    .or(result.message.as_deref())
            } else {
                None
            };
            for (key, value) in [
                ("expected", expected),
                ("actual", actual),
                ("counterexample", counterexample),
                ("message", message),
            ] {
                if let Some(value) = value {
                    let end = value.floor_char_boundary(256.min(value.len()));
                    if end < value.len() {
                        cut.push(key);
                    }
                    let _ = write!(out, ",\"{key}\":");
                    push_json_str(&mut out, &value[..end]);
                }
            }
            if !cut.is_empty() {
                out.push_str(",\"cut\":[");
                for (index, key) in cut.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    push_json_str(&mut out, key);
                }
                out.push(']');
            }
            out.push_str("}\n");
        }
        let _ = writeln!(
            out,
            "{{\"v\":1,\"seed\":\"{}\",\"jobs\":{},\"pass\":{},\"fail\":{fail},\"timeout\":{timeout},\"skip\":{}}}",
            self.seed,
            self.jobs,
            self.passed_count(),
            self.skipped_count(),
        );
        out
    }

    #[must_use]
    fn render_human(&self) -> String {
        let mut out = String::new();
        for res in &self.results {
            let tag = match res.outcome {
                TestOutcomeKind::Pass => "PASS",
                TestOutcomeKind::Fail => "FAIL",
                TestOutcomeKind::Timeout => "TIMEOUT",
                TestOutcomeKind::Skipped => "SKIP",
            };
            let _ = writeln!(out, "[{tag}] {} ({} us)", res.test_id, res.duration_us);
            if let Some(msg) = &res.message {
                for line in msg.lines() {
                    let _ = writeln!(out, "  {line}");
                }
            }
        }
        let _ = writeln!(
            out,
            "\nSummary (seed={}, jobs={}): {} passed, {} failed, {} skipped ({} total)",
            self.seed,
            self.jobs,
            self.passed_count(),
            self.failed_count(),
            self.skipped_count(),
            self.results.len()
        );
        out
    }

    #[must_use]
    fn render_json(&self) -> String {
        let mut out = String::new();
        let _ = write!(
            out,
            "{{\"seed\":{},\"jobs\":{},\"passed\":{},\"failed\":{},\"skipped\":{},\"results\":[",
            self.seed,
            self.jobs,
            self.passed_count(),
            self.failed_count(),
            self.skipped_count(),
        );
        for (idx, res) in self.results.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str("{\"test_id\":");
            push_json_str(&mut out, &res.test_id);
            let _ = write!(
                out,
                ",\"outcome\":{},\"duration_us\":{},\"estimated_us\":{},\"message\":",
                format_json_str(res.outcome.as_str()),
                res.duration_us,
                res.estimated_us,
            );
            match &res.message {
                Some(m) => push_json_str(&mut out, m),
                None => out.push_str("null"),
            }
            out.push('}');
        }
        out.push_str("]}\n");
        out
    }
}

/// Executes `tree` according to `config`, guaranteeing deterministic `TestTree`-order
/// reporting, LPT scheduling, work-stealing, DAG dependency checks, and full execution
/// across multiple independent failures (ADR 0008 I2, I3, I4, A1, A3).
pub fn run_test_tree(tree: &TestTree, config: &TestConfig) -> Result<TestReport, DiagnosticBag> {
    run_test_tree_with_metadata(tree, config, None).map(|(report, _)| report)
}

struct PreparedExecution {
    timings: TimingsStore,
    suite: FlattenedSuite,
    dag: DagInfo,
    estimates: Vec<u64>,
}

fn prepare_execution(
    tree: &TestTree,
    config: &TestConfig,
) -> Result<PreparedExecution, DiagnosticBag> {
    let timings = if config.no_history {
        TimingsStore::new()
    } else {
        TimingsStore::load(&config.timings_file).map_err(|d| DiagnosticBag::new().with(*d))?
    };

    let mut all_patterns = config.patterns.clone();
    if let Some(p) = &config.pattern {
        all_patterns.push(p.clone());
    }
    let suite = flatten_test_tree_with_options(tree, &all_patterns, &config.options);
    let dag = build_dag(&suite.tests)?;
    let estimates: Vec<u64> = suite
        .tests
        .iter()
        .map(|t| timings.estimate_duration_us(&t.test_id))
        .collect();

    Ok(PreparedExecution {
        timings,
        suite,
        dag,
        estimates,
    })
}

/// Plans initial LPT-sorted [`TestChunk`]s for `tree` without executing tests (ADR 0094).
pub fn plan_initial_chunks(
    tree: &TestTree,
    config: &TestConfig,
) -> Result<(Vec<String>, Vec<TestChunk>), DiagnosticBag> {
    let prepared = prepare_execution(tree, config)?;
    let test_ids = prepared
        .suite
        .tests
        .iter()
        .map(|t| t.test_id.clone())
        .collect();
    let chunks = build_initial_chunks(
        &prepared.suite,
        &prepared.dag,
        &prepared.estimates,
        config.timeout_ms,
    );
    Ok((test_ids, chunks))
}

pub(crate) fn run_test_tree_with_metadata(
    tree: &TestTree,
    config: &TestConfig,
    metadata: Option<&TestMetadata>,
) -> Result<(TestReport, BTreeMap<usize, Span>), DiagnosticBag> {
    if config.jobs == 0 {
        return Err(DiagnosticBag::new().with(Diagnostic::error(
            DiagnosticCode::from_static("E08006"),
            Span::new("<cli>", 1, 1, ByteRange::new(0, 0)),
            "`--jobs` must be at least 1",
        )));
    }

    let prepared = prepare_execution(tree, config)?;
    if config.list_only {
        let results = prepared
            .suite
            .tests
            .iter()
            .zip(prepared.estimates.iter())
            .map(|(t, &estimated_us)| TestCaseResult {
                tree_index: t.tree_index,
                test_id: t.test_id.clone(),
                outcome: TestOutcomeKind::Pass,
                duration_us: 0,
                estimated_us,
                message: None,
            })
            .collect();
        return Ok((
            TestReport {
                seed: config.seed,
                jobs: config.jobs,
                results,
            },
            BTreeMap::new(),
        ));
    }

    let results = execute_dag(
        &prepared.suite,
        &prepared.dag,
        &prepared.estimates,
        config,
        metadata,
    );

    if !config.no_history && !config.timings_read_only {
        let mut updated = prepared.timings;
        let now = current_epoch_secs();
        for res in &results {
            let outcome = match res.outcome {
                TestOutcomeKind::Pass => TestOutcome::Pass,
                TestOutcomeKind::Fail => TestOutcome::Fail,
                TestOutcomeKind::Timeout => TestOutcome::Timeout,
                TestOutcomeKind::Skipped => continue,
            };
            updated.record_outcome(&res.test_id, res.duration_us, outcome, now);
        }
        updated
            .save(&config.timings_file)
            .map_err(|d| DiagnosticBag::new().with(*d))?;
    }

    let locations = metadata.map_or_else(BTreeMap::new, |data| data.locations(&prepared.suite));
    Ok((
        TestReport {
            seed: config.seed,
            jobs: config.jobs,
            results,
        },
        locations,
    ))
}

struct DagInfo {
    /// For each test `i`, `(dep_idx, dep_type)` edges that `i` waits on.
    deps_of: Vec<Vec<(usize, DependencyType)>>,
    /// For each test `i`, downstream dependents notified when `i` finishes.
    dependents_of: Vec<Vec<usize>>,
}

fn build_dag(tests: &[FlattenedTest]) -> Result<DagInfo, DiagnosticBag> {
    let n = tests.len();
    let mut deps_of = vec![Vec::new(); n];
    let mut dependents_of = vec![Vec::new(); n];

    for (idx, t) in tests.iter().enumerate() {
        for req in &t.deps {
            for (cand_idx, cand) in tests.iter().enumerate() {
                let matches = req.scope.matches(&cand.test_id);
                if matches {
                    if cand_idx == idx {
                        return Err(cycle_error(&t.test_id));
                    }
                    if !deps_of[idx].iter().any(|(d, _)| *d == cand_idx) {
                        deps_of[idx].push((cand_idx, req.dep_type));
                        dependents_of[cand_idx].push(idx);
                    }
                }
            }
        }
    }

    // Kahn topological cycle check
    let mut indeg: Vec<usize> = deps_of.iter().map(Vec::len).collect();
    let mut q: VecDeque<usize> = indeg
        .iter()
        .enumerate()
        .filter_map(|(i, &d)| (d == 0).then_some(i))
        .collect();
    let mut visited = 0usize;
    while let Some(u) = q.pop_front() {
        visited += 1;
        for &v in &dependents_of[u] {
            indeg[v] -= 1;
            if indeg[v] == 0 {
                q.push_back(v);
            }
        }
    }
    if visited != n {
        let cyclic_id = indeg
            .iter()
            .enumerate()
            .find(|&(_, &d)| d > 0)
            .map_or("<unknown>", |(i, _)| tests[i].test_id.as_str());
        return Err(cycle_error(cyclic_id));
    }

    Ok(DagInfo {
        deps_of,
        dependents_of,
    })
}

fn cycle_error(test_id: &str) -> DiagnosticBag {
    DiagnosticBag::new().with(Diagnostic::error(
        CODE_CYCLIC_DEP,
        Span::new(test_id, 1, 1, ByteRange::new(0, 0)),
        format!("cyclic `After` dependency detected involving test `{test_id}`"),
    ))
}

struct SchedulerState {
    /// Per-worker deque ordered by chunk LPT (front = heaviest, back = lightest).
    worker_queues: Vec<VecDeque<TestChunk>>,
    remaining_deps: Vec<usize>,
    /// `StatusMap`-style result slots indexed by `tree_index`.
    results: Vec<Option<TestCaseResult>>,
    remaining_tests: usize,
    resource_remaining: Vec<usize>,
    lazy_remaining: Vec<usize>,
    done: bool,
}

type ChunkCompatibilityKey = (Vec<usize>, Vec<usize>, Option<u64>);

fn build_initial_chunks(
    suite: &FlattenedSuite,
    dag: &DagInfo,
    estimates: &[u64],
    default_timeout_ms: Option<u64>,
) -> Vec<TestChunk> {
    let n = suite.tests.len();
    let mut initial_ready: Vec<usize> = (0..n).filter(|&i| dag.deps_of[i].is_empty()).collect();
    sort_lpt(&mut initial_ready, suite, estimates);

    let mut chunks = Vec::new();
    let mut buckets: BTreeMap<ChunkCompatibilityKey, Vec<usize>> = BTreeMap::new();

    for idx in initial_ready {
        let test = &suite.tests[idx];
        let has_after_edges = !dag.deps_of[idx].is_empty() || !dag.dependents_of[idx].is_empty();
        let is_eligible_micro = estimates[idx] < MICRO_TEST_THRESHOLD_US
            && !has_after_edges
            && test.effect_class == crate::testing::tree::TestEffectClass::PureDeterministic;

        if !is_eligible_micro {
            chunks.push(TestChunk::single(idx, estimates[idx]));
            continue;
        }

        let effective_timeout = suite
            .options_by_test
            .get(idx)
            .and_then(OptionSet::timeout_ms)
            .or(default_timeout_ms);
        let lazy_scopes = suite
            .lazy_scopes_by_test
            .get(idx)
            .cloned()
            .unwrap_or_default();
        let key = (test.resource_scopes.clone(), lazy_scopes, effective_timeout);
        buckets.entry(key).or_default().push(idx);
    }

    for (_, indices) in buckets {
        let mut current: Option<TestChunk> = None;
        for idx in indices {
            let est = estimates[idx];
            match &mut current {
                Some(chunk)
                    if chunk.indices.len() < CHUNK_MAX_TESTS
                        && chunk.estimated_us.saturating_add(est) <= CHUNK_TARGET_US =>
                {
                    chunk.indices.push(idx);
                    chunk.estimated_us = chunk.estimated_us.saturating_add(est);
                }
                _ => {
                    if let Some(prev) = current.take() {
                        chunks.push(prev);
                    }
                    current = Some(TestChunk::single(idx, est));
                }
            }
        }
        if let Some(last) = current {
            chunks.push(last);
        }
    }

    chunks.sort_by(|a, b| {
        b.estimated_us.cmp(&a.estimated_us).then_with(|| {
            let a_id = a
                .indices
                .first()
                .map_or("", |&i| suite.tests[i].test_id.as_str());
            let b_id = b
                .indices
                .first()
                .map_or("", |&i| suite.tests[i].test_id.as_str());
            a_id.cmp(b_id)
        })
    });
    chunks
}

fn execute_dag(
    suite: &FlattenedSuite,
    dag: &DagInfo,
    estimates: &[u64],
    config: &TestConfig,
    metadata: Option<&TestMetadata>,
) -> Vec<TestCaseResult> {
    let n = suite.tests.len();
    if n == 0 {
        for res in &suite.resources {
            let dummy = Arc::new(()) as Arc<dyn std::any::Any + Send + Sync>;
            (res.release)(dummy);
        }
        return Vec::new();
    }

    let jobs = config.jobs.clamp(1, n);
    let mut resource_remaining = vec![0usize; suite.resources.len()];
    let mut lazy_remaining = vec![0usize; suite.lazy_slots.len()];
    for (t, lazy_scopes) in suite.tests.iter().zip(suite.lazy_scopes_by_test.iter()) {
        for &sc in &t.resource_scopes {
            resource_remaining[sc] += 1;
        }
        for &sc in lazy_scopes {
            lazy_remaining[sc] += 1;
        }
    }

    let remaining_deps: Vec<usize> = dag.deps_of.iter().map(Vec::len).collect();
    let initial_chunks = build_initial_chunks(suite, dag, estimates, config.timeout_ms);

    let mut worker_queues = vec![VecDeque::new(); jobs];
    let mut worker_loads = vec![0u128; jobs];
    for chunk in initial_chunks {
        let lightest = worker_loads
            .iter()
            .enumerate()
            .min_by_key(|(w, load)| (**load, *w))
            .map_or(0, |(w, _)| w);
        worker_loads[lightest] += u128::from(chunk.estimated_us);
        worker_queues[lightest].push_back(chunk);
    }

    let shared = Arc::new((
        Mutex::new(SchedulerState {
            worker_queues,
            remaining_deps,
            results: vec![None; n],
            remaining_tests: n,
            resource_remaining,
            lazy_remaining,
            done: false,
        }),
        Condvar::new(),
    ));

    let next_worker = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..jobs {
            let shared_ref = Arc::clone(&shared);
            let worker_id = next_worker.fetch_add(1, Ordering::SeqCst);
            scope.spawn(move || {
                worker_loop(
                    worker_id,
                    suite,
                    dag,
                    estimates,
                    config,
                    metadata,
                    &shared_ref,
                );
            });
        }
    });

    let (lock, _) = &*shared;
    let mut st = lock.lock().expect("scheduler lock");
    st.results
        .drain(..)
        .enumerate()
        .map(|(idx, slot)| {
            slot.unwrap_or_else(|| TestCaseResult {
                tree_index: idx,
                test_id: suite.tests[idx].test_id.clone(),
                outcome: TestOutcomeKind::Fail,
                duration_us: 0,
                estimated_us: estimates[idx],
                message: Some("internal scheduler error: missing result slot".to_owned()),
            })
        })
        .collect()
}

fn worker_loop(
    worker_id: usize,
    suite: &FlattenedSuite,
    dag: &DagInfo,
    estimates: &[u64],
    config: &TestConfig,
    metadata: Option<&TestMetadata>,
    shared: &Arc<(Mutex<SchedulerState>, Condvar)>,
) {
    let (lock, cvar) = &**shared;
    loop {
        let next_chunk = {
            let mut st = lock.lock().expect("scheduler lock");
            loop {
                if let Some(chunk) = pop_or_steal(worker_id, &mut st.worker_queues) {
                    break Some(chunk);
                }
                if st.done || st.remaining_tests == 0 {
                    st.done = true;
                    cvar.notify_all();
                    break None;
                }
                st = cvar.wait(st).expect("scheduler condvar");
            }
        };

        let Some(chunk) = next_chunk else {
            return;
        };

        let mut chunk_results = Vec::with_capacity(chunk.indices.len());
        for idx in chunk.indices {
            let test = &suite.tests[idx];
            let skip_reason = if dag.deps_of[idx].is_empty() {
                None
            } else {
                let st = lock.lock().expect("scheduler lock");
                check_dep_skip(idx, dag, &st.results)
            };

            let result = if let Some(reason) = skip_reason {
                TestCaseResult {
                    tree_index: idx,
                    test_id: test.test_id.clone(),
                    outcome: TestOutcomeKind::Skipped,
                    duration_us: 0,
                    estimated_us: estimates[idx],
                    message: Some(reason),
                }
            } else {
                let test_opts = suite.options_by_test.get(idx).cloned().unwrap_or_default();
                run_single_test(idx, test, estimates[idx], config, &test_opts, metadata)
            };
            chunk_results.push((idx, result));
        }

        // Release any `WithResource` / `WithResourceLazy` scopes whose last test just finished.
        let mut to_release = Vec::new();
        let mut to_release_lazy = Vec::new();
        {
            let mut st = lock.lock().expect("scheduler lock");
            let mut newly_ready = Vec::new();

            for (idx, result) in chunk_results {
                let test = &suite.tests[idx];
                st.results[idx] = Some(result);
                st.remaining_tests -= 1;

                for &sc in &test.resource_scopes {
                    st.resource_remaining[sc] -= 1;
                    if st.resource_remaining[sc] == 0 {
                        to_release.push(sc);
                    }
                }
                if let Some(lazy_scopes) = suite.lazy_scopes_by_test.get(idx) {
                    for &sc in lazy_scopes {
                        st.lazy_remaining[sc] -= 1;
                        if st.lazy_remaining[sc] == 0 {
                            to_release_lazy.push(sc);
                        }
                    }
                }

                for &dep in &dag.dependents_of[idx] {
                    st.remaining_deps[dep] -= 1;
                    if st.remaining_deps[dep] == 0 {
                        newly_ready.push(dep);
                    }
                }
            }

            if !newly_ready.is_empty() {
                sort_lpt(&mut newly_ready, suite, estimates);
                for r_idx in newly_ready {
                    st.worker_queues[worker_id]
                        .push_back(TestChunk::single(r_idx, estimates[r_idx]));
                }
            }

            if st.remaining_tests == 0 {
                st.done = true;
            }
            cvar.notify_all();
        }

        for sc in to_release.into_iter().rev() {
            let dummy = Arc::new(()) as Arc<dyn std::any::Any + Send + Sync>;
            (suite.resources[sc].release)(dummy);
        }
        for sc in to_release_lazy.into_iter().rev() {
            suite.lazy_slots[sc].release_if_created();
        }
    }
}

fn pop_or_steal(worker_id: usize, queues: &mut [VecDeque<TestChunk>]) -> Option<TestChunk> {
    if let Some(chunk) = queues[worker_id].pop_front() {
        return Some(chunk);
    }
    // Work-stealing: steal from the busiest peer worker (preferring its heaviest ready chunk,
    // breaking ties deterministically by smallest worker_id).
    let victim = queues
        .iter()
        .enumerate()
        .filter(|(id, q)| *id != worker_id && !q.is_empty())
        .max_by_key(|(id, q)| (q.len(), std::cmp::Reverse(*id)))
        .map(|(id, _)| id)?;
    queues[victim].pop_front()
}

fn run_single_test(
    idx: usize,
    test: &FlattenedTest,
    estimated_us: u64,
    config: &TestConfig,
    test_opts: &OptionSet,
    metadata: Option<&TestMetadata>,
) -> TestCaseResult {
    let effective_seed = test_opts.seed().unwrap_or(config.seed);
    let rng = TestRng::for_test(effective_seed, &test.test_id);
    let seed = crate::testing::sandbox::derive_test_seed(effective_seed, &test.test_id);
    let cancelled = Arc::new(AtomicBool::new(false));
    let ctx = TestContext {
        test_id: test.test_id.clone(),
        seed,
        rng,
        effect_class: test.effect_class,
        cancelled: Arc::clone(&cancelled),
        options: test_opts.clone(),
    };

    let effective_timeout = test_opts.timeout_ms().or(config.timeout_ms);
    let (outcome_res, duration_us, timed_out) = match effective_timeout {
        None => {
            let start = Instant::now();
            let res = invoke_test_body(&test.body, &ctx);
            let dur = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            (res, dur, false)
        }
        Some(timeout_ms) => {
            run_with_timeout(idx, &test.body, ctx, Arc::clone(&cancelled), timeout_ms)
        }
    };

    if outcome_res.is_err()
        && !timed_out
        && let Some(metadata) = metadata
    {
        metadata.finish_failure(idx, &cancelled);
    }

    match outcome_res {
        Ok(()) if !timed_out => TestCaseResult {
            tree_index: idx,
            test_id: test.test_id.clone(),
            outcome: TestOutcomeKind::Pass,
            duration_us,
            estimated_us,
            message: None,
        },
        Ok(()) => TestCaseResult {
            tree_index: idx,
            test_id: test.test_id.clone(),
            outcome: TestOutcomeKind::Timeout,
            duration_us,
            estimated_us,
            message: Some("test exceeded configured timeout".to_owned()),
        },
        Err(msg) => TestCaseResult {
            tree_index: idx,
            test_id: test.test_id.clone(),
            outcome: if timed_out {
                TestOutcomeKind::Timeout
            } else {
                TestOutcomeKind::Fail
            },
            duration_us,
            estimated_us,
            message: Some(msg),
        },
    }
}

fn invoke_test_body(
    body: &crate::testing::tree::TestBodyFn,
    ctx: &TestContext,
) -> Result<(), String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (body)(ctx))) {
        Ok(r) => r,
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("test panicked");
            Err(format!("test panicked: {msg}"))
        }
    }
}

fn run_with_timeout(
    idx: usize,
    body: &crate::testing::tree::TestBodyFn,
    ctx: TestContext,
    cancelled: Arc<AtomicBool>,
    timeout_ms: u64,
) -> (Result<(), String>, u64, bool) {
    let (tx, rx) = mpsc::sync_channel::<(Result<(), String>, u64)>(1);
    let body_fn = Arc::clone(body);
    let start = Instant::now();
    let spawn_res = thread::Builder::new()
        .name(format!("emet-test-exec-{idx}"))
        .spawn(move || {
            let res = invoke_test_body(&body_fn, &ctx);
            let elapsed_us = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            let _ = tx.send((res, elapsed_us));
        });

    let child = match spawn_res {
        Ok(h) => h,
        Err(err) => {
            let elapsed_us = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            return (
                Err(format!("failed to spawn test execution thread: {err}")),
                elapsed_us,
                false,
            );
        }
    };

    match rx.recv_timeout(Duration::from_millis(timeout_ms)) {
        Ok((res, elapsed_us)) => {
            let _ = child.join();
            let over_limit = elapsed_us > timeout_ms.saturating_mul(1000);
            (res, elapsed_us, over_limit)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            cancelled.store(true, Ordering::Release);
            let elapsed_us = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            // Detach hung worker thread so sibling tests and deterministic reporting proceed.
            drop(child);
            (
                Err(format!(
                    "test exceeded configured timeout ({timeout_ms} ms)"
                )),
                elapsed_us,
                true,
            )
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let _ = child.join();
            let elapsed_us = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            (
                Err("test execution thread disconnected unexpectedly".to_owned()),
                elapsed_us,
                false,
            )
        }
    }
}

fn sort_lpt(indices: &mut [usize], suite: &FlattenedSuite, estimates: &[u64]) {
    indices.sort_by(|&a, &b| {
        estimates[b]
            .cmp(&estimates[a])
            .then_with(|| suite.tests[a].test_id.cmp(&suite.tests[b].test_id))
    });
}

fn check_dep_skip(idx: usize, dag: &DagInfo, results: &[Option<TestCaseResult>]) -> Option<String> {
    for &(dep_idx, dep_type) in &dag.deps_of[idx] {
        if dep_type == DependencyType::AllSucceed
            && let Some(dep_res) = &results[dep_idx]
            && dep_res.outcome != TestOutcomeKind::Pass
        {
            return Some(format!(
                "skipped because dependency `{}` did not pass ({})",
                dep_res.test_id,
                dep_res.outcome.as_str()
            ));
        }
    }
    None
}

fn format_json_str(s: &str) -> String {
    let mut out = String::new();
    push_json_str(&mut out, s);
    out
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pop_or_steal_breaks_ties_by_smallest_worker_id() {
        let mut queues = vec![
            VecDeque::new(),
            VecDeque::from([TestChunk::single(10, 500), TestChunk::single(11, 400)]),
            VecDeque::from([TestChunk::single(20, 500), TestChunk::single(21, 400)]),
            VecDeque::from([TestChunk::single(30, 500)]),
        ];

        // Worker 0 steals: peers 1 and 2 are tied at len 2, so smallest worker_id (1) is chosen.
        let stolen = pop_or_steal(0, &mut queues).expect("worker 0 steals from worker 1");
        assert_eq!(stolen.indices, vec![10]);
        assert_eq!(queues[1].len(), 1);
        assert_eq!(queues[2].len(), 2);

        // Next steal by worker 0: peer 2 now uniquely has len 2.
        let stolen2 = pop_or_steal(0, &mut queues).expect("worker 0 steals from worker 2");
        assert_eq!(stolen2.indices, vec![20]);
        assert_eq!(queues[2].len(), 1);

        // Now peers 1, 2, 3 are all tied at len 1: worker 0 steals from smallest worker_id (1).
        let stolen3 = pop_or_steal(0, &mut queues).expect("worker 0 steals from worker 1");
        assert_eq!(stolen3.indices, vec![11]);
    }
}
