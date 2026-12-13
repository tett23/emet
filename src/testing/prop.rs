//! Hedgehog-style integrated shrinking via lazy rose trees (`Rose`),
//! explicit shrinking-origin `Range`s, and composable `Gen` combinators (ADR 0008).

use std::sync::Arc;

use crate::testing::sandbox::splitmix64;

type RoseBindFn<T, U> = Arc<dyn Fn(&T) -> Rose<U> + Send + Sync>;

/// A lazy rose tree pairing a generated value with lazily computed shrink candidates.
#[derive(Clone)]
pub struct Rose<T> {
    pub value: T,
    children: Arc<dyn Fn() -> Vec<Rose<T>> + Send + Sync>,
}

impl<T: std::fmt::Debug> std::fmt::Debug for Rose<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rose").field("value", &self.value).finish()
    }
}

impl<T: Clone + Send + Sync + 'static> Rose<T> {
    /// Creates a leaf rose node with no shrinks.
    #[must_use]
    pub fn pure(value: T) -> Self {
        Self {
            value,
            children: Arc::new(Vec::new),
        }
    }

    /// Creates a rose node with a lazy shrink-children closure.
    #[must_use]
    pub fn node(value: T, children: impl Fn() -> Vec<Rose<T>> + Send + Sync + 'static) -> Self {
        Self {
            value,
            children: Arc::new(children),
        }
    }

    /// Evaluates immediate shrink candidates.
    #[must_use]
    pub fn shrinks(&self) -> Vec<Rose<T>> {
        (self.children)()
    }

    /// Maps `f` over the value and lazily over all shrink subtrees.
    #[must_use]
    pub fn map<U: Clone + Send + Sync + 'static>(
        self,
        f: impl Fn(&T) -> U + Send + Sync + 'static,
    ) -> Rose<U> {
        let f_arc = Arc::new(f);
        Self::map_arc(self, f_arc)
    }

    fn map_arc<U: Clone + Send + Sync + 'static>(
        self,
        f: Arc<dyn Fn(&T) -> U + Send + Sync>,
    ) -> Rose<U> {
        let mapped_val = f(&self.value);
        let children_fn = Arc::clone(&self.children);
        Rose::node(mapped_val, move || {
            (children_fn)()
                .into_iter()
                .map(|c| c.map_arc(Arc::clone(&f)))
                .collect()
        })
    }

    /// Monadic bind over rose trees: shrinks both outer and inner trees while
    /// preserving generator invariants.
    #[must_use]
    pub fn bind<U: Clone + Send + Sync + 'static>(
        self,
        f: impl Fn(&T) -> Rose<U> + Send + Sync + 'static,
    ) -> Rose<U> {
        let f_arc = Arc::new(f);
        Self::bind_arc(self, f_arc)
    }

    fn bind_arc<U: Clone + Send + Sync + 'static>(self, f: RoseBindFn<T, U>) -> Rose<U> {
        let inner = f(&self.value);
        let inner_val = inner.value.clone();
        let outer_children = Arc::clone(&self.children);
        let inner_children = Arc::clone(&inner.children);
        Rose::node(inner_val, move || {
            let mut out: Vec<Rose<U>> = (outer_children)()
                .into_iter()
                .map(|oc| oc.bind_arc(Arc::clone(&f)))
                .collect();
            out.extend((inner_children)());
            out
        })
    }

    /// Prunes the shrink tree so only nodes satisfying `pred` remain.
    #[must_use]
    pub fn filter(self, pred: Arc<dyn Fn(&T) -> bool + Send + Sync>) -> Option<Self> {
        if !pred(&self.value) {
            return None;
        }
        let children_fn = Arc::clone(&self.children);
        Some(Self::node(self.value, move || {
            (children_fn)()
                .into_iter()
                .filter_map(|c| c.filter(Arc::clone(&pred)))
                .collect()
        }))
    }
}

/// Hedgehog-style `Range` with explicit shrinking origin and size scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    Constant { lo: i64, hi: i64, origin: i64 },
    Linear { lo: i64, hi: i64, origin: i64 },
}

impl Range {
    /// Constant single-value range (`origin == x`, `bounds == (x, x)`).
    #[must_use]
    pub const fn constant(x: i64) -> Self {
        Self::Constant {
            lo: x,
            hi: x,
            origin: x,
        }
    }

    /// Uniform range `[lo, hi]` with explicit shrinking `origin` (`constantFrom`).
    #[must_use]
    pub fn constant_from(origin: i64, lo: i64, hi: i64) -> Self {
        let (min_v, max_v) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        Self::Constant {
            lo: min_v,
            hi: max_v,
            origin: origin.clamp(min_v, max_v),
        }
    }

    /// Size-scaled linear range `[lo, hi]` shrinking toward `lo` (`linear`).
    #[must_use]
    pub fn linear(lo: i64, hi: i64) -> Self {
        let (min_v, max_v) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        Self::Linear {
            lo: min_v,
            hi: max_v,
            origin: lo.clamp(min_v, max_v),
        }
    }

    /// Size-scaled linear range `[lo, hi]` shrinking toward explicit `origin` (`linearFrom`).
    #[must_use]
    pub fn linear_from(origin: i64, lo: i64, hi: i64) -> Self {
        let (min_v, max_v) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        Self::Linear {
            lo: min_v,
            hi: max_v,
            origin: origin.clamp(min_v, max_v),
        }
    }

    /// Returns the shrinking origin of this range.
    #[must_use]
    pub const fn origin(self) -> i64 {
        match self {
            Self::Constant { origin, .. } | Self::Linear { origin, .. } => origin,
        }
    }

    /// Computes inclusive `(lower, upper)` bounds at generator `size` (`0..=99`).
    #[must_use]
    pub fn bounds(self, size: usize) -> (i64, i64) {
        match self {
            Self::Constant { lo, hi, .. } => (lo, hi),
            Self::Linear { lo, hi, origin } => {
                let s = (size.min(99) + 1) as i128;
                let lo_off = (i128::from(lo) - i128::from(origin)) * s / 100;
                let hi_off = (i128::from(hi) - i128::from(origin)) * s / 100;
                let eff_lo = (i128::from(origin) + lo_off).clamp(i128::from(lo), i128::from(hi));
                let eff_hi = (i128::from(origin) + hi_off).clamp(i128::from(lo), i128::from(hi));
                (eff_lo as i64, eff_hi as i64)
            }
        }
    }
}

/// Composable integrated-shrinking generator (`(size, seed) -> Rose<T>`).
#[derive(Clone)]
pub struct Gen<T> {
    run_fn: Arc<dyn Fn(usize, u64) -> Rose<T> + Send + Sync>,
}

impl<T: Clone + Send + Sync + 'static> Gen<T> {
    /// Builds a generator from a `(size, seed) -> Rose<T>` function.
    #[must_use]
    pub fn from_fn(f: impl Fn(usize, u64) -> Rose<T> + Send + Sync + 'static) -> Self {
        Self {
            run_fn: Arc::new(f),
        }
    }

    /// Runs the generator at `size` with deterministic `seed`.
    #[must_use]
    pub fn run(&self, size: usize, seed: u64) -> Rose<T> {
        (self.run_fn)(size, seed)
    }

    /// Always produces `value` with no shrinks.
    #[must_use]
    pub fn constant(value: T) -> Self {
        Self::from_fn(move |_, _| Rose::pure(value.clone()))
    }

    /// Maps a pure function over generated values and shrink trees.
    #[must_use]
    pub fn map<U: Clone + Send + Sync + 'static>(
        self,
        f: impl Fn(&T) -> U + Send + Sync + 'static,
    ) -> Gen<U> {
        let f_arc: Arc<dyn Fn(&T) -> U + Send + Sync> = Arc::new(f);
        let run_fn = Arc::clone(&self.run_fn);
        Gen::from_fn(move |size, seed| (run_fn)(size, seed).map_arc(Arc::clone(&f_arc)))
    }

    /// Monadic bind preserving integrated shrinking.
    #[must_use]
    pub fn bind<U: Clone + Send + Sync + 'static>(
        self,
        f: impl Fn(&T) -> Gen<U> + Send + Sync + 'static,
    ) -> Gen<U> {
        let f_arc = Arc::new(f);
        let run_fn = Arc::clone(&self.run_fn);
        Gen::from_fn(move |size, seed| {
            let left_seed = splitmix64(seed ^ 0x9e37_79b9_7f4a_7c15);
            let right_seed = splitmix64(seed ^ 0xbf58_476d_1ce4_e5b9);
            let outer = (run_fn)(size, left_seed);
            let f_inner = Arc::clone(&f_arc);
            outer.bind(move |a| (f_inner)(a).run(size, right_seed))
        })
    }

    /// Filters generated values and prunes shrink trees so invalid values never appear.
    #[must_use]
    pub fn filter(self, pred: impl Fn(&T) -> bool + Send + Sync + 'static) -> Self {
        let pred_arc: Arc<dyn Fn(&T) -> bool + Send + Sync> = Arc::new(pred);
        let run_fn = Arc::clone(&self.run_fn);
        Self::from_fn(move |size, seed| {
            let mut cur_seed = splitmix64(seed);
            for attempt in 0..1024 {
                let candidate = (run_fn)(size.saturating_add(attempt / 16), cur_seed);
                if let Some(filtered) = candidate.filter(Arc::clone(&pred_arc)) {
                    return filtered;
                }
                cur_seed = splitmix64(cur_seed);
            }
            (run_fn)(size, cur_seed)
        })
    }

    /// Uniformly selects an element from `items` (shrinking toward index 0).
    #[must_use]
    pub fn element(items: Vec<T>) -> Self {
        assert!(!items.is_empty(), "Gen::element requires non-empty items");
        Gen::<i64>::int(Range::constant_from(0, 0, (items.len() - 1) as i64))
            .map(move |idx| items[*idx as usize].clone())
    }
}

impl Gen<i64> {
    /// Generates an `i64` within `range` with binary-search shrinking toward `range.origin()`.
    #[must_use]
    pub fn int(range: Range) -> Self {
        Self::from_fn(move |size, seed| {
            let (lo, hi) = range.bounds(size);
            let origin = range.origin().clamp(lo, hi);
            let val = sample_range_i64(seed, lo, hi);
            rose_toward_origin(val, origin)
        })
    }

    /// Uniformly chooses an integer in `[lo, hi]`.
    #[must_use]
    pub fn choose(lo: i64, hi: i64) -> Self {
        Self::int(Range::constant_from(lo, lo, hi))
    }
}

impl Gen<u64> {
    /// Generates a `u64` within `range` with integrated shrinking toward `range.origin().max(0)`.
    #[must_use]
    pub fn nat(range: Range) -> Self {
        Gen::<i64>::int(range).map(|v| (*v).max(0) as u64)
    }
}

impl Gen<bool> {
    /// Generates a `bool` shrinking `true` -> `false`.
    #[must_use]
    pub fn bool() -> Self {
        Gen::<i64>::int(Range::constant_from(0, 0, 1)).map(|v| *v != 0)
    }
}

impl Gen<char> {
    /// Generates a `char` in `[lo, hi]` shrinking toward `lo`.
    #[must_use]
    pub fn char(lo: char, hi: char) -> Self {
        let (a, b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        Gen::<i64>::int(Range::constant_from(
            i64::from(a as u32),
            i64::from(a as u32),
            i64::from(b as u32),
        ))
        .map(|c| char::from_u32(*c as u32).unwrap_or('a'))
    }
}

impl Gen<String> {
    /// Generates a `String` whose length follows `len_range` and characters follow `char_gen`.
    #[must_use]
    pub fn string(len_range: Range, char_gen: Gen<char>) -> Self {
        Gen::<Vec<char>>::list(len_range, char_gen).map(|cs| cs.iter().collect())
    }
}

impl<T: Clone + Send + Sync + 'static> Gen<Vec<T>> {
    /// Generates a `Vec<T>` with integrated shrinking on both list length and elements.
    #[must_use]
    pub fn list(len_range: Range, elem_gen: Gen<T>) -> Self {
        Self::from_fn(move |size, seed| {
            let (lo, hi) = len_range.bounds(size);
            let len = sample_range_i64(splitmix64(seed), lo.max(0), hi.max(0)) as usize;
            let mut elem_roses = Vec::with_capacity(len);
            let mut s = splitmix64(seed ^ 0xa076_1d64_78bd_642f);
            for _ in 0..len {
                elem_roses.push(elem_gen.run(size, s));
                s = splitmix64(s);
            }
            rose_list(elem_roses, len_range.origin().max(0) as usize)
        })
    }
}

impl<T: Clone + Send + Sync + 'static> Gen<Option<T>> {
    /// Generates `Option<T>` shrinking `Some(x)` -> `None` and shrinking `x`.
    #[must_use]
    pub fn maybe(inner: Gen<T>) -> Self {
        Self::from_fn(move |size, seed| {
            let s1 = splitmix64(seed);
            if s1.is_multiple_of(4) {
                Rose::pure(None)
            } else {
                let inner_rose = inner.run(size, splitmix64(s1));
                let val = Some(inner_rose.value.clone());
                let inner_children = Arc::clone(&inner_rose.children);
                Rose::node(val, move || {
                    let mut out = vec![Rose::pure(None)];
                    out.extend(
                        (inner_children)()
                            .into_iter()
                            .map(|c| c.map(|v| Some(v.clone()))),
                    );
                    out
                })
            }
        })
    }
}

impl<A: Clone + Send + Sync + 'static, B: Clone + Send + Sync + 'static> Gen<(A, B)> {
    /// Generates a pair `(A, B)` shrinking both components.
    #[must_use]
    pub fn tuple(ga: Gen<A>, gb: Gen<B>) -> Self {
        Self::from_fn(move |size, seed| {
            let ra = ga.run(size, splitmix64(seed ^ 1));
            let rb = gb.run(size, splitmix64(seed ^ 2));
            rose_pair(ra, rb)
        })
    }
}

/// Outcome of running a property test via [`check_prop`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropOutcome<T, E = String> {
    Passed {
        tests_run: usize,
    },
    Falsified {
        tests_run: usize,
        shrink_steps: usize,
        initial_value: T,
        shrunk_value: T,
        failure_message: E,
    },
}

/// Runs `tests` trials of `prop` over `gen` starting from `seed`, shrinking any
/// counterexample through the rose tree to find a minimal failure.
pub fn check_prop<T, F>(tests: usize, seed: u64, generator: &Gen<T>, prop: F) -> PropOutcome<T>
where
    T: Clone + Send + Sync + 'static,
    F: Fn(&T) -> Result<(), String>,
{
    check_prop_with_failure(tests, seed, generator, prop)
}

pub(crate) fn check_prop_with_failure<T, E, F>(
    tests: usize,
    seed: u64,
    generator: &Gen<T>,
    prop: F,
) -> PropOutcome<T, E>
where
    T: Clone + Send + Sync + 'static,
    F: Fn(&T) -> Result<(), E>,
{
    let total = tests.max(1);
    for idx in 0..total {
        let size = (idx * 100) / total;
        let case_seed = splitmix64(seed ^ (idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let rose = generator.run(size, case_seed);
        if let Err(msg) = prop(&rose.value) {
            let initial_value = rose.value.clone();
            let (shrunk, shrink_steps, last_msg) = shrink_rose(rose, msg, &prop);
            return PropOutcome::Falsified {
                tests_run: idx + 1,
                shrink_steps,
                initial_value,
                shrunk_value: shrunk,
                failure_message: last_msg,
            };
        }
    }
    PropOutcome::Passed { tests_run: total }
}

fn shrink_rose<T, E, F>(mut cur: Rose<T>, mut cur_msg: E, prop: &F) -> (T, usize, E)
where
    T: Clone + Send + Sync + 'static,
    F: Fn(&T) -> Result<(), E>,
{
    let mut steps = 0usize;
    while steps < 256 {
        let mut advanced = false;
        for child in cur.shrinks() {
            if let Err(next_msg) = prop(&child.value) {
                cur = child;
                cur_msg = next_msg;
                steps += 1;
                advanced = true;
                break;
            }
        }
        if !advanced {
            break;
        }
    }
    (cur.value, steps, cur_msg)
}

fn sample_range_i64(seed: u64, lo: i64, hi: i64) -> i64 {
    if lo >= hi {
        return lo;
    }
    let span = lo.abs_diff(hi);
    if span == u64::MAX {
        return splitmix64(seed) as i64;
    }
    let offset = splitmix64(seed) % (span + 1);
    lo.wrapping_add_unsigned(offset)
}

/// Builds a rose tree shrinking `val` toward `origin` by halving distance.
pub fn rose_toward_origin(val: i64, origin: i64) -> Rose<i64> {
    if val == origin {
        return Rose::pure(val);
    }
    Rose::node(val, move || {
        let mut cands = Vec::new();
        cands.push(origin);
        let diff = i128::from(val) - i128::from(origin);
        let mut step = diff / 2;
        while step != 0 {
            let cand = (i128::from(val) - step) as i64;
            if cand != origin && cand != val && !cands.contains(&cand) {
                cands.push(cand);
            }
            step /= 2;
        }
        let toward_one = if val > origin { val - 1 } else { val + 1 };
        if toward_one != val && !cands.contains(&toward_one) {
            cands.push(toward_one);
        }
        cands
            .into_iter()
            .map(|c| rose_toward_origin(c, origin))
            .collect()
    })
}

fn rose_list<T: Clone + Send + Sync + 'static>(
    elems: Vec<Rose<T>>,
    min_len: usize,
) -> Rose<Vec<T>> {
    let cur_val: Vec<T> = elems.iter().map(|r| r.value.clone()).collect();
    Rose::node(cur_val, move || {
        let mut out = Vec::new();
        // 1. Shrink list length by halving / removing elements down to `min_len`.
        if elems.len() > min_len {
            let n = elems.len();
            let half = (n / 2).max(min_len);
            if half < n {
                out.push(rose_list(elems[..half].to_vec(), min_len));
            }
            for drop_idx in 0..n {
                if n > min_len {
                    let mut reduced = elems.clone();
                    reduced.remove(drop_idx);
                    out.push(rose_list(reduced, min_len));
                }
            }
        }
        // 2. Shrink each element individually.
        for (idx, elem_rose) in elems.iter().enumerate() {
            for shrunk_elem in elem_rose.shrinks() {
                let mut next = elems.clone();
                next[idx] = shrunk_elem;
                out.push(rose_list(next, min_len));
            }
        }
        out
    })
}

fn rose_pair<A: Clone + Send + Sync + 'static, B: Clone + Send + Sync + 'static>(
    ra: Rose<A>,
    rb: Rose<B>,
) -> Rose<(A, B)> {
    let val = (ra.value.clone(), rb.value.clone());
    Rose::node(val, move || {
        let mut out = Vec::new();
        for ca in ra.shrinks() {
            out.push(rose_pair(ca, rb.clone()));
        }
        for cb in rb.shrinks() {
            out.push(rose_pair(ra.clone(), cb));
        }
        out
    })
}
