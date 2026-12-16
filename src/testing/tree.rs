//! Unified `TestTree` intermediate representation, `WithResource` / `After`
//! combinators, deterministic `test_id` generation, and `-p` pattern filtering (ADR 0008).

use std::any::Any;
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticCode, Span};
use crate::testing::sandbox::TestRng;

/// Effect isolation class attached to a [`TestTree`] leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestEffectClass {
    /// Standard `<Fail, Rand, Trace>` (and deterministic sandbox) test: lock-free parallel safe.
    PureDeterministic,
    /// Host OS test (`itHost`, `goldenVsFile`): interacts with real host resources.
    HostEffects,
}

/// Dependency mode for [`TestTree::after`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependencyType {
    /// Dependent tests run only if every dependency test passed; otherwise marked `Skipped`.
    AllSucceed,
    /// Dependent tests run once every dependency test has finished, regardless of pass/fail.
    AllFinish,
}

/// Target selector for [`TestTree::after`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterScope {
    /// Matches tests whose `test_id` contains or equals this pattern.
    Pattern(String),
    /// AWK/boolean pattern expression (e.g. `/a/ && !/b/`, `/x/ || /y/`).
    AwkExpr(String),
    /// Extended regular expression (ERE) pattern matched against `test_id`.
    Ere(String),
}

impl AfterScope {
    /// Returns `true` if `test_id` satisfies this `AfterScope` selector.
    #[must_use]
    pub fn matches(&self, test_id: &str) -> bool {
        match self {
            Self::Pattern(pat) => test_id == pat || test_id.contains(pat.as_str()),
            Self::AwkExpr(expr) => eval_awk_pattern(expr, test_id),
            Self::Ere(re) => ere_match(re, test_id),
        }
    }
}

/// Option value stored in [`OptionSet`] (`tasty`-style `IsOption`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestOption {
    PropTests(usize),
    MaxRatio(usize),
    Seed(Option<u64>),
    TimeoutMs(Option<u64>),
    GoldenAccept(bool),
    GoldenNoCreate(bool),
    FalsifyVerbose(bool),
    Custom(String, String),
}

/// Extensible subtree/CLI option map (`tasty` `OptionSet` + `EMET_TEST_*` env vars).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OptionSet {
    pub prop_tests: Option<usize>,
    pub max_ratio: Option<usize>,
    pub seed: Option<u64>,
    pub timeout_ms: Option<u64>,
    pub golden_accept: Option<bool>,
    pub golden_no_create: Option<bool>,
    pub falsify_verbose: Option<bool>,
    pub custom: BTreeMap<String, String>,
}

impl OptionSet {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads `EMET_TEST_*` environment variables into an [`OptionSet`].
    #[must_use]
    pub fn from_env() -> Self {
        let mut opts = Self::new();
        if let Ok(v) = std::env::var("EMET_TEST_PROP_TESTS")
            && let Ok(n) = v.parse::<usize>()
        {
            opts.prop_tests = Some(n);
        }
        if let Ok(v) = std::env::var("EMET_TEST_MAX_RATIO")
            && let Ok(n) = v.parse::<usize>()
        {
            opts.max_ratio = Some(n);
        }
        if let Ok(v) = std::env::var("EMET_TEST_SEED")
            && let Ok(s) = v.parse::<u64>()
        {
            opts.seed = Some(s);
        }
        if let Ok(v) = std::env::var("EMET_TEST_TIMEOUT_MS")
            && let Ok(t) = v.parse::<u64>()
        {
            opts.timeout_ms = Some(t);
        }
        if let Ok(v) = std::env::var("EMET_TEST_GOLDEN_ACCEPT") {
            opts.golden_accept = Some(matches!(v.as_str(), "1" | "true" | "TRUE" | "yes"));
        }
        if let Ok(v) = std::env::var("EMET_TEST_GOLDEN_NO_CREATE") {
            opts.golden_no_create = Some(matches!(v.as_str(), "1" | "true" | "TRUE" | "yes"));
        }
        if let Ok(v) = std::env::var("EMET_TEST_FALSIFY_VERBOSE") {
            opts.falsify_verbose = Some(matches!(v.as_str(), "1" | "true" | "TRUE" | "yes"));
        }
        opts
    }

    /// Applies a single [`TestOption`] to this option set.
    pub fn apply(&mut self, opt: TestOption) {
        match opt {
            TestOption::PropTests(n) => self.prop_tests = Some(n),
            TestOption::MaxRatio(r) => self.max_ratio = Some(r),
            TestOption::Seed(s) => self.seed = s,
            TestOption::TimeoutMs(t) => self.timeout_ms = t,
            TestOption::GoldenAccept(b) => self.golden_accept = Some(b),
            TestOption::GoldenNoCreate(b) => self.golden_no_create = Some(b),
            TestOption::FalsifyVerbose(b) => self.falsify_verbose = Some(b),
            TestOption::Custom(k, v) => {
                self.custom.insert(k, v);
            }
        }
    }

    #[must_use]
    pub fn with(mut self, opt: TestOption) -> Self {
        self.apply(opt);
        self
    }

    #[must_use]
    pub fn prop_tests(&self) -> usize {
        self.prop_tests.unwrap_or(100)
    }

    #[must_use]
    pub fn max_ratio(&self) -> usize {
        self.max_ratio.unwrap_or(10)
    }

    #[must_use]
    pub fn seed(&self) -> Option<u64> {
        self.seed
    }

    #[must_use]
    pub fn timeout_ms(&self) -> Option<u64> {
        self.timeout_ms
    }

    #[must_use]
    pub fn golden_accept(&self) -> bool {
        self.golden_accept.unwrap_or(false)
    }

    #[must_use]
    pub fn golden_no_create(&self) -> bool {
        self.golden_no_create.unwrap_or(false)
    }

    #[must_use]
    pub fn falsify_verbose(&self) -> bool {
        self.falsify_verbose.unwrap_or(false)
    }
}

/// Extensible test-leaf trait (`tasty` `IsTest`).
pub trait IsTest: Send + Sync {
    fn run(&self, opts: &OptionSet, ctx: &TestContext) -> Result<(), String>;
    fn effect_class(&self) -> TestEffectClass {
        TestEffectClass::PureDeterministic
    }
}

/// Lifecycle state of a lazily acquired [`TestTree::with_resource_lazy`] resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceState {
    NotCreated,
    BeingCreated,
    Created,
    Failed,
}

struct ResourceSlotInner {
    state: ResourceState,
    value: Option<Arc<dyn Any + Send + Sync>>,
    error: Option<String>,
}

/// Thread-safe lazy resource slot enforcing `NotCreated -> BeingCreated -> Created`.
pub struct ResourceSlot {
    spec: ResourceSpec,
    inner: Mutex<ResourceSlotInner>,
    cvar: Condvar,
}

impl ResourceSlot {
    pub(crate) fn new(spec: ResourceSpec) -> Self {
        Self {
            spec,
            inner: Mutex::new(ResourceSlotInner {
                state: ResourceState::NotCreated,
                value: None,
                error: None,
            }),
            cvar: Condvar::new(),
        }
    }

    pub(crate) fn get_or_init(&self) -> Result<Arc<dyn Any + Send + Sync>, String> {
        let mut guard = self.inner.lock().expect("resource slot lock");
        loop {
            match guard.state {
                ResourceState::Created => {
                    return guard
                        .value
                        .as_ref()
                        .map(Arc::clone)
                        .ok_or_else(|| "resource created without value".to_owned());
                }
                ResourceState::Failed => {
                    return Err(guard
                        .error
                        .clone()
                        .unwrap_or_else(|| "resource acquisition failed".to_owned()));
                }
                ResourceState::BeingCreated => {
                    guard = self.cvar.wait(guard).expect("resource slot cvar");
                }
                ResourceState::NotCreated => {
                    guard.state = ResourceState::BeingCreated;
                    drop(guard);
                    let res = (self.spec.acquire)();
                    let mut guard = self.inner.lock().expect("resource slot lock");
                    match res {
                        Ok(val) => {
                            guard.state = ResourceState::Created;
                            guard.value = Some(Arc::clone(&val));
                            self.cvar.notify_all();
                            return Ok(val);
                        }
                        Err(err) => {
                            guard.state = ResourceState::Failed;
                            guard.error = Some(err.clone());
                            self.cvar.notify_all();
                            return Err(err);
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn release_if_created(&self) {
        let val_opt = {
            let mut guard = self.inner.lock().expect("resource slot lock");
            if guard.state == ResourceState::Created {
                guard.value.take()
            } else {
                None
            }
        };
        if let Some(val) = val_opt {
            (self.spec.release)(val);
        }
    }
}

/// Typed lazy handle passed into [`TestTree::with_resource_lazy`] subtrees.
pub struct ResourceHandle<R> {
    slot: Arc<ResourceSlot>,
    _marker: PhantomData<fn() -> R>,
}

impl<R> Clone for ResourceHandle<R> {
    fn clone(&self) -> Self {
        Self {
            slot: Arc::clone(&self.slot),
            _marker: PhantomData,
        }
    }
}

impl<R: Send + Sync + 'static> ResourceHandle<R> {
    /// Acquires (on first access) or returns the shared resource `R`.
    pub fn get(&self) -> Result<Arc<R>, String> {
        let any = self.slot.get_or_init()?;
        any.downcast::<R>()
            .map_err(|_| "WithResource type mismatch".to_owned())
    }
}

/// Shared resource acquisition/release specification for [`TestTree::with_resource`].
#[derive(Clone)]
pub struct ResourceSpec {
    pub(crate) acquire: Arc<dyn Fn() -> Result<Arc<dyn Any + Send + Sync>, String> + Send + Sync>,
    pub(crate) release: Arc<dyn Fn(Arc<dyn Any + Send + Sync>) + Send + Sync>,
}

impl ResourceSpec {
    /// Creates a type-safe [`ResourceSpec`] from `acquire` and `release` functions.
    #[must_use]
    pub fn new<R: Send + Sync + 'static>(
        acquire: impl Fn() -> R + Send + Sync + 'static,
        release: impl Fn(&R) + Send + Sync + 'static,
    ) -> Self {
        Self {
            acquire: Arc::new(move || Ok(Arc::new(acquire()) as Arc<dyn Any + Send + Sync>)),
            release: Arc::new(move |any_res| {
                if let Some(typed) = any_res.downcast_ref::<R>() {
                    release(typed);
                }
            }),
        }
    }

    /// Creates a fallible [`ResourceSpec`].
    #[must_use]
    pub fn try_new<R: Send + Sync + 'static>(
        acquire: impl Fn() -> Result<R, String> + Send + Sync + 'static,
        release: impl Fn(&R) + Send + Sync + 'static,
    ) -> Self {
        Self {
            acquire: Arc::new(move || acquire().map(|v| Arc::new(v) as Arc<dyn Any + Send + Sync>)),
            release: Arc::new(move |any_res| {
                if let Some(typed) = any_res.downcast_ref::<R>() {
                    release(typed);
                }
            }),
        }
    }
}

/// Execution context passed to each leaf test closure.
#[derive(Debug, Clone)]
pub struct TestContext {
    pub test_id: String,
    pub seed: u64,
    pub rng: TestRng,
    pub effect_class: TestEffectClass,
    pub cancelled: Arc<AtomicBool>,
    pub options: OptionSet,
}

impl TestContext {
    /// Returns `true` once the runner has signalled timeout cancellation for this test.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

pub(crate) type TestBodyFn = Arc<dyn Fn(&TestContext) -> Result<(), String> + Send + Sync>;
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TestFailure {
    pub(crate) message: String,
    pub(crate) cause: Option<String>,
    pub(crate) location: Option<Span>,
    pub(crate) code: Option<DiagnosticCode>,
    pub(crate) expected: Option<String>,
    pub(crate) actual: Option<String>,
    pub(crate) counterexample: Option<String>,
}

impl From<String> for Box<TestFailure> {
    fn from(message: String) -> Self {
        Box::new(TestFailure {
            message,
            ..TestFailure::default()
        })
    }
}

pub(crate) type TestResult = Result<(), Box<TestFailure>>;
type RegisteredBody = Weak<<TestBodyFn as std::ops::Deref>::Target>;
type PendingFailure = (Arc<AtomicBool>, Box<TestFailure>);

/// Metadata for one CLI run. Weak body identities remain stable through
/// flattening without retaining the closures that report failures.
#[derive(Default)]
pub(crate) struct TestMetadata {
    registrations: Mutex<BTreeMap<usize, (RegisteredBody, Span)>>,
    pending: Mutex<BTreeMap<usize, PendingFailure>>,
    failures: Mutex<BTreeMap<usize, Box<TestFailure>>>,
}

impl TestMetadata {
    fn body_key(body: &TestBodyFn) -> usize {
        Arc::as_ptr(body).cast::<()>() as usize
    }

    pub(crate) fn register(&self, tree: TestTree, span: Span) -> TestTree {
        if let TestTree::SingleTest { body, .. } = &tree {
            self.registrations
                .lock()
                .expect("test registrations")
                .insert(Self::body_key(body), (Arc::downgrade(body), span));
        }
        tree
    }

    pub(crate) fn locations(&self, suite: &FlattenedSuite) -> BTreeMap<usize, Span> {
        let registrations = self.registrations.lock().expect("test registrations");
        suite
            .tests
            .iter()
            .filter_map(|test| {
                let (_, span) = registrations.get(&Self::body_key(&test.body))?;
                Some((test.tree_index, span.clone()))
            })
            .collect()
    }

    pub(crate) fn single_test(
        self: &Arc<Self>,
        name: impl Into<String>,
        effect_class: TestEffectClass,
        body: impl Fn(&TestContext) -> TestResult + Send + Sync + 'static,
    ) -> TestTree {
        let metadata = Arc::clone(self);
        TestTree::single_test(name, effect_class, move |ctx| {
            body(ctx).map_err(|mut failure| {
                let message = std::mem::take(&mut failure.message);
                metadata
                    .pending
                    .lock()
                    .expect("pending test failures")
                    .insert(
                        Arc::as_ptr(&ctx.cancelled) as usize,
                        (Arc::clone(&ctx.cancelled), failure),
                    );
                message
            })
        })
    }

    pub(crate) fn finish_failure(&self, tree_index: usize, cancelled: &Arc<AtomicBool>) {
        let pending = self
            .pending
            .lock()
            .expect("pending test failures")
            .remove(&(Arc::as_ptr(cancelled) as usize));
        if let Some((_, failure)) = pending {
            self.failures
                .lock()
                .expect("test failures")
                .insert(tree_index, failure);
        }
    }

    pub(crate) fn take_failures(&self) -> BTreeMap<usize, Box<TestFailure>> {
        std::mem::take(&mut *self.failures.lock().expect("test failures"))
    }
}

type ResourceTreeBuilder = Arc<dyn Fn(&Arc<dyn Any + Send + Sync>) -> TestTree + Send + Sync>;
type LazyResourceTreeBuilder = Arc<dyn Fn(Arc<ResourceSlot>) -> TestTree + Send + Sync>;
type OptionModifier = Arc<dyn Fn(OptionSet) -> OptionSet + Send + Sync>;
type AskOptionsBuilder = Arc<dyn Fn(&OptionSet) -> TestTree + Send + Sync>;

/// Unified intermediate representation across all Emet test paradigms.
#[derive(Clone)]
pub enum TestTree {
    SingleTest {
        name: String,
        effect_class: TestEffectClass,
        body: TestBodyFn,
    },
    Group {
        name: String,
        children: Vec<TestTree>,
    },
    WithResource {
        spec: ResourceSpec,
        build: ResourceTreeBuilder,
    },
    WithResourceLazy {
        spec: ResourceSpec,
        build: LazyResourceTreeBuilder,
    },
    After {
        dep_type: DependencyType,
        scope: AfterScope,
        inner: Box<TestTree>,
    },
    PlusTestOptions {
        modifier: OptionModifier,
        inner: Box<TestTree>,
    },
    AskOptions {
        build: AskOptionsBuilder,
    },
}

impl TestTree {
    /// Creates a leaf test node.
    #[must_use]
    pub fn single_test(
        name: impl Into<String>,
        effect_class: TestEffectClass,
        body: impl Fn(&TestContext) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self::SingleTest {
            name: name.into(),
            effect_class,
            body: Arc::new(body),
        }
    }

    /// Creates a leaf test node from an [`IsTest`] implementation.
    #[must_use]
    pub fn from_is_test(name: impl Into<String>, test: impl IsTest + 'static) -> Self {
        let eff = test.effect_class();
        let test = Arc::new(test);
        Self::single_test(name, eff, move |ctx| test.run(&ctx.options, ctx))
    }

    /// Groups child trees under a shared path prefix.
    #[must_use]
    pub fn group(name: impl Into<String>, children: Vec<Self>) -> Self {
        Self::Group {
            name: name.into(),
            children,
        }
    }

    /// Attaches a group-scoped shared resource acquired once before any test in
    /// the subtree runs and released deterministically once the subtree finishes.
    #[must_use]
    pub fn with_resource<R: Send + Sync + 'static>(
        spec: ResourceSpec,
        build: impl Fn(&R) -> Self + Send + Sync + 'static,
    ) -> Self {
        Self::WithResource {
            spec,
            build: Arc::new(move |any_res| {
                let typed = any_res
                    .downcast_ref::<R>()
                    .expect("WithResource type mismatch");
                build(typed)
            }),
        }
    }

    /// Lazily attaches a group-scoped shared resource (`NotCreated -> BeingCreated -> Created`)
    /// so `acquire` / `release` are skipped when `-p` filters out all tests in the subtree.
    #[must_use]
    pub fn with_resource_lazy<R: Send + Sync + 'static>(
        spec: ResourceSpec,
        build: impl Fn(ResourceHandle<R>) -> Self + Send + Sync + 'static,
    ) -> Self {
        Self::WithResourceLazy {
            spec,
            build: Arc::new(move |slot| {
                build(ResourceHandle {
                    slot,
                    _marker: PhantomData,
                })
            }),
        }
    }

    /// Declares an ordering dependency (`AllSucceed` or `AllFinish`) on tests matching `scope`.
    #[must_use]
    pub fn after(dep_type: DependencyType, scope: AfterScope, inner: Self) -> Self {
        Self::After {
            dep_type,
            scope,
            inner: Box::new(inner),
        }
    }

    /// Overrides a single [`TestOption`] for this subtree (`tasty` `localOption`).
    #[must_use]
    pub fn local_option(opt: TestOption, inner: Self) -> Self {
        Self::PlusTestOptions {
            modifier: Arc::new(move |mut set| {
                set.apply(opt.clone());
                set
            }),
            inner: Box::new(inner),
        }
    }

    /// Transforms the subtree [`OptionSet`] (`tasty` `adjustOption`).
    #[must_use]
    pub fn adjust_option(
        modifier: impl Fn(OptionSet) -> OptionSet + Send + Sync + 'static,
        inner: Self,
    ) -> Self {
        Self::PlusTestOptions {
            modifier: Arc::new(modifier),
            inner: Box::new(inner),
        }
    }

    /// Builds a subtree dynamically from the active [`OptionSet`] (`tasty` `askOption`).
    #[must_use]
    pub fn ask_options(build: impl Fn(&OptionSet) -> Self + Send + Sync + 'static) -> Self {
        Self::AskOptions {
            build: Arc::new(build),
        }
    }

    /// Chains children sequentially so each test runs only if the previous test succeeded.
    #[must_use]
    pub fn dependent_test_group(name: impl Into<String>, children: Vec<Self>) -> Self {
        Self::sequential_dep_group(name, DependencyType::AllSucceed, children)
    }

    /// Chains children sequentially so each test runs after the previous test finishes.
    #[must_use]
    pub fn in_order_test_group(name: impl Into<String>, children: Vec<Self>) -> Self {
        Self::sequential_dep_group(name, DependencyType::AllFinish, children)
    }

    fn sequential_dep_group(
        name: impl Into<String>,
        dep_type: DependencyType,
        children: Vec<Self>,
    ) -> Self {
        let group_name = name.into();
        let mut wrapped = Vec::with_capacity(children.len());
        let mut prev_label: Option<String> = None;
        for (idx, child) in children.into_iter().enumerate() {
            let cur_label = leaf_or_group_name(&child).unwrap_or_else(|| format!("step_{idx}"));
            let node = match &prev_label {
                Some(prev) => Self::after(
                    dep_type,
                    AfterScope::Pattern(format!("{group_name}/{prev}")),
                    child,
                ),
                None => child,
            };
            prev_label = Some(cur_label);
            wrapped.push(node);
        }
        Self::group(group_name, wrapped)
    }
}

fn leaf_or_group_name(tree: &TestTree) -> Option<String> {
    match tree {
        TestTree::SingleTest { name, .. } | TestTree::Group { name, .. } => Some(name.clone()),
        TestTree::After { inner, .. } | TestTree::PlusTestOptions { inner, .. } => {
            leaf_or_group_name(inner)
        }
        _ => None,
    }
}

/// Resource scope binding associated with a flattened test leaf.
#[derive(Clone)]
pub struct ResourceBinding {
    pub scope_id: usize,
    pub spec: ResourceSpec,
    pub slot_idx: usize,
}

/// Dependency constraint extracted from enclosing `TestTree::After` nodes.
#[derive(Debug, Clone)]
pub struct AfterRequirement {
    pub dep_type: DependencyType,
    pub scope: AfterScope,
}

/// A flattened leaf test ready for filtering, DAG construction, and LPT scheduling.
#[derive(Clone)]
pub struct FlattenedTest {
    pub tree_index: usize,
    pub test_id: String,
    pub effect_class: TestEffectClass,
    pub deps: Vec<AfterRequirement>,
    pub resource_scopes: Vec<usize>,
    pub body: TestBodyFn,
}

/// Flattened `TestTree` plus collected resource specifications.
pub struct FlattenedSuite {
    pub tests: Vec<FlattenedTest>,
    pub resources: Vec<ResourceSpec>,
    pub(crate) lazy_slots: Vec<Arc<ResourceSlot>>,
    pub(crate) lazy_scopes_by_test: Vec<Vec<usize>>,
    pub(crate) options_by_test: Vec<OptionSet>,
}

/// Parsed `-p` / `--pattern` filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternFilter {
    raw: String,
}

impl PatternFilter {
    /// Parses and validates a test filter pattern (`E08006` on empty/unbalanced pattern).
    pub fn parse(raw: &str) -> Result<Self, Box<Diagnostic>> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(Box::new(Diagnostic::error(
                DiagnosticCode::from_static("E08006"),
                Span::new("<cli>", 1, 1, ByteRange::new(0, 0)),
                "test filter pattern `-p` must not be empty",
            )));
        }
        let mut depth = 0i32;
        for ch in trimmed.chars() {
            match ch {
                '[' | '(' => depth += 1,
                ']' | ')' => {
                    depth -= 1;
                    if depth < 0 {
                        return Err(Box::new(Diagnostic::error(
                            DiagnosticCode::from_static("E08006"),
                            Span::new("<cli>", 1, 1, ByteRange::new(0, 0)),
                            format!("unbalanced bracket in test pattern `{trimmed}`"),
                        )));
                    }
                }
                _ => {}
            }
        }
        if depth != 0 {
            return Err(Box::new(Diagnostic::error(
                DiagnosticCode::from_static("E08006"),
                Span::new("<cli>", 1, 1, ByteRange::new(0, 0)),
                format!("unclosed bracket in test pattern `{trimmed}`"),
            )));
        }
        Ok(Self {
            raw: trimmed.to_owned(),
        })
    }

    /// Returns `true` if `test_id` matches this pattern (substring or `*` glob).
    #[must_use]
    pub fn matches(&self, test_id: &str) -> bool {
        if self.raw.contains('*') {
            glob_match(&self.raw, test_id)
        } else {
            test_id.contains(&self.raw)
        }
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut dp = vec![vec![false; t.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p.len() {
        for j in 1..=t.len() {
            if p[i - 1] == '*' {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            } else if p[i - 1] == '?' || p[i - 1] == t[j - 1] {
                dp[i][j] = dp[i - 1][j - 1];
            }
        }
    }
    dp[p.len()][t.len()]
}

/// Flattens `tree` in exact definition order, acquiring `WithResourceLazy`
/// nodes only lazily when a selected test inside that scope executes.
pub fn flatten_test_tree(tree: &TestTree, pattern: Option<&PatternFilter>) -> FlattenedSuite {
    let patterns: Vec<PatternFilter> = pattern.cloned().into_iter().collect();
    flatten_test_tree_with_options(tree, &patterns, &OptionSet::default())
}

/// Flattens `tree` applying multiple `-p` patterns (combined via logical AND)
/// and propagating subtree [`OptionSet`] overrides.
pub fn flatten_test_tree_with_options(
    tree: &TestTree,
    patterns: &[PatternFilter],
    base_options: &OptionSet,
) -> FlattenedSuite {
    let mut flat = Vec::new();
    let mut resources = Vec::new();
    let mut lazy_slots = Vec::new();
    let mut lazy_scopes_by_test = Vec::new();
    let mut options_by_test = Vec::new();
    let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut path = Vec::new();
    let mut deps = Vec::new();
    let mut scopes = Vec::new();
    let mut lazy_scopes = Vec::new();
    let mut opts = base_options.clone();

    flatten_rec(
        tree,
        &mut path,
        &mut deps,
        &mut scopes,
        &mut lazy_scopes,
        &mut resources,
        &mut lazy_slots,
        &mut opts,
        &mut name_counts,
        &mut flat,
        &mut lazy_scopes_by_test,
        &mut options_by_test,
    );

    if !patterns.is_empty() {
        let mut kept_tests = Vec::with_capacity(flat.len());
        let mut kept_lazy = Vec::with_capacity(flat.len());
        let mut kept_opts = Vec::with_capacity(flat.len());
        for ((t, ls), opt) in flat
            .into_iter()
            .zip(lazy_scopes_by_test)
            .zip(options_by_test)
        {
            if patterns.iter().all(|p| p.matches(&t.test_id)) {
                kept_tests.push(t);
                kept_lazy.push(ls);
                kept_opts.push(opt);
            }
        }
        for (idx, item) in kept_tests.iter_mut().enumerate() {
            item.tree_index = idx;
        }
        flat = kept_tests;
        lazy_scopes_by_test = kept_lazy;
        options_by_test = kept_opts;
    }

    FlattenedSuite {
        tests: flat,
        resources,
        lazy_slots,
        lazy_scopes_by_test,
        options_by_test,
    }
}

#[allow(clippy::too_many_arguments)]
fn flatten_rec(
    node: &TestTree,
    path: &mut Vec<String>,
    deps: &mut Vec<AfterRequirement>,
    scopes: &mut Vec<usize>,
    lazy_scopes: &mut Vec<usize>,
    resources: &mut Vec<ResourceSpec>,
    lazy_slots: &mut Vec<Arc<ResourceSlot>>,
    opts: &mut OptionSet,
    name_counts: &mut BTreeMap<String, usize>,
    out: &mut Vec<FlattenedTest>,
    lazy_scopes_by_test: &mut Vec<Vec<usize>>,
    options_by_test: &mut Vec<OptionSet>,
) {
    match node {
        TestTree::SingleTest {
            name,
            effect_class,
            body,
        } => {
            path.push(name.clone());
            let base_id = path.join("/");
            let count = name_counts.entry(base_id.clone()).or_insert(0);
            *count += 1;
            let test_id = if *count == 1 {
                base_id
            } else {
                format!("{base_id}#{count}")
            };
            path.pop();

            let tree_index = out.len();
            out.push(FlattenedTest {
                tree_index,
                test_id,
                effect_class: *effect_class,
                deps: deps.clone(),
                resource_scopes: scopes.clone(),
                body: Arc::clone(body),
            });
            lazy_scopes_by_test.push(lazy_scopes.clone());
            options_by_test.push(opts.clone());
        }
        TestTree::Group { name, children } => {
            let pushed = !name.is_empty();
            if pushed {
                path.push(name.clone());
            }
            for child in children {
                flatten_rec(
                    child,
                    path,
                    deps,
                    scopes,
                    lazy_scopes,
                    resources,
                    lazy_slots,
                    opts,
                    name_counts,
                    out,
                    lazy_scopes_by_test,
                    options_by_test,
                );
            }
            if pushed {
                path.pop();
            }
        }
        TestTree::WithResource { spec, build } => {
            let scope_id = resources.len();
            let lazy_handle: Arc<std::sync::Mutex<Option<Arc<dyn Any + Send + Sync>>>> =
                Arc::new(std::sync::Mutex::new(None));
            let spec_acq = Arc::clone(&spec.acquire);
            let spec_rel = Arc::clone(&spec.release);
            let handle_for_acq = Arc::clone(&lazy_handle);
            let handle_for_rel = Arc::clone(&lazy_handle);

            match (spec_acq)() {
                Ok(val) => {
                    *handle_for_acq.lock().expect("res lock") = Some(Arc::clone(&val));
                    let wrapped_spec = ResourceSpec {
                        acquire: Arc::new(move || Ok(Arc::clone(&val))),
                        release: Arc::new(move |_| {
                            if let Some(v) = handle_for_rel.lock().expect("res lock").take() {
                                (spec_rel)(v);
                            }
                        }),
                    };
                    resources.push(wrapped_spec);
                    let inner = build(lazy_handle.lock().expect("res lock").as_ref().expect("set"));
                    scopes.push(scope_id);
                    flatten_rec(
                        &inner,
                        path,
                        deps,
                        scopes,
                        lazy_scopes,
                        resources,
                        lazy_slots,
                        opts,
                        name_counts,
                        out,
                        lazy_scopes_by_test,
                        options_by_test,
                    );
                    scopes.pop();
                }
                Err(err_msg) => {
                    path.push("<resource-error>".to_owned());
                    let test_id = path.join("/");
                    path.pop();
                    let tree_index = out.len();
                    out.push(FlattenedTest {
                        tree_index,
                        test_id,
                        effect_class: TestEffectClass::HostEffects,
                        deps: deps.clone(),
                        resource_scopes: scopes.clone(),
                        body: Arc::new(move |_| Err(err_msg.clone())),
                    });
                    lazy_scopes_by_test.push(lazy_scopes.clone());
                    options_by_test.push(opts.clone());
                }
            }
        }
        TestTree::WithResourceLazy { spec, build } => {
            let slot_id = lazy_slots.len();
            let slot = Arc::new(ResourceSlot::new(spec.clone()));
            lazy_slots.push(Arc::clone(&slot));
            let inner = build(slot);
            lazy_scopes.push(slot_id);
            flatten_rec(
                &inner,
                path,
                deps,
                scopes,
                lazy_scopes,
                resources,
                lazy_slots,
                opts,
                name_counts,
                out,
                lazy_scopes_by_test,
                options_by_test,
            );
            lazy_scopes.pop();
        }
        TestTree::After {
            dep_type,
            scope,
            inner,
        } => {
            deps.push(AfterRequirement {
                dep_type: *dep_type,
                scope: scope.clone(),
            });
            flatten_rec(
                inner,
                path,
                deps,
                scopes,
                lazy_scopes,
                resources,
                lazy_slots,
                opts,
                name_counts,
                out,
                lazy_scopes_by_test,
                options_by_test,
            );
            deps.pop();
        }
        TestTree::PlusTestOptions { modifier, inner } => {
            let prev = opts.clone();
            *opts = modifier(prev.clone());
            flatten_rec(
                inner,
                path,
                deps,
                scopes,
                lazy_scopes,
                resources,
                lazy_slots,
                opts,
                name_counts,
                out,
                lazy_scopes_by_test,
                options_by_test,
            );
            *opts = prev;
        }
        TestTree::AskOptions { build } => {
            let inner = build(opts);
            flatten_rec(
                &inner,
                path,
                deps,
                scopes,
                lazy_scopes,
                resources,
                lazy_slots,
                opts,
                name_counts,
                out,
                lazy_scopes_by_test,
                options_by_test,
            );
        }
    }
}

fn eval_awk_pattern(expr: &str, text: &str) -> bool {
    let trimmed = expr.trim();
    if trimmed.contains("||") {
        return trimmed.split("||").any(|part| eval_awk_pattern(part, text));
    }
    if trimmed.contains("&&") {
        return trimmed.split("&&").all(|part| eval_awk_pattern(part, text));
    }
    if let Some(rest) = trimmed.strip_prefix('!') {
        return !eval_awk_pattern(rest, text);
    }
    let pat = trimmed
        .strip_prefix('/')
        .and_then(|s| s.strip_suffix('/'))
        .unwrap_or(trimmed);
    ere_match(pat, text)
}

fn ere_match(pattern: &str, text: &str) -> bool {
    if pattern.is_empty() {
        return true;
    }
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut alts = Vec::new();
    for (idx, ch) in pattern.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => {
                alts.push(&pattern[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if !alts.is_empty() {
        alts.push(&pattern[start..]);
        return alts.into_iter().any(|alt| ere_match(alt, text));
    }

    let anchored_start = pattern.starts_with('^');
    let anchored_end = pattern.ends_with('$');
    let core = pattern
        .strip_prefix('^')
        .unwrap_or(pattern)
        .strip_suffix('$')
        .unwrap_or_else(|| pattern.strip_prefix('^').unwrap_or(pattern));

    let p_chars: Vec<char> = core.chars().collect();
    let t_chars: Vec<char> = text.chars().collect();
    if anchored_start && anchored_end {
        return ere_match_here(&p_chars, &t_chars) == Some(t_chars.len());
    }
    if anchored_start {
        return ere_match_here(&p_chars, &t_chars).is_some();
    }
    for offset in 0..=t_chars.len() {
        if let Some(end) = ere_match_here(&p_chars, &t_chars[offset..])
            && (!anchored_end || offset + end == t_chars.len())
        {
            return true;
        }
    }
    false
}

fn ere_match_here(pat: &[char], text: &[char]) -> Option<usize> {
    if pat.is_empty() {
        return Some(0);
    }
    if pat.len() >= 2 && pat[1] == '*' {
        return ere_match_star(pat[0], &pat[2..], text);
    }
    if pat.len() >= 2 && pat[1] == '+' {
        if !text.is_empty() && (pat[0] == '.' || pat[0] == text[0]) {
            return ere_match_star(pat[0], &pat[2..], &text[1..]).map(|n| n + 1);
        }
        return None;
    }
    if pat.len() >= 2 && pat[1] == '?' {
        if !text.is_empty()
            && (pat[0] == '.' || pat[0] == text[0])
            && let Some(n) = ere_match_here(&pat[2..], &text[1..])
        {
            return Some(n + 1);
        }
        return ere_match_here(&pat[2..], text);
    }
    if !text.is_empty() && (pat[0] == '.' || pat[0] == text[0]) {
        return ere_match_here(&pat[1..], &text[1..]).map(|n| n + 1);
    }
    None
}

fn ere_match_star(c: char, pat: &[char], text: &[char]) -> Option<usize> {
    for i in 0..=text.len() {
        if let Some(rest) = ere_match_here(pat, &text[i..]) {
            return Some(i + rest);
        }
        if i == text.len() || (c != '.' && text[i] != c) {
            break;
        }
    }
    None
}
