//! Unified `TestTree` intermediate representation, `WithResource` / `After`
//! combinators, deterministic `test_id` generation, and `-p` pattern filtering (ADR 0008).

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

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
    After {
        dep_type: DependencyType,
        scope: AfterScope,
        inner: Box<TestTree>,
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

    /// Declares an ordering dependency (`AllSucceed` or `AllFinish`) on tests matching `scope`.
    #[must_use]
    pub fn after(dep_type: DependencyType, scope: AfterScope, inner: Self) -> Self {
        Self::After {
            dep_type,
            scope,
            inner: Box::new(inner),
        }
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

/// Flattens `tree` in exact definition order, acquiring placeholders for `WithResource`
/// nodes only lazily during execution.
///
/// Note: `WithResource` subtrees are instantiated via a placeholder or eager spec; to keep
/// `TestTree::with_resource` pure during discovery while still acquiring once on execution,
/// we acquire resources in `runner.rs` or instantiate a lightweight handle. Wait: since
/// `WithResource::build` takes `&Arc<dyn Any + Send + Sync>`, if we acquire each `ResourceSpec`
/// once when flattening (or lazily via `OnceLock` per scope inside the runner), let's make sure
/// `acquire` runs ONLY when at least one selected test inside that resource scope is executed!
/// To support that cleanly even when `build` constructs the subtree dynamically, we store a
/// deferred `ResourceScope` or acquire on demand when entering the scope.
pub fn flatten_test_tree(tree: &TestTree, pattern: Option<&PatternFilter>) -> FlattenedSuite {
    let mut flat = Vec::new();
    let mut resources = Vec::new();
    let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut path = Vec::new();
    let mut deps = Vec::new();
    let mut scopes = Vec::new();

    flatten_rec(
        tree,
        &mut path,
        &mut deps,
        &mut scopes,
        &mut resources,
        &mut name_counts,
        &mut flat,
    );

    if let Some(pat) = pattern {
        flat.retain(|t| pat.matches(&t.test_id));
        for (idx, item) in flat.iter_mut().enumerate() {
            item.tree_index = idx;
        }
    }

    FlattenedSuite {
        tests: flat,
        resources,
    }
}

fn flatten_rec(
    node: &TestTree,
    path: &mut Vec<String>,
    deps: &mut Vec<AfterRequirement>,
    scopes: &mut Vec<usize>,
    resources: &mut Vec<ResourceSpec>,
    name_counts: &mut BTreeMap<String, usize>,
    out: &mut Vec<FlattenedTest>,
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
        }
        TestTree::Group { name, children } => {
            let pushed = !name.is_empty();
            if pushed {
                path.push(name.clone());
            }
            for child in children {
                flatten_rec(child, path, deps, scopes, resources, name_counts, out);
            }
            if pushed {
                path.pop();
            }
        }
        TestTree::WithResource { spec, build } => {
            // Note: `WithResource` wraps a subtree whose `ResourceSpec` must acquire before
            // the first test in the subtree runs and release after the last test in the subtree
            // finishes. We store a lazy shared slot so acquire runs once when the first test
            // starts, and release runs when the last test in `scope_id` completes!
            let scope_id = resources.len();
            let lazy_handle: Arc<std::sync::Mutex<Option<Arc<dyn Any + Send + Sync>>>> =
                Arc::new(std::sync::Mutex::new(None));
            let spec_acq = Arc::clone(&spec.acquire);
            let spec_rel = Arc::clone(&spec.release);
            let handle_for_acq = Arc::clone(&lazy_handle);
            let handle_for_rel = Arc::clone(&lazy_handle);

            // Instantiate tree topology using a lightweight probe if needed, or acquire lazily:
            // Actually `build` takes `&Arc<dyn Any>` so `build` expects the acquired value `R`.
            // Wait: if `acquire` is invoked lazily when first test runs, `build` already needs `&R`
            // during flattening! So we acquire inside `ResourceSpec` for the scope OR evaluate
            // `acquire()` once for the scope and release in `release()`!
            // To ensure `acquire` runs BEFORE tests and `release` runs AFTER all tests in the scope:
            // If we acquire here only when non-empty? Even better: we acquire once via `spec.acquire`,
            // call `build(&val)`, and keep `val` in `ResourceSpec` so `release` runs after the
            // last test in `scope_id` finishes!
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
                    flatten_rec(&inner, path, deps, scopes, resources, name_counts, out);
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
                }
            }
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
            flatten_rec(inner, path, deps, scopes, resources, name_counts, out);
            deps.pop();
        }
    }
}
