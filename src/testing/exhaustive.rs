//! LeanCheck / SmallCheck-style size-stratified exhaustive enumeration (`Tiers`)
//! with `cons0`..`cons5`, `holds`, `fails`, and `counter_example` (ADR 0008).

/// Size-indexed list of value tiers (`tiers[k]` holds values of size `k`).
pub type Tiers<T> = Vec<Vec<T>>;

/// Zero-argument constructor tier (`[[x]]`).
#[must_use]
pub fn cons0<T>(x: T) -> Tiers<T> {
    vec![vec![x]]
}

/// Delays a tier sequence by one size unit (prepends an empty tier `[]`).
#[must_use]
pub fn delay<T>(mut ts: Tiers<T>) -> Tiers<T> {
    ts.insert(0, Vec::new());
    ts
}

/// Merges two tier sequences tier-by-tier.
#[must_use]
pub fn concat_tiers<T: Clone>(a: &Tiers<T>, b: &Tiers<T>) -> Tiers<T> {
    let max_len = a.len().max(b.len());
    let mut out = Vec::with_capacity(max_len);
    for idx in 0..max_len {
        let mut tier = Vec::new();
        if let Some(xs) = a.get(idx) {
            tier.extend(xs.iter().cloned());
        }
        if let Some(ys) = b.get(idx) {
            tier.extend(ys.iter().cloned());
        }
        out.push(tier);
    }
    out
}

/// 1-argument constructor combinator delayed by 1 size unit (`cons1`).
#[must_use]
pub fn cons1<A, R>(f: impl Fn(&A) -> R, ta: Tiers<A>) -> Tiers<R> {
    let mut out = vec![Vec::new()];
    for tier in ta {
        out.push(tier.iter().map(&f).collect());
    }
    out
}

/// 2-argument constructor combinator combining diagonal sums `i + j = k` (`cons2`).
#[must_use]
pub fn cons2<A, B, R>(f: impl Fn(&A, &B) -> R, ta: Tiers<A>, tb: Tiers<B>) -> Tiers<R> {
    let mut out = vec![Vec::new()];
    let max_sum = ta.len().saturating_add(tb.len());
    for total in 0..max_sum {
        let mut tier = Vec::new();
        for i in 0..=total {
            let j = total - i;
            if let (Some(as_tier), Some(bs_tier)) = (ta.get(i), tb.get(j)) {
                for a in as_tier {
                    for b in bs_tier {
                        tier.push(f(a, b));
                    }
                }
            }
        }
        if !tier.is_empty() || total + 1 < max_sum {
            out.push(tier);
        }
    }
    out
}

/// 3-argument constructor combinator (`cons3`).
#[must_use]
pub fn cons3<A, B, C, R>(
    f: impl Fn(&A, &B, &C) -> R,
    ta: Tiers<A>,
    tb: Tiers<B>,
    tc: Tiers<C>,
) -> Tiers<R>
where
    A: Clone,
    B: Clone,
{
    let pairs = product_tiers(&ta, &tb);
    let mut out = vec![Vec::new()];
    let max_sum = pairs.len().saturating_add(tc.len());
    for total in 0..max_sum {
        let mut tier = Vec::new();
        for i in 0..=total {
            let j = total - i;
            if let (Some(ab_tier), Some(c_tier)) = (pairs.get(i), tc.get(j)) {
                for (a, b) in ab_tier {
                    for c in c_tier {
                        tier.push(f(a, b, c));
                    }
                }
            }
        }
        if !tier.is_empty() || total + 1 < max_sum {
            out.push(tier);
        }
    }
    out
}

/// 4-argument constructor combinator (`cons4`).
#[must_use]
pub fn cons4<A, B, C, D, R>(
    f: impl Fn(&A, &B, &C, &D) -> R,
    ta: Tiers<A>,
    tb: Tiers<B>,
    tc: Tiers<C>,
    td: Tiers<D>,
) -> Tiers<R>
where
    A: Clone,
    B: Clone,
    C: Clone,
    D: Clone,
{
    let ab = product_tiers(&ta, &tb);
    let cd = product_tiers(&tc, &td);
    let mut out = vec![Vec::new()];
    let max_sum = ab.len().saturating_add(cd.len());
    for total in 0..max_sum {
        let mut tier = Vec::new();
        for i in 0..=total {
            let j = total - i;
            if let (Some(ab_tier), Some(cd_tier)) = (ab.get(i), cd.get(j)) {
                for (a, b) in ab_tier {
                    for (c, d) in cd_tier {
                        tier.push(f(a, b, c, d));
                    }
                }
            }
        }
        if !tier.is_empty() || total + 1 < max_sum {
            out.push(tier);
        }
    }
    out
}

/// 5-argument constructor combinator (`cons5`).
#[must_use]
pub fn cons5<A, B, C, D, E, R>(
    f: impl Fn(&A, &B, &C, &D, &E) -> R,
    ta: Tiers<A>,
    tb: Tiers<B>,
    tc: Tiers<C>,
    td: Tiers<D>,
    te: Tiers<E>,
) -> Tiers<R>
where
    A: Clone,
    B: Clone,
    C: Clone,
    D: Clone,
    E: Clone,
{
    let ab = product_tiers(&ta, &tb);
    let cd = product_tiers(&tc, &td);
    let abcd = product_tiers(&ab, &cd);
    let mut out = vec![Vec::new()];
    let max_sum = abcd.len().saturating_add(te.len());
    for total in 0..max_sum {
        let mut tier = Vec::new();
        for i in 0..=total {
            let j = total - i;
            if let (Some(abcd_tier), Some(e_tier)) = (abcd.get(i), te.get(j)) {
                for ((a, b), (c, d)) in abcd_tier {
                    for e in e_tier {
                        tier.push(f(a, b, c, d, e));
                    }
                }
            }
        }
        if !tier.is_empty() || total + 1 < max_sum {
            out.push(tier);
        }
    }
    out
}

fn product_tiers<A: Clone, B: Clone>(ta: &Tiers<A>, tb: &Tiers<B>) -> Tiers<(A, B)> {
    let max_sum = ta.len().saturating_add(tb.len());
    let mut out = Vec::with_capacity(max_sum);
    for total in 0..max_sum {
        let mut tier = Vec::new();
        for i in 0..=total {
            let j = total - i;
            if let (Some(as_tier), Some(bs_tier)) = (ta.get(i), tb.get(j)) {
                for a in as_tier {
                    for b in bs_tier {
                        tier.push((a.clone(), b.clone()));
                    }
                }
            }
        }
        out.push(tier);
    }
    out
}

/// Exhaustive tiers for `bool`: `[[false, true]]`.
#[must_use]
pub fn tiers_bool() -> Tiers<bool> {
    vec![vec![false, true]]
}

/// Exhaustive tiers for non-negative integers (`0, 1, 2, ...`).
#[must_use]
pub fn tiers_nat() -> Tiers<i64> {
    (0..16).map(|n| vec![n]).collect()
}

/// Exhaustive tiers for signed integers (`0, 1, -1, 2, -2, ...`).
#[must_use]
pub fn tiers_int() -> Tiers<i64> {
    let mut out = vec![vec![0]];
    for n in 1..16 {
        out.push(vec![n, -n]);
    }
    out
}

/// Exhaustive tiers for `Vec<T>` bounded up to 8 tiers.
#[must_use]
pub fn tiers_list<T: Clone>(elem: &Tiers<T>) -> Tiers<Vec<T>> {
    let mut out: Tiers<Vec<T>> = vec![vec![Vec::new()]];
    for size in 1..=6 {
        let mut tier = Vec::new();
        for head_sz in 0..size {
            let tail_sz = size - 1 - head_sz;
            if let (Some(heads), Some(tails)) = (elem.get(head_sz), out.get(tail_sz)) {
                for h in heads {
                    for t in tails {
                        let mut v = Vec::with_capacity(1 + t.len());
                        v.push(h.clone());
                        v.extend(t.iter().cloned());
                        tier.push(v);
                    }
                }
            }
        }
        out.push(tier);
    }
    out
}

/// Exhaustive tiers for pairs `(A, B)`.
#[must_use]
pub fn tiers_pair<A: Clone, B: Clone>(ta: &Tiers<A>, tb: &Tiers<B>) -> Tiers<(A, B)> {
    product_tiers(ta, tb)
}

/// Returns `true` if `pred` holds for all elements up to tier `depth`.
pub fn holds<T>(depth: usize, tiers: &Tiers<T>, pred: impl Fn(&T) -> bool) -> bool {
    counter_example_ref(depth, tiers, pred).is_none()
}

/// Returns `true` if `pred` fails for at least one element up to tier `depth`.
pub fn fails<T>(depth: usize, tiers: &Tiers<T>, pred: impl Fn(&T) -> bool) -> bool {
    counter_example_ref(depth, tiers, pred).is_some()
}

/// Returns the smallest-tier counterexample up to `depth`, if any.
pub fn counter_example<T: Clone>(
    depth: usize,
    tiers: &Tiers<T>,
    pred: impl Fn(&T) -> bool,
) -> Option<T> {
    counter_example_ref(depth, tiers, pred).cloned()
}

fn counter_example_ref<T>(depth: usize, tiers: &Tiers<T>, pred: impl Fn(&T) -> bool) -> Option<&T> {
    for tier in tiers.iter().take(depth + 1) {
        for item in tier {
            if !pred(item) {
                return Some(item);
            }
        }
    }
    None
}
