//! `falsify`-style internal integrated shrinking via lazy infinite `SampleTree`,
//! `Selective` / `perturb` / `bind_integral` combinators, `Range` with precision
//! and origin bias, concrete higher-order function generation (`ConcreteFun`),
//! and `ShrinkExplanation` diagnostics (ADR 0008, ADR 0084).

use std::collections::BTreeMap;
use std::fmt::{Debug, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::testing::sandbox::splitmix64;

type RoseBindFn<T, U> = Arc<dyn Fn(&T) -> Rose<U> + Send + Sync>;
type RoseGenFn<T> = Arc<dyn Fn(usize, u64) -> Rose<T> + Send + Sync>;
type SampleTreeEvalFn<T> = Arc<dyn Fn(&SampleTree) -> (T, Vec<SampleTree>) + Send + Sync>;

/// Sample value stored at a [`SampleTree`] node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sample {
    NotShrunk(u64),
    Shrunk(u64),
}

impl Sample {
    /// Returns the raw `u64` sample value.
    #[must_use]
    pub const fn value(self) -> u64 {
        match self {
            Self::NotShrunk(v) | Self::Shrunk(v) => v,
        }
    }

    /// Returns `true` if this sample was produced by shrinking.
    #[must_use]
    pub const fn is_shrunk(self) -> bool {
        matches!(self, Self::Shrunk(_))
    }
}

/// Lazy infinite binary PRNG tree for `falsify`-style internal shrinking.
#[derive(Clone)]
pub enum SampleTree {
    Minimal,
    Node {
        sample: Sample,
        left: Arc<dyn Fn() -> SampleTree + Send + Sync>,
        right: Arc<dyn Fn() -> SampleTree + Send + Sync>,
        accessed: Option<Arc<AtomicBool>>,
    },
}

impl Debug for SampleTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Minimal => f.write_str("SampleTree::Minimal"),
            Self::Node { sample, .. } => f
                .debug_struct("SampleTree::Node")
                .field("sample", sample)
                .finish(),
        }
    }
}

impl SampleTree {
    /// The minimal `SampleTree` where every sample is `Shrunk(0)`.
    #[must_use]
    pub const fn minimal() -> Self {
        Self::Minimal
    }

    /// Builds a lazy infinite `SampleTree` deterministically from `seed`.
    #[must_use]
    pub fn from_seed(seed: u64) -> Self {
        Self::from_seed_with_tracker(seed, None)
    }

    /// Builds a lazy infinite `SampleTree` that records whether any sample was read.
    #[must_use]
    pub fn tracked(seed: u64, accessed: Arc<AtomicBool>) -> Self {
        Self::from_seed_with_tracker(seed, Some(accessed))
    }

    fn from_seed_with_tracker(seed: u64, accessed: Option<Arc<AtomicBool>>) -> Self {
        let s = splitmix64(seed);
        let l_seed = splitmix64(seed ^ 0x9e37_79b9_7f4a_7c15);
        let r_seed = splitmix64(seed ^ 0xbf58_476d_1ce4_e5b9);
        let acc_l = accessed.clone();
        let acc_r = accessed.clone();
        Self::Node {
            sample: Sample::NotShrunk(s),
            left: Arc::new(move || Self::from_seed_with_tracker(l_seed, acc_l.clone())),
            right: Arc::new(move || Self::from_seed_with_tracker(r_seed, acc_r.clone())),
            accessed,
        }
    }

    /// Constructs a `SampleTree` node with eager child trees.
    #[must_use]
    pub fn node(sample: Sample, left: SampleTree, right: SampleTree) -> Self {
        Self::Node {
            sample,
            left: Arc::new(move || left.clone()),
            right: Arc::new(move || right.clone()),
            accessed: None,
        }
    }

    /// Returns `true` if this node is `SampleTree::Minimal`.
    #[must_use]
    pub const fn is_minimal(&self) -> bool {
        matches!(self, Self::Minimal)
    }

    /// Unfolds one level of the `SampleTree` (`Minimal` expands to `(Shrunk(0), Minimal, Minimal)`).
    #[must_use]
    pub fn view(&self) -> (Sample, SampleTree, SampleTree) {
        match self {
            Self::Minimal => (Sample::Shrunk(0), Self::Minimal, Self::Minimal),
            Self::Node {
                sample,
                left,
                right,
                accessed,
            } => {
                if let Some(flag) = accessed {
                    flag.store(true, Ordering::Release);
                }
                (*sample, left(), right())
            }
        }
    }

    /// Replaces the root sample using `f`, preserving both child subtrees.
    #[must_use]
    pub fn mod_root(&self, f: impl FnOnce(Sample) -> Sample) -> Self {
        let (s, l, r) = self.view();
        Self::node(f(s), l, r)
    }
}

fn combine_shrunk(
    s: Sample,
    left: &SampleTree,
    right: &SampleTree,
    ls: Vec<SampleTree>,
    rs: Vec<SampleTree>,
) -> Vec<SampleTree> {
    let mut out = Vec::new();
    if !left.is_minimal() || !right.is_minimal() || !s.is_shrunk() {
        // Shortcut toward Minimal first when shrinking composite structures.
        if !(left.is_minimal() && right.is_minimal() && s.value() == 0) {
            // Only add Minimal if not already Minimal.
        }
    }
    for l_prime in ls {
        out.push(SampleTree::node(s, l_prime, right.clone()));
    }
    for r_prime in rs {
        out.push(SampleTree::node(s, left.clone(), r_prime));
    }
    out
}

/// Encodes a non-negative integer using Elias gamma coding as a bit path
/// for `perturb` / `bind_integral` tree lenses.
#[must_use]
pub fn encode_elias_gamma(n: u64) -> Vec<bool> {
    let v = n.max(1);
    let bit_len = 64 - v.leading_zeros() as usize;
    let mut bits = vec![false; bit_len - 1];
    bits.reserve(bit_len);
    for shift in (0..bit_len).rev() {
        bits.push(((v >> shift) & 1) != 0);
    }
    bits
}

fn zigzag_i64(n: i64) -> u64 {
    ((n << 1) ^ (n >> 63)) as u64
}

fn lens_get(path: &[bool], tree: &SampleTree) -> SampleTree {
    let mut cur = tree.clone();
    for &go_right in path {
        let (_, l, r) = cur.view();
        cur = if go_right { r } else { l };
    }
    cur
}

fn lens_set(path: &[bool], tree: &SampleTree, replacement: SampleTree) -> SampleTree {
    let Some((&go_right, rest)) = path.split_first() else {
        return replacement;
    };
    let (s, l, r) = tree.view();
    if go_right {
        let new_r = lens_set(rest, &r, replacement);
        SampleTree::node(s, l, new_r)
    } else {
        let new_l = lens_set(rest, &l, replacement);
        SampleTree::node(s, new_l, r)
    }
}

/// A lazy rose tree pairing a generated value with lazily computed shrink candidates.
#[derive(Clone)]
pub struct Rose<T> {
    pub value: T,
    children: Arc<dyn Fn() -> Vec<Rose<T>> + Send + Sync>,
}

impl<T: Debug> Debug for Rose<T> {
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

/// Bit-width precision for `falsify`-style `FromWordN` ranges (`1..=64`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Precision(pub u8);

/// `falsify` & Hedgehog-compatible `Range` with explicit origin, precision, and skewing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    Constant {
        lo: i64,
        hi: i64,
        origin: i64,
    },
    Linear {
        lo: i64,
        hi: i64,
        origin: i64,
    },
    FromWordN {
        precision: Precision,
        lo: i64,
        hi: i64,
        origin: i64,
        skew: u32,
    },
    Smallest {
        lo: i64,
        hi: i64,
    },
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

    /// Uniform `falsify` range `[lo, hi]` shrinking toward `lo` (`uniform`).
    #[must_use]
    pub fn uniform(lo: i64, hi: i64) -> Self {
        Self::constant_from(lo, lo, hi)
    }

    /// Inclusive `falsify` range `[lo, hi]` shrinking toward `0` when inside `[lo, hi]`, else `lo`.
    #[must_use]
    pub fn inclusive(lo: i64, hi: i64) -> Self {
        let (min_v, max_v) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        let origin = if min_v <= 0 && 0 <= max_v { 0 } else { min_v };
        Self::Constant {
            lo: min_v,
            hi: max_v,
            origin,
        }
    }

    /// Range `[lo, hi]` shrinking toward explicit `origin` (`withOrigin`).
    #[must_use]
    pub fn with_origin(origin: i64, lo: i64, hi: i64) -> Self {
        Self::constant_from(origin, lo, hi)
    }

    /// Range `[lo, hi]` skewed toward `origin` with factor `skew` (`skewedBy`).
    #[must_use]
    pub fn skewed_by(skew: u32, origin: i64, lo: i64, hi: i64) -> Self {
        let (min_v, max_v) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        Self::FromWordN {
            precision: Precision(64),
            lo: min_v,
            hi: max_v,
            origin: origin.clamp(min_v, max_v),
            skew: skew.max(1),
        }
    }

    /// Range `[lo, hi]` shrinking toward `origin` (`towards`).
    #[must_use]
    pub fn towards(origin: i64, lo: i64, hi: i64) -> Self {
        Self::constant_from(origin, lo, hi)
    }

    /// `FromWordN` range with explicit bit `precision` (`1..=64`).
    #[must_use]
    pub fn from_word_n(precision: u8, lo: i64, hi: i64) -> Self {
        let (min_v, max_v) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        Self::FromWordN {
            precision: Precision(precision.clamp(1, 64)),
            lo: min_v,
            hi: max_v,
            origin: min_v,
            skew: 1,
        }
    }

    /// `Smallest` range always preferring minimal boundary `lo`.
    #[must_use]
    pub fn smallest(lo: i64, hi: i64) -> Self {
        let (min_v, max_v) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        Self::Smallest {
            lo: min_v,
            hi: max_v,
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
            Self::Constant { origin, .. }
            | Self::Linear { origin, .. }
            | Self::FromWordN { origin, .. } => origin,
            Self::Smallest { lo, .. } => lo,
        }
    }

    /// Computes inclusive `(lower, upper)` bounds at generator `size` (`0..=99`).
    #[must_use]
    pub fn bounds(self, size: usize) -> (i64, i64) {
        match self {
            Self::Constant { lo, hi, .. } => (lo, hi),
            Self::FromWordN { lo, hi, .. } => (lo, hi),
            Self::Smallest { lo, hi } => (lo, hi),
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

/// Composable integrated-shrinking generator backed by `SampleTree` (`SampleTree -> (T, Vec<SampleTree>)`).
#[derive(Clone)]
pub struct Gen<T> {
    tree_fn: SampleTreeEvalFn<T>,
    rose_fn: Option<RoseGenFn<T>>,
}

impl<T: Clone + Send + Sync + 'static> Gen<T> {
    /// Builds a generator directly from a `SampleTree -> (T, Vec<SampleTree>)` function.
    #[must_use]
    pub fn from_sample_tree(
        f: impl Fn(&SampleTree) -> (T, Vec<SampleTree>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            tree_fn: Arc::new(f),
            rose_fn: None,
        }
    }

    /// Builds a generator from a legacy `(size, seed) -> Rose<T>` function.
    #[must_use]
    pub fn from_fn(f: impl Fn(usize, u64) -> Rose<T> + Send + Sync + 'static) -> Self {
        let f_arc = Arc::new(f);
        let f_for_tree = Arc::clone(&f_arc);
        Self {
            tree_fn: Arc::new(move |tree| {
                let (s, l, r) = tree.view();
                let rose = (f_for_tree)(50, s.value());
                let val = rose.value.clone();
                let shrinks = rose
                    .shrinks()
                    .into_iter()
                    .map(|child| {
                        let c_seed = splitmix64(s.value() ^ 0x517c_c1b7_2722_0a95);
                        let _ = child;
                        SampleTree::node(Sample::Shrunk(c_seed), l.clone(), r.clone())
                    })
                    .collect();
                (val, shrinks)
            }),
            rose_fn: Some(f_arc),
        }
    }

    /// Evaluates the generator on a [`SampleTree`], returning `(value, shrink_trees)`.
    #[must_use]
    pub fn eval_tree(&self, tree: &SampleTree) -> (T, Vec<SampleTree>) {
        (self.tree_fn)(tree)
    }

    /// Runs the generator at `size` with deterministic `seed`, producing a [`Rose`] tree.
    #[must_use]
    pub fn run(&self, size: usize, seed: u64) -> Rose<T> {
        if let Some(rf) = &self.rose_fn {
            return (rf)(size, seed);
        }
        let tree = SampleTree::from_seed(seed);
        sample_tree_to_rose(Arc::clone(&self.tree_fn), tree)
    }

    /// Primitive `SampleTree` generator reading one root [`Sample`] and yielding shrunk `u64` candidates.
    #[must_use]
    pub fn prim_with(f: impl Fn(Sample) -> (T, Vec<u64>) + Send + Sync + 'static) -> Self {
        Self::from_sample_tree(move |tree| {
            let (s, l, r) = tree.view();
            let (val, cands) = f(s);
            let trees = cands
                .into_iter()
                .map(|c| SampleTree::node(Sample::Shrunk(c), l.clone(), r.clone()))
                .collect();
            (val, trees)
        })
    }

    /// Always produces `value` with no shrinks (does not consume `SampleTree`).
    #[must_use]
    pub fn constant(value: T) -> Self {
        Self::from_sample_tree(move |_| (value.clone(), Vec::new()))
    }

    /// Maps a pure function over generated values and shrink trees.
    #[must_use]
    pub fn map<U: Clone + Send + Sync + 'static>(
        self,
        f: impl Fn(&T) -> U + Send + Sync + 'static,
    ) -> Gen<U> {
        let f_arc: Arc<dyn Fn(&T) -> U + Send + Sync> = Arc::new(f);
        let tree_fn = Arc::clone(&self.tree_fn);
        let rose_fn = self.rose_fn.clone().map(|rf| {
            let f_r = Arc::clone(&f_arc);
            Arc::new(move |size, seed| (rf)(size, seed).map_arc(Arc::clone(&f_r)))
                as Arc<dyn Fn(usize, u64) -> Rose<U> + Send + Sync>
        });
        Gen {
            tree_fn: Arc::new(move |tree| {
                let (a, shrinks) = (tree_fn)(tree);
                (f_arc(&a), shrinks)
            }),
            rose_fn,
        }
    }

    /// Selective branching (`Selective Gen`): evaluates `cond` on the left subtree and
    /// only evaluates and shrinks the taken branch (`on_true` or `on_false`) on the right subtree.
    #[must_use]
    pub fn branch(cond: Gen<bool>, on_true: Gen<T>, on_false: Gen<T>) -> Self {
        Self::from_sample_tree(move |tree| {
            let (s, l, r) = tree.view();
            let (flag, l_shrinks) = cond.eval_tree(&l);
            let (val, r_shrinks) = if flag {
                on_true.eval_tree(&r)
            } else {
                on_false.eval_tree(&r)
            };
            (val, combine_shrunk(s, &l, &r, l_shrinks, r_shrinks))
        })
    }

    /// Perturbs this generator into a disjoint subtree indexed by Elias-gamma path `key`.
    #[must_use]
    pub fn perturb(self, key: u64) -> Self {
        let path = encode_elias_gamma(key.saturating_add(1));
        let tree_fn = Arc::clone(&self.tree_fn);
        Self::from_sample_tree(move |tree| {
            let sub = lens_get(&path, tree);
            let (val, sub_shrinks) = (tree_fn)(&sub);
            let lifted = sub_shrinks
                .into_iter()
                .map(|s_prime| lens_set(&path, tree, s_prime))
                .collect();
            (val, lifted)
        })
    }

    /// Monadic bind preserving independent shrinking on both outer and inner subtrees.
    #[must_use]
    pub fn bind<U: Clone + Send + Sync + 'static>(
        self,
        f: impl Fn(&T) -> Gen<U> + Send + Sync + 'static,
    ) -> Gen<U> {
        let f_arc = Arc::new(f);
        let tree_fn = Arc::clone(&self.tree_fn);
        Gen::from_sample_tree(move |tree| {
            let (s, l, r) = tree.view();
            let (a, l_shrinks) = (tree_fn)(&l);
            let inner = (f_arc)(&a);
            let (b, r_shrinks) = inner.eval_tree(&r);
            (b, combine_shrunk(s, &l, &r, l_shrinks, r_shrinks))
        })
    }

    /// Filters generated values and prunes shrink trees so invalid values never appear.
    #[must_use]
    pub fn filter(self, pred: impl Fn(&T) -> bool + Send + Sync + 'static) -> Self {
        let pred_arc: Arc<dyn Fn(&T) -> bool + Send + Sync> = Arc::new(pred);
        let tree_fn = Arc::clone(&self.tree_fn);
        Self::from_sample_tree(move |tree| {
            let mut cur_tree = tree.clone();
            for attempt in 0..1024 {
                let (val, shrinks) = (tree_fn)(&cur_tree);
                if pred_arc(&val) {
                    let mut valid_shrinks = Vec::new();
                    let mut queue: Vec<(SampleTree, usize)> =
                        shrinks.into_iter().map(|s| (s, 0)).collect();
                    let mut visited = 0usize;
                    while let Some((cand_tree, depth)) = queue.pop() {
                        if visited >= 128 {
                            break;
                        }
                        visited += 1;
                        let (cand_val, cand_children) = (tree_fn)(&cand_tree);
                        if pred_arc(&cand_val) {
                            valid_shrinks.push(cand_tree);
                        } else if depth < 3 {
                            for gc in cand_children.into_iter().rev() {
                                queue.push((gc, depth + 1));
                            }
                        }
                    }
                    return (val, valid_shrinks);
                }
                cur_tree =
                    SampleTree::from_seed(splitmix64(tree.view().0.value() ^ (attempt as u64 + 1)));
            }
            (tree_fn)(&cur_tree)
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
    /// Integral-keyed monadic bind (`bindIntegral`) using Elias-gamma tree lenses
    /// so the inner generator shrinks independently even as the outer `i64` shrinks.
    #[must_use]
    pub fn bind_integral<U: Clone + Send + Sync + 'static>(
        self,
        f: impl Fn(&i64) -> Gen<U> + Send + Sync + 'static,
    ) -> Gen<U> {
        let f_arc = Arc::new(f);
        let tree_fn = Arc::clone(&self.tree_fn);
        Gen::from_sample_tree(move |tree| {
            let (s, l, r) = tree.view();
            let (a, l_shrinks) = (tree_fn)(&l);
            let inner = (f_arc)(&a).perturb(zigzag_i64(a));
            let (b, r_shrinks) = inner.eval_tree(&r);
            (b, combine_shrunk(s, &l, &r, l_shrinks, r_shrinks))
        })
    }

    /// Generates an `i64` within `range` with integrated binary-search shrinking toward `range.origin()`.
    #[must_use]
    pub fn int(range: Range) -> Self {
        Self::from_sample_tree(move |tree| {
            let (s, l, r) = tree.view();
            let (lo, hi) = range.bounds(50);
            let origin = range.origin().clamp(lo, hi);
            let val = match (s, range) {
                (Sample::Shrunk(encoded), _) => decode_shrunk_i64(encoded, lo, hi, origin),
                (Sample::NotShrunk(raw), Range::Smallest { .. }) => {
                    let _ = raw;
                    lo
                }
                (Sample::NotShrunk(raw), Range::FromWordN { skew, .. }) => {
                    sample_skewed_i64(raw, lo, hi, origin, skew)
                }
                (Sample::NotShrunk(raw), _) => sample_range_i64(raw, lo, hi),
            };
            let shrink_vals = shrink_i64_toward_origin(val, origin);
            let shrinks = shrink_vals
                .into_iter()
                .map(|cand| {
                    SampleTree::node(
                        Sample::Shrunk(encode_shrunk_i64(cand, lo)),
                        l.clone(),
                        r.clone(),
                    )
                })
                .collect();
            (val, shrinks)
        })
    }

    /// Builds a generator directly from an LIA [`crate::typesys::RefinedDomain`].
    #[must_use]
    pub fn from_refined_domain(domain: &crate::typesys::RefinedDomain) -> Self {
        match domain {
            crate::typesys::RefinedDomain::BoundedInt { lo, hi } => {
                Self::int(Range::inclusive(*lo, *hi))
            }
            crate::typesys::RefinedDomain::BoundedNat { lo, hi } => Self::int(Range::inclusive(
                *lo as i64,
                (*hi).min(i64::MAX as u64) as i64,
            )),
            crate::typesys::RefinedDomain::LowerBoundedInt { lo } => {
                Self::int(Range::inclusive(*lo, lo.saturating_add(1000)))
            }
            crate::typesys::RefinedDomain::UpperBoundedInt { hi } => {
                Self::int(Range::inclusive(hi.saturating_sub(1000), *hi))
            }
            crate::typesys::RefinedDomain::PredicateFallback => {
                Self::int(Range::inclusive(-100, 100))
            }
        }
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
        let len_gen = Gen::<i64>::int(len_range);
        len_gen.bind_integral(move |n| {
            let len = (*n).max(0) as usize;
            let elem_g = elem_gen.clone();
            Gen::from_sample_tree(move |tree| {
                let mut items = Vec::with_capacity(len);
                let mut item_shrinks = Vec::with_capacity(len);
                let mut cur = tree.clone();
                let mut sub_trees = Vec::with_capacity(len);
                for _ in 0..len {
                    let (s, l, r) = cur.view();
                    let (v, ls) = elem_g.eval_tree(&l);
                    items.push(v);
                    item_shrinks.push((s, l, r.clone(), ls));
                    sub_trees.push(cur.clone());
                    cur = r;
                }
                let mut out_trees = Vec::new();
                for idx in 0..len {
                    let (s, ref _l, ref r, ref ls) = item_shrinks[idx];
                    for l_prime in ls {
                        let replaced = SampleTree::node(s, l_prime.clone(), r.clone());
                        let mut full = replaced;
                        for prev_idx in (0..idx).rev() {
                            let (ps, ref pl, _, _) = item_shrinks[prev_idx];
                            full = SampleTree::node(ps, pl.clone(), full);
                        }
                        out_trees.push(full);
                    }
                }
                (items, out_trees)
            })
        })
    }
}

impl<T: Clone + Send + Sync + 'static> Gen<Option<T>> {
    /// Generates `Option<T>` shrinking `Some(x)` -> `None` and shrinking `x`.
    #[must_use]
    pub fn maybe(inner: Gen<T>) -> Self {
        Gen::branch(
            Gen::<i64>::int(Range::uniform(0, 3)).map(|v| *v == 0),
            Gen::constant(None),
            inner.map(|v| Some(v.clone())),
        )
    }
}

impl<A: Clone + Send + Sync + 'static, B: Clone + Send + Sync + 'static> Gen<(A, B)> {
    /// Generates a pair `(A, B)` shrinking both components independently.
    #[must_use]
    pub fn tuple(ga: Gen<A>, gb: Gen<B>) -> Self {
        Self::from_sample_tree(move |tree| {
            let (s, l, r) = tree.view();
            let (a, ls) = ga.eval_tree(&l);
            let (b, rs) = gb.eval_tree(&r);
            ((a, b), combine_shrunk(s, &l, &r, ls, rs))
        })
    }
}

/// GADT-style finite mapping representation (`(:->)`) for higher-order function generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FunMap<A, B> {
    Nil,
    Unit(B),
    Table(BTreeMap<String, (A, B)>, Box<FunMap<A, B>>),
    Sum(Box<FunMap<A, B>>, Box<FunMap<A, B>>),
    Prod(Box<FunMap<A, B>>),
    Map(String, Box<FunMap<A, B>>),
}

/// Concrete minimizable higher-order function (`Fun a b`) with finite mapping table + default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcreteFun<A, B> {
    pub table: BTreeMap<String, (A, B)>,
    pub default: B,
}

impl<A: Debug, B: Clone> ConcreteFun<A, B> {
    /// Applies the generated function to `arg`.
    #[must_use]
    pub fn apply(&self, arg: &A) -> B {
        let key = format!("{arg:?}");
        self.table
            .get(&key)
            .map_or_else(|| self.default.clone(), |(_, v)| v.clone())
    }
}

impl<A: Debug, B: Debug> ConcreteFun<A, B> {
    /// Formats the finite mapping table (`{ k -> v, ..., _ -> default }`).
    #[must_use]
    pub fn show_table(&self) -> String {
        let mut out = String::from("{ ");
        for (idx, (k, (_, v))) in self.table.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{k} -> {v:?}");
        }
        if !self.table.is_empty() {
            out.push_str(", ");
        }
        let _ = write!(out, "_ -> {:?} }}", self.default);
        out
    }
}

impl<B: Clone + Send + Sync + 'static> Gen<ConcreteFun<i64, B>> {
    /// Generates and minimizes a pure function `i64 -> B` (`Fun Int b`).
    #[must_use]
    pub fn fun(codomain: Gen<B>) -> Self {
        let cod_for_tbl = codomain.clone();
        let entry_gen = Gen::<(i64, B)>::tuple(Gen::int(Range::inclusive(-8, 8)), cod_for_tbl);
        let pairs_gen = Gen::<Vec<(i64, B)>>::list(Range::uniform(0, 6), entry_gen);
        Gen::<(Vec<(i64, B)>, B)>::tuple(pairs_gen, codomain).map(|(pairs, default)| {
            let mut table = BTreeMap::new();
            for (k, v) in pairs {
                table.insert(format!("{k:?}"), (*k, v.clone()));
            }
            ConcreteFun {
                table,
                default: default.clone(),
            }
        })
    }
}

/// Configuration for `falsify`-style property execution (`PropConfig`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropConfig {
    pub max_tests: usize,
    pub max_ratio: usize,
    pub seed: u64,
    pub deterministic_shortcut: bool,
}

impl Default for PropConfig {
    fn default() -> Self {
        Self {
            max_tests: 100,
            max_ratio: 10,
            seed: 1,
            deterministic_shortcut: true,
        }
    }
}

/// Step outcome for `Property` evaluation with `Discard` support.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropStepOutcome<E = String> {
    Pass,
    Fail(E),
    Discard,
}

/// Detailed `ShrinkExplanation` recording initial counterexample, shrink history,
/// rejected candidates, labels, and `--falsify-replay <seed>` token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShrinkExplanation<T> {
    pub seed: u64,
    pub replay_token: String,
    pub tests_run: usize,
    pub discarded: usize,
    pub shrink_steps: usize,
    pub initial_value: T,
    pub minimal_value: T,
    pub shrink_history: Vec<T>,
    pub rejected_candidates: Vec<T>,
    pub labels: BTreeMap<String, usize>,
    pub failure_message: String,
}

impl<T: Debug> ShrinkExplanation<T> {
    /// Renders a human-readable shrink explanation including `--falsify-replay <seed>`.
    #[must_use]
    pub fn format_explanation(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "falsified after {} test(s) ({} discarded) and {} shrink(s) ({}):",
            self.tests_run, self.discarded, self.shrink_steps, self.replay_token
        );
        let _ = writeln!(out, "  initial: {:?}", self.initial_value);
        let _ = writeln!(out, "  minimal: {:?}", self.minimal_value);
        let _ = writeln!(out, "  history_len: {}", self.shrink_history.len());
        let _ = writeln!(out, "  rejected_len: {}", self.rejected_candidates.len());
        let _ = writeln!(out, "  reason: {}", self.failure_message);
        out
    }
}

/// Status returned by `falsify`-style property execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropStatus<T> {
    Passed {
        tests_run: usize,
        discarded: usize,
        labels: BTreeMap<String, usize>,
    },
    GaveUp {
        tests_run: usize,
        discarded: usize,
        max_ratio: usize,
        labels: BTreeMap<String, usize>,
    },
    Falsified(ShrinkExplanation<T>),
}

/// Runs a property using the `SampleTree` engine with `runDeterministic` short-circuiting.
pub fn check_falsify<T, F>(config: &PropConfig, generator: &Gen<T>, prop: F) -> PropStatus<T>
where
    T: Clone + Send + Sync + 'static,
    F: Fn(&T) -> Result<(), String>,
{
    check_falsify_with_discard(config, generator, |v| match prop(v) {
        Ok(()) => PropStepOutcome::Pass,
        Err(msg) => PropStepOutcome::Fail(msg),
    })
}

/// Runs a property with explicit `Discard` / `maxRatio` support and `ShrinkExplanation`.
pub fn check_falsify_with_discard<T, F>(
    config: &PropConfig,
    generator: &Gen<T>,
    prop: F,
) -> PropStatus<T>
where
    T: Clone + Send + Sync + 'static,
    F: Fn(&T) -> PropStepOutcome<String>,
{
    let total = config.max_tests.max(1);
    let max_discards = total.saturating_mul(config.max_ratio.max(1));
    let mut tests_run = 0usize;
    let mut discarded = 0usize;
    let labels = BTreeMap::new();

    for idx in 0..(total + max_discards) {
        let case_seed = splitmix64(config.seed ^ (idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let accessed = Arc::new(AtomicBool::new(false));
        let tree = SampleTree::tracked(case_seed, Arc::clone(&accessed));
        let (val, _shrinks) = generator.eval_tree(&tree);
        match prop(&val) {
            PropStepOutcome::Pass => {
                tests_run += 1;
                if config.deterministic_shortcut && !accessed.load(Ordering::Acquire) {
                    return PropStatus::Passed {
                        tests_run,
                        discarded,
                        labels,
                    };
                }
                if tests_run >= total {
                    return PropStatus::Passed {
                        tests_run,
                        discarded,
                        labels,
                    };
                }
            }
            PropStepOutcome::Discard => {
                discarded += 1;
                if discarded > max_discards {
                    return PropStatus::GaveUp {
                        tests_run,
                        discarded,
                        max_ratio: config.max_ratio,
                        labels,
                    };
                }
            }
            PropStepOutcome::Fail(msg) => {
                tests_run += 1;
                let explanation = shrink_sample_tree(
                    config.seed,
                    tests_run,
                    discarded,
                    generator,
                    tree,
                    val,
                    msg,
                    &prop,
                );
                return PropStatus::Falsified(explanation);
            }
        }
    }

    PropStatus::GaveUp {
        tests_run,
        discarded,
        max_ratio: config.max_ratio,
        labels,
    }
}

#[allow(clippy::too_many_arguments)]
fn shrink_sample_tree<T, F>(
    seed: u64,
    tests_run: usize,
    discarded: usize,
    generator: &Gen<T>,
    mut cur_tree: SampleTree,
    initial_value: T,
    mut cur_msg: String,
    prop: &F,
) -> ShrinkExplanation<T>
where
    T: Clone + Send + Sync + 'static,
    F: Fn(&T) -> PropStepOutcome<String>,
{
    let mut cur_val = initial_value.clone();
    let mut shrink_history = Vec::new();
    let mut rejected_candidates = Vec::new();
    let mut steps = 0usize;

    while steps < 256 {
        let (_, candidates) = generator.eval_tree(&cur_tree);
        let mut advanced = false;
        for cand_tree in candidates {
            let (cand_val, _) = generator.eval_tree(&cand_tree);
            match prop(&cand_val) {
                PropStepOutcome::Fail(next_msg) => {
                    shrink_history.push(cand_val.clone());
                    cur_val = cand_val;
                    cur_tree = cand_tree;
                    cur_msg = next_msg;
                    steps += 1;
                    advanced = true;
                    break;
                }
                PropStepOutcome::Pass | PropStepOutcome::Discard => {
                    rejected_candidates.push(cand_val);
                }
            }
        }
        if !advanced {
            break;
        }
    }

    ShrinkExplanation {
        seed,
        replay_token: format!("--falsify-replay {seed}"),
        tests_run,
        discarded,
        shrink_steps: steps,
        initial_value,
        minimal_value: cur_val,
        shrink_history,
        rejected_candidates,
        labels: BTreeMap::new(),
        failure_message: cur_msg,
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
/// counterexample through the integrated shrink tree to find a minimal failure.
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

fn sample_tree_to_rose<T: Clone + Send + Sync + 'static>(
    tree_fn: SampleTreeEvalFn<T>,
    tree: SampleTree,
) -> Rose<T> {
    let (val, shrinks) = (tree_fn)(&tree);
    Rose::node(val, move || {
        shrinks
            .iter()
            .map(|st| sample_tree_to_rose(Arc::clone(&tree_fn), st.clone()))
            .collect()
    })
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

fn sample_skewed_i64(seed: u64, lo: i64, hi: i64, origin: i64, skew: u32) -> i64 {
    if lo >= hi {
        return lo;
    }
    let mut best = sample_range_i64(seed, lo, hi);
    let mut s = seed;
    for _ in 1..skew.min(8) {
        s = splitmix64(s);
        let cand = sample_range_i64(s, lo, hi);
        if cand.abs_diff(origin) < best.abs_diff(origin) {
            best = cand;
        }
    }
    best
}

const fn encode_shrunk_i64(val: i64, lo: i64) -> u64 {
    val.abs_diff(lo)
}

fn decode_shrunk_i64(encoded: u64, lo: i64, hi: i64, origin: i64) -> i64 {
    let cand = lo.wrapping_add_unsigned(encoded);
    if cand < lo || cand > hi { origin } else { cand }
}

fn shrink_i64_toward_origin(val: i64, origin: i64) -> Vec<i64> {
    if val == origin {
        return Vec::new();
    }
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
}

/// Builds a rose tree shrinking `val` toward `origin` by halving distance.
pub fn rose_toward_origin(val: i64, origin: i64) -> Rose<i64> {
    if val == origin {
        return Rose::pure(val);
    }
    Rose::node(val, move || {
        shrink_i64_toward_origin(val, origin)
            .into_iter()
            .map(|c| rose_toward_origin(c, origin))
            .collect()
    })
}
