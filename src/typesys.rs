//! Bidirectional type checker, kind inference, type class coherence solver,
//! GADT local equality refinement, and decidable linear integer arithmetic (LIA)
//! solver for refinements, dependent types, and `assume` (ADR 0003).

mod comparisons;
mod cycles;
mod deriving;
mod deriving_via;
mod floats;
mod joins;
pub(crate) mod numbers;
mod typeclassopedia;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::effects::{BUILTIN_HOST_OPS, BUILTIN_TEST_OPS, is_protected_host_effect};
use crate::embed::HostModuleSpec;
use crate::fixed_int::FixedTy;
use crate::haskell_import::names::{self, HaskellTypes};
use crate::haskell_import::{CompiledHaskellBundle, CompiledHaskellDep, HaskellIneligible};
use crate::instances::{CheckedCtor, CheckedData, CheckedInstance, DeclaredClasses, Evidence};
use crate::module::{
    ImportItems, ModuleId, PackageOrigin, ProjectResolution,
    resolve_project_with_options_and_parallel,
};
use crate::numeric::{BigInt, BigRat, NumericTier, join_numeric_tier};
use crate::pattern::{
    ExternalCtorSpec, ExternalDataSpec, PatternCheckContext, check_all_patterns_with_context,
    head_type_name,
};
use crate::profiler::TypeCheckProfile;
use crate::standard_classes;
use crate::syntax::{
    BinOp, CtorKind, DataCtor, Decl, EffectRowExpr, EqBody, Expr, FloatWidth, FunEq, GuardCond,
    ImportTarget, KindExpr, Module, Multiplicity, Pattern, Spanned, TypeArithOp, TypeConstraint,
    TypeExpr, TypeLit, TypeParam, VisibilitySpec, WhereItem, is_effect_literal_arg, parse_module,
};
use crate::type_table::{TypeId, TypeTable};
use crate::vfs::{OsSourceProvider, SourceProvider};
use floats::{LiteralRef, LiteralVar, LiteralVars};
use joins::Known;
use numbers::{NumberSites, PendingNumbers};

// ============================================================================
// Decidable Linear Integer Arithmetic (LIA) Solver
// ============================================================================

/// Affine integer expression `constant + sum(coeff_i * var_i)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LinExpr {
    pub constant: i128,
    pub coeffs: BTreeMap<String, i128>,
}

impl LinExpr {
    #[must_use]
    pub fn constant(c: i128) -> Self {
        Self {
            constant: c,
            coeffs: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn var(name: impl Into<String>) -> Self {
        let mut coeffs = BTreeMap::new();
        coeffs.insert(name.into(), 1);
        Self {
            constant: 0,
            coeffs,
        }
    }

    #[must_use]
    pub fn add(&self, other: &Self) -> Option<Self> {
        let constant = self.constant.checked_add(other.constant)?;
        let mut coeffs = self.coeffs.clone();
        for (k, &v) in &other.coeffs {
            let next = coeffs.get(k).copied().unwrap_or(0).checked_add(v)?;
            if next == 0 {
                coeffs.remove(k);
            } else {
                coeffs.insert(k.clone(), next);
            }
        }
        Some(Self { constant, coeffs })
    }

    #[must_use]
    pub fn negate(&self) -> Option<Self> {
        let constant = self.constant.checked_neg()?;
        let mut coeffs = BTreeMap::new();
        for (k, &v) in &self.coeffs {
            coeffs.insert(k.clone(), v.checked_neg()?);
        }
        Some(Self { constant, coeffs })
    }

    #[must_use]
    pub fn sub(&self, other: &Self) -> Option<Self> {
        let neg = other.negate()?;
        self.add(&neg)
    }

    #[must_use]
    pub fn scale(&self, factor: i128) -> Option<Self> {
        if factor == 0 {
            return Some(Self::constant(0));
        }
        let constant = self.constant.checked_mul(factor)?;
        let mut coeffs = BTreeMap::new();
        for (k, &v) in &self.coeffs {
            let nv = v.checked_mul(factor)?;
            if nv != 0 {
                coeffs.insert(k.clone(), nv);
            }
        }
        Some(Self { constant, coeffs })
    }

    fn as_constant(&self) -> Option<i128> {
        self.coeffs.is_empty().then_some(self.constant)
    }

    /// Normalizes `expr <= 0` over integers by dividing out `gcd(|coeffs|)`
    /// and taking `ceil(constant / gcd)`.
    fn normalize_le_zero(&self) -> Self {
        let mut g: u128 = 0;
        for &c in self.coeffs.values() {
            g = gcd_u128(g, c.unsigned_abs());
        }
        if g <= 1 {
            return self.clone();
        }
        let gi = g as i128;
        let constant = div_ceil_i128(self.constant, gi);
        let coeffs = self
            .coeffs
            .iter()
            .map(|(k, &v)| (k.clone(), v / gi))
            .collect();
        Self { constant, coeffs }
    }

    fn substitute_var(&self, target: &str, replacement: &Self, denom: i128) -> Option<Self> {
        let Some(&c) = self.coeffs.get(target) else {
            return self.scale(denom.abs());
        };
        // denom * self where target -> replacement / denom:
        // scale rest by |denom|, add sign(denom) * c * replacement.
        let sign = if denom < 0 { -1 } else { 1 };
        let abs_d = denom.abs();
        let mut rest = self.clone();
        rest.coeffs.remove(target);
        let scaled_rest = rest.scale(abs_d)?;
        let scaled_rep = replacement.scale(c.checked_mul(sign)?)?;
        scaled_rest.add(&scaled_rep)
    }
}

fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

fn div_ceil_i128(a: i128, b: i128) -> i128 {
    debug_assert!(b > 0);
    if a >= 0 { (a + b - 1) / b } else { -((-a) / b) }
}

fn div_floor_i128(a: i128, b: i128) -> i128 {
    debug_assert!(b > 0);
    if a >= 0 { a / b } else { -((-a + b - 1) / b) }
}

/// Static domain extracted from a linear integer arithmetic (LIA) refinement predicate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefinedDomain {
    BoundedInt { lo: i64, hi: i64 },
    BoundedNat { lo: u64, hi: u64 },
    LowerBoundedInt { lo: i64 },
    UpperBoundedInt { hi: i64 },
    PredicateFallback,
}

/// Extracts static integer bounds from a refinement type `{ var :: base | pred }` when
/// `pred` is a conjunction of univariate LIA constraints over `var` (ADR 0084).
#[must_use]
pub fn extract_lia_domain(var: &str, base: &Ty, pred: &Pred) -> RefinedDomain {
    let is_nat = matches!(base.strip_refined(), Ty::Nat);
    let mut lo: Option<i128> = if is_nat { Some(0) } else { None };
    let mut hi: Option<i128> = None;

    fn collect_conjuncts(
        var: &str,
        pred: &Pred,
        lo: &mut Option<i128>,
        hi: &mut Option<i128>,
    ) -> bool {
        match pred {
            Pred::True => true,
            Pred::False => false,
            Pred::And(a, b) => {
                collect_conjuncts(var, a, lo, hi) && collect_conjuncts(var, b, lo, hi)
            }
            Pred::Or(_, _) | Pred::Compared { .. } => false,
            Pred::LeZero(expr) => {
                // Only univariate linear constraints `coeff * var + constant <= 0` yield direct bounds.
                if expr.coeffs.len() > 1 {
                    return false;
                }
                let coeff = expr.coeffs.get(var).copied().unwrap_or(0);
                if coeff == 0 {
                    return expr.coeffs.is_empty() && expr.constant <= 0;
                }
                if coeff > 0 {
                    // coeff * var <= -constant => var <= floor(-constant / coeff)
                    let bound = div_floor_i128(-expr.constant, coeff);
                    *hi = Some(hi.map_or(bound, |prev| prev.min(bound)));
                } else {
                    // (-coeff) * var >= constant => var >= ceil(constant / -coeff)
                    let bound = div_ceil_i128(expr.constant, -coeff);
                    *lo = Some(lo.map_or(bound, |prev| prev.max(bound)));
                }
                true
            }
        }
    }

    if !collect_conjuncts(var, pred, &mut lo, &mut hi) {
        return RefinedDomain::PredicateFallback;
    }

    match (lo, hi) {
        (Some(l), Some(h)) => {
            if is_nat {
                let l_u = l.max(0).min(i128::from(u64::MAX)) as u64;
                let h_u = h.max(0).min(i128::from(u64::MAX)) as u64;
                RefinedDomain::BoundedNat { lo: l_u, hi: h_u }
            } else {
                RefinedDomain::BoundedInt {
                    lo: l.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
                    hi: h.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
                }
            }
        }
        (Some(l), None) => RefinedDomain::LowerBoundedInt {
            lo: l.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
        },
        (None, Some(h)) => RefinedDomain::UpperBoundedInt {
            hi: h.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
        },
        (None, None) => RefinedDomain::PredicateFallback,
    }
}

/// Returns the names of constructors in `source` whose return type can unify with `target`
/// (pruning unreachable GADT branches such as `VNil` for `Vec 3 Int`).
#[must_use]
pub fn reachable_gadt_ctors_in_source(file: &str, source: &str, target: &Ty) -> Vec<String> {
    let mut bag = DiagnosticBag::new();
    let Some(module) = crate::syntax::parse_module(file, source, &mut bag) else {
        return Vec::new();
    };
    let mut env = TypeEnv::new(None);
    let _ = check_module_with_env_repl_allowed_and_profile(
        file, source, &module, &mut env, &mut bag, None, None, None,
    );
    reachable_gadt_ctors(&env, target)
}

fn reachable_gadt_ctors(env: &TypeEnv, target: &Ty) -> Vec<String> {
    fn head_and_args(ty: &Ty) -> (&Ty, Vec<&Ty>) {
        let mut args = Vec::new();
        let mut cur = ty;
        while let Ty::App(f, a) = cur {
            args.push(a.as_ref());
            cur = f.as_ref();
        }
        args.reverse();
        (cur, args)
    }

    fn simple_index_compatible(pat: &Ty, target: &Ty) -> bool {
        match (pat.strip_refined(), target.strip_refined()) {
            (Ty::Var(_), _) | (_, Ty::Var(_)) | (Ty::Meta { .. }, _) | (_, Ty::Meta { .. }) => true,
            (Ty::IntLit(a), Ty::IntLit(b)) => a == b,
            (Ty::Con(a), Ty::Con(b)) => a == b,
            (Ty::Int, Ty::Int)
            | (Ty::Nat, Ty::Nat)
            | (Ty::Bool, Ty::Bool)
            | (Ty::String, Ty::String) => true,
            (Ty::App(f1, a1), Ty::App(f2, a2)) => {
                simple_index_compatible(f1, f2) && simple_index_compatible(a1, a2)
            }
            (Ty::Arith(TypeArithOp::Add, a1, b1), Ty::IntLit(n)) => {
                if let (Ty::IntLit(x), Ty::IntLit(y)) = (a1.as_ref(), b1.as_ref()) {
                    x + y == *n
                } else if let Ty::IntLit(k) = b1.as_ref() {
                    *n >= *k
                } else if let Ty::IntLit(k) = a1.as_ref() {
                    *n >= *k
                } else {
                    true
                }
            }
            _ => true,
        }
    }

    let (head, target_args) = head_and_args(target);
    let Ty::Con(type_name) = head else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (ctor_name, cdef) in &env.ctors {
        if &cdef.type_name != type_name {
            continue;
        }
        let (_, ctor_args) = head_and_args(&cdef.ret_type);
        if ctor_args.len() != target_args.len() {
            continue;
        }
        if ctor_args
            .iter()
            .zip(target_args.iter())
            .all(|(p, t)| simple_index_compatible(p, t))
        {
            out.push(ctor_name.clone());
        }
    }
    out
}

/// Presburger / quantifier-free LIA predicate in negation-normal form.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Pred {
    True,
    False,
    /// Represents `expr <= 0`.
    LeZero(LinExpr),
    And(Box<Pred>, Box<Pred>),
    Or(Box<Pred>, Box<Pred>),
    /// The result of a comparison that may call a method of the program, which says nothing
    /// about its operands (Emet ADR 0152).
    Compared {
        op: BinOp,
        holds: bool,
        lhs: LinExpr,
        rhs: LinExpr,
    },
}

impl Pred {
    #[must_use]
    pub fn not(&self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::LeZero(e) => match e.negate().and_then(|neg| neg.add(&LinExpr::constant(1))) {
                Some(flipped) => Self::LeZero(flipped),
                None => Self::True,
            },
            Self::And(a, b) => Self::Or(Box::new(a.not()), Box::new(b.not())),
            Self::Or(a, b) => Self::And(Box::new(a.not()), Box::new(b.not())),
            Self::Compared {
                op,
                holds,
                lhs,
                rhs,
            } => Self::Compared {
                op: *op,
                holds: !holds,
                lhs: lhs.clone(),
                rhs: rhs.clone(),
            },
        }
    }

    /// The equation or the inequation that `op` states.
    fn comparison(op: BinOp, lhs: &LinExpr, rhs: &LinExpr) -> Self {
        match op {
            BinOp::Eq => Self::eq(lhs, rhs),
            BinOp::Ne => Self::ne(lhs, rhs),
            BinOp::Lt => Self::lt(lhs, rhs),
            BinOp::Le => Self::le(lhs, rhs),
            BinOp::Gt => Self::gt(lhs, rhs),
            BinOp::Ge => Self::ge(lhs, rhs),
            _ => Self::True,
        }
    }

    /// Replaces the comparisons whose operators are not `is_opaque` by what they state.
    fn settle(&self, is_opaque: &dyn Fn(BinOp) -> bool) -> Self {
        match self {
            Self::Compared {
                op,
                holds,
                lhs,
                rhs,
            } if !is_opaque(*op) => {
                let stated = Self::comparison(*op, lhs, rhs);
                if *holds { stated } else { stated.not() }
            }
            Self::And(a, b) => Self::and(a.settle(is_opaque), b.settle(is_opaque)),
            Self::Or(a, b) => Self::or(a.settle(is_opaque), b.settle(is_opaque)),
            other => other.clone(),
        }
    }

    #[must_use]
    pub fn and(a: Self, b: Self) -> Self {
        match (a, b) {
            (Self::False, _) | (_, Self::False) => Self::False,
            (Self::True, x) | (x, Self::True) => x,
            (x, y) => Self::And(Box::new(x), Box::new(y)),
        }
    }

    #[must_use]
    pub fn or(a: Self, b: Self) -> Self {
        match (a, b) {
            (Self::True, _) | (_, Self::True) => Self::True,
            (Self::False, x) | (x, Self::False) => x,
            (x, y) => Self::Or(Box::new(x), Box::new(y)),
        }
    }

    #[must_use]
    pub fn eq(a: &LinExpr, b: &LinExpr) -> Self {
        let Some(d1) = a.sub(b) else {
            return Self::True;
        };
        let Some(d2) = b.sub(a) else {
            return Self::True;
        };
        Self::and(Self::LeZero(d1), Self::LeZero(d2))
    }

    #[must_use]
    pub fn ne(a: &LinExpr, b: &LinExpr) -> Self {
        Self::eq(a, b).not()
    }

    #[must_use]
    pub fn le(a: &LinExpr, b: &LinExpr) -> Self {
        a.sub(b).map_or(Self::True, Self::LeZero)
    }

    #[must_use]
    pub fn lt(a: &LinExpr, b: &LinExpr) -> Self {
        a.sub(b)
            .and_then(|d| d.add(&LinExpr::constant(1)))
            .map_or(Self::True, Self::LeZero)
    }

    #[must_use]
    pub fn ge(a: &LinExpr, b: &LinExpr) -> Self {
        Self::le(b, a)
    }

    #[must_use]
    pub fn gt(a: &LinExpr, b: &LinExpr) -> Self {
        Self::lt(b, a)
    }

    fn substitute_var(&self, var: &str, rep: &LinExpr) -> Self {
        match self {
            Self::True => Self::True,
            Self::False => Self::False,
            Self::LeZero(e) => e
                .substitute_var(var, rep, 1)
                .map_or(Self::True, Self::LeZero),
            Self::And(a, b) => Self::and(a.substitute_var(var, rep), b.substitute_var(var, rep)),
            Self::Or(a, b) => Self::or(a.substitute_var(var, rep), b.substitute_var(var, rep)),
            Self::Compared {
                op,
                holds,
                lhs,
                rhs,
            } => match (
                lhs.substitute_var(var, rep, 1),
                rhs.substitute_var(var, rep, 1),
            ) {
                (Some(lhs), Some(rhs)) => Self::Compared {
                    op: *op,
                    holds: *holds,
                    lhs,
                    rhs,
                },
                _ => Self::True,
            },
        }
    }
}

/// Checks whether `assumptions |= goal` over $\mathbb{Z}$ (i.e. `assumptions && !goal` is UNSAT).
#[must_use]
pub fn entails(assumptions: &[Pred], goal: &Pred) -> bool {
    let mut all = assumptions.to_vec();
    all.push(goal.not());
    !is_conjunction_of_preds_sat(&all)
}

/// Checks whether a conjunction of predicates is satisfiable over $\mathbb{Z}$.
#[must_use]
pub fn is_conjunction_of_preds_sat(preds: &[Pred]) -> bool {
    let mut ineqs = Vec::new();
    let mut disj = Vec::new();
    push_preds(preds.to_vec(), &mut ineqs, &mut disj) && solve_branch(ineqs, disj)
}

fn solve_branch(mut ineqs: Vec<LinExpr>, mut disj: Vec<(Pred, Pred)>) -> bool {
    if !quick_normalize_and_check(&mut ineqs) {
        return false;
    }
    if let Some((a, b)) = disj.pop() {
        let mut left_preds = Vec::new();
        collect_and_preds(a, &mut left_preds);
        if left_preds.iter().all(|p| !matches!(p, Pred::False)) {
            let mut l_ineqs = ineqs.clone();
            let mut l_disj = disj.clone();
            if push_preds(left_preds, &mut l_ineqs, &mut l_disj) && solve_branch(l_ineqs, l_disj) {
                return true;
            }
        }
        let mut right_preds = Vec::new();
        collect_and_preds(b, &mut right_preds);
        if right_preds.iter().all(|p| !matches!(p, Pred::False))
            && push_preds(right_preds, &mut ineqs, &mut disj)
            && solve_branch(ineqs, disj)
        {
            return true;
        }
        return false;
    }
    omega_sat(ineqs, 0)
}

fn collect_and_preds(p: Pred, out: &mut Vec<Pred>) {
    match p {
        Pred::And(a, b) => {
            collect_and_preds(*a, out);
            collect_and_preds(*b, out);
        }
        other => out.push(other),
    }
}

fn push_preds(preds: Vec<Pred>, ineqs: &mut Vec<LinExpr>, disj: &mut Vec<(Pred, Pred)>) -> bool {
    let mut stack = preds;
    while let Some(p) = stack.pop() {
        match p {
            Pred::True => {}
            Pred::False => return false,
            Pred::LeZero(e) => ineqs.push(e),
            Pred::And(a, b) => {
                stack.push(*a);
                stack.push(*b);
            }
            Pred::Or(a, b) => disj.push((*a, *b)),
            Pred::Compared {
                op,
                holds,
                lhs,
                rhs,
            } => {
                let name = format!("__compared_{op:?}_{lhs:?}_{rhs:?}");
                let value = LinExpr::constant(i128::from(holds));
                stack.push(Pred::eq(&LinExpr::var(name), &value));
            }
        }
    }
    true
}

fn quick_normalize_and_check(ineqs: &mut Vec<LinExpr>) -> bool {
    let mut set = BTreeSet::new();
    for raw in ineqs.drain(..) {
        let norm = raw.normalize_le_zero();
        if let Some(c) = norm.as_constant() {
            if c > 0 {
                return false;
            }
            continue;
        }
        set.insert(norm);
    }
    for e in &set {
        if let Some(neg) = e.negate() {
            // If e <= 0 and -e + k <= 0 for k > 0 (i.e. e >= k), wait: check exact negation
            if let Some(strict_neg) = neg.add(&LinExpr::constant(1))
                && set.contains(&strict_neg)
            {
                return false;
            }
        }
    }
    ineqs.extend(set);
    true
}

fn omega_sat(mut ineqs: Vec<LinExpr>, depth: usize) -> bool {
    if depth > 32 {
        return true;
    }
    if !quick_normalize_and_check(&mut ineqs) {
        return false;
    }
    if ineqs.is_empty() {
        return true;
    }

    // Check for equalities e == 0 (both e <= 0 and -e <= 0 present) with a unit coeff.
    let ineq_set: BTreeSet<LinExpr> = ineqs.iter().cloned().collect();
    for e in &ineqs {
        if let Some(neg) = e.negate()
            && ineq_set.contains(&neg)
            && let Some((unit_var, &unit_c)) = e.coeffs.iter().find(|(_, c)| c.abs() == 1)
        {
            // e == 0 => unit_c * unit_var + rest = 0 => unit_var = -(unit_c) * rest
            let mut rest = e.clone();
            rest.coeffs.remove(unit_var);
            if let Some(rep) = rest.scale(-unit_c) {
                let next: Option<Vec<LinExpr>> = ineqs
                    .iter()
                    .map(|q| q.substitute_var(unit_var, &rep, 1))
                    .collect();
                if let Some(n) = next {
                    return omega_sat(n, depth + 1);
                }
            }
        }
    }

    // Collect all variables and choose one to eliminate.
    let mut vars: BTreeSet<String> = BTreeSet::new();
    for e in &ineqs {
        vars.extend(e.coeffs.keys().cloned());
    }
    let Some(chosen) = pick_elim_var(&vars, &ineqs) else {
        return true;
    };

    let mut lower = Vec::new(); // a * x >= A  (i.e. A - a * x <= 0, a > 0)
    let mut upper = Vec::new(); // b * x <= B  (i.e. b * x - B <= 0, b > 0)
    let mut rest = Vec::new();

    for e in ineqs {
        match e.coeffs.get(&chosen).copied() {
            None | Some(0) => rest.push(e),
            Some(c) if c < 0 => {
                // c * x + R <= 0 with c < 0 => (-c) * x >= R
                let a = -c;
                let mut rhs = e;
                rhs.coeffs.remove(&chosen);
                lower.push((a, rhs));
            }
            Some(c) => {
                // c * x + R <= 0 with c > 0 => c * x <= -R
                let mut rhs = e;
                rhs.coeffs.remove(&chosen);
                if let Some(neg_rhs) = rhs.negate() {
                    upper.push((c, neg_rhs));
                }
            }
        }
    }

    if lower.is_empty() || upper.is_empty() {
        return omega_sat(rest, depth + 1);
    }

    let all_lower_unit = lower.iter().all(|(a, _)| *a == 1);
    let all_upper_unit = upper.iter().all(|(b, _)| *b == 1);

    if all_lower_unit || all_upper_unit {
        let mut next = rest;
        for (a, cap_a) in &lower {
            for (b, cap_b) in &upper {
                // b * A <= a * B => b * A - a * B <= 0
                if let (Some(lhs), Some(rhs)) = (cap_a.scale(*b), cap_b.scale(*a))
                    && let Some(diff) = lhs.sub(&rhs)
                {
                    next.push(diff);
                }
            }
        }
        return omega_sat(next, depth + 1);
    }

    // Dark shadow: b * A - a * B + (a - 1) * (b - 1) <= 0
    let mut dark = rest.clone();
    for (a, cap_a) in &lower {
        for (b, cap_b) in &upper {
            if let (Some(lhs), Some(rhs)) = (cap_a.scale(*b), cap_b.scale(*a))
                && let Some(diff) = lhs.sub(&rhs)
                && let Some(gap) = (*a - 1).checked_mul(*b - 1)
                && let Some(shifted) = diff.add(&LinExpr::constant(gap))
            {
                dark.push(shifted);
            }
        }
    }
    if omega_sat(dark, depth + 1) {
        return true;
    }

    // Gray shadow splinters for smallest (a * b) pair.
    if let Some(((a, cap_a), (b, cap_b))) = lower
        .iter()
        .flat_map(|l| upper.iter().map(move |u| (l, u)))
        .min_by_key(|((a, _), (b, _))| a.saturating_mul(*b))
    {
        let max_i = ((a * b - a - b) / b).clamp(0, 64);
        for i in 0..=max_i {
            if let Some(target) = cap_a.add(&LinExpr::constant(i)) {
                // a * x = target => test real shadow + equality `a * x == target`
                let mut branch = rest.clone();
                for (la, l_a) in &lower {
                    if let (Some(lhs), Some(rhs)) = (l_a.scale(*a), target.scale(*la))
                        && let Some(diff) = lhs.sub(&rhs)
                    {
                        branch.push(diff);
                    }
                }
                for (ub, u_b) in &upper {
                    if let (Some(lhs), Some(rhs)) = (target.scale(*ub), u_b.scale(*a))
                        && let Some(diff) = lhs.sub(&rhs)
                    {
                        branch.push(diff);
                    }
                }
                if let (Some(lhs), Some(rhs)) = (target.scale(*b), cap_b.scale(*a))
                    && let Some(diff) = lhs.sub(&rhs)
                {
                    branch.push(diff);
                }
                if omega_sat(branch, depth + 1) {
                    return true;
                }
            }
        }
    }
    false
}

fn pick_elim_var(vars: &BTreeSet<String>, ineqs: &[LinExpr]) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for v in vars {
        let mut lower_cnt = 0usize;
        let mut upper_cnt = 0usize;
        let mut non_unit = 0usize;
        for e in ineqs {
            if let Some(&c) = e.coeffs.get(v) {
                if c < 0 {
                    lower_cnt += 1;
                } else if c > 0 {
                    upper_cnt += 1;
                }
                if c.abs() > 1 {
                    non_unit += 1;
                }
            }
        }
        let score = if lower_cnt == 0 || upper_cnt == 0 {
            0
        } else {
            non_unit * 1000 + lower_cnt * upper_cnt
        };
        if best.as_ref().is_none_or(|(bscore, _)| score < *bscore) {
            best = Some((score, v.clone()));
        }
    }
    best.map(|(_, v)| v)
}

fn bigint_to_i128(n: &BigInt) -> Option<i128> {
    let mag = n.magnitude().to_u64()?;
    let val = i128::from(mag);
    Some(if n.is_neg() { -val } else { val })
}

// ============================================================================
// Kinds & Core Type Representation
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Kind {
    Star,
    Value(String),
    Arrow(Box<Kind>, Box<Kind>),
    Var(usize),
    /// The kind of effect rows (Emet ADR 0077).
    Row,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Star => f.write_str("*"),
            Self::Value(v) => f.write_str(v),
            Self::Arrow(a, b) => match &**a {
                Self::Arrow(_, _) => write!(f, "({a}) -> {b}"),
                _ => write!(f, "{a} -> {b}"),
            },
            Self::Var(id) => f.write_str(&kind_var_name(*id)),
            Self::Row => f.write_str("Row"),
        }
    }
}

/// The name of the `i`-th kind variable in a diagnostic or a hover: `k`, `k1`, `k2`, …
/// (Emet ADR 0078).
fn kind_var_name(i: usize) -> String {
    if i == 0 {
        "k".to_owned()
    } else {
        format!("k{i}")
    }
}

impl Kind {
    /// The kind variables of `self`, in the order they first appear.
    fn vars_in_order(&self, out: &mut Vec<usize>) {
        match self {
            Self::Var(id) => {
                if !out.contains(id) {
                    out.push(*id);
                }
            }
            Self::Arrow(a, b) => {
                a.vars_in_order(out);
                b.vars_in_order(out);
            }
            _ => {}
        }
    }

    /// `self` with its kind variables replaced by `map`.
    fn subst(&self, map: &BTreeMap<usize, Self>) -> Self {
        match self {
            Self::Var(id) => map.get(id).cloned().unwrap_or(Self::Var(*id)),
            Self::Arrow(a, b) => Self::Arrow(Box::new(a.subst(map)), Box::new(b.subst(map))),
            other => other.clone(),
        }
    }
}

/// `kinds` with their kind variables numbered from 0 in the order they first appear, so
/// that a diagnostic shows them as `k`, `k1`, `k2`, … (Emet ADR 0078).
fn number_kind_vars(kinds: &[&Kind]) -> Vec<Kind> {
    let mut vars = Vec::new();
    for k in kinds {
        k.vars_in_order(&mut vars);
    }
    let map: BTreeMap<usize, Kind> = vars
        .iter()
        .enumerate()
        .map(|(i, v)| (*v, Kind::Var(i)))
        .collect();
    kinds.iter().map(|k| k.subst(&map)).collect()
}

/// A kind scheme (Emet ADR 0078): `vars` are the quantified kind variables of `kind`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindScheme {
    vars: Vec<usize>,
    kind: Kind,
}

impl KindScheme {
    /// The kind `kind` without quantified variables.
    #[must_use]
    pub fn mono(kind: Kind) -> Self {
        Self {
            vars: Vec::new(),
            kind,
        }
    }

    /// The quantified kind variables.
    #[must_use]
    pub fn vars(&self) -> &[usize] {
        &self.vars
    }

    /// The kind under the quantifier.
    #[must_use]
    pub fn kind(&self) -> &Kind {
        &self.kind
    }
}

/// `forall k k1. k -> k1 -> *`, the quantified variables named in the order they first
/// appear in the kind (Emet ADR 0078).
impl fmt::Display for KindScheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.vars.is_empty() {
            return write!(f, "{}", self.kind);
        }
        let mut order = Vec::new();
        self.kind.vars_in_order(&mut order);
        for v in &self.vars {
            if !order.contains(v) {
                order.push(*v);
            }
        }
        let map: BTreeMap<usize, Kind> = order
            .iter()
            .enumerate()
            .map(|(i, v)| (*v, Kind::Var(i)))
            .collect();
        let names: Vec<String> = (0..order.len()).map(kind_var_name).collect();
        write!(f, "forall {}. {}", names.join(" "), self.kind.subst(&map))
    }
}

/// Tail of a Koka-style algebraic effect row.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowTail {
    Closed,
    Var(String),
    /// A rigid row variable (Emet ADR 0076: with its level and origin).
    Skolem {
        id: usize,
        name: String,
        level: usize,
        origin: SkolemOrigin,
    },
    /// A row inference variable and the level where it was made (Emet ADR 0076).
    Meta {
        id: usize,
        level: usize,
    },
}

/// Row-polymorphic record row (`{ x :: Int, y :: String | r }`, ADR 0086).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordRow {
    pub fields: BTreeMap<String, Ty>,
    pub tail: RowTail,
}

impl fmt::Display for RecordRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{")?;
        for (i, (k, v)) in self.fields.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, " {k} :: {v}")?;
        }
        match &self.tail {
            RowTail::Closed => {
                if !self.fields.is_empty() {
                    f.write_str(" ")?;
                }
            }
            RowTail::Var(v) | RowTail::Skolem { name: v, .. } => {
                write!(f, " | {v} ")?;
            }
            RowTail::Meta { id, .. } => {
                write!(f, " | ?r{id} ")?;
            }
        }
        f.write_str("}")
    }
}

/// Koka-style algebraic effect row (`<>`, `<E1, E2>`, `<|e>`, `<E1 | e>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EffRow {
    pub effects: Vec<Ty>,
    pub tail: RowTail,
}

impl EffRow {
    #[must_use]
    pub fn pure() -> Self {
        Self {
            effects: Vec::new(),
            tail: RowTail::Closed,
        }
    }

    #[must_use]
    pub fn is_pure(&self) -> bool {
        self.effects.is_empty() && self.tail == RowTail::Closed
    }

    /// The row with its elements in the order of their label names, the elements of the
    /// same label in the order they were written (Emet ADR 0077).
    #[must_use]
    pub fn sorted_by_label(mut self) -> Self {
        self.effects.sort_by_cached_key(head_con_name);
        self
    }
}

impl fmt::Display for EffRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_pure() {
            return f.write_str("<>");
        }
        f.write_str("<")?;
        for (i, eff) in self.effects.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{eff}")?;
        }
        match &self.tail {
            RowTail::Closed => {}
            RowTail::Var(v) | RowTail::Skolem { name: v, .. } => {
                if self.effects.is_empty() {
                    write!(f, "|{v}")?;
                } else {
                    write!(f, " | {v}")?;
                }
            }
            RowTail::Meta { id, .. } => {
                if self.effects.is_empty() {
                    write!(f, "|?e{id}")?;
                } else {
                    write!(f, " | ?e{id}")?;
                }
            }
        }
        f.write_str(">")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ty {
    Nat,
    Int,
    Rat,
    /// `Float` or `Double` (Emet ADR 0146). A type of the user with one of these names is a
    /// [`Self::Con`].
    Floating(FloatWidth),
    Bool,
    Unit,
    Char,
    String,
    Symbol,
    List(Box<Ty>),
    Maybe(Box<Ty>),
    Tuple(Vec<Ty>),
    Fun {
        multiplicity: Multiplicity,
        param_name: Option<String>,
        param: Box<Ty>,
        effect: EffRow,
        ret: Box<Ty>,
    },
    Eff(EffRow, Box<Ty>),
    Lazy(Box<Ty>),
    Con(String),
    App(Box<Ty>, Box<Ty>),
    Var(String),
    /// A rigid type (Emet ADR 0076: with the level of the skolemization that made it and
    /// its origin), and its kind (Emet ADR 0078).
    Skolem {
        id: usize,
        name: String,
        level: usize,
        origin: SkolemOrigin,
        kind: Kind,
    },
    /// An inference variable, the level where it was made (Emet ADR 0076), and its kind
    /// (Emet ADR 0078).
    Meta {
        id: usize,
        level: usize,
        kind: Kind,
    },
    Refined {
        var: String,
        base: Box<Ty>,
        pred: Box<Pred>,
    },
    IntLit(i128),
    Arith(TypeArithOp, Box<Ty>, Box<Ty>),
    /// Literal argument of an effect row element (ADR 0064). Numbers are
    /// normalized so that integral values are `IntLit` whenever they fit.
    Lit(TypeLit),
    /// `forall a e. T` inside a type (Emet ADR 0076). A binder of a kind other than `Row`
    /// is a `Ty::Var` of the body, and a binder of kind `Row` is a `RowTail::Var`
    /// (Emet ADR 0077).
    Forall {
        binders: Vec<(String, Kind)>,
        body: Box<Ty>,
    },
    /// The application of a type synonym to fewer arguments than its parameters
    /// (Emet ADR 0076).
    SynApp {
        name: String,
        args: Vec<Ty>,
    },
    /// A type-level function, the solution of a Miller pattern (Emet ADR 0076). It
    /// exists only inside the type checker and prints as `\a. T`.
    Lam {
        params: Vec<(String, Kind)>,
        body: Box<Ty>,
    },
    /// A row as the argument of a type application (Emet ADR 0077). `effects` are in the
    /// order of their label names, the elements of the same label in the order they were
    /// written.
    Row(EffRow),
    /// A record row argument `{ x :: Int | r }` (ADR 0086).
    RecordRow(RecordRow),
}

/// Where a skolem of the type checker comes from (Emet ADR 0076). Only the skolems of
/// `forall` are checked for escape and reported with `E02116`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkolemOrigin {
    /// The skolemization of a `forall` type. The skolems of the head of a signature have
    /// level 0, and only those of a level above 0 are checked for escape.
    Forall,
    /// The pattern match of a GADT constructor.
    Gadt,
}

/// A type synonym (Emet ADR 0076): a named type operator whose parameters have kinds.
#[derive(Debug, Clone)]
struct SynonymInfo {
    params: Vec<(String, Kind)>,
    body: Ty,
    kind: Kind,
}

impl SynonymInfo {
    fn param_names(&self) -> Vec<String> {
        self.params.iter().map(|(n, _)| n.clone()).collect()
    }
}

impl Ty {
    /// The row argument `row`, with its elements sorted by label (Emet ADR 0077).
    #[must_use]
    pub fn row(row: EffRow) -> Self {
        Self::Row(row.sorted_by_label())
    }

    /// The row argument `<|name>` of the row variable `name` (Emet ADR 0077).
    #[must_use]
    pub fn row_var(name: &str) -> Self {
        Self::Row(EffRow {
            effects: Vec::new(),
            tail: RowTail::Var(name.to_owned()),
        })
    }

    #[must_use]
    pub fn unlazy(&self) -> &Self {
        match self {
            Self::Lazy(inner) => inner.unlazy(),
            other => other,
        }
    }

    /// Replaces the name of each type constructor for which `rename` has a new one.
    fn rename_cons(&mut self, rename: &dyn Fn(&str) -> Option<String>) {
        match self {
            Self::Con(name) => {
                if let Some(new) = rename(name) {
                    *name = new;
                }
            }
            Self::List(t)
            | Self::Maybe(t)
            | Self::Lazy(t)
            | Self::Refined { base: t, .. }
            | Self::Forall { body: t, .. }
            | Self::Lam { body: t, .. } => t.rename_cons(rename),
            Self::App(a, b) | Self::Arith(_, a, b) => {
                a.rename_cons(rename);
                b.rename_cons(rename);
            }
            Self::Fun {
                param, effect, ret, ..
            } => {
                param.rename_cons(rename);
                for t in &mut effect.effects {
                    t.rename_cons(rename);
                }
                ret.rename_cons(rename);
            }
            Self::Eff(effect, t) => {
                for e in &mut effect.effects {
                    e.rename_cons(rename);
                }
                t.rename_cons(rename);
            }
            Self::Tuple(ts)
            | Self::SynApp { args: ts, .. }
            | Self::Row(EffRow { effects: ts, .. }) => {
                for t in ts {
                    t.rename_cons(rename);
                }
            }
            Self::RecordRow(row) => {
                for t in row.fields.values_mut() {
                    t.rename_cons(rename);
                }
            }
            Self::Nat
            | Self::Int
            | Self::Rat
            | Self::Floating(_)
            | Self::Bool
            | Self::Unit
            | Self::Char
            | Self::String
            | Self::Symbol
            | Self::Var(_)
            | Self::Skolem { .. }
            | Self::Meta { .. }
            | Self::IntLit(_)
            | Self::Lit(_) => {}
        }
    }

    #[must_use]
    pub fn strip_refined(&self) -> &Self {
        match self.unlazy() {
            Self::Refined { base, .. } => base.strip_refined(),
            other => other,
        }
    }

    #[must_use]
    pub fn numeric_tier(&self) -> Option<NumericTier> {
        match self.strip_refined() {
            Self::Nat => Some(NumericTier::Nat),
            Self::Int => Some(NumericTier::Int),
            Self::Rat => Some(NumericTier::Rat),
            _ => None,
        }
    }
}

/// Formats an effect row element for `ExportInfo` and the C ABI (ADR 0064 I5).
///
/// An element with an ADR 0064 argument (a literal, a tuple of literals, or a dependent
/// parameter named in `dep_params`) prints without outer parentheses (`File "a"`,
/// `File path`). Every other element prints exactly as `Ty`'s `Display` (`(State Int)`).
#[must_use]
pub fn format_effect_element(ty: &Ty, dep_params: &[String]) -> String {
    let has_arg = match ty {
        Ty::App(_, a) => match a.as_ref() {
            Ty::Var(v) => dep_params.contains(v),
            other => is_effect_label_arg(other),
        },
        _ => false,
    };
    if !has_arg {
        return ty.to_string();
    }
    let mut args = Vec::new();
    let mut head = ty;
    while let Ty::App(f, a) = head {
        args.push(a.to_string());
        head = f;
    }
    std::iter::once(head.to_string())
        .chain(args.into_iter().rev())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn head_con_name(ty: &Ty) -> Option<String> {
    match ty.strip_refined() {
        Ty::Nat => Some("Nat".to_owned()),
        Ty::Int => Some("Int".to_owned()),
        Ty::Rat => Some("Rat".to_owned()),
        Ty::Floating(width) => Some(width.name().to_owned()),
        Ty::Bool => Some("Bool".to_owned()),
        Ty::Unit => Some("Unit".to_owned()),
        Ty::Char => Some("Char".to_owned()),
        Ty::String => Some("String".to_owned()),
        Ty::Symbol => Some("Symbol".to_owned()),
        Ty::List(_) => Some("List".to_owned()),
        Ty::Maybe(_) => Some("Maybe".to_owned()),
        Ty::Tuple(xs) => Some(format!("__Tuple{}", xs.len())),
        Ty::Fun {
            multiplicity,
            effect,
            ..
        } if effect.is_pure() && *multiplicity == Multiplicity::Many => Some("__Fun".to_owned()),
        Ty::Con(n) => Some(n.clone()),
        Ty::App(f, _) => head_con_name(f),
        _ => None,
    }
}

fn has_unresolved_type_constructor(ty: &Ty) -> bool {
    let Ty::App(head, _) = ty else { return false };
    matches!(head.as_ref(), Ty::Meta { .. })
        || matches!(head.as_ref(), Ty::App(base, _) if matches!(base.as_ref(), Ty::Meta { .. }))
}

fn decompose_app(ty: &Ty) -> Option<(Ty, Ty)> {
    match ty.unlazy() {
        Ty::App(f, a) => Some(((**f).clone(), (**a).clone())),
        Ty::List(a) => Some((Ty::Con("List".to_owned()), (**a).clone())),
        Ty::Maybe(a) => Some((Ty::Con("Maybe".to_owned()), (**a).clone())),
        Ty::Tuple(items) if items.len() == 2 => {
            Some((build_app_ty("__Tuple2", &items[..1]), items[1].clone()))
        }
        Ty::Fun {
            multiplicity,
            param,
            effect,
            ret,
            ..
        } if effect.is_pure() && *multiplicity == Multiplicity::Many => Some((
            build_app_ty("__Fun", &[param.as_ref().clone()]),
            ret.as_ref().clone(),
        )),
        _ => None,
    }
}

fn ty_to_lin_expr(ty: &Ty) -> Option<LinExpr> {
    match ty.strip_refined() {
        Ty::IntLit(n) => Some(LinExpr::constant(*n)),
        Ty::Var(v) => Some(LinExpr::var(v)),
        Ty::Skolem { id, name, .. } => Some(LinExpr::var(format!("__sk_{id}_{name}"))),
        Ty::Meta { id, .. } => Some(LinExpr::var(format!("__meta_{id}"))),
        Ty::Arith(TypeArithOp::Add, l, r) => ty_to_lin_expr(l)?.add(&ty_to_lin_expr(r)?),
        Ty::Arith(TypeArithOp::Sub, l, r) => ty_to_lin_expr(l)?.sub(&ty_to_lin_expr(r)?),
        Ty::Arith(TypeArithOp::Mul, l, r) => {
            let ll = ty_to_lin_expr(l)?;
            let lr = ty_to_lin_expr(r)?;
            if let Some(c) = ll.as_constant() {
                lr.scale(c)
            } else if let Some(c) = lr.as_constant() {
                ll.scale(c)
            } else {
                None
            }
        }
        _ => None,
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nat => f.write_str("Nat"),
            Self::Int => f.write_str("Int"),
            Self::Rat => f.write_str("Rat"),
            Self::Floating(width) => f.write_str(width.name()),
            Self::Bool => f.write_str("Bool"),
            Self::Unit => f.write_str("Unit"),
            Self::Char => f.write_str("Char"),
            Self::String => f.write_str("String"),
            Self::Symbol => f.write_str("Symbol"),
            Self::List(a) => write!(f, "List {a}"),
            Self::Maybe(a) => write!(f, "Maybe {a}"),
            Self::Tuple(xs) => {
                f.write_str("(")?;
                for (i, x) in xs.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{x}")?;
                }
                f.write_str(")")
            }
            Self::Fun {
                multiplicity,
                param_name,
                param,
                effect,
                ret,
            } => {
                if let Some(name) = param_name {
                    let lhs = match multiplicity {
                        Multiplicity::Zero => format!("{{0 {name} :: {param}}}"),
                        Multiplicity::One => format!("{{1 {name} :: {param}}}"),
                        Multiplicity::Many => format!("({name} :: {param})"),
                    };
                    if effect.is_pure() {
                        write!(f, "({lhs} -> {ret})")
                    } else {
                        write!(f, "({lhs} -> {effect} {ret})")
                    }
                } else {
                    let arrow = match multiplicity {
                        Multiplicity::Zero => "%0 ->",
                        Multiplicity::One => "%1 ->",
                        Multiplicity::Many => "->",
                    };
                    if effect.is_pure() {
                        write!(f, "({param} {arrow} {ret})")
                    } else {
                        write!(f, "({param} {arrow} {effect} {ret})")
                    }
                }
            }
            Self::Eff(eff, inner) => {
                if eff.is_pure() {
                    write!(f, "{inner}")
                } else {
                    write!(f, "({eff} {inner})")
                }
            }
            Self::Lazy(inner) => write!(f, "lazy {inner}"),
            Self::Con(n) => f.write_str(n),
            Self::App(a, b) => write!(f, "({a} {b})"),
            Self::Var(v) => f.write_str(v),
            Self::Skolem { name, .. } => f.write_str(name),
            Self::Meta { id, .. } => write!(f, "?t{id}"),
            Self::Refined { var, base, .. } => write!(f, "{{{var} :: {base} | ...}}"),
            Self::IntLit(n) => write!(f, "{n}"),
            Self::Lit(TypeLit::Rat(r)) if r.to_integer().is_some() => {
                write!(f, "{}", r.to_integer().unwrap_or_else(BigInt::zero))
            }
            Self::Lit(l) => write!(f, "{l}"),
            Self::Arith(op, l, r) => {
                let sym = match op {
                    TypeArithOp::Add => "+",
                    TypeArithOp::Sub => "-",
                    TypeArithOp::Mul => "*",
                };
                write!(f, "({l} {sym} {r})")
            }
            Self::Forall { binders, body } => {
                f.write_str("(forall")?;
                for (name, kind) in binders {
                    match kind {
                        Kind::Star | Kind::Var(_) | Kind::Row => write!(f, " {name}")?,
                        k => write!(f, " ({name} :: {k})")?,
                    }
                }
                write!(f, ". {body})")
            }
            Self::SynApp { name, args } => {
                if args.is_empty() {
                    return f.write_str(name);
                }
                f.write_str("(")?;
                f.write_str(name)?;
                for a in args {
                    write!(f, " {a}")?;
                }
                f.write_str(")")
            }
            Self::Lam { params, body } => {
                let names: Vec<&str> = params.iter().map(|(n, _)| n.as_str()).collect();
                write!(f, "(\\{}. {body})", names.join(" "))
            }
            Self::Row(row) => write!(f, "({row})"),
            Self::RecordRow(row) => write!(f, "{row}"),
        }
    }
}

// ============================================================================
// Environment Structures (Classes, Instances, Constructors, Signatures)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassConstraint {
    pub class_name: String,
    pub args: Vec<Ty>,
}

/// A type scheme. `var_kinds` are the kinds of the free type variables of `ty`, and
/// `kind_vars` the kind variables generalized with them (Emet ADR 0078). A variable
/// without an entry in `var_kinds` has a kind not known, a new kind variable when the
/// scheme is instantiated.
#[derive(Debug, Clone)]
pub struct Scheme {
    pub constraints: Vec<ClassConstraint>,
    pub var_kinds: BTreeMap<String, Kind>,
    pub kind_vars: Vec<usize>,
    pub ty: Ty,
    /// The type variables for which the function has numeric literals. `None` for a name that
    /// is no function with a signature.
    pub(crate) literals: Option<Arc<LiteralVars>>,
}

impl Scheme {
    /// The scheme of `ty` under `constraints`, with the kinds of its variables not known.
    #[must_use]
    pub fn new(constraints: Vec<ClassConstraint>, ty: Ty) -> Self {
        Self {
            constraints,
            var_kinds: BTreeMap::new(),
            kind_vars: Vec::new(),
            ty,
            literals: None,
        }
    }
}

#[derive(Debug, Clone)]
struct DataInfo {
    kind: KindScheme,
    /// The kinds of the parameters, in which the quantified variables of `kind` appear.
    params: Vec<(String, Kind)>,
    /// Indices `idx` of `params` where every constructed value satisfies `param_idx >= 0`.
    nonneg_indices: BTreeSet<usize>,
}

#[derive(Debug, Clone)]
struct CtorDef {
    type_name: String,
    #[allow(dead_code)]
    type_module: Option<String>,
    quantified_vars: BTreeSet<String>,
    field_names: Option<Vec<String>>,
    field_types: Vec<Ty>,
    ret_type: Ty,
}

#[derive(Debug, Clone)]
struct ClassInfo {
    supers: Vec<ClassConstraint>,
    params: Vec<(String, Kind)>,
    /// The quantified kind variables of the kinds of `params` (Emet ADR 0078).
    kind_vars: Vec<usize>,
    methods: BTreeMap<String, Ty>,
    defaults: BTreeSet<String>,
    /// The constraints that the signatures of the methods write (Emet ADR 0156).
    method_constraints: BTreeMap<String, Vec<ClassConstraint>>,
    /// The [`declared_name`] of a class that is not of the standard library (Emet ADR
    /// 0155).
    declared: Option<String>,
}

#[derive(Debug, Clone)]
struct InstanceInfo {
    constraints: Vec<ClassConstraint>,
    class_name: String,
    args: Vec<Ty>,
    span: ByteRange,
    /// Whether the program writes the methods, or takes them from another type with
    /// `deriving via`.
    is_written: bool,
    /// The methods that the program writes in an `instance` (Emet ADR 0156).
    methods: Option<BTreeSet<String>>,
}

/// The name of a class or a type together with the module that declares it, so that
/// two modules can declare the same name (Emet ADR 0155). The names of the standard
/// library stay as they are.
pub(crate) fn declared_name(name: &str, module: &str) -> String {
    format!("{name}@{module}")
}

/// The name in the source of a class or a type.
pub(crate) fn bare_name(name: &str) -> &str {
    name.split_once('@').map_or(name, |(bare, _)| bare)
}

/// Whether `name` is the [`declared_name`] of a class.
pub(crate) fn is_declared_class(name: &str) -> bool {
    name.contains('@')
}

/// Standard instances chosen for one method reference: class name to instance type name.
pub(crate) type ClassSite = BTreeMap<String, &'static str>;

/// Class evidence the type checker resolved for lowering (Emet ADR 0054).
#[derive(Debug, Clone, Default)]
pub(crate) struct ResolvedClassSites {
    /// Resolved effect types at perform expressions and handler operation clauses.
    pub(crate) effect_labels: BTreeMap<ByteRange, Ty>,
    /// Handler clauses whose effect declaration has no type parameters and can match a
    /// permitted literal-labelled request (Emet ADR 0064, 0069).
    pub(crate) effect_wide_handlers: BTreeSet<ByteRange>,
    /// Generalized type variables used by a top-level function's resolved effect rows.
    pub(crate) function_effect_vars: BTreeMap<String, Vec<String>>,
    /// Inferred effect variables of each generalized `where` function.
    pub(crate) local_effect_vars: BTreeMap<String, Vec<String>>,
    /// Method references whose standard instances are known concretely.
    pub(crate) concrete: BTreeMap<ByteRange, ClassSite>,
    /// Method references: the classes, by the [`declared_name`] unless they are of the
    /// standard library, and their arguments (Emet ADR 0155).
    pub(crate) methods: BTreeMap<ByteRange, BTreeMap<String, Vec<Ty>>>,
    /// References to constrained functions: type variable of the referenced
    /// scheme to the type it was instantiated with.
    pub(crate) calls: BTreeMap<ByteRange, BTreeMap<String, Ty>>,
    /// Arguments of Haskell functions and constructors that may have an effect, which are
    /// evaluated before the call (Emet ADR 0142).
    pub(crate) eager_args: BTreeSet<ByteRange>,
    pub(crate) declared: DeclaredClasses,
    /// The operand type of each `++`, which selects its lowering (Emet ADR 0157).
    /// A type variable of a `where` function is named as in [`LocalInstance`].
    pub(crate) appends: BTreeMap<ByteRange, Ty>,
    /// References to generalized `where` functions (Emet ADR 0157).
    pub(crate) local_instances: BTreeMap<ByteRange, LocalInstance>,
    /// The types of the numbers (Emet ADR 0144).
    pub(crate) numbers: NumberSites,
    /// Projections, updates, extensions and record patterns, and the type each one works on
    /// (Emet ADR 0149).
    pub(crate) records: BTreeMap<ByteRange, RecordSite>,
    /// The module is one of the standard library, compiled as itself.
    pub(crate) is_standard: bool,
}

/// The type that an operation on a record works on (Emet ADR 0149).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordSite {
    pub(crate) target: RecordTarget,
    /// The type is `lazy`, so the operation forces the value first.
    pub(crate) lazy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RecordTarget {
    /// A structural record.
    Structural,
    /// A `data` type, by its [`declared_name`].
    Nominal(String),
}

/// The instantiation of a generalized `where` function at one reference
/// (Emet ADR 0157): the type of each of its type variables, which are named
/// `<function id>/<variable>`, unique in a module.
pub(crate) type LocalInstance = BTreeMap<String, Ty>;

impl ResolvedClassSites {
    pub(crate) fn is_empty(&self) -> bool {
        self.effect_labels.is_empty()
            && self.effect_wide_handlers.is_empty()
            && self.function_effect_vars.is_empty()
            && self.local_effect_vars.is_empty()
            && self.concrete.is_empty()
            && self.methods.is_empty()
            && self.calls.is_empty()
            && self.eager_args.is_empty()
            && self.declared.is_empty()
            && self.appends.is_empty()
            && self.numbers.is_empty()
            && self.records.is_empty()
    }

    /// Adds the references that `other` has.
    pub(crate) fn extend(&mut self, other: Self) {
        self.effect_labels.extend(other.effect_labels);
        self.effect_wide_handlers.extend(other.effect_wide_handlers);
        self.function_effect_vars.extend(other.function_effect_vars);
        self.local_effect_vars.extend(other.local_effect_vars);
        self.concrete.extend(other.concrete);
        self.methods.extend(other.methods);
        self.calls.extend(other.calls);
        self.eager_args.extend(other.eager_args);
        self.appends.extend(other.appends);
        self.local_instances.extend(other.local_instances);
        self.numbers.extend(other.numbers);
        self.records.extend(other.records);
    }

    /// The argument of the standard class `class_name` at `span`.
    fn standard_arg(&self, span: ByteRange, class_name: &str) -> Option<&Ty> {
        self.methods.get(&span)?.get(class_name)?.first()
    }

    /// The arguments of the standard classes at `span` that contain a skolem of the
    /// enclosing constrained function.
    pub(crate) fn standard_params(&self, span: ByteRange) -> impl Iterator<Item = (&String, &Ty)> {
        self.methods
            .get(&span)
            .into_iter()
            .flatten()
            .filter(|(class, _)| !is_declared_class(class))
            .filter_map(|(class, args)| Some((class, args.first()?)))
            .filter(|(_, ty)| ty_has_skolem(ty))
    }

    /// The head type constructor of the instance of the standard class `class_name` at
    /// `span`, using `evidence` for the skolems of the enclosing constrained function.
    pub(crate) fn instance_head(
        &self,
        span: ByteRange,
        class_name: &str,
        types: &mut TypeTable,
        evidence: &Evidence,
    ) -> Option<String> {
        let ty = self.standard_arg(span, class_name)?;
        if !ty_has_skolem(ty) {
            return head_con_name(ty).map(|head| bare_name(&head).to_owned());
        }
        if evidence.is_empty() {
            return None;
        }
        let ty = types.intern(ty);
        let ty = types.substitute(ty, evidence);
        types.head_name(ty).map(str::to_owned)
    }

    /// The standard instances of the method reference at `span`, using
    /// `evidence` for the skolems of the enclosing constrained function.
    pub(crate) fn site(
        &self,
        span: ByteRange,
        types: &mut TypeTable,
        evidence: &Evidence,
    ) -> Option<ClassSite> {
        if let Some(site) = self.concrete.get(&span) {
            return Some(site.clone());
        }
        if evidence.is_empty() {
            return None;
        }
        let mut site = ClassSite::new();
        for (class, ty) in self.standard_params(span) {
            let ty = types.intern(ty);
            let ty = types.substitute(ty, evidence);
            site.extend(concretize_type(class, ty, types));
        }
        (!site.is_empty()).then_some(site)
    }
}

/// The type `ty` in which the types that a package declares have their
/// [`declared_name`].
fn with_declared_names(ty: &Ty, modules: &BTreeMap<String, String>) -> Ty {
    let go = |t: &Ty| with_declared_names(t, modules);
    let boxed = |t: &Ty| Box::new(with_declared_names(t, modules));
    if modules.is_empty() {
        return ty.clone();
    }
    match ty {
        Ty::Con(name) => match modules.get(name) {
            Some(module) => Ty::Con(declared_name(name, module)),
            None => ty.clone(),
        },
        Ty::List(a) => Ty::List(boxed(a)),
        Ty::Maybe(a) => Ty::Maybe(boxed(a)),
        Ty::Lazy(a) => Ty::Lazy(boxed(a)),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(go).collect()),
        Ty::App(f, a) => Ty::App(boxed(f), boxed(a)),
        Ty::Fun {
            multiplicity,
            param_name,
            param,
            effect,
            ret,
        } => Ty::Fun {
            multiplicity: *multiplicity,
            param_name: param_name.clone(),
            param: boxed(param),
            effect: effect.clone(),
            ret: boxed(ret),
        },
        Ty::Refined { var, base, pred } => Ty::Refined {
            var: var.clone(),
            base: boxed(base),
            pred: pred.clone(),
        },
        other => other.clone(),
    }
}

fn ty_has_skolem(ty: &Ty) -> bool {
    match ty {
        Ty::Skolem { .. } | Ty::Forall { .. } | Ty::Lam { .. } => true,
        Ty::SynApp { args, .. } => args.iter().any(ty_has_skolem),
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => ty_has_skolem(a),
        Ty::Tuple(xs) => xs.iter().any(ty_has_skolem),
        Ty::App(f, a) => ty_has_skolem(f) || ty_has_skolem(a),
        Ty::Fun { param, ret, .. } => ty_has_skolem(param) || ty_has_skolem(ret),
        Ty::Row(row) => {
            matches!(row.tail, RowTail::Skolem { .. }) || row.effects.iter().any(ty_has_skolem)
        }
        Ty::RecordRow(row) => {
            matches!(row.tail, RowTail::Skolem { .. }) || row.fields.values().any(ty_has_skolem)
        }
        _ => false,
    }
}

/// Standard classes whose instance the lowering selects from type checking.
fn is_lowered_standard_class(class: &str) -> bool {
    matches!(
        class,
        "Read"
            | "Show"
            | "Semigroup"
            | "Monoid"
            | "Ord"
            | "Alternative"
            | "Applicative"
            | "Functor"
            | "MonadPlus"
            | "Arrow"
            | "ArrowApply"
            | "ArrowZero"
            | "Category"
            | "Foldable"
    )
}

/// The standard instance that `class ty` selects, with the `Monad` instance a
/// `Kleisli m` instance requires. Empty when no lowered instance applies.
fn concretize(class: &str, ty: &Ty) -> Vec<(String, &'static str)> {
    let arg = match ty.strip_refined() {
        Ty::App(_, arg) => head_con_name(arg),
        _ => None,
    };
    head_con_name(ty).map_or_else(Vec::new, |head| {
        concretize_head(class, &head, arg.as_deref())
    })
}

/// [`concretize`] for a type of `types`.
pub(crate) fn concretize_type(
    class: &str,
    ty: TypeId,
    types: &TypeTable,
) -> Vec<(String, &'static str)> {
    let arg = types.last_arg(ty).and_then(|arg| types.head_name(arg));
    types
        .head_name(ty)
        .map_or_else(Vec::new, |head| concretize_head(class, head, arg))
}

pub(crate) fn concretize_head(
    class: &str,
    head: &str,
    arg: Option<&str>,
) -> Vec<(String, &'static str)> {
    let concrete = match (class, head) {
        ("Alternative" | "MonadPlus", "Maybe") => "Maybe",
        ("Alternative" | "MonadPlus", "List") => "List",
        ("Applicative" | "Functor" | "Show", "Identity") => "Identity",
        ("Read" | "Show", "Nat") => "Nat",
        ("Read" | "Show", "Int") => "Int",
        ("Show", "Rat") => "Rat",
        ("Read" | "Show", "Float") => "Float",
        ("Read" | "Show", "Double") => "Double",
        ("Arrow" | "ArrowApply", "__Fun") => "__Fun",
        ("Arrow" | "ArrowApply" | "ArrowZero" | "Category", "Kleisli") => "Kleisli",
        ("Category", "Op") => "Op",
        ("Foldable", "List") => "List",
        (_, "ByteString") => "ByteString",
        (_, "Text") => "Text",
        _ => return Vec::new(),
    };
    let mut out = vec![(class.to_owned(), concrete)];
    if concrete == "Kleisli"
        && let Some(monad) = arg
        && let Some((_, monad)) = crate::stdlib::ARROW_ARR_KLEISLI_TARGETS
            .iter()
            .find(|(_, concrete)| *concrete == monad)
    {
        out.push(("Monad".to_owned(), monad));
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct TypeCheckArtifacts {
    pub case_scrutinee_types: BTreeMap<ByteRange, TypeExpr>,
    pub fn_param_refinements: BTreeMap<String, Vec<Pred>>,
    pub repl_expr_type: Option<String>,
    pub top_level_schemes: BTreeMap<String, Scheme>,
    pub local_types: BTreeMap<ByteRange, (String, Ty)>,
    /// The kinds of the local `data` and `type` declarations (Emet ADR 0077).
    pub type_kinds: BTreeMap<String, Kind>,
    /// The kinds of the parameters of the local `data` and `type` declarations (Emet ADR
    /// 0077).
    pub type_param_kinds: BTreeMap<String, Vec<(String, Kind)>>,
    /// The kind schemes of the local `data` and `type` declarations (Emet ADR 0078).
    pub type_kind_schemes: BTreeMap<String, KindScheme>,
    /// The quantified kind variables and the kinds of the parameters of the local
    /// classes (Emet ADR 0078).
    pub class_kind_schemes: BTreeMap<String, ClassKinds>,
}

/// The quantified kind variables of a class and the kinds of its parameters (Emet ADR
/// 0078).
pub type ClassKinds = (Vec<usize>, Vec<(String, Kind)>);

/// Formats a [`Ty`] concisely for LSP hover and signature display.
#[must_use]
pub fn format_ty_for_hover(ty: &Ty) -> String {
    match ty {
        Ty::Fun {
            multiplicity,
            param_name,
            param,
            effect,
            ret,
        } => {
            let ret_s = format_ty_for_hover(ret);
            if let Some(name) = param_name {
                let lhs = match multiplicity {
                    Multiplicity::Zero => format!("{{0 {name} :: {param}}}"),
                    Multiplicity::One => format!("{{1 {name} :: {param}}}"),
                    Multiplicity::Many => format!("({name} :: {param})"),
                };
                if effect.is_pure() {
                    format!("{lhs} -> {ret_s}")
                } else {
                    format!("{lhs} -> {effect} {ret_s}")
                }
            } else {
                let arrow = match multiplicity {
                    Multiplicity::Zero => "%0 ->",
                    Multiplicity::One => "%1 ->",
                    Multiplicity::Many => "->",
                };
                if effect.is_pure() {
                    format!("{param} {arrow} {ret_s}")
                } else {
                    format!("{param} {arrow} {effect} {ret_s}")
                }
            }
        }
        other => other.to_string(),
    }
}

/// Formats a [`Scheme`] concisely for LSP hover display.
#[must_use]
pub fn format_scheme_for_hover(scheme: &Scheme) -> String {
    let body = format_ty_for_hover(&scheme.ty);
    if scheme.constraints.is_empty() {
        return body;
    }
    let cs: Vec<String> = scheme
        .constraints
        .iter()
        .map(|c| {
            let args: Vec<String> = c.args.iter().map(ToString::to_string).collect();
            if args.is_empty() {
                c.class_name.clone()
            } else {
                format!("{} {}", c.class_name, args.join(" "))
            }
        })
        .collect();
    if cs.len() == 1 {
        format!("{} => {body}", cs[0])
    } else {
        format!("({}) => {body}", cs.join(", "))
    }
}

#[derive(Debug, Clone)]
struct EffectOpInfo {
    #[allow(dead_code)]
    effect_name: String,
    effect_params: Vec<String>,
    arg_tys: Vec<Ty>,
    ret_ty: Ty,
    extra_vars: BTreeSet<String>,
}

#[derive(Debug, Clone)]
struct EffectInfo {
    #[allow(dead_code)]
    name: String,
    params: Vec<(String, Kind)>,
    #[allow(dead_code)]
    is_host: bool,
    ops: BTreeMap<String, EffectOpInfo>,
}

/// Immutable process-wide base environment shared across all [`TypeEnv`] instances (`ADR 0040`).
#[derive(Debug)]
struct BaseTypeEnv {
    types: BTreeMap<String, DataInfo>,
    ctors: BTreeMap<String, CtorDef>,
    classes: BTreeMap<String, ClassInfo>,
    instances: BTreeMap<String, Vec<InstanceInfo>>,
    effects: BTreeMap<String, EffectInfo>,
    builtin_sigs: BTreeMap<String, Scheme>,
    typeclassopedia_data: BTreeMap<&'static str, typeclassopedia::ImportedData>,
    newtypes: BTreeMap<String, (Vec<String>, Ty)>,
}

/// Per-module type environment backed by `&'static BaseTypeEnv` and module-local overlays.
/// Compilation boundary mode for built-in redeclaration and stdlib self-definition checks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CompileBoundary {
    /// Standard user code / package compilation. Built-in redeclarations are rejected.
    #[default]
    Standard,
    /// Single-module standard library self-compilation (`--stdlib`).
    StdlibSelf { self_module: String },
}

fn is_stdlib_builtin_ctor_owner(self_module: &str, type_name: &str) -> bool {
    matches!(
        (self_module, type_name),
        ("Maybe", "Maybe") | ("Ord", "Ordering") | ("Either", "Either") | ("NonEmpty", "NonEmpty")
    )
}

#[derive(Debug, Clone)]
struct TypeEnv {
    resolved_class_sites: Option<ResolvedClassSites>,
    /// The functions of the imported standard modules by their unqualified names.
    standard_names: BTreeMap<String, &'static str>,
    boundary: CompileBoundary,
    base: &'static BaseTypeEnv,
    current_module: Option<String>,
    types: BTreeMap<String, DataInfo>,
    type_synonyms: BTreeMap<String, SynonymInfo>,
    ctors: BTreeMap<String, CtorDef>,
    classes: BTreeMap<String, ClassInfo>,
    instances: BTreeMap<String, Vec<InstanceInfo>>,
    cleared_base_instances: BTreeSet<String>,
    effects: BTreeMap<String, EffectInfo>,
    builtin_sigs: BTreeMap<String, Scheme>,
    top_sigs: BTreeMap<String, Scheme>,
    qualified_sigs: BTreeMap<String, BTreeMap<String, Scheme>>,
    /// The kinds of the public types of each imported module, by the qualifiers that
    /// `qualified_sigs` uses (Emet ADR 0076).
    qualified_type_kinds: BTreeMap<String, BTreeMap<String, Kind>>,
    /// Maps `(module_alias, type_name)` -> canonical `Ty::Con` name (ADR 0112).
    qualified_type_canonical: BTreeMap<(String, String), String>,
    /// Maps unqualified Haskell type name -> canonical `Ty::Con` name when not shadowed (ADR 0112).
    unqualified_type_canonical: BTreeMap<String, String>,
    qualified_private: BTreeMap<String, BTreeSet<String>>,
    /// Exported Haskell names excluded at the Emet boundary, per module alias (ADR 0115).
    qualified_ineligible: BTreeMap<String, BTreeMap<String, HaskellIneligible>>,
    /// The Haskell functions among `top_sigs`, with the path to show, such as `h::length'`
    /// (Emet ADR 0153).
    haskell_refs: BTreeMap<String, Arc<str>>,
    /// The constructors of Haskell among `ctors`, with whether each field is strict.
    haskell_ctors: BTreeMap<String, Vec<bool>>,
    /// The Haskell functions among `qualified_sigs` (Emet ADR 0153).
    qualified_haskell_refs: BTreeMap<String, BTreeMap<String, Arc<str>>>,
    /// The types of Haskell in the project (Emet ADR 0153).
    haskell_types: Arc<HaskellTypes>,
    /// The paths of the Haskell types that the module imports, by `Ty::Con` name.
    haskell_type_paths: BTreeMap<String, String>,
    /// For each Emet data type, the parameters that stand for a type of Haskell (Emet ADR
    /// 0153).
    haskell_params: BTreeMap<String, BTreeSet<usize>>,
    /// While an instance method is checked, its type variables that stand for a type of
    /// Haskell by the declaration of the class (Emet ADR 0153).
    method_haskell_vars: Option<BTreeSet<String>>,
    default_types: Vec<Ty>,
    imported_typeclassopedia_data: BTreeSet<&'static str>,
    newtypes: BTreeMap<String, (Vec<String>, Ty)>,
    derived_via: BTreeMap<(String, String), Ty>,
    empty_adts: BTreeSet<String>,
    /// The modules that declare the types of a package (Emet ADR 0155).
    type_modules: BTreeMap<String, String>,
    /// The classes of the methods in scope that are not of the standard library, by
    /// their [`declared_name`] (Emet ADR 0155).
    method_classes: BTreeMap<String, String>,
    /// The references to functions with type variables, which may have numeric literals for
    /// them (Emet ADR 0146).
    literal_refs: RefCell<Vec<LiteralRef>>,
}

impl TypeEnv {
    fn new(current_module: Option<ModuleId>) -> Self {
        static BASE_ENV: std::sync::OnceLock<BaseTypeEnv> = std::sync::OnceLock::new();
        let base = BASE_ENV.get_or_init(BaseTypeEnv::build);
        Self {
            resolved_class_sites: None,
            standard_names: BTreeMap::new(),
            boundary: CompileBoundary::Standard,
            base,
            current_module: current_module.map(|m| m.to_string()),
            types: BTreeMap::new(),
            type_synonyms: BTreeMap::new(),
            ctors: BTreeMap::new(),
            classes: BTreeMap::new(),
            instances: BTreeMap::new(),
            cleared_base_instances: BTreeSet::new(),
            effects: BTreeMap::new(),
            builtin_sigs: BTreeMap::new(),
            top_sigs: BTreeMap::new(),
            qualified_sigs: BTreeMap::new(),
            qualified_type_kinds: BTreeMap::new(),
            qualified_type_canonical: BTreeMap::new(),
            unqualified_type_canonical: BTreeMap::new(),
            qualified_private: BTreeMap::new(),
            qualified_ineligible: BTreeMap::new(),
            haskell_refs: BTreeMap::new(),
            haskell_ctors: BTreeMap::new(),
            qualified_haskell_refs: BTreeMap::new(),
            haskell_types: Arc::default(),
            haskell_type_paths: BTreeMap::new(),
            haskell_params: BTreeMap::new(),
            method_haskell_vars: None,
            literal_refs: RefCell::default(),
            default_types: vec![Ty::Rat],
            imported_typeclassopedia_data: BTreeSet::new(),
            newtypes: BTreeMap::new(),
            derived_via: BTreeMap::new(),
            empty_adts: BTreeSet::new(),
            type_modules: BTreeMap::new(),
            method_classes: BTreeMap::new(),
        }
    }

    /// The kind of the qualified type name `segs` in the module that defines it, when
    /// that module is imported (Emet ADR 0076).
    fn qualified_type_kind(&self, segs: &[String]) -> Option<Kind> {
        if let Some(kind) = self.haskell_types.kind(segs) {
            return Some(kind);
        }
        let (name, quals) = segs.split_last()?;
        let module = quals.join("::");
        self.qualified_type_kinds
            .get(&module)
            .or_else(|| quals.last().and_then(|q| self.qualified_type_kinds.get(q)))
            .and_then(|m| m.get(name))
            .cloned()
    }

    /// Resolves an unqualified type constructor name to its canonical `Ty::Con` name (ADR 0112).
    fn resolve_con_canonical<'a>(&'a self, name: &'a str) -> &'a str {
        if self.has_type(name) {
            return name;
        }
        self.unqualified_type_canonical
            .get(name)
            .map(String::as_str)
            .unwrap_or(name)
    }

    /// The type that the qualified type constructor `segs` names. A synonym of Haskell stands
    /// for its definition (Emet ADR 0153).
    fn resolve_qualified_type(&self, segs: &[String]) -> Ty {
        self.haskell_types
            .resolve(segs)
            .unwrap_or_else(|| Ty::Con(self.resolve_qualified_con_canonical(segs)))
    }

    /// Whether `segs` names a type of a Haskell module that has no such type.
    fn is_unknown_haskell_type(&self, segs: &[String]) -> bool {
        self.haskell_types.is_haskell_path(segs) && self.qualified_type_kind(segs).is_none()
    }

    fn is_haskell_con(&self, name: &str) -> bool {
        names::is_haskell_con(name, self.haskell_types.names())
    }

    /// Calls `f` with each type inside `ty` that has to be a type of Haskell, with the type
    /// constructor that requires it: an argument of a type constructor of Haskell, or of an
    /// Emet data type with a field that uses it as one (Emet ADR 0153).
    fn visit_haskell_args<'t>(&self, ty: &'t Ty, f: &mut dyn FnMut(&'t str, &'t Ty)) {
        match ty {
            Ty::App(..) => {
                let mut args = Vec::new();
                let mut head = ty;
                while let Ty::App(g, a) = head {
                    args.push(&**a);
                    head = g;
                }
                args.reverse();
                if let Ty::Con(name) = head {
                    let is_haskell = self.is_haskell_con(name);
                    let params = self.haskell_params.get(name);
                    for (i, arg) in args.iter().enumerate() {
                        if is_haskell || params.is_some_and(|p| p.contains(&i)) {
                            f(name, arg);
                        }
                    }
                }
                for arg in args {
                    self.visit_haskell_args(arg, f);
                }
            }
            Ty::List(t) | Ty::Maybe(t) | Ty::Lazy(t) | Ty::Refined { base: t, .. } => {
                self.visit_haskell_args(t, f);
            }
            Ty::Tuple(ts) => ts.iter().for_each(|t| self.visit_haskell_args(t, f)),
            Ty::Fun { param, ret, .. } => {
                self.visit_haskell_args(param, f);
                self.visit_haskell_args(ret, f);
            }
            Ty::Eff(_, t) | Ty::Forall { body: t, .. } => self.visit_haskell_args(t, f),
            _ => {}
        }
    }

    /// The type variables of `ty` that stand for a type of Haskell (Emet ADR 0153).
    fn haskell_vars(&self, ty: &Ty) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.visit_haskell_args(ty, &mut |_, arg| collect_free_vars(arg, &mut out));
        out
    }

    /// Records the parameters of the data types of the module that stand for a type of
    /// Haskell, until no declaration adds one (Emet ADR 0153).
    fn infer_haskell_params(&mut self) {
        loop {
            let mut found: Vec<(String, usize)> = Vec::new();
            for ctor in self.ctors.values() {
                let mut vars = BTreeSet::new();
                for field in &ctor.field_types {
                    vars.append(&mut self.haskell_vars(field));
                }
                if vars.is_empty() || self.is_haskell_con(&ctor.type_name) {
                    continue;
                }
                let mut index = Vec::new();
                let mut head = &ctor.ret_type;
                while let Ty::App(f, a) = head {
                    index.push(&**a);
                    head = f;
                }
                index.reverse();
                for (i, arg) in index.into_iter().enumerate() {
                    if matches!(arg, Ty::Var(v) if vars.contains(v))
                        && !self
                            .haskell_params
                            .get(&ctor.type_name)
                            .is_some_and(|p| p.contains(&i))
                    {
                        found.push((ctor.type_name.clone(), i));
                    }
                }
            }
            if found.is_empty() {
                return;
            }
            for (name, i) in found {
                self.haskell_params.entry(name).or_default().insert(i);
            }
        }
    }

    /// Rewrites the names of Haskell types in the diagnostics from `start` on.
    fn render_haskell_types(&self, bag: &mut DiagnosticBag, start: usize) {
        bag.rewrite_text_from(start, |text| {
            self.haskell_types.render(text, &self.haskell_type_paths)
        });
    }

    /// Gives the Haskell types in `ty` the names that hover shows (ADR 0153).
    fn show_haskell_names(&self, ty: &mut Ty) {
        ty.rename_cons(&|name| {
            // Only the name of a Haskell type has a dot.
            name.contains('.')
                .then(|| self.haskell_types.render(name, &self.haskell_type_paths))
        });
    }

    /// Resolves a qualified type constructor `segs` to its canonical `Ty::Con` name (ADR 0112).
    fn resolve_qualified_con_canonical(&self, segs: &[String]) -> String {
        if let Some((name, quals)) = segs.split_last() {
            let module = quals.join("::");
            if let Some(canon) = self
                .qualified_type_canonical
                .get(&(module, name.clone()))
                .or_else(|| {
                    quals.last().and_then(|q| {
                        self.qualified_type_canonical
                            .get(&(q.clone(), name.clone()))
                    })
                })
            {
                return canon.clone();
            }
        }
        segs.join(".")
    }

    fn get_type(&self, name: &str) -> Option<&DataInfo> {
        self.types.get(name).or_else(|| self.base.types.get(name))
    }

    fn has_type(&self, name: &str) -> bool {
        self.types.contains_key(name) || self.base.types.contains_key(name)
    }

    fn get_type_mut(&mut self, name: &str) -> Option<&mut DataInfo> {
        if !self.types.contains_key(name)
            && let Some(base_info) = self.base.types.get(name)
        {
            self.types.insert(name.to_owned(), base_info.clone());
        }
        self.types.get_mut(name)
    }

    fn get_ctor(&self, name: &str) -> Option<&CtorDef> {
        self.ctors.get(name).or_else(|| self.base.ctors.get(name))
    }

    fn contains_ctor(&self, name: &str) -> bool {
        self.ctors.contains_key(name) || self.base.ctors.contains_key(name)
    }

    fn iter_ctors(&self) -> impl Iterator<Item = (&String, &CtorDef)> {
        self.ctors.iter().chain(
            self.base
                .ctors
                .iter()
                .filter(|(k, _)| !self.ctors.contains_key(*k)),
        )
    }

    fn get_class(&self, name: &str) -> Option<&ClassInfo> {
        self.classes
            .get(name)
            .or_else(|| self.base.classes.get(name))
    }

    fn clear_instances(&mut self, cls_name: &str) {
        self.instances.remove(cls_name);
        if self.base.instances.contains_key(cls_name) {
            self.cleared_base_instances.insert(cls_name.to_owned());
        }
    }

    fn iter_instances(&self, cls_name: &str) -> impl Iterator<Item = &InstanceInfo> {
        let base_slice = if self.cleared_base_instances.contains(cls_name) {
            &[]
        } else {
            self.base
                .instances
                .get(cls_name)
                .map_or(&[][..], Vec::as_slice)
        };
        let overlay_slice = self.instances.get(cls_name).map_or(&[][..], Vec::as_slice);
        base_slice.iter().chain(overlay_slice.iter())
    }

    fn get_effect(&self, name: &str) -> Option<&EffectInfo> {
        self.effects
            .get(name)
            .or_else(|| self.base.effects.get(name))
    }

    fn iter_effects(&self) -> impl Iterator<Item = (&String, &EffectInfo)> {
        self.effects.iter().chain(
            self.base
                .effects
                .iter()
                .filter(|(k, _)| !self.effects.contains_key(*k)),
        )
    }

    fn contains_builtin_sig(&self, name: &str) -> bool {
        self.builtin_sigs.contains_key(name) || self.base.builtin_sigs.contains_key(name)
    }

    fn get_newtype(&self, name: &str) -> Option<&(Vec<String>, Ty)> {
        self.newtypes
            .get(name)
            .or_else(|| self.base.newtypes.get(name))
    }
}

impl BaseTypeEnv {
    fn build() -> Self {
        let mut env = Self {
            types: BTreeMap::new(),
            ctors: BTreeMap::new(),
            classes: BTreeMap::new(),
            instances: BTreeMap::new(),
            effects: BTreeMap::new(),
            builtin_sigs: BTreeMap::new(),
            typeclassopedia_data: BTreeMap::new(),
            newtypes: BTreeMap::new(),
        };
        for prim in [
            "Nat",
            "Int",
            "Rat",
            "Bool",
            "Unit",
            "Char",
            "String",
            "Symbol",
            "Ordering",
            "Bytes",
            "ByteString",
            "Text",
            "Word",
            "Word8",
            "Word16",
            "Word32",
            "Word64",
            "Int8",
            "Int16",
            "Int32",
            "Int64",
            "Ratio",
            "TestTree",
            "DependencyType",
            "DeleteOutput",
            "Sample",
            "SampleTree",
            "OptionSet",
            "TestOpt",
        ] {
            env.types.insert(
                prim.to_owned(),
                DataInfo {
                    kind: KindScheme::mono(Kind::Star),
                    params: Vec::new(),
                    nonneg_indices: BTreeSet::new(),
                },
            );
        }
        for hkt in [
            "List",
            "Maybe",
            "NonEmpty",
            "Set",
            "Gen",
            "Range",
            "StateCommand",
        ] {
            env.types.insert(
                hkt.to_owned(),
                DataInfo {
                    kind: KindScheme::mono(Kind::Arrow(Box::new(Kind::Star), Box::new(Kind::Star))),
                    params: vec![("a".to_owned(), Kind::Star)],
                    nonneg_indices: BTreeSet::new(),
                },
            );
        }
        for hkt2 in ["Either", "Map", "Fun", ":->"] {
            env.types.insert(
                hkt2.to_owned(),
                DataInfo {
                    kind: KindScheme::mono(Kind::Arrow(
                        Box::new(Kind::Star),
                        Box::new(Kind::Arrow(Box::new(Kind::Star), Box::new(Kind::Star))),
                    )),
                    params: vec![("a".to_owned(), Kind::Star), ("b".to_owned(), Kind::Star)],
                    nonneg_indices: BTreeSet::new(),
                },
            );
        }
        env.ctors.insert(
            "True".to_owned(),
            CtorDef {
                type_name: "Bool".to_owned(),
                type_module: None,
                quantified_vars: BTreeSet::new(),
                field_names: None,
                field_types: Vec::new(),
                ret_type: Ty::Bool,
            },
        );
        env.ctors.insert(
            "False".to_owned(),
            CtorDef {
                type_name: "Bool".to_owned(),
                type_module: None,
                quantified_vars: BTreeSet::new(),
                field_names: None,
                field_types: Vec::new(),
                ret_type: Ty::Bool,
            },
        );
        let mut maybe_q = BTreeSet::new();
        maybe_q.insert("a".to_owned());
        env.ctors.insert(
            "Nothing".to_owned(),
            CtorDef {
                type_name: "Maybe".to_owned(),
                type_module: None,
                quantified_vars: maybe_q.clone(),
                field_names: None,
                field_types: Vec::new(),
                ret_type: Ty::Maybe(Box::new(Ty::Var("a".to_owned()))),
            },
        );
        env.ctors.insert(
            "Just".to_owned(),
            CtorDef {
                type_name: "Maybe".to_owned(),
                type_module: None,
                quantified_vars: maybe_q,
                field_names: None,
                field_types: vec![Ty::Var("a".to_owned())],
                ret_type: Ty::Maybe(Box::new(Ty::Var("a".to_owned()))),
            },
        );
        for ord_ctor in ["LT", "EQ", "GT"] {
            env.ctors.insert(
                ord_ctor.to_owned(),
                CtorDef {
                    type_name: "Ordering".to_owned(),
                    type_module: None,
                    quantified_vars: BTreeSet::new(),
                    field_names: None,
                    field_types: Vec::new(),
                    ret_type: Ty::Con("Ordering".to_owned()),
                },
            );
        }
        for dep_ctor in ["AllSucceed", "AllFinish"] {
            env.ctors.insert(
                dep_ctor.to_owned(),
                CtorDef {
                    type_name: "DependencyType".to_owned(),
                    type_module: None,
                    quantified_vars: BTreeSet::new(),
                    field_names: None,
                    field_types: Vec::new(),
                    ret_type: Ty::Con("DependencyType".to_owned()),
                },
            );
        }
        for del_ctor in ["Never", "OnPass", "Always"] {
            env.ctors.insert(
                del_ctor.to_owned(),
                CtorDef {
                    type_name: "DeleteOutput".to_owned(),
                    type_module: None,
                    quantified_vars: BTreeSet::new(),
                    field_names: None,
                    field_types: Vec::new(),
                    ret_type: Ty::Con("DeleteOutput".to_owned()),
                },
            );
        }
        let mut either_q = BTreeSet::new();
        either_q.insert("a".to_owned());
        either_q.insert("b".to_owned());
        let either_ret = Ty::App(
            Box::new(Ty::App(
                Box::new(Ty::Con("Either".to_owned())),
                Box::new(Ty::Var("a".to_owned())),
            )),
            Box::new(Ty::Var("b".to_owned())),
        );
        env.ctors.insert(
            "Left".to_owned(),
            CtorDef {
                type_name: "Either".to_owned(),
                type_module: None,
                quantified_vars: either_q.clone(),
                field_names: None,
                field_types: vec![Ty::Var("a".to_owned())],
                ret_type: either_ret.clone(),
            },
        );
        env.ctors.insert(
            "Right".to_owned(),
            CtorDef {
                type_name: "Either".to_owned(),
                type_module: None,
                quantified_vars: either_q,
                field_names: None,
                field_types: vec![Ty::Var("b".to_owned())],
                ret_type: either_ret,
            },
        );
        let mut ne_q = BTreeSet::new();
        ne_q.insert("a".to_owned());
        env.ctors.insert(
            "NonEmpty".to_owned(),
            CtorDef {
                type_name: "NonEmpty".to_owned(),
                type_module: None,
                quantified_vars: ne_q,
                field_names: None,
                field_types: vec![
                    Ty::Var("a".to_owned()),
                    Ty::List(Box::new(Ty::Var("a".to_owned()))),
                ],
                ret_type: Ty::App(
                    Box::new(Ty::Con("NonEmpty".to_owned())),
                    Box::new(Ty::Var("a".to_owned())),
                ),
            },
        );

        env.types.insert(
            "Record".to_owned(),
            DataInfo {
                kind: KindScheme::mono(Kind::Arrow(Box::new(Kind::Row), Box::new(Kind::Star))),
                params: vec![("r".to_owned(), Kind::Row)],
                nonneg_indices: BTreeSet::new(),
            },
        );
        for nt in ["Sum", "Product", "Generically"] {
            let params = vec![("a".to_owned(), Kind::Star)];
            let mut q = BTreeSet::new();
            q.insert("a".to_owned());
            env.types.insert(
                nt.to_owned(),
                DataInfo {
                    kind: KindScheme::mono(Kind::Arrow(Box::new(Kind::Star), Box::new(Kind::Star))),
                    params,
                    nonneg_indices: BTreeSet::new(),
                },
            );
            env.ctors.insert(
                nt.to_owned(),
                CtorDef {
                    type_name: nt.to_owned(),
                    type_module: None,
                    quantified_vars: q,
                    field_names: None,
                    field_types: vec![Ty::Var("a".to_owned())],
                    ret_type: Ty::App(
                        Box::new(Ty::Con(nt.to_owned())),
                        Box::new(Ty::Var("a".to_owned())),
                    ),
                },
            );
            env.newtypes.insert(
                nt.to_owned(),
                (vec!["a".to_owned()], Ty::Var("a".to_owned())),
            );
        }
        for name in ["__Tuple2", "__Fun"] {
            let params = vec![("a".to_owned(), Kind::Star), ("b".to_owned(), Kind::Star)];
            env.types.insert(
                name.to_owned(),
                DataInfo {
                    kind: KindScheme::mono(build_arrow_kind(&params)),
                    params,
                    nonneg_indices: BTreeSet::new(),
                },
            );
        }
        env.register_builtin_classes();
        env.register_typeclassopedia();
        env.register_builtin_host_effects();
        env.register_stdlib_prelude();
        env
    }

    fn register_stdlib_prelude(&mut self) {
        let empty_aliases = BTreeMap::new();
        for sig in crate::stdlib::prelude_exports() {
            if !self.builtin_sigs.contains_key(sig.name) {
                self.builtin_sigs.insert(
                    sig.name.to_owned(),
                    stdlib_scheme_aliases(sig.signature, &empty_aliases),
                );
            }
        }
    }
}

impl TypeEnv {
    fn register_adr0085_std_module(&mut self, module_name: &str) {
        let star1 = Kind::Arrow(Box::new(Kind::Star), Box::new(Kind::Star));
        let star2 = Kind::Arrow(Box::new(Kind::Star), Box::new(star1.clone()));
        let star3 = Kind::Arrow(Box::new(Kind::Star), Box::new(star2.clone()));
        let mut q_a = BTreeSet::new();
        q_a.insert("a".to_owned());
        match crate::stdlib::normalize_module_name(module_name) {
            "IntMap" => {
                self.types.insert(
                    "IntMap".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(star1),
                        params: vec![("a".to_owned(), Kind::Star)],
                        nonneg_indices: BTreeSet::new(),
                    },
                );
            }
            "IntSet" => {
                self.types.insert(
                    "IntSet".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(Kind::Star),
                        params: Vec::new(),
                        nonneg_indices: BTreeSet::new(),
                    },
                );
            }
            "Sequence" => {
                for t in ["Seq", "ViewL", "ViewR"] {
                    self.types.insert(
                        t.to_owned(),
                        DataInfo {
                            kind: KindScheme::mono(star1.clone()),
                            params: vec![("a".to_owned(), Kind::Star)],
                            nonneg_indices: BTreeSet::new(),
                        },
                    );
                }
                let seq_a = Ty::App(
                    Box::new(Ty::Con("Seq".to_owned())),
                    Box::new(Ty::Var("a".to_owned())),
                );
                let viewl_a = Ty::App(
                    Box::new(Ty::Con("ViewL".to_owned())),
                    Box::new(Ty::Var("a".to_owned())),
                );
                let viewr_a = Ty::App(
                    Box::new(Ty::Con("ViewR".to_owned())),
                    Box::new(Ty::Var("a".to_owned())),
                );
                self.ctors.insert(
                    "EmptyL".to_owned(),
                    CtorDef {
                        type_name: "ViewL".to_owned(),
                        type_module: None,
                        quantified_vars: q_a.clone(),
                        field_names: None,
                        field_types: Vec::new(),
                        ret_type: viewl_a.clone(),
                    },
                );
                self.ctors.insert(
                    "ConsL".to_owned(),
                    CtorDef {
                        type_name: "ViewL".to_owned(),
                        type_module: None,
                        quantified_vars: q_a.clone(),
                        field_names: None,
                        field_types: vec![Ty::Var("a".to_owned()), seq_a.clone()],
                        ret_type: viewl_a,
                    },
                );
                self.ctors.insert(
                    "EmptyR".to_owned(),
                    CtorDef {
                        type_name: "ViewR".to_owned(),
                        type_module: None,
                        quantified_vars: q_a.clone(),
                        field_names: None,
                        field_types: Vec::new(),
                        ret_type: viewr_a.clone(),
                    },
                );
                self.ctors.insert(
                    "SnocR".to_owned(),
                    CtorDef {
                        type_name: "ViewR".to_owned(),
                        type_module: None,
                        quantified_vars: q_a,
                        field_names: None,
                        field_types: vec![seq_a, Ty::Var("a".to_owned())],
                        ret_type: viewr_a,
                    },
                );
            }
            "Tree" => {
                self.types.insert(
                    "Tree".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(star1),
                        params: vec![("a".to_owned(), Kind::Star)],
                        nonneg_indices: BTreeSet::new(),
                    },
                );
                let tree_a = Ty::App(
                    Box::new(Ty::Con("Tree".to_owned())),
                    Box::new(Ty::Var("a".to_owned())),
                );
                self.ctors.insert(
                    "Node".to_owned(),
                    CtorDef {
                        type_name: "Tree".to_owned(),
                        type_module: None,
                        quantified_vars: q_a,
                        field_names: None,
                        field_types: vec![
                            Ty::Var("a".to_owned()),
                            Ty::List(Box::new(tree_a.clone())),
                        ],
                        ret_type: tree_a,
                    },
                );
            }
            "Graph" => {
                self.types.insert(
                    "Graph".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(Kind::Star),
                        params: Vec::new(),
                        nonneg_indices: BTreeSet::new(),
                    },
                );
            }
            "Array" => {
                self.types.insert(
                    "Array".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(star2),
                        params: vec![("i".to_owned(), Kind::Star), ("e".to_owned(), Kind::Star)],
                        nonneg_indices: BTreeSet::new(),
                    },
                );
                self.types.insert(
                    "DenseArray".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(star1),
                        params: vec![("a".to_owned(), Kind::Star)],
                        nonneg_indices: BTreeSet::new(),
                    },
                );
            }
            "ST" => {
                self.register_adr0085_std_module("Array");
                self.types.insert(
                    "STRef".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(star2),
                        params: vec![("s".to_owned(), Kind::Star), ("a".to_owned(), Kind::Star)],
                        nonneg_indices: BTreeSet::new(),
                    },
                );
                self.types.insert(
                    "STArray".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(star3),
                        params: vec![
                            ("s".to_owned(), Kind::Star),
                            ("i".to_owned(), Kind::Star),
                            ("e".to_owned(), Kind::Star),
                        ],
                        nonneg_indices: BTreeSet::new(),
                    },
                );
            }
            "Mut" => {
                self.register_adr0085_std_module("Array");
                self.types.insert(
                    "MutRef".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(star1),
                        params: vec![("a".to_owned(), Kind::Star)],
                        nonneg_indices: BTreeSet::new(),
                    },
                );
                self.types.insert(
                    "MutArray".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(star2),
                        params: vec![("i".to_owned(), Kind::Star), ("e".to_owned(), Kind::Star)],
                        nonneg_indices: BTreeSet::new(),
                    },
                );
            }
            "Proxy" => {
                let k_var0 = Kind::Var(0);
                self.types.insert(
                    "Proxy".to_owned(),
                    DataInfo {
                        kind: KindScheme {
                            vars: vec![0],
                            kind: Kind::Arrow(Box::new(k_var0.clone()), Box::new(Kind::Star)),
                        },
                        params: vec![("t".to_owned(), k_var0)],
                        nonneg_indices: BTreeSet::new(),
                    },
                );
                let mut proxy_q = BTreeSet::new();
                proxy_q.insert("t".to_owned());
                self.ctors.insert(
                    "Proxy".to_owned(),
                    CtorDef {
                        type_name: "Proxy".to_owned(),
                        type_module: None,
                        quantified_vars: proxy_q,
                        field_names: None,
                        field_types: Vec::new(),
                        ret_type: Ty::App(
                            Box::new(Ty::Con("Proxy".to_owned())),
                            Box::new(Ty::Var("t".to_owned())),
                        ),
                    },
                );
            }
            "Type.Equality" => {
                let k_var0 = Kind::Var(0);
                self.types.insert(
                    "EqType".to_owned(),
                    DataInfo {
                        kind: KindScheme {
                            vars: vec![0],
                            kind: Kind::Arrow(
                                Box::new(k_var0.clone()),
                                Box::new(Kind::Arrow(
                                    Box::new(k_var0.clone()),
                                    Box::new(Kind::Star),
                                )),
                            ),
                        },
                        params: vec![("a".to_owned(), k_var0.clone()), ("b".to_owned(), k_var0)],
                        nonneg_indices: BTreeSet::new(),
                    },
                );
                let mut eq_q = BTreeSet::new();
                eq_q.insert("a".to_owned());
                self.ctors.insert(
                    "Refl".to_owned(),
                    CtorDef {
                        type_name: "EqType".to_owned(),
                        type_module: None,
                        quantified_vars: eq_q,
                        field_names: None,
                        field_types: Vec::new(),
                        ret_type: Ty::App(
                            Box::new(Ty::App(
                                Box::new(Ty::Con("EqType".to_owned())),
                                Box::new(Ty::Var("a".to_owned())),
                            )),
                            Box::new(Ty::Var("a".to_owned())),
                        ),
                    },
                );
            }
            "Fin" => {
                let k_int = Kind::Value("Int".to_owned());
                self.types.insert(
                    "Fin".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(Kind::Arrow(
                            Box::new(k_int.clone()),
                            Box::new(Kind::Star),
                        )),
                        params: vec![("n".to_owned(), k_int)],
                        nonneg_indices: BTreeSet::from([0]),
                    },
                );
                let n_plus_1 = Ty::Arith(
                    TypeArithOp::Add,
                    Box::new(Ty::Var("n".to_owned())),
                    Box::new(Ty::IntLit(1)),
                );
                let mut fin_q = BTreeSet::new();
                fin_q.insert("n".to_owned());
                let fin_n = Ty::App(
                    Box::new(Ty::Con("Fin".to_owned())),
                    Box::new(Ty::Var("n".to_owned())),
                );
                let fin_n1 = Ty::App(Box::new(Ty::Con("Fin".to_owned())), Box::new(n_plus_1));
                self.ctors.insert(
                    "FZ".to_owned(),
                    CtorDef {
                        type_name: "Fin".to_owned(),
                        type_module: None,
                        quantified_vars: fin_q.clone(),
                        field_names: None,
                        field_types: Vec::new(),
                        ret_type: fin_n1.clone(),
                    },
                );
                self.ctors.insert(
                    "FS".to_owned(),
                    CtorDef {
                        type_name: "Fin".to_owned(),
                        type_module: None,
                        quantified_vars: fin_q,
                        field_names: None,
                        field_types: vec![fin_n],
                        ret_type: fin_n1,
                    },
                );
                let k_int2 = Kind::Value("Int".to_owned());
                self.types.insert(
                    "SNat".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(Kind::Arrow(
                            Box::new(k_int2.clone()),
                            Box::new(Kind::Star),
                        )),
                        params: vec![("n".to_owned(), k_int2)],
                        nonneg_indices: BTreeSet::from([0]),
                    },
                );
                let snat_n = Ty::App(
                    Box::new(Ty::Con("SNat".to_owned())),
                    Box::new(Ty::Var("n".to_owned())),
                );
                let snat_0 = Ty::App(
                    Box::new(Ty::Con("SNat".to_owned())),
                    Box::new(Ty::IntLit(0)),
                );
                let snat_n1 = Ty::App(
                    Box::new(Ty::Con("SNat".to_owned())),
                    Box::new(Ty::Arith(
                        TypeArithOp::Add,
                        Box::new(Ty::Var("n".to_owned())),
                        Box::new(Ty::IntLit(1)),
                    )),
                );
                self.ctors.insert(
                    "SZ".to_owned(),
                    CtorDef {
                        type_name: "SNat".to_owned(),
                        type_module: None,
                        quantified_vars: BTreeSet::new(),
                        field_names: None,
                        field_types: Vec::new(),
                        ret_type: snat_0,
                    },
                );
                let mut snat_q = BTreeSet::new();
                snat_q.insert("n".to_owned());
                self.ctors.insert(
                    "SS".to_owned(),
                    CtorDef {
                        type_name: "SNat".to_owned(),
                        type_module: None,
                        quantified_vars: snat_q,
                        field_names: None,
                        field_types: vec![snat_n],
                        ret_type: snat_n1,
                    },
                );
            }
            "Vec" => {
                self.register_adr0085_std_module("Fin");
                let k_int = Kind::Value("Int".to_owned());
                self.types.insert(
                    "Vec".to_owned(),
                    DataInfo {
                        kind: KindScheme::mono(Kind::Arrow(
                            Box::new(k_int.clone()),
                            Box::new(star1),
                        )),
                        params: vec![("n".to_owned(), k_int), ("a".to_owned(), Kind::Star)],
                        nonneg_indices: BTreeSet::from([0]),
                    },
                );
                let n_plus_1 = Ty::Arith(
                    TypeArithOp::Add,
                    Box::new(Ty::Var("n".to_owned())),
                    Box::new(Ty::IntLit(1)),
                );
                let mut nil_q = BTreeSet::new();
                nil_q.insert("a".to_owned());
                self.ctors.insert(
                    "Nil".to_owned(),
                    CtorDef {
                        type_name: "Vec".to_owned(),
                        type_module: None,
                        quantified_vars: nil_q,
                        field_names: None,
                        field_types: Vec::new(),
                        ret_type: Ty::App(
                            Box::new(Ty::App(
                                Box::new(Ty::Con("Vec".to_owned())),
                                Box::new(Ty::IntLit(0)),
                            )),
                            Box::new(Ty::Var("a".to_owned())),
                        ),
                    },
                );
                let mut cons_q = BTreeSet::new();
                cons_q.insert("n".to_owned());
                cons_q.insert("a".to_owned());
                let vec_n_a = Ty::App(
                    Box::new(Ty::App(
                        Box::new(Ty::Con("Vec".to_owned())),
                        Box::new(Ty::Var("n".to_owned())),
                    )),
                    Box::new(Ty::Var("a".to_owned())),
                );
                let vec_n1_a = Ty::App(
                    Box::new(Ty::App(
                        Box::new(Ty::Con("Vec".to_owned())),
                        Box::new(n_plus_1),
                    )),
                    Box::new(Ty::Var("a".to_owned())),
                );
                self.ctors.insert(
                    "Cons".to_owned(),
                    CtorDef {
                        type_name: "Vec".to_owned(),
                        type_module: None,
                        quantified_vars: cons_q,
                        field_names: None,
                        field_types: vec![Ty::Var("a".to_owned()), vec_n_a],
                        ret_type: vec_n1_a,
                    },
                );
            }
            _ => {}
        }
    }

    fn load_std_module_imports(&mut self, module_name: &str) {
        let norm = crate::stdlib::normalize_module_name(module_name);
        self.import_typeclassopedia_data(norm);
        self.register_adr0085_std_module(norm);
        if norm == "Ord" && !self.has_type("Down") {
            let mut q_a = BTreeSet::new();
            q_a.insert("a".to_owned());
            let star1 = Kind::Arrow(Box::new(Kind::Star), Box::new(Kind::Star));
            self.types.insert(
                "Down".to_owned(),
                DataInfo {
                    kind: KindScheme::mono(star1),
                    params: vec![("a".to_owned(), Kind::Star)],
                    nonneg_indices: BTreeSet::new(),
                },
            );
            let down_a = Ty::App(
                Box::new(Ty::Con("Down".to_owned())),
                Box::new(Ty::Var("a".to_owned())),
            );
            self.ctors.insert(
                "Down".to_owned(),
                CtorDef {
                    type_name: "Down".to_owned(),
                    type_module: None,
                    quantified_vars: q_a,
                    field_names: None,
                    field_types: vec![Ty::Var("a".to_owned())],
                    ret_type: down_a.clone(),
                },
            );
            self.newtypes.insert(
                "Down".to_owned(),
                (vec!["a".to_owned()], Ty::Var("a".to_owned())),
            );
            for cls in ["Eq", "Ord", "Show"] {
                self.instances
                    .entry(cls.to_owned())
                    .or_default()
                    .push(InstanceInfo {
                        constraints: vec![ClassConstraint {
                            class_name: cls.to_owned(),
                            args: vec![Ty::Var("a".to_owned())],
                        }],
                        class_name: cls.to_owned(),
                        args: vec![down_a.clone()],
                        span: ByteRange::new(0, 0),
                        is_written: false,
                        methods: None,
                    });
            }
            self.instances
                .entry("Functor".to_owned())
                .or_default()
                .push(InstanceInfo {
                    constraints: Vec::new(),
                    class_name: "Functor".to_owned(),
                    args: vec![Ty::Con("Down".to_owned())],
                    span: ByteRange::new(0, 0),
                    is_written: false,
                    methods: None,
                });
        } else if norm == "Void" && !self.has_type("Void") {
            self.types.insert(
                "Void".to_owned(),
                DataInfo {
                    kind: KindScheme::mono(Kind::Star),
                    params: Vec::new(),
                    nonneg_indices: BTreeSet::new(),
                },
            );
            self.empty_adts.insert("Void".to_owned());
        } else if norm == "Effect" {
            self.effects
                .entry("Reader".to_owned())
                .or_insert_with(|| EffectInfo {
                    name: "Reader".to_owned(),
                    params: vec![("r".to_owned(), Kind::Star)],
                    is_host: false,
                    ops: BTreeMap::from([(
                        "ask".to_owned(),
                        EffectOpInfo {
                            effect_name: "Reader".to_owned(),
                            effect_params: vec!["r".to_owned()],
                            arg_tys: vec![Ty::Unit],
                            ret_ty: Ty::Var("r".to_owned()),
                            extra_vars: BTreeSet::new(),
                        },
                    )]),
                });
            self.effects
                .entry("State".to_owned())
                .or_insert_with(|| EffectInfo {
                    name: "State".to_owned(),
                    params: vec![("s".to_owned(), Kind::Star)],
                    is_host: false,
                    ops: BTreeMap::from([
                        (
                            "get".to_owned(),
                            EffectOpInfo {
                                effect_name: "State".to_owned(),
                                effect_params: vec!["s".to_owned()],
                                arg_tys: vec![Ty::Unit],
                                ret_ty: Ty::Var("s".to_owned()),
                                extra_vars: BTreeSet::new(),
                            },
                        ),
                        (
                            "put".to_owned(),
                            EffectOpInfo {
                                effect_name: "State".to_owned(),
                                effect_params: vec!["s".to_owned()],
                                arg_tys: vec![Ty::Var("s".to_owned())],
                                ret_ty: Ty::Unit,
                                extra_vars: BTreeSet::new(),
                            },
                        ),
                    ]),
                });
            self.effects
                .entry("Writer".to_owned())
                .or_insert_with(|| EffectInfo {
                    name: "Writer".to_owned(),
                    params: vec![("w".to_owned(), Kind::Star)],
                    is_host: false,
                    ops: BTreeMap::from([(
                        "tell".to_owned(),
                        EffectOpInfo {
                            effect_name: "Writer".to_owned(),
                            effect_params: vec!["w".to_owned()],
                            arg_tys: vec![Ty::Var("w".to_owned())],
                            ret_ty: Ty::Unit,
                            extra_vars: BTreeSet::new(),
                        },
                    )]),
                });
            self.effects
                .entry("Except".to_owned())
                .or_insert_with(|| EffectInfo {
                    name: "Except".to_owned(),
                    params: vec![("err".to_owned(), Kind::Star)],
                    is_host: false,
                    ops: BTreeMap::from([(
                        "throwError".to_owned(),
                        EffectOpInfo {
                            effect_name: "Except".to_owned(),
                            effect_params: vec!["err".to_owned()],
                            arg_tys: vec![Ty::Var("err".to_owned())],
                            ret_ty: Ty::Var("a".to_owned()),
                            extra_vars: BTreeSet::from(["a".to_owned()]),
                        },
                    )]),
                });
        } else if norm == "Tree" {
            self.type_synonyms.insert(
                "Forest".to_owned(),
                SynonymInfo {
                    params: vec![("a".to_owned(), Kind::Star)],
                    body: Ty::List(Box::new(Ty::App(
                        Box::new(Ty::Con("Tree".to_owned())),
                        Box::new(Ty::Var("a".to_owned())),
                    ))),
                    kind: Kind::Arrow(Box::new(Kind::Star), Box::new(Kind::Star)),
                },
            );
        } else if norm == "Graph" {
            self.type_synonyms.insert(
                "Vertex".to_owned(),
                SynonymInfo {
                    params: Vec::new(),
                    body: Ty::Int,
                    kind: Kind::Star,
                },
            );
            self.type_synonyms.insert(
                "Edge".to_owned(),
                SynonymInfo {
                    params: Vec::new(),
                    body: Ty::Tuple(vec![Ty::Int, Ty::Int]),
                    kind: Kind::Star,
                },
            );
            self.type_synonyms.insert(
                "Bounds".to_owned(),
                SynonymInfo {
                    params: Vec::new(),
                    body: Ty::Tuple(vec![Ty::Int, Ty::Int]),
                    kind: Kind::Star,
                },
            );
        }
        for sig in crate::stdlib::module_exports(module_name) {
            if !self.contains_builtin_sig(sig.name) {
                let scheme = stdlib_scheme_aliases(sig.signature, &self.type_synonyms);
                self.builtin_sigs.insert(sig.name.to_owned(), scheme);
                self.standard_names
                    .insert(sig.name.to_owned(), sig.canonical);
            }
        }
    }

    fn load_host_module(&mut self, spec: &HostModuleSpec, items: &ImportItems) {
        if matches!(items, ImportItems::Empty) {
            return;
        }
        for opaque in &spec.opaque_types {
            let mut kind = Kind::Star;
            for _ in &opaque.type_params {
                kind = Kind::Arrow(Box::new(Kind::Star), Box::new(kind));
            }
            let params = opaque
                .type_params
                .iter()
                .map(|p| (p.clone(), Kind::Star))
                .collect();
            if !self.has_type(&opaque.name) {
                self.types.insert(
                    opaque.name.clone(),
                    DataInfo {
                        kind: KindScheme::mono(kind),
                        params,
                        nonneg_indices: BTreeSet::new(),
                    },
                );
            }
        }

        for eff in &spec.effects {
            let mut ops_map = BTreeMap::new();
            for op_spec in &eff.ops {
                let arg_tys: Vec<Ty> = op_spec
                    .args
                    .iter()
                    .map(|a| stdlib_scheme_aliases(a, &self.type_synonyms).ty)
                    .collect();
                let ret_ty = stdlib_scheme_aliases(&op_spec.ret, &self.type_synonyms).ty;
                let mut extra_vars = BTreeSet::new();
                for at in &arg_tys {
                    collect_free_vars(at, &mut extra_vars);
                }
                collect_free_vars(&ret_ty, &mut extra_vars);
                ops_map.insert(
                    op_spec.op.clone(),
                    EffectOpInfo {
                        effect_name: eff.name.clone(),
                        effect_params: Vec::new(),
                        arg_tys,
                        ret_ty,
                        extra_vars,
                    },
                );
            }
            if !self.effects.contains_key(&eff.name)
                && let Some(base_eff) = self.base.effects.get(&eff.name)
            {
                self.effects.insert(eff.name.clone(), base_eff.clone());
            }
            let entry = self
                .effects
                .entry(eff.name.clone())
                .or_insert_with(|| EffectInfo {
                    name: eff.name.clone(),
                    params: Vec::new(),
                    is_host: true,
                    ops: BTreeMap::new(),
                });
            entry.is_host = true;
            entry.ops.extend(ops_map);
        }

        let mut mod_sigs = BTreeMap::new();
        for func in &spec.functions {
            let mut scheme = stdlib_scheme_aliases(&func.signature, &self.type_synonyms);
            if let Some(req_eff) = &func.required_effect {
                scheme.ty = attach_required_effect(scheme.ty, func.arity, req_eff);
            }
            mod_sigs.insert(func.name.clone(), scheme.clone());
            let expose_unqualified = match items {
                ImportItems::Module | ImportItems::Empty => false,
                ImportItems::All => true,
                ImportItems::Named(list) => list.iter().any(|(n, _)| n == &func.name),
            };
            if expose_unqualified && !self.contains_builtin_sig(&func.name) {
                self.builtin_sigs.insert(func.name.clone(), scheme);
            }
        }
        self.qualified_sigs
            .entry(spec.module_name.clone())
            .or_default()
            .extend(mod_sigs.clone());
        if let Some(last_seg) = spec.module_name.rsplit("::").next() {
            self.qualified_sigs
                .entry(last_seg.to_owned())
                .or_default()
                .extend(mod_sigs);
        }
    }

    fn qualified_ineligible_reason(
        &self,
        primary_key: &str,
        fallback_key: Option<&str>,
        sym: &str,
    ) -> Option<&HaskellIneligible> {
        self.qualified_ineligible
            .get(primary_key)
            .and_then(|m| m.get(sym))
            .or_else(|| {
                fallback_key
                    .and_then(|fb| self.qualified_ineligible.get(fb))
                    .and_then(|m| m.get(sym))
            })
    }

    /// The Haskell function that `sym` refers to in the module that `qualified_sigs` finds
    /// under `primary_key` or `fallback_key` (Emet ADR 0153).
    fn qualified_haskell_ref(
        &self,
        primary_key: &str,
        fallback_key: &str,
        sym: &str,
    ) -> Option<Arc<str>> {
        let key = if self.qualified_sigs.contains_key(primary_key) {
            primary_key
        } else {
            fallback_key
        };
        self.qualified_haskell_refs.get(key)?.get(sym).cloned()
    }

    /// The path of the Haskell function that the qualified name `expr` refers to.
    fn names_haskell_function(&self, expr: &Expr) -> Option<Arc<str>> {
        fn segments(expr: &Expr) -> Option<Vec<&str>> {
            match expr {
                Expr::Var(name) => Some(vec![name]),
                Expr::Qualified(segs) => Some(segs.iter().map(String::as_str).collect()),
                Expr::FieldAccess { target, field } => {
                    let mut segs = segments(&target.node)?;
                    segs.push(field);
                    Some(segs)
                }
                _ => None,
            }
        }
        let segs = segments(expr)?;
        let (name, module) = segs.split_last()?;
        self.qualified_haskell_ref(&module.join("::"), module.last()?, name)
            .or_else(|| self.qualified_haskell_ref(&module.join("::"), module.first()?, name))
    }

    fn load_haskell_dep_modules(
        &mut self,
        deps: &[&CompiledHaskellDep],
        items: &ImportItems,
        register_qualified: bool,
        bag: &mut DiagnosticBag,
    ) {
        for dep in deps {
            self.load_haskell_dep(dep, items, register_qualified);
        }
        if let ImportItems::Named(list) = items {
            for (sym, item_span) in list {
                if let Some((mod_name, reason)) =
                    CompiledHaskellBundle::find_ineligible_named_export(deps, sym)
                {
                    bag.push(reason.annotate(Diagnostic::error(
                        DiagnosticCode::from_static("E03006"),
                        item_span.clone(),
                        format!(
                            "Haskell symbol `{sym}` from `{mod_name}` cannot cross the Emet boundary: {reason}"
                        ),
                    )));
                }
            }
        }
    }

    fn load_haskell_dep(
        &mut self,
        dep: &CompiledHaskellDep,
        items: &ImportItems,
        register_qualified: bool,
    ) {
        if matches!(items, ImportItems::Empty) {
            return;
        }
        let is_named_selected = |name: &str| -> bool {
            match items {
                ImportItems::All => true,
                ImportItems::Named(list) => list.iter().any(|(n, _)| n == name),
                ImportItems::Module | ImportItems::Empty => false,
            }
        };

        for (name, path) in names::exported_paths(dep) {
            // The module that defines the type names it best.
            let is_definition = name
                .rsplit_once('.')
                .is_some_and(|(m, _)| m == dep.module_name);
            if is_definition || !self.haskell_type_paths.contains_key(&name) {
                self.haskell_type_paths.insert(name, path);
            }
        }
        let mut pub_kinds = BTreeMap::new();
        let mut pub_canonical = BTreeMap::new();
        for data in &dep.data_types {
            pub_kinds.insert(data.name.clone(), data.kind_scheme.kind().clone());
            pub_canonical.insert(data.name.clone(), data.qualified_name.clone());
            let data_selected = matches!(items, ImportItems::All | ImportItems::Module)
                || is_named_selected(&data.name)
                || data.constructors.iter().any(|c| is_named_selected(&c.name));
            if data_selected {
                if !self.has_type(&data.qualified_name) {
                    self.types.insert(
                        data.qualified_name.clone(),
                        DataInfo {
                            kind: data.kind_scheme.clone(),
                            params: data.params.clone(),
                            nonneg_indices: BTreeSet::new(),
                        },
                    );
                }
                self.unqualified_type_canonical
                    .entry(data.name.clone())
                    .or_insert_with(|| data.qualified_name.clone());
            }
            for ctor in &data.constructors {
                let ctor_selected = matches!(items, ImportItems::All)
                    || is_named_selected(&data.name)
                    || is_named_selected(&ctor.name);
                if ctor_selected && !self.ctors.contains_key(&ctor.name) {
                    self.haskell_ctors
                        .insert(ctor.name.clone(), ctor.strict_fields.clone());
                    self.ctors.insert(
                        ctor.name.clone(),
                        CtorDef {
                            type_name: data.qualified_name.clone(),
                            type_module: Some(dep.dep_name.clone()),
                            quantified_vars: ctor.quantified_vars.clone(),
                            field_names: (!ctor.fields.is_empty()).then(|| ctor.fields.clone()),
                            field_types: ctor.emet_field_tys.clone(),
                            ret_type: ctor.emet_ret_ty.clone(),
                        },
                    );
                }
            }
        }

        let mut mod_sigs = BTreeMap::new();
        let mut mod_refs = BTreeMap::new();
        for exp in &dep.exports {
            mod_sigs.insert(exp.name.clone(), exp.emet_scheme.clone());
            let path: Arc<str> = format!("{}::{}", dep.dep_name, exp.name)
                .replace('.', "::")
                .into();
            mod_refs.insert(exp.name.clone(), Arc::clone(&path));
            if is_named_selected(&exp.name) {
                self.top_sigs
                    .insert(exp.name.clone(), exp.emet_scheme.clone());
                self.haskell_refs.insert(exp.name.clone(), path);
                self.method_classes.remove(&exp.name);
            }
        }

        if register_qualified {
            let (mut aliases, opt_last) = dep.qualified_aliases_for();
            if let Some(last_seg) = opt_last
                && !self.qualified_sigs.contains_key(&last_seg)
            {
                aliases.push(last_seg);
            }
            for alias in aliases {
                self.qualified_sigs
                    .entry(alias.clone())
                    .or_default()
                    .extend(mod_sigs.clone());
                let refs = self
                    .qualified_haskell_refs
                    .entry(alias.clone())
                    .or_default();
                refs.extend(mod_refs.clone());
                self.qualified_type_kinds
                    .entry(alias.clone())
                    .or_default()
                    .extend(pub_kinds.clone());
                if !dep.ineligible_exports.is_empty() {
                    self.qualified_ineligible
                        .entry(alias.clone())
                        .or_default()
                        .extend(dep.ineligible_exports.clone());
                }
                for (short, canon) in &pub_canonical {
                    self.qualified_type_canonical
                        .insert((alias.clone(), short.clone()), canon.clone());
                }
            }
        }
    }
}

impl BaseTypeEnv {
    fn register_builtin_host_effects(&mut self) {
        self.effects.insert(
            "ST".to_owned(),
            EffectInfo {
                name: "ST".to_owned(),
                params: vec![("s".to_owned(), Kind::Star)],
                is_host: false,
                ops: BTreeMap::new(),
            },
        );
        self.effects.insert(
            "Mut".to_owned(),
            EffectInfo {
                name: "Mut".to_owned(),
                params: Vec::new(),
                is_host: false,
                ops: BTreeMap::new(),
            },
        );
        let host_ty = |s: &str| match s {
            "String" => Ty::String,
            "Unit" => Ty::Unit,
            "Nat" => Ty::Nat,
            "Int" => Ty::Int,
            "Bool" => Ty::Bool,
            "ListString" => Ty::List(Box::new(Ty::String)),
            "MaybeString" => Ty::Maybe(Box::new(Ty::String)),
            "a" => Ty::Var("a".to_owned()),
            other => Ty::Con(other.to_owned()),
        };
        for (is_host, ops) in [(true, BUILTIN_HOST_OPS), (false, BUILTIN_TEST_OPS)] {
            for spec in ops {
                let entry = self
                    .effects
                    .entry(spec.effect.to_owned())
                    .or_insert_with(|| EffectInfo {
                        name: spec.effect.to_owned(),
                        params: Vec::new(),
                        is_host,
                        ops: BTreeMap::new(),
                    });
                let arg_tys: Vec<Ty> = spec.args.iter().map(|a| host_ty(a)).collect();
                let ret_ty = host_ty(spec.ret);
                let mut extra_vars = BTreeSet::new();
                for at in &arg_tys {
                    collect_free_vars(at, &mut extra_vars);
                }
                collect_free_vars(&ret_ty, &mut extra_vars);
                entry.ops.insert(
                    spec.op.to_owned(),
                    EffectOpInfo {
                        effect_name: spec.effect.to_owned(),
                        effect_params: Vec::new(),
                        arg_tys,
                        ret_ty,
                        extra_vars,
                    },
                );
            }
        }
    }

    fn register_builtin_classes(&mut self) {
        let var_a = Ty::Var("a".to_owned());
        let var_b = Ty::Var("b".to_owned());
        let var_c = Ty::Var("c".to_owned());
        let var_k = Ty::Var("k".to_owned());
        let var_v = Ty::Var("v".to_owned());
        let var_f = Ty::Var("f".to_owned());
        let var_m = Ty::Var("m".to_owned());
        let var_t = Ty::Var("t".to_owned());
        let eff_e = EffRow {
            effects: Vec::new(),
            tail: RowTail::Var("e".to_owned()),
        };
        let fun_pure = |p: Ty, r: Ty| Ty::Fun {
            multiplicity: Multiplicity::Many,
            param_name: None,
            param: Box::new(p),
            effect: EffRow::pure(),
            ret: Box::new(r),
        };
        let fun_eff = |p: Ty, eff: EffRow, r: Ty| Ty::Fun {
            multiplicity: Multiplicity::Many,
            param_name: None,
            param: Box::new(p),
            effect: eff,
            ret: Box::new(r),
        };
        let app1 = |f: Ty, a: Ty| Ty::App(Box::new(f), Box::new(a));
        let app_con1 = |c: &str, a: Ty| app1(Ty::Con(c.to_owned()), a);
        let app_con2 = |c: &str, a: Ty, b: Ty| app1(app_con1(c, a), b);
        let cc = |cls: &str, args: Vec<Ty>| ClassConstraint {
            class_name: cls.to_owned(),
            args,
        };
        let star_to_star = Kind::Arrow(Box::new(Kind::Star), Box::new(Kind::Star));

        type MethodSpec = (&'static str, Vec<ClassConstraint>, Ty);
        let register_cls = |env: &mut BaseTypeEnv,
                            cls_name: &str,
                            supers: Vec<ClassConstraint>,
                            params: Vec<(&str, Kind)>,
                            methods: Vec<MethodSpec>,
                            defaults: &[&str]| {
            let class_constraint = cc(
                cls_name,
                params
                    .iter()
                    .map(|(n, _)| Ty::Var((*n).to_owned()))
                    .collect(),
            );
            let mut method_map = BTreeMap::new();
            let mut method_constraints = BTreeMap::new();
            for (mname, extra_cs, mty) in methods {
                method_map.insert(mname.to_owned(), mty.clone());
                method_constraints.insert(mname.to_owned(), extra_cs.clone());
                let mut constraints = vec![class_constraint.clone()];
                constraints.extend(extra_cs);
                env.builtin_sigs.insert(
                    mname.to_owned(),
                    Scheme {
                        var_kinds: BTreeMap::new(),
                        kind_vars: Vec::new(),
                        constraints,
                        ty: mty,
                        literals: None,
                    },
                );
            }
            env.classes.insert(
                cls_name.to_owned(),
                ClassInfo {
                    supers,
                    params: params.into_iter().map(|(n, k)| (n.to_owned(), k)).collect(),
                    kind_vars: Vec::new(),
                    methods: method_map,
                    defaults: defaults.iter().map(|s| (*s).to_owned()).collect(),
                    method_constraints,
                    declared: None,
                },
            );
        };

        // 1. Eq a
        let eq_ty = fun_pure(var_a.clone(), fun_pure(var_a.clone(), Ty::Bool));
        register_cls(
            self,
            "Eq",
            Vec::new(),
            vec![("a", Kind::Star)],
            vec![
                ("eq", Vec::new(), eq_ty.clone()),
                ("neq", Vec::new(), eq_ty),
            ],
            &["neq"],
        );

        // 2. Eq a => Ord a
        let cmp_ty = fun_pure(var_a.clone(), fun_pure(var_a.clone(), Ty::Int));
        let ord_ty = fun_pure(
            var_a.clone(),
            fun_pure(var_a.clone(), Ty::Con("Ordering".to_owned())),
        );
        let minmax_ty = fun_pure(var_a.clone(), fun_pure(var_a.clone(), var_a.clone()));
        register_cls(
            self,
            "Ord",
            vec![cc("Eq", vec![var_a.clone()])],
            vec![("a", Kind::Star)],
            vec![
                ("compare", Vec::new(), cmp_ty),
                ("ordering", Vec::new(), ord_ty),
                ("min", Vec::new(), minmax_ty.clone()),
                ("max", Vec::new(), minmax_ty),
            ],
            &["ordering", "min", "max"],
        );

        // 2b. Ord a => Ix a
        let tuple_aa = Ty::Tuple(vec![var_a.clone(), var_a.clone()]);
        register_cls(
            self,
            "Ix",
            vec![cc("Ord", vec![var_a.clone()])],
            vec![("a", Kind::Star)],
            vec![
                (
                    "range",
                    Vec::new(),
                    fun_pure(tuple_aa.clone(), Ty::List(Box::new(var_a.clone()))),
                ),
                (
                    "index",
                    Vec::new(),
                    fun_pure(tuple_aa.clone(), fun_pure(var_a.clone(), Ty::Int)),
                ),
                (
                    "inRange",
                    Vec::new(),
                    fun_pure(tuple_aa.clone(), fun_pure(var_a.clone(), Ty::Bool)),
                ),
                ("rangeSize", Vec::new(), fun_pure(tuple_aa, Ty::Int)),
            ],
            &[],
        );

        // 3. Show a
        register_cls(
            self,
            "Show",
            Vec::new(),
            vec![("a", Kind::Star)],
            vec![("show", Vec::new(), fun_pure(var_a.clone(), Ty::String))],
            &[],
        );

        // 4. Read a
        register_cls(
            self,
            "Read",
            Vec::new(),
            vec![("a", Kind::Star)],
            vec![(
                "read",
                Vec::new(),
                fun_pure(Ty::String, Ty::Maybe(Box::new(var_a.clone()))),
            )],
            &[],
        );

        // 5. Enum a
        let endo_a = fun_pure(var_a.clone(), var_a.clone());
        register_cls(
            self,
            "Enum",
            Vec::new(),
            vec![("a", Kind::Star)],
            vec![
                ("succ", Vec::new(), endo_a.clone()),
                ("pred", Vec::new(), endo_a.clone()),
                ("toEnum", Vec::new(), fun_pure(Ty::Int, var_a.clone())),
                ("fromEnum", Vec::new(), fun_pure(var_a.clone(), Ty::Int)),
            ],
            &["succ", "pred"],
        );

        // 6. Bounded a
        register_cls(
            self,
            "Bounded",
            Vec::new(),
            vec![("a", Kind::Star)],
            vec![
                ("minBound", Vec::new(), var_a.clone()),
                ("maxBound", Vec::new(), var_a.clone()),
            ],
            &[],
        );

        // 7. Num a
        register_cls(
            self,
            "Num",
            Vec::new(),
            vec![("a", Kind::Star)],
            vec![
                ("abs", Vec::new(), endo_a.clone()),
                ("negate", Vec::new(), endo_a.clone()),
                ("signum", Vec::new(), endo_a.clone()),
            ],
            &[],
        );

        // 8. (Num a, Ord a) => Real a
        register_cls(
            self,
            "Real",
            vec![
                cc("Num", vec![var_a.clone()]),
                cc("Ord", vec![var_a.clone()]),
            ],
            vec![("a", Kind::Star)],
            vec![("toRational", Vec::new(), fun_pure(var_a.clone(), Ty::Rat))],
            &[],
        );

        // 9. (Real a, Enum a) => Integral a
        let bin_a = fun_pure(var_a.clone(), fun_pure(var_a.clone(), var_a.clone()));
        register_cls(
            self,
            "Integral",
            vec![
                cc("Real", vec![var_a.clone()]),
                cc("Enum", vec![var_a.clone()]),
            ],
            vec![("a", Kind::Star)],
            vec![
                ("quot", Vec::new(), bin_a.clone()),
                ("rem", Vec::new(), bin_a.clone()),
                ("div", Vec::new(), bin_a.clone()),
                ("mod", Vec::new(), bin_a.clone()),
                ("toInteger", Vec::new(), fun_pure(var_a.clone(), Ty::Int)),
            ],
            &["div", "mod"],
        );

        // 10. Num a => Fractional a
        register_cls(
            self,
            "Fractional",
            vec![cc("Num", vec![var_a.clone()])],
            vec![("a", Kind::Star)],
            vec![
                ("recip", Vec::new(), endo_a),
                ("fromRational", Vec::new(), fun_pure(Ty::Rat, var_a.clone())),
            ],
            &["recip"],
        );

        // 11. (Real a, Fractional a) => RealFrac a
        let frac_to_int = fun_pure(var_a.clone(), Ty::Int);
        register_cls(
            self,
            "RealFrac",
            vec![
                cc("Real", vec![var_a.clone()]),
                cc("Fractional", vec![var_a.clone()]),
            ],
            vec![("a", Kind::Star)],
            vec![
                (
                    "properFraction",
                    Vec::new(),
                    fun_pure(var_a.clone(), Ty::Tuple(vec![Ty::Int, var_a.clone()])),
                ),
                ("truncate", Vec::new(), frac_to_int.clone()),
                ("round", Vec::new(), frac_to_int.clone()),
                ("ceiling", Vec::new(), frac_to_int.clone()),
                ("floor", Vec::new(), frac_to_int),
            ],
            &["truncate", "round", "ceiling", "floor"],
        );

        // 12. Semigroup a
        register_cls(
            self,
            "Semigroup",
            Vec::new(),
            vec![("a", Kind::Star)],
            vec![("append", Vec::new(), bin_a)],
            &[],
        );

        // 13. Semigroup a => Monoid a
        register_cls(
            self,
            "Monoid",
            vec![cc("Semigroup", vec![var_a.clone()])],
            vec![("a", Kind::Star)],
            vec![
                ("mempty", Vec::new(), var_a.clone()),
                (
                    "mconcat",
                    Vec::new(),
                    fun_pure(Ty::List(Box::new(var_a.clone())), var_a.clone()),
                ),
            ],
            &["mconcat"],
        );

        // 14. Functor (f :: * -> *)
        let fa = app1(var_f.clone(), var_a.clone());
        let fb = app1(var_f.clone(), var_b.clone());
        let fc = app1(var_f.clone(), var_c.clone());
        register_cls(
            self,
            "Functor",
            Vec::new(),
            vec![("f", star_to_star.clone())],
            vec![
                (
                    "fmap",
                    Vec::new(),
                    fun_pure(
                        fun_eff(var_a.clone(), eff_e.clone(), var_b.clone()),
                        fun_eff(fa.clone(), eff_e.clone(), fb.clone()),
                    ),
                ),
                (
                    "mapConst",
                    Vec::new(),
                    fun_pure(var_a.clone(), fun_pure(fb.clone(), fa.clone())),
                ),
            ],
            &["mapConst"],
        );

        // 15. Functor f => Applicative (f :: * -> *)
        register_cls(
            self,
            "Applicative",
            vec![cc("Functor", vec![var_f.clone()])],
            vec![("f", star_to_star.clone())],
            vec![
                ("pure", Vec::new(), fun_pure(var_a.clone(), fa.clone())),
                (
                    "ap",
                    Vec::new(),
                    fun_pure(
                        app1(
                            var_f.clone(),
                            fun_eff(var_a.clone(), eff_e.clone(), var_b.clone()),
                        ),
                        fun_eff(fa.clone(), eff_e.clone(), fb.clone()),
                    ),
                ),
                (
                    "liftA2",
                    Vec::new(),
                    fun_pure(
                        fun_pure(
                            var_a.clone(),
                            fun_eff(var_b.clone(), eff_e.clone(), var_c.clone()),
                        ),
                        fun_pure(fa, fun_eff(fb, eff_e.clone(), fc)),
                    ),
                ),
            ],
            &["ap", "liftA2"],
        );

        // 16. Applicative m => Monad (m :: * -> *)
        let ma = app1(var_m.clone(), var_a.clone());
        let mb = app1(var_m.clone(), var_b.clone());
        register_cls(
            self,
            "Monad",
            vec![cc("Applicative", vec![var_m.clone()])],
            vec![("m", star_to_star.clone())],
            vec![
                (
                    "bind",
                    Vec::new(),
                    fun_pure(
                        ma.clone(),
                        fun_eff(
                            fun_eff(var_a.clone(), eff_e.clone(), mb.clone()),
                            eff_e.clone(),
                            mb.clone(),
                        ),
                    ),
                ),
                (
                    "seq",
                    Vec::new(),
                    fun_pure(ma.clone(), fun_pure(mb.clone(), mb)),
                ),
            ],
            &["seq"],
        );

        // 17. Monad m => MonadFail (m :: * -> *)
        register_cls(
            self,
            "MonadFail",
            vec![cc("Monad", vec![var_m.clone()])],
            vec![("m", star_to_star.clone())],
            vec![("fail", Vec::new(), fun_pure(Ty::String, ma))],
            &[],
        );

        // 18. Foldable (t :: * -> *)
        let ta = app1(var_t.clone(), var_a.clone());
        let tb = app1(var_t.clone(), var_b.clone());
        register_cls(
            self,
            "Foldable",
            Vec::new(),
            vec![("t", star_to_star.clone())],
            vec![
                (
                    "foldMap",
                    vec![cc("Monoid", vec![var_m.clone()])],
                    fun_pure(
                        fun_eff(var_a.clone(), eff_e.clone(), var_m.clone()),
                        fun_eff(ta.clone(), eff_e.clone(), var_m),
                    ),
                ),
                (
                    "foldr",
                    Vec::new(),
                    fun_pure(
                        fun_pure(
                            var_a.clone(),
                            fun_eff(var_b.clone(), eff_e.clone(), var_b.clone()),
                        ),
                        fun_pure(
                            var_b.clone(),
                            fun_eff(ta.clone(), eff_e.clone(), var_b.clone()),
                        ),
                    ),
                ),
                (
                    "foldl'",
                    Vec::new(),
                    fun_pure(
                        fun_pure(
                            var_b.clone(),
                            fun_eff(var_a.clone(), eff_e.clone(), var_b.clone()),
                        ),
                        fun_pure(
                            var_b.clone(),
                            fun_eff(ta.clone(), eff_e.clone(), var_b.clone()),
                        ),
                    ),
                ),
            ],
            &["foldMap", "foldl'"],
        );

        // 19. (Functor t, Foldable t) => Traversable (t :: * -> *)
        register_cls(
            self,
            "Traversable",
            vec![
                cc("Functor", vec![var_t.clone()]),
                cc("Foldable", vec![var_t.clone()]),
            ],
            vec![("t", star_to_star)],
            vec![
                (
                    "traverse",
                    vec![cc("Applicative", vec![var_f.clone()])],
                    fun_pure(
                        fun_eff(
                            var_a.clone(),
                            eff_e.clone(),
                            app1(var_f.clone(), var_b.clone()),
                        ),
                        fun_eff(ta, eff_e, app1(var_f.clone(), tb)),
                    ),
                ),
                (
                    "sequenceA",
                    vec![cc("Applicative", vec![var_f.clone()])],
                    fun_pure(
                        app1(var_t.clone(), app1(var_f.clone(), var_a.clone())),
                        app1(var_f, app1(var_t, var_a.clone())),
                    ),
                ),
            ],
            &["sequenceA"],
        );

        self.builtin_sigs.insert(
            "not".to_owned(),
            Scheme {
                var_kinds: BTreeMap::new(),
                kind_vars: Vec::new(),
                constraints: Vec::new(),
                ty: fun_pure(Ty::Bool, Ty::Bool),
                literals: None,
            },
        );

        let fixed_signed = [
            Ty::Con("Int8".to_owned()),
            Ty::Con("Int16".to_owned()),
            Ty::Con("Int32".to_owned()),
            Ty::Con("Int64".to_owned()),
        ];
        let fixed_unsigned = [
            Ty::Con("Word".to_owned()),
            Ty::Con("Word8".to_owned()),
            Ty::Con("Word16".to_owned()),
            Ty::Con("Word32".to_owned()),
            Ty::Con("Word64".to_owned()),
        ];
        let add_inst = |env: &mut BaseTypeEnv, cls: &str, cs: Vec<ClassConstraint>, arg: Ty| {
            env.instances
                .entry(cls.to_owned())
                .or_default()
                .push(InstanceInfo {
                    constraints: cs,
                    class_name: cls.to_owned(),
                    args: vec![arg],
                    span: ByteRange::new(0, 0),
                    is_written: false,
                    methods: None,
                });
        };

        // Eq / Ord / Show
        for cls in ["Eq", "Ord", "Show"] {
            for prim in [
                Ty::Nat,
                Ty::Int,
                Ty::Rat,
                Ty::Bool,
                Ty::Unit,
                Ty::Char,
                Ty::String,
                Ty::Symbol,
                Ty::Con("Ordering".to_owned()),
                Ty::Con("Bytes".to_owned()),
                Ty::Con("ByteString".to_owned()),
                Ty::Con("Text".to_owned()),
                Ty::Con("Ratio".to_owned()),
            ] {
                add_inst(self, cls, Vec::new(), prim);
            }
            for w in fixed_signed.iter().chain(fixed_unsigned.iter()) {
                add_inst(self, cls, Vec::new(), w.clone());
            }
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()])],
                Ty::List(Box::new(var_a.clone())),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()])],
                Ty::Maybe(Box::new(var_a.clone())),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()])],
                app_con1("NonEmpty", var_a.clone()),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()])],
                app_con1("Set", var_a.clone()),
            );
            add_inst(self, cls, Vec::new(), Ty::Con("IntSet".to_owned()));
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()])],
                app_con1("IntMap", var_a.clone()),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()])],
                app_con1("Seq", var_a.clone()),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()])],
                app_con1("Tree", var_a.clone()),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()]), cc(cls, vec![var_b.clone()])],
                app_con2("Array", var_a.clone(), var_b.clone()),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()])],
                app_con1("DenseArray", var_a.clone()),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()]), cc(cls, vec![var_b.clone()])],
                app_con2("Either", var_a.clone(), var_b.clone()),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_k.clone()]), cc(cls, vec![var_v.clone()])],
                app_con2("Map", var_k.clone(), var_v.clone()),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()]), cc(cls, vec![var_b.clone()])],
                Ty::Tuple(vec![var_a.clone(), var_b.clone()]),
            );
            add_inst(
                self,
                cls,
                vec![
                    cc(cls, vec![var_a.clone()]),
                    cc(cls, vec![var_b.clone()]),
                    cc(cls, vec![var_c.clone()]),
                ],
                Ty::Tuple(vec![var_a.clone(), var_b.clone(), var_c.clone()]),
            );
            add_inst(
                self,
                cls,
                vec![
                    cc(cls, vec![var_a.clone()]),
                    cc(cls, vec![var_b.clone()]),
                    cc(cls, vec![var_c.clone()]),
                    cc(cls, vec![Ty::Var("d".to_owned())]),
                ],
                Ty::Tuple(vec![
                    var_a.clone(),
                    var_b.clone(),
                    var_c.clone(),
                    Ty::Var("d".to_owned()),
                ]),
            );
        }

        for cls in ["Eq", "Ord"] {
            let fin = app_con1("Fin", Ty::Var("n".to_owned()));
            add_inst(self, cls, Vec::new(), fin);
        }

        // Read
        for prim in [
            Ty::Nat,
            Ty::Int,
            Ty::Rat,
            Ty::Bool,
            Ty::Unit,
            Ty::Char,
            Ty::String,
            Ty::Con("Ordering".to_owned()),
            Ty::Con("ByteString".to_owned()),
            Ty::Con("Text".to_owned()),
        ] {
            add_inst(self, "Read", Vec::new(), prim);
        }
        for w in fixed_signed.iter().chain(fixed_unsigned.iter()) {
            add_inst(self, "Read", Vec::new(), w.clone());
        }
        add_inst(
            self,
            "Read",
            vec![cc("Read", vec![var_a.clone()])],
            Ty::Maybe(Box::new(var_a.clone())),
        );
        add_inst(
            self,
            "Read",
            vec![cc("Read", vec![var_a.clone()])],
            Ty::List(Box::new(var_a.clone())),
        );

        // Enum
        for prim in [
            Ty::Nat,
            Ty::Int,
            Ty::Bool,
            Ty::Unit,
            Ty::Char,
            Ty::Con("Ordering".to_owned()),
        ] {
            add_inst(self, "Enum", Vec::new(), prim);
        }
        for w in fixed_signed.iter().chain(fixed_unsigned.iter()) {
            add_inst(self, "Enum", Vec::new(), w.clone());
        }

        // Bounded
        for prim in [
            Ty::Int,
            Ty::Bool,
            Ty::Unit,
            Ty::Char,
            Ty::Con("Ordering".to_owned()),
        ] {
            add_inst(self, "Bounded", Vec::new(), prim);
        }
        for w in fixed_signed.iter().chain(fixed_unsigned.iter()) {
            add_inst(self, "Bounded", Vec::new(), w.clone());
        }
        add_inst(
            self,
            "Bounded",
            vec![
                cc("Bounded", vec![var_a.clone()]),
                cc("Bounded", vec![var_b.clone()]),
            ],
            Ty::Tuple(vec![var_a.clone(), var_b.clone()]),
        );
        add_inst(
            self,
            "Bounded",
            vec![
                cc("Bounded", vec![var_a.clone()]),
                cc("Bounded", vec![var_b.clone()]),
                cc("Bounded", vec![var_c.clone()]),
            ],
            Ty::Tuple(vec![var_a.clone(), var_b.clone(), var_c.clone()]),
        );

        // Num & Real
        for cls in ["Num", "Real"] {
            for prim in [Ty::Nat, Ty::Int, Ty::Rat, Ty::Con("Ratio".to_owned())] {
                add_inst(self, cls, Vec::new(), prim);
            }
            for w in fixed_signed.iter().chain(fixed_unsigned.iter()) {
                add_inst(self, cls, Vec::new(), w.clone());
            }
        }

        // Integral
        for prim in [Ty::Nat, Ty::Int] {
            add_inst(self, "Integral", Vec::new(), prim);
        }
        for w in fixed_signed.iter().chain(fixed_unsigned.iter()) {
            add_inst(self, "Integral", Vec::new(), w.clone());
        }

        // The floating-point numbers (Emet ADR 0146)
        for cls in [
            "Eq",
            "Ord",
            "Show",
            "Read",
            "Num",
            "Real",
            "Fractional",
            "RealFrac",
            "Enum",
        ] {
            for width in [FloatWidth::F32, FloatWidth::F64] {
                add_inst(self, cls, Vec::new(), Ty::Floating(width));
            }
        }

        // Fractional & RealFrac
        for cls in ["Fractional", "RealFrac"] {
            add_inst(self, cls, Vec::new(), Ty::Rat);
            add_inst(self, cls, Vec::new(), Ty::Con("Ratio".to_owned()));
        }

        // Semigroup & Monoid
        for prim in [
            Ty::String,
            Ty::Unit,
            Ty::Con("Ordering".to_owned()),
            Ty::Con("Bytes".to_owned()),
            Ty::Con("ByteString".to_owned()),
            Ty::Con("Text".to_owned()),
        ] {
            add_inst(self, "Semigroup", Vec::new(), prim.clone());
            add_inst(self, "Monoid", Vec::new(), prim);
        }
        for cls in ["Semigroup", "Monoid"] {
            add_inst(self, cls, Vec::new(), Ty::List(Box::new(var_a.clone())));
            add_inst(self, cls, Vec::new(), Ty::Con("IntSet".to_owned()));
            add_inst(self, cls, Vec::new(), app_con1("IntMap", var_a.clone()));
            add_inst(self, cls, Vec::new(), app_con1("Seq", var_a.clone()));
            add_inst(
                self,
                cls,
                vec![cc("Ord", vec![var_a.clone()])],
                app_con1("Set", var_a.clone()),
            );
            add_inst(
                self,
                cls,
                vec![cc("Semigroup", vec![var_a.clone()])],
                Ty::Maybe(Box::new(var_a.clone())),
            );
            add_inst(
                self,
                cls,
                vec![cc("Ord", vec![var_k.clone()])],
                app_con2("Map", var_k.clone(), var_v.clone()),
            );
            add_inst(
                self,
                cls,
                vec![cc(cls, vec![var_a.clone()]), cc(cls, vec![var_b.clone()])],
                Ty::Tuple(vec![var_a.clone(), var_b.clone()]),
            );
            add_inst(
                self,
                cls,
                vec![
                    cc(cls, vec![var_a.clone()]),
                    cc(cls, vec![var_b.clone()]),
                    cc(cls, vec![var_c.clone()]),
                ],
                Ty::Tuple(vec![var_a.clone(), var_b.clone(), var_c.clone()]),
            );
        }
        add_inst(
            self,
            "Semigroup",
            Vec::new(),
            app_con1("NonEmpty", var_a.clone()),
        );
        add_inst(
            self,
            "Semigroup",
            Vec::new(),
            app_con2("Either", var_a.clone(), var_b.clone()),
        );

        // Ix instances: Int, Nat, Char, Bool, Unit, (a, b)
        for prim in [Ty::Int, Ty::Nat, Ty::Char, Ty::Bool, Ty::Unit] {
            add_inst(self, "Ix", Vec::new(), prim);
        }
        add_inst(
            self,
            "Ix",
            vec![cc("Ix", vec![var_a.clone()]), cc("Ix", vec![var_b.clone()])],
            Ty::Tuple(vec![var_a.clone(), var_b.clone()]),
        );

        // Functor / Applicative / Monad / MonadFail / Foldable / Traversable
        let unary_list = Ty::Con("List".to_owned());
        let unary_maybe = Ty::Con("Maybe".to_owned());
        let unary_ne = Ty::Con("NonEmpty".to_owned());
        let unary_set = Ty::Con("Set".to_owned());
        let unary_intmap = Ty::Con("IntMap".to_owned());
        let unary_seq = Ty::Con("Seq".to_owned());
        let unary_tree = Ty::Con("Tree".to_owned());
        let unary_dense = Ty::Con("DenseArray".to_owned());
        let unary_array_i = app_con1("Array", Ty::Var("i".to_owned()));
        let unary_gen = Ty::Con("Gen".to_owned());
        let unary_either_a = app_con1("Either", var_a.clone());
        let unary_map_k = app_con1("Map", var_k);

        for cls in ["Functor", "Applicative", "Monad"] {
            for t in [
                unary_list.clone(),
                unary_maybe.clone(),
                unary_ne.clone(),
                unary_either_a.clone(),
                unary_gen.clone(),
                unary_seq.clone(),
                unary_tree.clone(),
            ] {
                add_inst(self, cls, Vec::new(), t);
            }
        }
        add_inst(self, "Alternative", Vec::new(), unary_seq.clone());
        add_inst(self, "Functor", Vec::new(), unary_map_k.clone());
        add_inst(self, "Functor", Vec::new(), unary_intmap.clone());
        add_inst(self, "Functor", Vec::new(), unary_dense.clone());
        add_inst(self, "Functor", Vec::new(), unary_array_i.clone());

        add_inst(self, "MonadFail", Vec::new(), unary_list.clone());
        add_inst(self, "MonadFail", Vec::new(), unary_maybe.clone());

        for cls in ["Foldable", "Traversable"] {
            for t in [
                unary_list.clone(),
                unary_maybe.clone(),
                unary_ne.clone(),
                unary_either_a.clone(),
                unary_map_k.clone(),
                unary_seq.clone(),
                unary_tree.clone(),
                unary_intmap.clone(),
                unary_dense.clone(),
                unary_array_i.clone(),
            ] {
                add_inst(self, cls, Vec::new(), t);
            }
        }
        add_inst(self, "Foldable", Vec::new(), unary_set);

        // ADR 0086: Generic, Coercible, and Sum / Product / Generically instances
        register_cls(
            self,
            "Generic",
            Vec::new(),
            vec![("a", Kind::Star)],
            Vec::new(),
            &[],
        );
        register_cls(
            self,
            "Coercible",
            Vec::new(),
            vec![("a", Kind::Star), ("b", Kind::Star)],
            Vec::new(),
            &[],
        );
        self.builtin_sigs.insert(
            "coerce".to_owned(),
            Scheme {
                var_kinds: [("a".to_owned(), Kind::Star), ("b".to_owned(), Kind::Star)]
                    .into_iter()
                    .collect(),
                kind_vars: Vec::new(),
                constraints: vec![cc("Coercible", vec![var_a.clone(), var_b.clone()])],
                ty: fun_pure(var_a.clone(), var_b.clone()),
                literals: None,
            },
        );
        let sum_a = app_con1("Sum", var_a.clone());
        let prod_a = app_con1("Product", var_a.clone());
        let gen_a = app_con1("Generically", var_a.clone());
        for wrapper_ty in [&sum_a, &prod_a, &gen_a] {
            for cls in ["Eq", "Ord", "Show"] {
                add_inst(
                    self,
                    cls,
                    vec![cc(cls, vec![var_a.clone()])],
                    wrapper_ty.clone(),
                );
            }
        }
        for cls in ["Semigroup", "Monoid"] {
            add_inst(
                self,
                cls,
                vec![cc("Num", vec![var_a.clone()])],
                sum_a.clone(),
            );
            add_inst(
                self,
                cls,
                vec![cc("Num", vec![var_a.clone()])],
                prod_a.clone(),
            );
            add_inst(
                self,
                cls,
                vec![cc("Generic", vec![var_a.clone()])],
                gen_a.clone(),
            );
        }
    }
}

impl TypeEnv {
    fn export_public_into(&self, target: &mut TypeEnv, module: &Module) {
        let mut pub_types = BTreeSet::new();
        let mut pub_classes = BTreeSet::new();
        let mut pub_effects = BTreeSet::new();
        let mut pub_sigs = BTreeSet::new();

        for decl in &module.decls {
            match &decl.node {
                Decl::Data { vis, name, .. } if *vis != VisibilitySpec::Private => {
                    pub_types.insert(name.clone());
                }
                Decl::TypeAlias { vis, name, .. } if *vis != VisibilitySpec::Private => {
                    pub_types.insert(name.clone());
                }
                Decl::Class { vis, name, .. } if *vis != VisibilitySpec::Private => {
                    pub_classes.insert(name.clone());
                }
                Decl::Effect { vis, name, .. } if *vis != VisibilitySpec::Private => {
                    pub_effects.insert(name.clone());
                }
                Decl::TypeSig { vis, name, .. } if *vis != VisibilitySpec::Private => {
                    pub_sigs.insert(name.clone());
                }
                _ => {}
            }
        }

        for tname in &pub_types {
            if let Some(info) = self.get_type(tname) {
                target.types.insert(tname.clone(), info.clone());
            }
            if let Some(alias) = self.type_synonyms.get(tname) {
                target.type_synonyms.insert(tname.clone(), alias.clone());
            }
            if self.empty_adts.contains(tname) {
                target.empty_adts.insert(tname.clone());
            }
            if let Some(params) = self.haskell_params.get(tname) {
                target.haskell_params.insert(tname.clone(), params.clone());
            }
        }
        for (cname, cdef) in &self.ctors {
            if pub_types.contains(&cdef.type_name) {
                target.ctors.insert(cname.clone(), cdef.clone());
            }
        }
        for cls_name in &pub_classes {
            if let Some(cinfo) = self.get_class(cls_name) {
                if cinfo.declared.is_some() {
                    target.hide_standard_class(cls_name);
                }
                target.classes.insert(cls_name.clone(), cinfo.clone());
                for mname in cinfo.methods.keys() {
                    if let Some(sig) = self.top_sigs.get(mname) {
                        target.haskell_refs.remove(mname);
                        target.top_sigs.insert(mname.clone(), sig.clone());
                    }
                    if let Some(class) = &cinfo.declared {
                        target.method_classes.insert(mname.clone(), class.clone());
                    }
                }
            }
            if self.cleared_base_instances.contains(cls_name) {
                target.clear_instances(cls_name);
            }
        }
        for eff_name in &pub_effects {
            if let Some(einfo) = self.get_effect(eff_name) {
                target.effects.insert(eff_name.clone(), einfo.clone());
            }
        }
        for sname in &pub_sigs {
            if let Some(sig) = self.top_sigs.get(sname) {
                target.haskell_refs.remove(sname);
                target.top_sigs.insert(sname.clone(), sig.clone());
                target.method_classes.remove(sname);
            }
        }
        for (name, module) in &self.type_modules {
            if pub_types.contains(name) {
                target.type_modules.insert(name.clone(), module.clone());
            } else {
                target
                    .type_modules
                    .entry(name.clone())
                    .or_insert_with(|| module.clone());
            }
        }
        for (cls_name, insts) in &self.instances {
            if pub_classes.contains(cls_name) {
                target.clear_instances(cls_name);
            }
            for inst in insts {
                if inst.span == ByteRange::new(0, 0) {
                    continue;
                }
                let Some((cls_name, inst)) = self.exported_instance(target, cls_name, inst) else {
                    continue;
                };
                if !target
                    .iter_instances(&cls_name)
                    .any(|e| e.class_name == inst.class_name && e.args == inst.args)
                {
                    target.instances.entry(cls_name).or_default().push(inst);
                }
            }
        }
    }
}

// ============================================================================
// Kind Inference & Unification
// ============================================================================

struct KindChecker {
    bindings: Vec<Option<Kind>>,
    /// The parameters of the `data` or `type` declaration being checked and the binders
    /// of the `forall`s around the type being checked (Emet ADR 0077). Such a variable at
    /// the tail of an effect row has kind `Row`; the other variables of a signature are
    /// quantified apart as types and as rows.
    declared: Vec<String>,
    /// The kind variables that unify with no other kind (Emet ADR 0078): those written in
    /// the declaration being checked, and those of the kind schemes of the declarations
    /// already checked.
    rigid: BTreeSet<usize>,
    /// The kind variables written in the declaration being checked, by name (Emet ADR
    /// 0078).
    kind_var_names: BTreeMap<String, Kind>,
    /// The `data` and `type` declarations used without instantiating their kind schemes:
    /// those of the strongly connected component being checked (Emet ADR 0078).
    mono: BTreeSet<String>,
    /// Kind variables instantiated or skolemized from a `Scheme` in this engine (Emet ADR
    /// 0078).
    from_scheme: BTreeSet<usize>,
}

impl KindChecker {
    fn new() -> Self {
        Self {
            bindings: Vec::new(),
            declared: Vec::new(),
            rigid: BTreeSet::new(),
            kind_var_names: BTreeMap::new(),
            mono: BTreeSet::new(),
            from_scheme: BTreeSet::new(),
        }
    }

    fn fresh(&mut self) -> Kind {
        let id = self.bindings.len();
        self.bindings.push(None);
        Kind::Var(id)
    }

    fn fresh_rigid(&mut self) -> Kind {
        let k = self.fresh();
        if let Kind::Var(id) = k {
            self.rigid.insert(id);
        }
        k
    }

    fn resolve(&self, k: &Kind) -> Kind {
        match k {
            Kind::Var(id) => match self.bindings.get(*id).and_then(Option::as_ref) {
                Some(bound) => self.resolve(bound),
                None => Kind::Var(*id),
            },
            Kind::Arrow(a, b) => Kind::Arrow(Box::new(self.resolve(a)), Box::new(self.resolve(b))),
            other => other.clone(),
        }
    }

    /// Starts a declaration: the kind variables written in it are its own (Emet ADR 0078).
    fn begin_kind_scope(&mut self) {
        self.kind_var_names.clear();
    }

    /// The kind variables of the resolved kinds `kinds` that are not solved, in the order
    /// they first appear.
    fn free_vars(&self, kinds: &[&Kind]) -> Vec<usize> {
        let mut out = Vec::new();
        for k in kinds {
            self.resolve(k).vars_in_order(&mut out);
        }
        out
    }

    /// Generalizes the kind variables of `kinds` that are not solved (Emet ADR 0078): they
    /// become rigid, so that a later use of the declaration through these kinds does not
    /// solve them, and are returned as the quantified variables.
    fn generalize(&mut self, kinds: &[&Kind]) -> Vec<usize> {
        let vars = self.free_vars(kinds);
        self.rigid.extend(vars.iter().copied());
        vars
    }

    /// A map from the quantified kind variables `vars` to new kind variables.
    fn instantiation(&mut self, vars: &[usize]) -> BTreeMap<usize, Kind> {
        vars.iter().map(|v| (*v, self.fresh())).collect()
    }

    /// The kind scheme `scheme` with its quantified variables replaced by new kind
    /// variables (Emet ADR 0078).
    fn instantiate(&mut self, scheme: &KindScheme) -> Kind {
        let map = self.instantiation(&scheme.vars);
        scheme.kind.subst(&map)
    }

    /// The kind `k` of another declaration, whose kind variables are all quantified (the
    /// kind of a synonym, or of a type of another module), with them replaced by new kind
    /// variables (Emet ADR 0078).
    fn instantiate_all(&mut self, k: &Kind) -> Kind {
        let mut vars = Vec::new();
        k.vars_in_order(&mut vars);
        let map = self.instantiation(&vars);
        k.subst(&map)
    }

    /// Solves the kind variables that the top-level declaration being checked left
    /// unsolved and did not generalize to `*` (Emet ADR 0078).
    fn default_unsolved_to_star(&mut self) {
        for id in 0..self.bindings.len() {
            if self.bindings[id].is_none() && !self.rigid.contains(&id) {
                self.bindings[id] = Some(Kind::Star);
            }
        }
    }

    fn occurs(&self, id: usize, k: &Kind) -> bool {
        match self.resolve(k) {
            Kind::Var(other) => id == other,
            Kind::Arrow(a, b) => self.occurs(id, &a) || self.occurs(id, &b),
            _ => false,
        }
    }

    /// Unifies `k1` with `k2`. A rigid kind variable unifies only with itself and with an
    /// inference variable (Emet ADR 0078). The kinds of an error are numbered for display.
    fn unify(&mut self, k1: &Kind, k2: &Kind) -> Result<(), (Kind, Kind)> {
        self.unify_resolved(k1, k2).map_err(|(a, b)| {
            let numbered = number_kind_vars(&[&a, &b]);
            (numbered[0].clone(), numbered[1].clone())
        })
    }

    fn unify_resolved(&mut self, k1: &Kind, k2: &Kind) -> Result<(), (Kind, Kind)> {
        let r1 = self.resolve(k1);
        let r2 = self.resolve(k2);
        match (r1, r2) {
            (Kind::Star, Kind::Star) | (Kind::Row, Kind::Row) => Ok(()),
            (Kind::Value(a), Kind::Value(b)) if a == b => Ok(()),
            // Allow Nat kind to match Int value kind
            (Kind::Value(a), Kind::Value(b))
                if (a == "Nat" && b == "Int") || (a == "Int" && b == "Nat") =>
            {
                Ok(())
            }
            (Kind::Var(a), Kind::Var(b)) if a == b => Ok(()),
            (Kind::Var(a), Kind::Var(b)) => {
                if !self.rigid.contains(&a) {
                    self.bindings[a] = Some(Kind::Var(b));
                    Ok(())
                } else if !self.rigid.contains(&b) {
                    self.bindings[b] = Some(Kind::Var(a));
                    Ok(())
                } else {
                    Err((Kind::Var(a), Kind::Var(b)))
                }
            }
            (Kind::Var(id), other) if self.rigid.contains(&id) => Err((Kind::Var(id), other)),
            (other, Kind::Var(id)) if self.rigid.contains(&id) => Err((other, Kind::Var(id))),
            (Kind::Var(id), other) | (other, Kind::Var(id)) => {
                if self.occurs(id, &other) {
                    Err((Kind::Var(id), other))
                } else {
                    self.bindings[id] = Some(other);
                    Ok(())
                }
            }
            (Kind::Arrow(a1, b1), Kind::Arrow(a2, b2)) => {
                self.unify_resolved(&a1, &a2)?;
                self.unify_resolved(&b1, &b2)
            }
            (a, b) => Err((a, b)),
        }
    }

    /// Lowers a kind annotation. A kind variable is the rigid kind variable of its name in
    /// the declaration being checked (Emet ADR 0078).
    fn lower_kind_expr(&mut self, ke: &KindExpr) -> Kind {
        match ke {
            KindExpr::Star => Kind::Star,
            KindExpr::Value(name) => Kind::Value(name.clone()),
            KindExpr::Arrow(l, r) => Kind::Arrow(
                Box::new(self.lower_kind_expr(&l.node)),
                Box::new(self.lower_kind_expr(&r.node)),
            ),
            KindExpr::Row => Kind::Row,
            KindExpr::Var(name) => {
                if let Some(k) = self.kind_var_names.get(name) {
                    return k.clone();
                }
                let k = self.fresh_rigid();
                self.kind_var_names.insert(name.clone(), k.clone());
                k
            }
        }
    }

    /// The kind of the type constructor `name` at one of its uses: its kind scheme
    /// instantiated, or as it is inside the strongly connected component being checked
    /// (Emet ADR 0078).
    fn con_kind(&mut self, name: &str, env: &TypeEnv) -> Option<Kind> {
        let resolved = env.resolve_con_canonical(name);
        if let Some(info) = env.get_type(resolved) {
            return Some(if self.mono.contains(resolved) {
                info.kind.kind.clone()
            } else {
                self.instantiate(&info.kind)
            });
        }
        let Some(syn) = env.type_synonyms.get(name) else {
            return floats::builtin_type(name, Some(env)).map(|_| Kind::Star);
        };
        Some(if self.mono.contains(name) {
            syn.kind.clone()
        } else {
            self.instantiate_all(&syn.kind)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_type_expr_kind(
        &mut self,
        file: &str,
        source: &str,
        ty: &TypeExpr,
        span: ByteRange,
        env: &TypeEnv,
        var_kinds: &mut BTreeMap<String, Kind>,
        bag: &mut DiagnosticBag,
    ) -> Option<Kind> {
        match ty {
            TypeExpr::Unit => Some(Kind::Star),
            TypeExpr::IntLit(_) => Some(Kind::Value("Int".to_owned())),
            TypeExpr::Lit(l) => Some(Kind::Value(
                match l {
                    TypeLit::Str(_) => "String",
                    TypeLit::Char(_) => "Char",
                    TypeLit::Rat(_) => "Rat",
                    TypeLit::Symbol(_) => "Symbol",
                }
                .to_owned(),
            )),
            TypeExpr::Arith { lhs, rhs, .. } => {
                let lk = self
                    .infer_type_expr_kind(file, source, &lhs.node, lhs.span, env, var_kinds, bag)?;
                let rk = self
                    .infer_type_expr_kind(file, source, &rhs.node, rhs.span, env, var_kinds, bag)?;
                let int_k = Kind::Value("Int".to_owned());
                if let Err((a, b)) = self.unify(&lk, &int_k) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02110"),
                        span_for(file, source, lhs.span),
                        format!("kind mismatch in type arithmetic: expected `{b}`, found `{a}`"),
                    ));
                }
                if let Err((a, b)) = self.unify(&rk, &int_k) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02110"),
                        span_for(file, source, rhs.span),
                        format!("kind mismatch in type arithmetic: expected `{b}`, found `{a}`"),
                    ));
                }
                Some(int_k)
            }
            TypeExpr::Var(name) => Some(
                var_kinds
                    .entry(name.clone())
                    .or_insert_with(|| self.fresh())
                    .clone(),
            ),
            TypeExpr::Con(name) => {
                if let Some(k) = self.con_kind(name, env) {
                    Some(k)
                } else {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02102"),
                        span_for(file, source, span),
                        format!("unbound type constructor `{name}`"),
                    ));
                    None
                }
            }
            TypeExpr::QualifiedCon(segs) if env.is_unknown_haskell_type(segs) => {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02102"),
                    span_for(file, source, span),
                    format!("unbound type constructor `{}`", segs.join("::")),
                ));
                None
            }
            // The kind of the definition in its module (Emet ADR 0076).
            TypeExpr::QualifiedCon(segs) => Some(
                env.qualified_type_kind(segs)
                    .map_or(Kind::Star, |k| self.instantiate_all(&k)),
            ),
            TypeExpr::Forall { binders, ty } => {
                self.check_forall_kind(file, source, binders, ty, env, var_kinds, bag, false)
            }
            TypeExpr::Lazy(inner) => self.infer_type_expr_kind(
                file,
                source,
                &inner.node,
                inner.span,
                env,
                var_kinds,
                bag,
            ),
            TypeExpr::Tuple(elems) => {
                for e in elems {
                    report_impredicative_arg(file, source, e, bag);
                    if let Some(ek) = self
                        .infer_type_expr_kind(file, source, &e.node, e.span, env, var_kinds, bag)
                        && let Err((a, b)) = self.unify(&ek, &Kind::Star)
                    {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02110"),
                            span_for(file, source, e.span),
                            format!("tuple element must have kind `{b}`, found `{a}`"),
                        ));
                    }
                }
                Some(Kind::Star)
            }
            TypeExpr::EffectAnnotated { effect, ty } => {
                self.check_effect_row_expr(file, source, effect, env, var_kinds, bag);
                self.infer_type_expr_kind(file, source, &ty.node, ty.span, env, var_kinds, bag)
            }
            // A row argument has kind `Row` (Emet ADR 0077).
            TypeExpr::RowArg(row) => {
                self.check_effect_row_expr(file, source, row, env, var_kinds, bag);
                Some(Kind::Row)
            }
            TypeExpr::Record { fields, tail } => {
                for (_, fty) in fields {
                    if let Some(k) = self.infer_type_expr_kind(
                        file, source, &fty.node, fty.span, env, var_kinds, bag,
                    ) {
                        let _ = self.unify(&k, &Kind::Star);
                    }
                }
                if let Some(t) = tail {
                    if let Some(k) = var_kinds.get(&t.node).cloned() {
                        let _ = self.unify(&k, &Kind::Row);
                    } else {
                        var_kinds.insert(t.node.clone(), Kind::Row);
                    }
                }
                Some(Kind::Star)
            }
            TypeExpr::Fun {
                param, effect, ret, ..
            } => {
                if let Some(row) = effect {
                    self.check_effect_row_expr(file, source, row, env, var_kinds, bag);
                }
                if let Some(pk) = self.infer_type_expr_kind(
                    file,
                    source,
                    &param.node,
                    param.span,
                    env,
                    var_kinds,
                    bag,
                ) && let Err((a, b)) = self.unify(&pk, &Kind::Star)
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02110"),
                        span_for(file, source, param.span),
                        format!("function parameter type must have kind `{b}`, found `{a}`"),
                    ));
                }
                if let Some(rk) = self
                    .infer_type_expr_kind(file, source, &ret.node, ret.span, env, var_kinds, bag)
                    && let Err((a, b)) = self.unify(&rk, &Kind::Star)
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02110"),
                        span_for(file, source, ret.span),
                        format!("function return type must have kind `{b}`, found `{a}`"),
                    ));
                }
                Some(Kind::Star)
            }
            TypeExpr::DepFun {
                param_name,
                param,
                effect,
                ret,
                ..
            } => {
                if let Some(pk) = self.infer_type_expr_kind(
                    file,
                    source,
                    &param.node,
                    param.span,
                    env,
                    var_kinds,
                    bag,
                ) && let Err((a, b)) = self.unify(&pk, &Kind::Star)
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02110"),
                        span_for(file, source, param.span),
                        format!("dependent parameter type must have kind `{b}`, found `{a}`"),
                    ));
                }
                let val_kind = value_kind_of_type(&param.node).unwrap_or(Kind::Star);
                let prev = var_kinds.insert(param_name.clone(), val_kind);
                if let Some(row) = effect {
                    self.check_effect_row_expr(file, source, row, env, var_kinds, bag);
                }
                if let Some(rk) = self
                    .infer_type_expr_kind(file, source, &ret.node, ret.span, env, var_kinds, bag)
                    && let Err((a, b)) = self.unify(&rk, &Kind::Star)
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02110"),
                        span_for(file, source, ret.span),
                        format!("dependent return type must have kind `{b}`, found `{a}`"),
                    ));
                }
                if let Some(p) = prev {
                    var_kinds.insert(param_name.clone(), p);
                } else {
                    var_kinds.remove(param_name);
                }
                Some(Kind::Star)
            }
            TypeExpr::Refined { base, .. } => {
                let kind = self
                    .infer_type_expr_kind(file, source, &base.node, base.span, env, var_kinds, bag);
                if let Some(width) = floats::width_of(&lower_type_expr(&base.node, env)) {
                    bag.push(
                        Diagnostic::error(
                            DiagnosticCode::from_static("E02127"),
                            span_for(file, source, base.span),
                            format!("a refinement type cannot be based on `{width}`"),
                        )
                        .with_help("refine `Int` or `Nat`"),
                    );
                }
                kind
            }
            TypeExpr::Constrained { constraints, ty } => {
                for c in constraints {
                    self.check_constraint_kind(file, source, c, env, var_kinds, bag);
                }
                self.infer_type_expr_kind(file, source, &ty.node, ty.span, env, var_kinds, bag)
            }
            TypeExpr::App(f, a) => {
                let fk =
                    self.infer_type_expr_kind(file, source, &f.node, f.span, env, var_kinds, bag)?;
                if report_impredicative_arg(file, source, a, bag) {
                    return None;
                }
                let ak =
                    self.infer_type_expr_kind(file, source, &a.node, a.span, env, var_kinds, bag)?;
                let param_k = self.fresh();
                let res_k = self.fresh();
                let arrow_k = Kind::Arrow(Box::new(param_k.clone()), Box::new(res_k.clone()));
                if let Err((k1, k2)) = self.unify(&fk, &arrow_k) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02110"),
                        span_for(file, source, span),
                        format!(
                            "kind mismatch in type application: cannot apply `{k1}` (expected `{k2}`)"
                        ),
                    ));
                    return None;
                }
                if let Err((k1, k2)) = self.unify(&ak, &param_k) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02110"),
                        span_for(file, source, a.span),
                        format!("kind mismatch in type argument: expected `{k2}`, found `{k1}`"),
                    ));
                    return None;
                }
                report_emet_type_argument(file, source, ty, a, env, bag);
                Some(self.resolve(&res_k))
            }
        }
    }

    /// Checks `forall binders. body` (Emet ADR 0076) and returns `*`. A binder that is the
    /// tail of an effect row is a row; one used both as a row and as a type is `E02110`.
    /// The body has kind `*`, and has no class constraints unless `allow_constraints`
    /// (`E02119`). The binders are visible only in the body.
    #[allow(clippy::too_many_arguments)]
    fn check_forall_kind(
        &mut self,
        file: &str,
        source: &str,
        binders: &[TypeParam],
        body: &Spanned<TypeExpr>,
        env: &TypeEnv,
        var_kinds: &mut BTreeMap<String, Kind>,
        bag: &mut DiagnosticBag,
        allow_constraints: bool,
    ) -> Option<Kind> {
        let saved: Vec<(String, Option<Kind>)> = binders
            .iter()
            .map(|b| (b.name.clone(), var_kinds.get(&b.name).cloned()))
            .collect();
        let declared = self.declared.len();
        self.bind_forall_binders(binders, var_kinds);
        if !allow_constraints
            && let TypeExpr::Constrained { constraints, .. } = strip_prenex_foralls(&body.node)
        {
            let at = constraints.first().map_or(body.span, |c| c.span);
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02119"),
                span_for(file, source, at),
                "a class constraint inside a `forall` type is not supported; constrain the signature instead",
            ));
        }
        if let Some(k) =
            self.infer_type_expr_kind(file, source, &body.node, body.span, env, var_kinds, bag)
            && let Err((a, b)) = self.unify(&k, &Kind::Star)
        {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02110"),
                span_for(file, source, body.span),
                format!("the body of a `forall` type must have kind `{b}`, found `{a}`"),
            ));
        }
        self.declared.truncate(declared);
        for (name, prev) in saved {
            match prev {
                Some(k) => {
                    var_kinds.insert(name, k);
                }
                None => {
                    var_kinds.remove(&name);
                }
            }
        }
        Some(Kind::Star)
    }

    /// Gives the binders of a `forall` their kinds in `var_kinds`, the annotation or a new
    /// kind variable (Emet ADR 0076), and declares them, so that a binder at the tail of an
    /// effect row has kind `Row` and one used both as a type and as a row is `E02110`
    /// (Emet ADR 0077). The caller undeclares them.
    fn bind_forall_binders(
        &mut self,
        binders: &[TypeParam],
        var_kinds: &mut BTreeMap<String, Kind>,
    ) {
        for b in binders {
            let k = match &b.kind {
                Some(ke) => self.lower_kind_expr(&ke.node),
                None => self.fresh(),
            };
            var_kinds.insert(b.name.clone(), k);
            self.declared.push(b.name.clone());
        }
    }

    /// Checks the kind of a signature: the `forall`s and the class constraints at its
    /// head, then the type under them, which must have kind `*` (Emet ADR 0076).
    #[allow(clippy::too_many_arguments)]
    fn check_signature_kind(
        &mut self,
        file: &str,
        source: &str,
        ty: &Spanned<TypeExpr>,
        env: &TypeEnv,
        var_kinds: &mut BTreeMap<String, Kind>,
        bag: &mut DiagnosticBag,
    ) -> Result<(), (Kind, Kind)> {
        let declared = self.declared.len();
        let r = self.check_signature_kind_declared(file, source, ty, env, var_kinds, bag);
        self.declared.truncate(declared);
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn check_signature_kind_declared(
        &mut self,
        file: &str,
        source: &str,
        ty: &Spanned<TypeExpr>,
        env: &TypeEnv,
        var_kinds: &mut BTreeMap<String, Kind>,
        bag: &mut DiagnosticBag,
    ) -> Result<(), (Kind, Kind)> {
        let mut cur = ty;
        loop {
            match &cur.node {
                TypeExpr::Forall { binders, ty: inner } => {
                    self.bind_forall_binders(binders, var_kinds);
                    cur = inner;
                }
                TypeExpr::Constrained {
                    constraints,
                    ty: inner,
                } => {
                    for c in constraints {
                        self.check_constraint_kind(file, source, c, env, var_kinds, bag);
                    }
                    cur = inner;
                }
                _ => break,
            }
        }
        match self.infer_type_expr_kind(file, source, &cur.node, cur.span, env, var_kinds, bag) {
            Some(k) => self.unify(&k, &Kind::Star),
            None => Ok(()),
        }
    }

    fn check_constraint_kind(
        &mut self,
        file: &str,
        source: &str,
        c: &Spanned<TypeConstraint>,
        env: &TypeEnv,
        var_kinds: &mut BTreeMap<String, Kind>,
        bag: &mut DiagnosticBag,
    ) {
        let Some(cls) = env.get_class(&c.node.class_name) else {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02102"),
                span_for(file, source, c.span),
                format!("unbound type class `{}`", c.node.class_name),
            ));
            return;
        };
        if c.node.args.len() != cls.params.len() {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02110"),
                span_for(file, source, c.span),
                format!(
                    "type class `{}` expects {} arguments, found {}",
                    c.node.class_name,
                    cls.params.len(),
                    c.node.args.len()
                ),
            ));
            return;
        }
        // The kinds of the parameters with the class's kind scheme instantiated (Emet ADR
        // 0078).
        let map = self.instantiation(&cls.kind_vars);
        let expected: Vec<Kind> = cls.params.iter().map(|(_, k)| k.subst(&map)).collect();
        for (arg, expected_k) in c.node.args.iter().zip(expected.iter()) {
            if let Some(actual_k) =
                self.infer_type_expr_kind(file, source, &arg.node, arg.span, env, var_kinds, bag)
                && let Err((a, b)) = self.unify(&actual_k, expected_k)
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02110"),
                    span_for(file, source, arg.span),
                    format!(
                        "kind mismatch for class `{}` argument: expected `{b}`, found `{a}`",
                        c.node.class_name
                    ),
                ));
            }
        }
    }

    fn check_effect_row_expr(
        &mut self,
        file: &str,
        source: &str,
        row: &EffectRowExpr,
        env: &TypeEnv,
        var_kinds: &mut BTreeMap<String, Kind>,
        bag: &mut DiagnosticBag,
    ) {
        for bare in &row.bare_vars {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E04009"),
                span_for(file, source, bare.span),
                format!(
                    "bare effect row variable `<{}>` is not allowed; use `<|{}>`",
                    bare.node, bare.node
                ),
            ));
        }
        // A declared variable at the tail has kind `Row` (Emet ADR 0077).
        if let Some(tail) = &row.tail
            && self.declared.contains(&tail.node)
        {
            let k = var_kinds
                .entry(tail.node.clone())
                .or_insert_with(|| self.fresh())
                .clone();
            if let Err((a, b)) = self.unify(&k, &Kind::Row) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02110"),
                    span_for(file, source, tail.span),
                    format!(
                        "`{}` is the tail of an effect row, so it must have kind `{b}`, found `{a}`; it is used both as a type and as an effect row",
                        tail.node
                    ),
                ));
            }
        }

        let mut seen = Vec::new();
        for eff_expr in &row.effects {
            let (head_name, all_args) = split_type_expr_head_args(&eff_expr.node);
            if let Some(eff_name) = head_name {
                if let Some(einfo) = env.get_effect(eff_name) {
                    // ADR 0064: one value argument may follow the declared type arguments.
                    let has_label = all_args.len() == einfo.params.len() + 1
                        && all_args.last().is_some_and(|a| match &a.node {
                            TypeExpr::Var(v) => {
                                matches!(var_kinds.get(v), Some(Kind::Value(_)))
                            }
                            other => is_effect_literal_arg(other),
                        });
                    let args = if has_label {
                        &all_args[..einfo.params.len()]
                    } else {
                        &all_args[..]
                    };
                    if args.len() != einfo.params.len() {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02110"),
                            span_for(file, source, eff_expr.span),
                            format!(
                                "effect `{eff_name}` expects {} type arguments, found {}",
                                einfo.params.len(),
                                args.len()
                            ),
                        ));
                    } else {
                        for (arg, (_, expected_k)) in args.iter().zip(einfo.params.iter()) {
                            if let Some(actual_k) = self.infer_type_expr_kind(
                                file, source, &arg.node, arg.span, env, var_kinds, bag,
                            ) && let Err((a, b)) = self.unify(&actual_k, expected_k)
                            {
                                bag.push(Diagnostic::error(
                                    DiagnosticCode::from_static("E02110"),
                                    span_for(file, source, arg.span),
                                    format!(
                                        "kind mismatch for effect `{eff_name}` argument: expected `{b}`, found `{a}`"
                                    ),
                                ));
                            }
                        }
                    }
                } else {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E04002"),
                        span_for(file, source, eff_expr.span),
                        format!("unknown effect `{eff_name}`"),
                    ));
                }
            } else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E04002"),
                    span_for(file, source, eff_expr.span),
                    "expected named effect constructor in effect row",
                ));
            }

            let lowered = lower_ty(&eff_expr.node, &LowerCx::of_env(env));
            if seen.contains(&lowered) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E04003"),
                    span_for(file, source, eff_expr.span),
                    format!("duplicate effect `{lowered}` in effect row"),
                ));
            } else {
                seen.push(lowered);
            }
        }
    }
}

/// The kind `ke` of a parameter of a `class` or an `effect`, which cannot be or contain
/// `Row` (Emet ADR 0077): such a kind is `E02110` and becomes `*`.
fn reject_row_kind(
    file: &str,
    source: &str,
    what: &str,
    ke: &Spanned<KindExpr>,
    kc: &mut KindChecker,
    bag: &mut DiagnosticBag,
) -> Kind {
    let k = kc.lower_kind_expr(&ke.node);
    if !kind_has_row(&k) {
        return k;
    }
    bag.push(Diagnostic::error(
        DiagnosticCode::from_static("E02110"),
        span_for(file, source, ke.span),
        format!("a parameter of `{what}` cannot have the kind `{k}`; only `data`, `type` and `forall` take rows"),
    ));
    Kind::Star
}

fn kind_has_row(k: &Kind) -> bool {
    match k {
        Kind::Row => true,
        Kind::Arrow(a, b) => kind_has_row(a) || kind_has_row(b),
        _ => false,
    }
}

/// Reports `E02121` when the argument of a type application or an element of a tuple
/// type is a `forall` type (Emet ADR 0076), and returns whether it did.
fn report_impredicative_arg(
    file: &str,
    source: &str,
    arg: &Spanned<TypeExpr>,
    bag: &mut DiagnosticBag,
) -> bool {
    if !matches!(arg.node, TypeExpr::Forall { .. }) {
        return false;
    }
    bag.push(Diagnostic::error(
        DiagnosticCode::from_static("E02121"),
        span_for(file, source, arg.span),
        "a `forall` type cannot be the argument of a type application or an element of a tuple; inference variables take only monomorphic types",
    ));
    true
}

/// Reports the last argument `arg` of the type application `app` when it is an Emet type and
/// the type constructor takes a type of Haskell there (Emet ADR 0153 I7).
fn report_emet_type_argument(
    file: &str,
    source: &str,
    app: &TypeExpr,
    arg: &Spanned<TypeExpr>,
    env: &TypeEnv,
    bag: &mut DiagnosticBag,
) {
    let mut index = 0;
    let mut head = app;
    while let TypeExpr::App(f, _) = head {
        head = &f.node;
        index += 1;
    }
    let con = match head {
        TypeExpr::Con(_) | TypeExpr::QualifiedCon(_) => lower_type_expr(head, env),
        _ => return,
    };
    let Ty::Con(name) = &con else { return };
    let takes_haskell_type = env.is_haskell_con(name)
        || env
            .haskell_params
            .get(name)
            .is_some_and(|params| params.contains(&(index - 1)));
    if !takes_haskell_type {
        return;
    }
    let ty = lower_type_expr(&arg.node, env);
    let names = env.haskell_types.names();
    // The arguments of a type constructor of Haskell are checked on their own.
    if names::has_haskell_head(&ty, names) || names::is_haskell_type(&ty, names, &|_| true) {
        return;
    }
    let shown = match head {
        TypeExpr::QualifiedCon(segs) => segs.join("::"),
        _ => name.clone(),
    };
    bag.push(
        Diagnostic::error(
            DiagnosticCode::from_static("E03006"),
            span_for(file, source, arg.span),
            format!("argument `{ty}` of `{shown}` is not a Haskell type"),
        )
        .with_help(names::counterpart_help(&ty)),
    );
}

fn split_type_expr_head_args(mut ty: &TypeExpr) -> (Option<&str>, Vec<&Spanned<TypeExpr>>) {
    let mut args = Vec::new();
    while let TypeExpr::App(f, a) = ty {
        args.push(a.as_ref());
        ty = &f.node;
    }
    args.reverse();
    match ty {
        TypeExpr::Con(name) => (Some(name.as_str()), args),
        TypeExpr::Unit => (Some("Unit"), args),
        _ => (None, args),
    }
}

fn value_kind_of_type(ty: &TypeExpr) -> Option<Kind> {
    match ty {
        TypeExpr::Con(c) if matches!(c.as_str(), "Int" | "Nat") => Some(Kind::Value("Int".into())),
        TypeExpr::Con(c) => Some(Kind::Value(c.clone())),
        TypeExpr::Refined { base, .. } => value_kind_of_type(&base.node),
        _ => None,
    }
}

// ============================================================================
// AST -> Ty / Pred Lowering
// ============================================================================

fn span_for(file: &str, source: &str, range: ByteRange) -> Span {
    if source.is_empty() {
        Span::new(file, 1, 1, range)
    } else {
        Span::from_source(file, source, range.start, range.end)
    }
}

fn expr_to_lin_opt(expr: &Expr) -> Option<LinExpr> {
    match expr {
        Expr::Nat(n) => {
            let v = i128::from(n.to_u64()?);
            Some(LinExpr::constant(v))
        }
        Expr::Neg(inner) => expr_to_lin_opt(&inner.node)?.negate(),
        Expr::Var(name) => Some(LinExpr::var(name)),
        Expr::BinOp {
            op: BinOp::Add,
            lhs,
            rhs,
        } => expr_to_lin_opt(&lhs.node)?.add(&expr_to_lin_opt(&rhs.node)?),
        Expr::BinOp {
            op: BinOp::Sub,
            lhs,
            rhs,
        } => expr_to_lin_opt(&lhs.node)?.sub(&expr_to_lin_opt(&rhs.node)?),
        Expr::BinOp {
            op: BinOp::Mul,
            lhs,
            rhs,
        } => {
            let l = expr_to_lin_opt(&lhs.node)?;
            let r = expr_to_lin_opt(&rhs.node)?;
            if let Some(c) = l.as_constant() {
                r.scale(c)
            } else if let Some(c) = r.as_constant() {
                l.scale(c)
            } else {
                Some(LinExpr::var(format!("__opaque_{expr:?}")))
            }
        }
        _ => Some(LinExpr::var(format!("__opaque_{expr:?}"))),
    }
}

fn expr_to_pred(expr: &Expr) -> Pred {
    match expr {
        Expr::Con(c) if c == "True" => Pred::True,
        Expr::Con(c) if c == "False" => Pred::False,
        Expr::Var(name) => Pred::eq(
            &LinExpr::var(format!("__bool_{name}")),
            &LinExpr::constant(1),
        ),
        Expr::App(f, a) if matches!(&f.node, Expr::Var(v) if v == "not") => {
            expr_to_pred(&a.node).not()
        }
        Expr::BinOp {
            op: BinOp::And,
            lhs,
            rhs,
        } => Pred::and(expr_to_pred(&lhs.node), expr_to_pred(&rhs.node)),
        Expr::BinOp {
            op: BinOp::Or,
            lhs,
            rhs,
        } => Pred::or(expr_to_pred(&lhs.node), expr_to_pred(&rhs.node)),
        Expr::BinOp { op, lhs, rhs } if op.is_comparison() => {
            let (Some(l), Some(r)) = (expr_to_lin_opt(&lhs.node), expr_to_lin_opt(&rhs.node))
            else {
                return Pred::True;
            };
            Pred::comparison(*op, &l, &r)
        }
        _ => Pred::eq(
            &LinExpr::var(format!("__bterm_{expr:?}")),
            &LinExpr::constant(1),
        ),
    }
}

/// What lowering a type expression to a [`Ty`] reads (Emet ADR 0077): the synonyms, the
/// kinds of the type constructors, and the variables of kind `Row`.
struct LowerCx<'a> {
    type_synonyms: &'a BTreeMap<String, SynonymInfo>,
    env: Option<&'a TypeEnv>,
    row_vars: BTreeSet<String>,
    kind_var_names: Option<&'a BTreeMap<String, Kind>>,
}

impl<'a> LowerCx<'a> {
    fn synonyms_only(type_synonyms: &'a BTreeMap<String, SynonymInfo>) -> Self {
        Self {
            type_synonyms,
            env: None,
            row_vars: BTreeSet::new(),
            kind_var_names: None,
        }
    }

    fn of_env(env: &'a TypeEnv) -> Self {
        Self {
            type_synonyms: &env.type_synonyms,
            env: Some(env),
            row_vars: BTreeSet::new(),
            kind_var_names: None,
        }
    }

    /// The context of the type `ty`, with the kinds that the kind checker infers for its
    /// variables (Emet ADR 0077).
    fn of_type(ty: &TypeExpr, env: &'a TypeEnv) -> Self {
        let spanned = Spanned::new(ty.clone(), ByteRange::new(0, 0));
        Self {
            row_vars: row_kinded_vars(&spanned, env, &[], &BTreeSet::new()),
            ..Self::of_env(env)
        }
    }

    /// The kind of the type constructor `head`, when it is known.
    fn head_kind(&self, head: &TypeExpr) -> Option<Kind> {
        match head {
            TypeExpr::Con(name) => self
                .type_synonyms
                .get(name)
                .map(|s| s.kind.clone())
                .or_else(|| {
                    self.env.and_then(|e| {
                        let resolved = e.resolve_con_canonical(name);
                        e.get_type(resolved).map(|i| i.kind.kind.clone())
                    })
                }),
            TypeExpr::QualifiedCon(segs) => self.env.and_then(|e| e.qualified_type_kind(segs)),
            _ => None,
        }
    }
}

/// The kinds of the parameters of the arrow kind `kind`, in order.
fn arrow_param_kinds(kind: &Kind) -> Vec<Kind> {
    let mut out = Vec::new();
    let mut cur = kind;
    while let Kind::Arrow(p, r) = cur {
        out.push((**p).clone());
        cur = r;
    }
    out
}

fn lower_effect_row_aliases(row: &EffectRowExpr, cx: &LowerCx<'_>) -> EffRow {
    let effects = row.effects.iter().map(|e| lower_ty(&e.node, cx)).collect();
    let tail = match &row.tail {
        Some(v) => RowTail::Var(v.node.clone()),
        None => RowTail::Closed,
    };
    EffRow { effects, tail }
}

/// Lowers an integer literal; values outside `i128` keep their exact value as an integral `Rat`
/// literal so that distinct effect labels never collapse (ADR 0064 I10).
fn lower_int_lit(n: &BigInt) -> Ty {
    bigint_to_i128(n).map_or_else(
        || Ty::Lit(TypeLit::Rat(BigRat::from_int(n.clone()))),
        Ty::IntLit,
    )
}

/// Lowers `ty`, where the variables that the kind checker infers to have kind `Row` are
/// rows (Emet ADR 0077).
fn lower_type_expr(ty: &TypeExpr, env: &TypeEnv) -> Ty {
    lower_ty(ty, &LowerCx::of_type(ty, env))
}

/// The variables of `ty` that the kind checker infers to have kind `Row`, with `binders`
/// declared around `ty` and the variables `rows` of kind `Row` (Emet ADR 0077): the free
/// variables of `ty`, the binders of the `forall`s at its head, and `binders`. The kind
/// errors are reported where `ty` is kind checked, not here.
fn row_kinded_vars(
    ty: &Spanned<TypeExpr>,
    env: &TypeEnv,
    binders: &[TypeParam],
    rows: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut kc = KindChecker::new();
    let mut vk: BTreeMap<String, Kind> = rows.iter().map(|r| (r.clone(), Kind::Row)).collect();
    kc.bind_forall_binders(binders, &mut vk);
    let mut scratch = DiagnosticBag::new();
    let _ = kc.check_signature_kind("", "", ty, env, &mut vk, &mut scratch);
    vk.iter()
        .filter(|(_, k)| kc.resolve(k) == Kind::Row)
        .map(|(n, _)| n.clone())
        .collect()
}

/// Lowers `ty` where the variables `row_vars` have kind `Row` (Emet ADR 0077): the
/// parameters of kind `Row` of a `data` or `type` declaration.
fn lower_type_expr_with_rows(ty: &TypeExpr, env: &TypeEnv, row_vars: BTreeSet<String>) -> Ty {
    let cx = LowerCx {
        row_vars,
        ..LowerCx::of_env(env)
    };
    lower_ty(ty, &cx)
}

fn lower_type_expr_aliases(ty: &TypeExpr, type_synonyms: &BTreeMap<String, SynonymInfo>) -> Ty {
    lower_ty(ty, &LowerCx::synonyms_only(type_synonyms))
}

/// Lowers the argument `arg` of a type application at a position of kind `kind`: a
/// variable at a position of kind `Row` is the row `<|v>` (Emet ADR 0077).
fn lower_type_arg(arg: &TypeExpr, kind: Option<&Kind>, cx: &LowerCx<'_>) -> Ty {
    match (arg, kind) {
        (TypeExpr::Var(v), Some(Kind::Row)) => Ty::row_var(v),
        _ => lower_ty(arg, cx),
    }
}

fn lower_ty(ty: &TypeExpr, cx: &LowerCx<'_>) -> Ty {
    match ty {
        TypeExpr::Unit => Ty::Unit,
        TypeExpr::Var(v) if cx.row_vars.contains(v) => Ty::row_var(v),
        TypeExpr::Var(v) => Ty::Var(v.clone()),
        TypeExpr::RowArg(row) => Ty::row(lower_effect_row_aliases(row, cx)),
        TypeExpr::Record { fields, tail } => {
            let mut f_map = BTreeMap::new();
            for (k, v) in fields {
                f_map.insert(k.clone(), lower_ty(&v.node, cx));
            }
            let rtail = tail
                .as_ref()
                .map_or(RowTail::Closed, |t| RowTail::Var(t.node.clone()));
            Ty::App(
                Box::new(Ty::Con("Record".to_owned())),
                Box::new(Ty::RecordRow(RecordRow {
                    fields: f_map,
                    tail: rtail,
                })),
            )
        }
        TypeExpr::Lazy(inner) => Ty::Lazy(Box::new(lower_ty(&inner.node, cx))),
        TypeExpr::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| lower_ty(&x.node, cx)).collect()),
        TypeExpr::EffectAnnotated { effect, ty } => {
            let eff = lower_effect_row_aliases(effect, cx);
            let inner = lower_ty(&ty.node, cx);
            if eff.is_pure() {
                inner
            } else {
                Ty::Eff(eff, Box::new(inner))
            }
        }
        TypeExpr::Fun {
            multiplicity,
            param,
            effect,
            ret,
        } => {
            let p_ty = lower_ty(&param.node, cx);
            let p_name = match &p_ty {
                Ty::Refined { var, .. } => Some(var.clone()),
                _ => None,
            };
            Ty::Fun {
                multiplicity: *multiplicity,
                param_name: p_name,
                param: Box::new(p_ty),
                effect: effect
                    .as_ref()
                    .map_or_else(EffRow::pure, |r| lower_effect_row_aliases(r, cx)),
                ret: Box::new(lower_ty(&ret.node, cx)),
            }
        }
        TypeExpr::DepFun {
            multiplicity,
            param_name,
            param,
            effect,
            ret,
        } => Ty::Fun {
            multiplicity: *multiplicity,
            param_name: Some(param_name.clone()),
            param: Box::new(lower_ty(&param.node, cx)),
            effect: effect
                .as_ref()
                .map_or_else(EffRow::pure, |r| lower_effect_row_aliases(r, cx)),
            ret: Box::new(lower_ty(&ret.node, cx)),
        },
        TypeExpr::Constrained { ty, .. } => lower_ty(&ty.node, cx),
        TypeExpr::Refined { var, base, pred } => {
            let base = lower_ty(&base.node, cx);
            let pred = comparisons::written_pred(&base, &pred.node);
            Ty::Refined {
                var: var.clone(),
                base: Box::new(base),
                pred: Box::new(pred),
            }
        }
        TypeExpr::IntLit(n) => lower_int_lit(n),
        TypeExpr::Lit(TypeLit::Rat(r)) => r
            .to_integer()
            .map_or_else(|| Ty::Lit(TypeLit::Rat(r.clone())), |n| lower_int_lit(&n)),
        TypeExpr::Lit(l) => Ty::Lit(l.clone()),
        TypeExpr::Arith { op, lhs, rhs } => Ty::Arith(
            *op,
            Box::new(lower_ty(&lhs.node, cx)),
            Box::new(lower_ty(&rhs.node, cx)),
        ),
        TypeExpr::QualifiedCon(segs) => cx.env.map_or_else(
            || names::builtin_type(segs).unwrap_or_else(|| Ty::Con(segs.join("."))),
            |e| e.resolve_qualified_type(segs),
        ),
        TypeExpr::Con(name) => match name.as_str() {
            "Nat" => Ty::Nat,
            "Int" => Ty::Int,
            "Rat" => Ty::Rat,
            "Bool" => Ty::Bool,
            "Unit" => Ty::Unit,
            "Char" => Ty::Char,
            "String" => Ty::String,
            "Symbol" => Ty::Symbol,
            _ => match cx.type_synonyms.get(name) {
                Some(syn) if syn.params.is_empty() => syn.body.clone(),
                // A synonym without its arguments is a type operator (Emet ADR 0076).
                Some(_) => Ty::SynApp {
                    name: name.clone(),
                    args: Vec::new(),
                },
                None => match floats::builtin_type(name, cx.env) {
                    Some(width) => Ty::Floating(width),
                    None => Ty::Con(cx.env.map_or_else(
                        || name.clone(),
                        |e| e.resolve_con_canonical(name).to_owned(),
                    )),
                },
            },
        },
        TypeExpr::Forall { binders, ty } => {
            // A binder written with kind `Row`, or whose kind the kind checker infers to
            // be `Row`, is a row in the body (Emet ADR 0077).
            let inferred = cx
                .env
                .map(|env| row_kinded_vars(ty, env, binders, &cx.row_vars))
                .unwrap_or_default();
            let is_row = |b: &TypeParam| {
                b.kind.as_ref().is_some_and(|k| k.node == KindExpr::Row)
                    || inferred.contains(&b.name)
            };
            let mut inner_cx = LowerCx {
                type_synonyms: cx.type_synonyms,
                env: cx.env,
                row_vars: cx.row_vars.clone(),
                kind_var_names: cx.kind_var_names,
            };
            for b in binders {
                if is_row(b) {
                    inner_cx.row_vars.insert(b.name.clone());
                } else {
                    inner_cx.row_vars.remove(&b.name);
                }
            }
            let body = lower_ty(&ty.node, &inner_cx);
            // Kind variables written in binder annotations share the enclosing signature's
            // kind scope when present (`cx.kind_var_names`), and are otherwise numbered
            // apart and instantiated where the `forall` is opened (Emet ADR 0078).
            let mut kind_vars = BTreeMap::new();
            let mut bs: Vec<(String, Kind)> = binders
                .iter()
                .map(|b| {
                    let k = if b.kind.is_none() && is_row(b) {
                        Kind::Row
                    } else {
                        forall_binder_kind(b, &ty.node, &body, cx.kind_var_names, &mut kind_vars)
                    };
                    (b.name.clone(), k)
                })
                .collect();
            // `forall a. forall b. T` is `forall a b. T`.
            let body = match body {
                Ty::Forall {
                    binders: inner,
                    body,
                } => {
                    bs.extend(inner);
                    *body
                }
                other => other,
            };
            Ty::Forall {
                binders: bs,
                body: Box::new(body),
            }
        }
        TypeExpr::App(f, a) => {
            let mut arg_exprs = vec![&a.node];
            let mut head = &f.node;
            while let TypeExpr::App(inf, ina) = head {
                arg_exprs.push(&ina.node);
                head = &inf.node;
            }
            arg_exprs.reverse();
            let param_kinds = cx
                .head_kind(head)
                .map(|k| arrow_param_kinds(&k))
                .unwrap_or_default();
            let mut args: Vec<Ty> = arg_exprs
                .iter()
                .enumerate()
                .map(|(i, a)| lower_type_arg(a, param_kinds.get(i), cx))
                .collect();
            match head {
                TypeExpr::Con(name) if name == "List" && args.len() == 1 => {
                    Ty::List(Box::new(args.remove(0)))
                }
                TypeExpr::Con(name) if name == "Maybe" && args.len() == 1 => {
                    Ty::Maybe(Box::new(args.remove(0)))
                }
                TypeExpr::Con(name) => {
                    if let Some(syn) = cx.type_synonyms.get(name) {
                        return apply_synonym(name, syn, args);
                    }
                    let mut acc = Ty::Con(name.clone());
                    for arg in args {
                        acc = Ty::App(Box::new(acc), Box::new(arg));
                    }
                    acc
                }
                _ => {
                    let mut acc = lower_ty(head, cx);
                    for arg in args {
                        acc = Ty::App(Box::new(acc), Box::new(arg));
                    }
                    acc
                }
            }
        }
    }
}

/// Collects the free kind variables of `ty` (in `Ty::Forall`, `Ty::Skolem`, `Ty::Meta`,
/// `Ty::Lam`) into `out` (Emet ADR 0078).
fn collect_ty_kind_vars(ty: &Ty, out: &mut Vec<usize>) {
    match ty {
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } | Ty::Eff(_, a) => {
            collect_ty_kind_vars(a, out);
        }
        Ty::Tuple(xs) => {
            for x in xs {
                collect_ty_kind_vars(x, out);
            }
        }
        Ty::App(f, a) => {
            collect_ty_kind_vars(f, out);
            collect_ty_kind_vars(a, out);
        }
        Ty::Fun { param, ret, .. } => {
            collect_ty_kind_vars(param, out);
            collect_ty_kind_vars(ret, out);
        }
        Ty::SynApp { args, .. } => {
            for a in args {
                collect_ty_kind_vars(a, out);
            }
        }
        Ty::Forall { binders, body } => {
            for (_, k) in binders {
                k.vars_in_order(out);
            }
            collect_ty_kind_vars(body, out);
        }
        Ty::Lam { params, body } => {
            for (_, k) in params {
                k.vars_in_order(out);
            }
            collect_ty_kind_vars(body, out);
        }
        Ty::Skolem { kind, .. } | Ty::Meta { kind, .. } => kind.vars_in_order(out),
        _ => {}
    }
}

/// Replaces kind variables in `ty` according to `map` (Emet ADR 0078).
fn subst_ty_kinds(ty: &Ty, map: &BTreeMap<usize, Kind>) -> Ty {
    if map.is_empty() {
        return ty.clone();
    }
    match ty {
        Ty::List(a) => Ty::List(Box::new(subst_ty_kinds(a, map))),
        Ty::Maybe(a) => Ty::Maybe(Box::new(subst_ty_kinds(a, map))),
        Ty::Lazy(a) => Ty::Lazy(Box::new(subst_ty_kinds(a, map))),
        Ty::Refined { var, base, pred } => Ty::Refined {
            var: var.clone(),
            base: Box::new(subst_ty_kinds(base, map)),
            pred: pred.clone(),
        },
        Ty::Eff(r, a) => Ty::Eff(r.clone(), Box::new(subst_ty_kinds(a, map))),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| subst_ty_kinds(x, map)).collect()),
        Ty::App(f, a) => Ty::App(
            Box::new(subst_ty_kinds(f, map)),
            Box::new(subst_ty_kinds(a, map)),
        ),
        Ty::Fun {
            multiplicity,
            param_name,
            param,
            effect,
            ret,
        } => Ty::Fun {
            multiplicity: *multiplicity,
            param_name: param_name.clone(),
            param: Box::new(subst_ty_kinds(param, map)),
            effect: effect.clone(),
            ret: Box::new(subst_ty_kinds(ret, map)),
        },
        Ty::SynApp { name, args } => Ty::SynApp {
            name: name.clone(),
            args: args.iter().map(|a| subst_ty_kinds(a, map)).collect(),
        },
        Ty::Forall { binders, body } => Ty::Forall {
            binders: binders
                .iter()
                .map(|(n, k)| (n.clone(), k.subst(map)))
                .collect(),
            body: Box::new(subst_ty_kinds(body, map)),
        },
        Ty::Lam { params, body } => Ty::Lam {
            params: params
                .iter()
                .map(|(n, k)| (n.clone(), k.subst(map)))
                .collect(),
            body: Box::new(subst_ty_kinds(body, map)),
        },
        Ty::Skolem {
            id,
            name,
            level,
            origin,
            kind,
        } => Ty::Skolem {
            id: *id,
            name: name.clone(),
            level: *level,
            origin: *origin,
            kind: kind.subst(map),
        },
        Ty::Meta { id, level, kind } => Ty::Meta {
            id: *id,
            level: *level,
            kind: kind.subst(map),
        },
        other => other.clone(),
    }
}

/// The scheme of the signature `ty`, whose variables have the kinds `var_kinds` that the
/// kind checker `kc` inferred. The kind variables left open in them are generalized at the
/// signature (Emet ADR 0078).
fn signature_scheme(
    kc: &KindChecker,
    ty: &TypeExpr,
    env: &TypeEnv,
    var_kinds: &BTreeMap<String, Kind>,
) -> Scheme {
    let var_kinds: BTreeMap<String, Kind> = var_kinds
        .iter()
        .map(|(n, k)| (n.clone(), kc.resolve(k)))
        .collect();
    let cx = LowerCx {
        kind_var_names: Some(&kc.kind_var_names),
        ..LowerCx::of_type(ty, env)
    };
    let lowered = lower_scheme_cx(ty, &cx);
    let mut kind_vars = kc.free_vars(&var_kinds.values().collect::<Vec<_>>());
    collect_ty_kind_vars(&lowered.ty, &mut kind_vars);
    for c in &lowered.constraints {
        for a in &c.args {
            collect_ty_kind_vars(a, &mut kind_vars);
        }
    }
    let mut dedup = Vec::new();
    for v in kind_vars {
        if !dedup.contains(&v) {
            dedup.push(v);
        }
    }
    Scheme {
        var_kinds,
        kind_vars: dedup,
        ..lowered
    }
}

fn lower_scheme_aliases(ty: &TypeExpr, type_synonyms: &BTreeMap<String, SynonymInfo>) -> Scheme {
    lower_scheme_cx(ty, &LowerCx::synonyms_only(type_synonyms))
}

fn lower_scheme_cx(ty: &TypeExpr, cx: &LowerCx<'_>) -> Scheme {
    let mut constraints = Vec::new();
    let mut cur = strip_prenex_foralls(ty);
    while let TypeExpr::Constrained {
        constraints: cs,
        ty: inner,
    } = cur
    {
        cur = strip_prenex_foralls(&inner.node);
        for c in cs {
            constraints.push(ClassConstraint {
                class_name: c.node.class_name.clone(),
                args: c.node.args.iter().map(|a| lower_ty(&a.node, cx)).collect(),
            });
        }
    }
    Scheme {
        var_kinds: BTreeMap::new(),
        kind_vars: Vec::new(),
        constraints,
        ty: lower_ty(cur, cx),
        literals: None,
    }
}

/// The type under the `forall`s at the head of a signature (Emet ADR 0076). Their
/// binders are quantified at the head of the scheme, as the free variables are.
fn strip_prenex_foralls(mut ty: &TypeExpr) -> &TypeExpr {
    while let TypeExpr::Forall { ty: inner, .. } = ty {
        ty = &inner.node;
    }
    ty
}

/// Applies the synonym `name` to `args` (Emet ADR 0076): with all its arguments it
/// expands, with more it expands and applies the result to the rest, and with fewer it
/// is the type operator `Ty::SynApp`.
fn apply_synonym(name: &str, syn: &SynonymInfo, mut args: Vec<Ty>) -> Ty {
    let arity = syn.params.len();
    if args.len() < arity {
        return Ty::SynApp {
            name: name.to_owned(),
            args,
        };
    }
    let rest = args.split_off(arity);
    let map: BTreeMap<String, Ty> = syn.param_names().into_iter().zip(args).collect();
    let mut acc = subst_ty(&syn.body, &map);
    for arg in rest {
        acc = app_ty(acc, arg);
    }
    acc
}

/// `f a`, in the normal form of the type checker: `List a`, `Maybe a`, `(x, a)` for
/// `__Tuple2 x a` and `x -> a` for `__Fun x a`.
fn app_ty(f: Ty, a: Ty) -> Ty {
    match f {
        Ty::Con(ref c) if c == "List" => Ty::List(Box::new(a)),
        Ty::Con(ref c) if c == "Maybe" => Ty::Maybe(Box::new(a)),
        Ty::App(head, first) => match head.as_ref() {
            Ty::Con(c) if c == "__Fun" => Ty::Fun {
                multiplicity: Multiplicity::Many,
                param_name: None,
                param: first,
                effect: EffRow::pure(),
                ret: Box::new(a),
            },
            Ty::Con(c) if c == "__Tuple2" => Ty::Tuple(vec![*first, a]),
            _ => Ty::App(Box::new(Ty::App(head, first)), Box::new(a)),
        },
        other => Ty::App(Box::new(other), Box::new(a)),
    }
}

/// The kind of a binder of `forall`: the annotation; else `Row` when the binder is a row
/// of the lowered body `lowered` (the tail of an effect row, or a row argument) and not a
/// type there (Emet ADR 0077); else the arrow kind of `*`s for the most arguments the
/// binder is applied to in `body` (Emet ADR 0076).
fn forall_binder_kind(
    binder: &TypeParam,
    body: &TypeExpr,
    lowered: &Ty,
    shared_kind_vars: Option<&BTreeMap<String, Kind>>,
    kind_vars: &mut BTreeMap<String, usize>,
) -> Kind {
    if let Some(k) = &binder.kind {
        return lower_kind_expr_with_shared(&k.node, shared_kind_vars, kind_vars);
    }
    let mut rows = BTreeSet::new();
    collect_free_row_vars(lowered, &mut rows);
    let mut tys = BTreeSet::new();
    collect_free_vars(lowered, &mut tys);
    if rows.contains(&binder.name) && !tys.contains(&binder.name) {
        return Kind::Row;
    }
    let uses = binder_uses(&binder.name, body);
    let mut kind = Kind::Star;
    for _ in 0..uses.max_args {
        kind = Kind::Arrow(Box::new(Kind::Star), Box::new(kind));
    }
    kind
}

/// Lowers a kind annotation using `shared` kind variables from the enclosing signature when
/// present, falling back to `kind_vars` (Emet ADR 0078).
fn lower_kind_expr_with_shared(
    ke: &KindExpr,
    shared: Option<&BTreeMap<String, Kind>>,
    kind_vars: &mut BTreeMap<String, usize>,
) -> Kind {
    match ke {
        KindExpr::Star => Kind::Star,
        KindExpr::Value(name) => Kind::Value(name.clone()),
        KindExpr::Arrow(l, r) => Kind::Arrow(
            Box::new(lower_kind_expr_with_shared(&l.node, shared, kind_vars)),
            Box::new(lower_kind_expr_with_shared(&r.node, shared, kind_vars)),
        ),
        KindExpr::Row => Kind::Row,
        KindExpr::Var(name) => {
            if let Some(k) = shared.and_then(|s| s.get(name)) {
                return k.clone();
            }
            let next = kind_vars.len();
            Kind::Var(*kind_vars.entry(name.clone()).or_insert(next))
        }
    }
}

/// How the type variable `name` is used in `ty`, outside the binders that shadow it.
#[derive(Default)]
struct BinderUses {
    as_type: bool,
    as_row: bool,
    max_args: usize,
}

fn binder_uses(name: &str, ty: &TypeExpr) -> BinderUses {
    let mut uses = BinderUses::default();
    collect_binder_uses(name, ty, &mut uses);
    uses
}

fn collect_binder_uses_row(name: &str, row: &EffectRowExpr, uses: &mut BinderUses) {
    if row.tail.as_ref().is_some_and(|t| t.node == name) {
        uses.as_row = true;
    }
    for e in &row.effects {
        collect_binder_uses(name, &e.node, uses);
    }
}

fn collect_binder_uses(name: &str, ty: &TypeExpr, uses: &mut BinderUses) {
    match ty {
        TypeExpr::Var(v) if v == name => uses.as_type = true,
        TypeExpr::App(..) => {
            let (head, args) = {
                let mut args = Vec::new();
                let mut cur = ty;
                while let TypeExpr::App(f, a) = cur {
                    args.push(a.as_ref());
                    cur = &f.node;
                }
                (cur, args)
            };
            if matches!(head, TypeExpr::Var(v) if v == name) {
                uses.as_type = true;
                uses.max_args = uses.max_args.max(args.len());
            } else {
                collect_binder_uses(name, head, uses);
            }
            for a in args {
                collect_binder_uses(name, &a.node, uses);
            }
        }
        TypeExpr::Tuple(xs) => {
            for x in xs {
                collect_binder_uses(name, &x.node, uses);
            }
        }
        TypeExpr::Fun {
            param, effect, ret, ..
        }
        | TypeExpr::DepFun {
            param, effect, ret, ..
        } => {
            collect_binder_uses(name, &param.node, uses);
            if let Some(row) = effect {
                collect_binder_uses_row(name, row, uses);
            }
            collect_binder_uses(name, &ret.node, uses);
        }
        TypeExpr::EffectAnnotated { effect, ty } => {
            collect_binder_uses_row(name, effect, uses);
            collect_binder_uses(name, &ty.node, uses);
        }
        TypeExpr::Constrained { constraints, ty } => {
            for c in constraints {
                for a in &c.node.args {
                    collect_binder_uses(name, &a.node, uses);
                }
            }
            collect_binder_uses(name, &ty.node, uses);
        }
        TypeExpr::Refined { base, .. } | TypeExpr::Lazy(base) => {
            collect_binder_uses(name, &base.node, uses);
        }
        TypeExpr::Arith { lhs, rhs, .. } => {
            collect_binder_uses(name, &lhs.node, uses);
            collect_binder_uses(name, &rhs.node, uses);
        }
        TypeExpr::Forall { binders, ty } => {
            if !binders.iter().any(|b| b.name == name) {
                collect_binder_uses(name, &ty.node, uses);
            }
        }
        TypeExpr::RowArg(row) => collect_binder_uses_row(name, row, uses),
        TypeExpr::Record { fields, tail } => {
            for (_, t) in fields {
                collect_binder_uses(name, &t.node, uses);
            }
            if tail.as_ref().is_some_and(|t| t.node == name) {
                uses.as_row = true;
            }
        }
        TypeExpr::Unit
        | TypeExpr::Con(_)
        | TypeExpr::QualifiedCon(_)
        | TypeExpr::Var(_)
        | TypeExpr::IntLit(_)
        | TypeExpr::Lit(_) => {}
    }
}

/// The constraints of `written`, a signature in a standard module, or those of `exported`,
/// the text of a signature that a reference uses.
#[cfg(test)]
pub(crate) fn signature_constraints(
    written: Option<&TypeExpr>,
    exported: &str,
) -> Vec<ClassConstraint> {
    let aliases = BTreeMap::new();
    match written {
        Some(ty) => lower_scheme_aliases(ty, &aliases).constraints,
        None => stdlib_scheme_aliases(exported, &aliases).constraints,
    }
}

/// The constraints of the method `name` for a reference without a module.
#[cfg(test)]
pub(crate) fn prelude_constraints(name: &str) -> Option<Vec<ClassConstraint>> {
    let env = TypeEnv::new(None);
    Some(env.base.builtin_sigs.get(name)?.constraints.clone())
}

fn stdlib_scheme(sig_str: &str, env: &TypeEnv) -> Scheme {
    stdlib_scheme_aliases(sig_str, &env.type_synonyms)
}

fn stdlib_scheme_aliases(sig_str: &str, type_synonyms: &BTreeMap<String, SynonymInfo>) -> Scheme {
    use std::sync::OnceLock;
    static PARSED_CACHE: OnceLock<BTreeMap<String, TypeExpr>> = OnceLock::new();
    let cache = PARSED_CACHE.get_or_init(|| {
        let sigs: Vec<&str> = crate::stdlib::all_exported_signatures()
            .iter()
            .map(|spec| spec.signature)
            .collect();
        parse_stdlib_signatures(&sigs, &mut |src: &str, bag: &mut DiagnosticBag| {
            parse_module("<stdlib>", src, bag)
        })
    });
    if let Some(ty_expr) = cache.get(sig_str) {
        return lower_scheme_aliases(ty_expr, type_synonyms);
    }
    let src = format!("_std :: {sig_str}\n");
    let mut bag = DiagnosticBag::new();
    if let Some(m) = parse_module("<stdlib>", &src, &mut bag)
        && let Some(Decl::TypeSig { ty, .. }) = m.decls.first().map(|d| &d.node)
    {
        return lower_scheme_aliases(&ty.node, type_synonyms);
    }
    Scheme {
        var_kinds: BTreeMap::new(),
        kind_vars: Vec::new(),
        constraints: Vec::new(),
        ty: Ty::Unit,
        literals: None,
    }
}

/// Parses the given type signatures into a cache keyed by the signature text.
///
/// The distinct signatures are joined into one source of `_std<i> :: <sig>`
/// lines and parsed once (Emet ADR 0138). When that parse reports any
/// diagnostic or misses a `_std<i>` declaration, every signature is parsed on
/// its own instead, so the cache equals the one built one by one.
fn parse_stdlib_signatures<P>(sigs: &[&str], parse: &mut P) -> BTreeMap<String, TypeExpr>
where
    P: FnMut(&str, &mut DiagnosticBag) -> Option<Module>,
{
    let distinct: Vec<&str> = sigs.iter().fold(Vec::new(), |mut acc, sig| {
        if !acc.contains(sig) {
            acc.push(*sig);
        }
        acc
    });
    if distinct.is_empty() {
        return BTreeMap::new();
    }
    parse_stdlib_signatures_joined(&distinct, parse).unwrap_or_else(|| {
        distinct
            .iter()
            .filter_map(|sig| {
                parse_stdlib_signature_alone(sig, parse).map(|ty| ((*sig).to_owned(), ty))
            })
            .collect()
    })
}

fn parse_stdlib_signatures_joined<P>(
    distinct: &[&str],
    parse: &mut P,
) -> Option<BTreeMap<String, TypeExpr>>
where
    P: FnMut(&str, &mut DiagnosticBag) -> Option<Module>,
{
    let src: String = distinct
        .iter()
        .enumerate()
        .map(|(i, sig)| format!("_std{} :: {sig}\n", i + 1))
        .collect();
    let mut bag = DiagnosticBag::new();
    let module = parse(&src, &mut bag)?;
    if !bag.resolve().is_empty() {
        return None;
    }
    let by_name: BTreeMap<&str, &TypeExpr> = module
        .decls
        .iter()
        .filter_map(|d| match &d.node {
            Decl::TypeSig { name, ty, .. } => Some((name.as_str(), &ty.node)),
            _ => None,
        })
        .collect();
    distinct
        .iter()
        .enumerate()
        .map(|(i, sig)| {
            by_name
                .get(format!("_std{}", i + 1).as_str())
                .map(|ty| ((*sig).to_owned(), (*ty).clone()))
        })
        .collect()
}

fn parse_stdlib_signature_alone<P>(sig: &str, parse: &mut P) -> Option<TypeExpr>
where
    P: FnMut(&str, &mut DiagnosticBag) -> Option<Module>,
{
    let src = format!("_std :: {sig}\n");
    let mut bag = DiagnosticBag::new();
    let module = parse(&src, &mut bag)?;
    match module.decls.first().map(|d| &d.node) {
        Some(Decl::TypeSig { ty, .. }) => Some(ty.node.clone()),
        _ => None,
    }
}

fn subst_record_row_ty(
    row: &RecordRow,
    map: &BTreeMap<String, Ty>,
    row_map: &BTreeMap<String, EffRow>,
) -> RecordRow {
    let mut fields: BTreeMap<String, Ty> = row
        .fields
        .iter()
        .map(|(k, v)| (k.clone(), subst_ty_with_rows(v, map, row_map)))
        .collect();
    let tail = match &row.tail {
        RowTail::Var(v) => match map.get(v) {
            Some(Ty::RecordRow(rep)) => {
                for (k, fv) in &rep.fields {
                    fields.entry(k.clone()).or_insert_with(|| fv.clone());
                }
                rep.tail.clone()
            }
            Some(Ty::Row(r)) if r.effects.is_empty() => r.tail.clone(),
            _ => match row_map.get(v) {
                Some(r) if r.effects.is_empty() => r.tail.clone(),
                _ => RowTail::Var(v.clone()),
            },
        },
        other => other.clone(),
    };
    RecordRow { fields, tail }
}

fn subst_row_ty(
    row: &EffRow,
    map: &BTreeMap<String, Ty>,
    row_map: &BTreeMap<String, EffRow>,
) -> EffRow {
    let mut effects: Vec<Ty> = row.effects.iter().map(|e| subst_ty(e, map)).collect();
    let tail = match &row.tail {
        RowTail::Var(v) => {
            // A row variable is replaced by a row of `row_map`, or by a row argument of
            // `map` (Emet ADR 0077).
            let rep = row_map.get(v).or_else(|| match map.get(v) {
                Some(Ty::Row(r)) => Some(r),
                _ => None,
            });
            if let Some(rep) = rep {
                for e in &rep.effects {
                    if !effects.contains(e) {
                        effects.push(e.clone());
                    }
                }
                rep.tail.clone()
            } else {
                RowTail::Var(v.clone())
            }
        }
        other => other.clone(),
    };
    EffRow { effects, tail }
}

fn subst_ty_with_rows(
    ty: &Ty,
    map: &BTreeMap<String, Ty>,
    row_map: &BTreeMap<String, EffRow>,
) -> Ty {
    match ty {
        Ty::Var(v) => map.get(v).cloned().unwrap_or_else(|| ty.clone()),
        Ty::List(a) => Ty::List(Box::new(subst_ty_with_rows(a, map, row_map))),
        Ty::Maybe(a) => Ty::Maybe(Box::new(subst_ty_with_rows(a, map, row_map))),
        Ty::Tuple(xs) => Ty::Tuple(
            xs.iter()
                .map(|x| subst_ty_with_rows(x, map, row_map))
                .collect(),
        ),
        Ty::Fun {
            multiplicity,
            param_name,
            param,
            effect,
            ret,
        } => Ty::Fun {
            multiplicity: *multiplicity,
            param_name: param_name.clone(),
            param: Box::new(subst_ty_with_rows(param, map, row_map)),
            effect: subst_row_ty(effect, map, row_map),
            ret: Box::new(subst_ty_with_rows(ret, map, row_map)),
        },
        Ty::Eff(eff, inner) => Ty::Eff(
            subst_row_ty(eff, map, row_map),
            Box::new(subst_ty_with_rows(inner, map, row_map)),
        ),
        Ty::Lazy(inner) => Ty::Lazy(Box::new(subst_ty_with_rows(inner, map, row_map))),
        Ty::App(f, a) => Ty::App(
            Box::new(subst_ty_with_rows(f, map, row_map)),
            Box::new(subst_ty_with_rows(a, map, row_map)),
        ),
        Ty::Refined { var, base, pred } => {
            let mut next_pred = (**pred).clone();
            for (k, v) in map {
                if k != var
                    && let Some(lin) = ty_to_lin_expr(v)
                {
                    next_pred = next_pred.substitute_var(k, &lin);
                }
            }
            Ty::Refined {
                var: var.clone(),
                base: Box::new(subst_ty_with_rows(base, map, row_map)),
                pred: Box::new(next_pred),
            }
        }
        Ty::Arith(op, l, r) => Ty::Arith(
            *op,
            Box::new(subst_ty_with_rows(l, map, row_map)),
            Box::new(subst_ty_with_rows(r, map, row_map)),
        ),
        Ty::Forall { binders, body } => {
            let names: Vec<String> = binders.iter().map(|(n, _)| n.clone()).collect();
            let (names, body) = subst_under_binders(&names, body, map, row_map);
            Ty::Forall {
                binders: names
                    .into_iter()
                    .zip(binders.iter().map(|(_, k)| k.clone()))
                    .collect(),
                body: Box::new(body),
            }
        }
        Ty::Lam { params, body } => {
            let names: Vec<String> = params.iter().map(|(n, _)| n.clone()).collect();
            let (names, body) = subst_under_binders(&names, body, map, row_map);
            Ty::Lam {
                params: names
                    .into_iter()
                    .zip(params.iter().map(|(_, k)| k.clone()))
                    .collect(),
                body: Box::new(body),
            }
        }
        Ty::SynApp { name, args } => Ty::SynApp {
            name: name.clone(),
            args: args
                .iter()
                .map(|a| subst_ty_with_rows(a, map, row_map))
                .collect(),
        },
        Ty::Row(row) => Ty::row(subst_row_ty(row, map, row_map)),
        Ty::RecordRow(row) => Ty::RecordRow(subst_record_row_ty(row, map, row_map)),
        other => other.clone(),
    }
}

/// Substitutes `map` and `row_map` in `body` under the binders `names` (Emet ADR 0076):
/// the bound names are not replaced, and a binder that a replacement mentions is renamed,
/// so that no free variable of a replacement is captured. Returns the binders and the body.
fn subst_under_binders(
    names: &[String],
    body: &Ty,
    map: &BTreeMap<String, Ty>,
    row_map: &BTreeMap<String, EffRow>,
) -> (Vec<String>, Ty) {
    let mut inner_map = map.clone();
    let mut inner_rows = row_map.clone();
    for n in names {
        inner_map.remove(n);
        inner_rows.remove(n);
    }
    if inner_map.is_empty() && inner_rows.is_empty() {
        return (names.to_vec(), body.clone());
    }
    let mut free = BTreeSet::new();
    for t in inner_map.values() {
        collect_free_vars(t, &mut free);
        collect_free_row_vars(t, &mut free);
    }
    for r in inner_rows.values() {
        for e in &r.effects {
            collect_free_vars(e, &mut free);
        }
        if let RowTail::Var(v) = &r.tail {
            free.insert(v.clone());
        }
    }
    let mut out = Vec::with_capacity(names.len());
    for n in names {
        if free.contains(n) {
            let mut fresh = format!("{n}'");
            while free.contains(&fresh) || names.contains(&fresh) {
                fresh.push('\'');
            }
            inner_map.insert(n.clone(), Ty::Var(fresh.clone()));
            inner_rows.insert(
                n.clone(),
                EffRow {
                    effects: Vec::new(),
                    tail: RowTail::Var(fresh.clone()),
                },
            );
            out.push(fresh);
        } else {
            out.push(n.clone());
        }
    }
    (out, subst_ty_with_rows(body, &inner_map, &inner_rows))
}

fn subst_ty(ty: &Ty, map: &BTreeMap<String, Ty>) -> Ty {
    subst_ty_with_rows(ty, map, &BTreeMap::new())
}

/// Substitutes `map` in the elements of `row`, and at its tail a row skolem whose
/// replacement is a row argument (Emet ADR 0077).
fn subst_skolem_row(row: &EffRow, map: &BTreeMap<usize, Ty>) -> EffRow {
    let mut effects: Vec<Ty> = row.effects.iter().map(|e| subst_skolem(e, map)).collect();
    let tail = match &row.tail {
        RowTail::Skolem { id, .. } => match map.get(id) {
            Some(Ty::Row(rep)) => {
                for e in &rep.effects {
                    if !effects.contains(e) {
                        effects.push(e.clone());
                    }
                }
                rep.tail.clone()
            }
            _ => row.tail.clone(),
        },
        other => other.clone(),
    };
    EffRow { effects, tail }
}

fn subst_skolem(ty: &Ty, map: &BTreeMap<usize, Ty>) -> Ty {
    match ty {
        Ty::Skolem { id, .. } => map.get(id).cloned().unwrap_or_else(|| ty.clone()),
        Ty::List(a) => Ty::List(Box::new(subst_skolem(a, map))),
        Ty::Maybe(a) => Ty::Maybe(Box::new(subst_skolem(a, map))),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| subst_skolem(x, map)).collect()),
        Ty::Fun {
            multiplicity,
            param_name,
            param,
            effect,
            ret,
        } => Ty::Fun {
            multiplicity: *multiplicity,
            param_name: param_name.clone(),
            param: Box::new(subst_skolem(param, map)),
            effect: subst_skolem_row(effect, map),
            ret: Box::new(subst_skolem(ret, map)),
        },
        Ty::Eff(eff, inner) => Ty::Eff(
            subst_skolem_row(eff, map),
            Box::new(subst_skolem(inner, map)),
        ),
        Ty::Lazy(inner) => Ty::Lazy(Box::new(subst_skolem(inner, map))),
        Ty::App(f, a) => Ty::App(
            Box::new(subst_skolem(f, map)),
            Box::new(subst_skolem(a, map)),
        ),
        Ty::Refined { var, base, pred } => Ty::Refined {
            var: var.clone(),
            base: Box::new(subst_skolem(base, map)),
            pred: pred.clone(),
        },
        Ty::Arith(op, l, r) => Ty::Arith(
            *op,
            Box::new(subst_skolem(l, map)),
            Box::new(subst_skolem(r, map)),
        ),
        Ty::Forall { binders, body } => Ty::Forall {
            binders: binders.clone(),
            body: Box::new(subst_skolem(body, map)),
        },
        Ty::Lam { params, body } => Ty::Lam {
            params: params.clone(),
            body: Box::new(subst_skolem(body, map)),
        },
        Ty::SynApp { name, args } => Ty::SynApp {
            name: name.clone(),
            args: args.iter().map(|a| subst_skolem(a, map)).collect(),
        },
        Ty::Row(row) => Ty::row(subst_skolem_row(row, map)),
        Ty::RecordRow(row) => Ty::RecordRow(RecordRow {
            fields: row
                .fields
                .iter()
                .map(|(k, v)| (k.clone(), subst_skolem(v, map)))
                .collect(),
            tail: row.tail.clone(),
        }),
        other => other.clone(),
    }
}

fn collect_free_vars(ty: &Ty, out: &mut BTreeSet<String>) {
    match ty {
        Ty::Var(v) => {
            out.insert(v.clone());
        }
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) => collect_free_vars(a, out),
        Ty::Tuple(xs) => {
            for x in xs {
                collect_free_vars(x, out);
            }
        }
        Ty::Fun {
            param_name,
            param,
            effect,
            ret,
            ..
        } => {
            collect_free_vars(param, out);
            // The effect of `(x :: T) -> <E x> U` happens after application, so
            // `x` is bound there as well as in `U` (ADR 0064).
            let mut inner = BTreeSet::new();
            for e in &effect.effects {
                collect_free_vars(e, &mut inner);
            }
            collect_free_vars(ret, &mut inner);
            if let Some(p) = param_name {
                inner.remove(p);
            }
            out.extend(inner);
        }
        Ty::Eff(eff, inner) => {
            for e in &eff.effects {
                collect_free_vars(e, out);
            }
            collect_free_vars(inner, out);
        }
        Ty::App(f, a) | Ty::Arith(_, f, a) => {
            collect_free_vars(f, out);
            collect_free_vars(a, out);
        }
        Ty::Refined { base, .. } => collect_free_vars(base, out),
        Ty::Forall { binders, body } => {
            let mut inner = BTreeSet::new();
            collect_free_vars(body, &mut inner);
            for (b, _) in binders {
                inner.remove(b);
            }
            out.extend(inner);
        }
        Ty::Lam { params, body } => {
            let mut inner = BTreeSet::new();
            collect_free_vars(body, &mut inner);
            for (p, _) in params {
                inner.remove(p);
            }
            out.extend(inner);
        }
        Ty::SynApp { args, .. } => {
            for a in args {
                collect_free_vars(a, out);
            }
        }
        Ty::Row(row) => {
            for e in &row.effects {
                collect_free_vars(e, out);
            }
        }
        Ty::RecordRow(row) => {
            for v in row.fields.values() {
                collect_free_vars(v, out);
            }
        }
        _ => {}
    }
}

fn collect_free_row_vars(ty: &Ty, out: &mut BTreeSet<String>) {
    match ty {
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) => collect_free_row_vars(a, out),
        Ty::Tuple(xs) => {
            for x in xs {
                collect_free_row_vars(x, out);
            }
        }
        Ty::Fun {
            param, effect, ret, ..
        } => {
            collect_free_row_vars(param, out);
            if let RowTail::Var(v) = &effect.tail {
                out.insert(v.clone());
            }
            collect_free_row_vars(ret, out);
        }
        Ty::Eff(eff, inner) => {
            if let RowTail::Var(v) = &eff.tail {
                out.insert(v.clone());
            }
            collect_free_row_vars(inner, out);
        }
        Ty::App(f, a) | Ty::Arith(_, f, a) => {
            collect_free_row_vars(f, out);
            collect_free_row_vars(a, out);
        }
        Ty::Refined { base, .. } => collect_free_row_vars(base, out),
        Ty::Forall { binders, body } => {
            let mut inner = BTreeSet::new();
            collect_free_row_vars(body, &mut inner);
            for (b, _) in binders {
                inner.remove(b);
            }
            out.extend(inner);
        }
        Ty::Lam { params, body } => {
            let mut inner = BTreeSet::new();
            collect_free_row_vars(body, &mut inner);
            for (p, _) in params {
                inner.remove(p);
            }
            out.extend(inner);
        }
        Ty::SynApp { args, .. } => {
            for a in args {
                collect_free_row_vars(a, out);
            }
        }
        Ty::Row(row) => {
            if let RowTail::Var(v) = &row.tail {
                out.insert(v.clone());
            }
            for e in &row.effects {
                collect_free_row_vars(e, out);
            }
        }
        Ty::RecordRow(row) => {
            if let RowTail::Var(v) = &row.tail {
                out.insert(v.clone());
            }
            for v in row.fields.values() {
                collect_free_row_vars(v, out);
            }
        }
        _ => {}
    }
}

// ============================================================================
// Type Unification, Constraints, and Bidirectional Inference
// ============================================================================

#[derive(Debug, Clone)]
struct PendingClassObligation {
    constraint: ClassConstraint,
    span: ByteRange,
}

#[derive(Debug, Clone)]
struct PendingIndexObligation {
    lhs: Ty,
    rhs: Ty,
    assumptions: Vec<Pred>,
    span: ByteRange,
}

#[derive(Clone)]
struct ScopeEnv<'a> {
    base_builtins: &'a BTreeMap<String, Scheme>,
    builtins: &'a BTreeMap<String, Scheme>,
    tops: &'a BTreeMap<String, Scheme>,
    locals: BTreeMap<String, Scheme>,
    /// Local names bound to a dependent parameter that labels effects (ADR 0064).
    dep_labels: BTreeSet<String>,
}

impl<'a> ScopeEnv<'a> {
    fn new(
        base_builtins: &'a BTreeMap<String, Scheme>,
        builtins: &'a BTreeMap<String, Scheme>,
        tops: &'a BTreeMap<String, Scheme>,
    ) -> Self {
        Self {
            base_builtins,
            builtins,
            tops,
            locals: BTreeMap::new(),
            dep_labels: BTreeSet::new(),
        }
    }

    fn get(&self, name: &str) -> Option<&Scheme> {
        self.locals
            .get(name)
            .or_else(|| self.tops.get(name))
            .or_else(|| self.builtins.get(name))
            .or_else(|| self.base_builtins.get(name))
    }

    fn contains_key(&self, name: &str) -> bool {
        self.locals.contains_key(name)
            || self.tops.contains_key(name)
            || self.builtins.contains_key(name)
            || self.base_builtins.contains_key(name)
    }

    fn insert(&mut self, name: String, scheme: Scheme) -> Option<Scheme> {
        self.dep_labels.remove(&name);
        self.locals.insert(name, scheme)
    }
}

pub(crate) fn ty_has_meta(ty: &Ty) -> bool {
    match ty {
        Ty::Meta { .. } => true,
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => ty_has_meta(a),
        Ty::Tuple(xs) => xs.iter().any(ty_has_meta),
        Ty::Fun {
            param, effect, ret, ..
        } => {
            ty_has_meta(param)
                || matches!(effect.tail, RowTail::Meta { .. })
                || effect.effects.iter().any(ty_has_meta)
                || ty_has_meta(ret)
        }
        Ty::Eff(eff, inner) => {
            matches!(eff.tail, RowTail::Meta { .. })
                || eff.effects.iter().any(ty_has_meta)
                || ty_has_meta(inner)
        }
        Ty::App(f, a) | Ty::Arith(_, f, a) => ty_has_meta(f) || ty_has_meta(a),
        Ty::Forall { body, .. } | Ty::Lam { body, .. } => ty_has_meta(body),
        Ty::SynApp { args, .. } => args.iter().any(ty_has_meta),
        Ty::Row(row) => {
            matches!(row.tail, RowTail::Meta { .. }) || row.effects.iter().any(ty_has_meta)
        }
        Ty::RecordRow(row) => {
            matches!(row.tail, RowTail::Meta { .. }) || row.fields.values().any(ty_has_meta)
        }
        _ => false,
    }
}

/// Whether the type expression `ty` has `forall` anywhere (Emet ADR 0076).
fn type_expr_has_forall(ty: &TypeExpr) -> bool {
    let row = |r: &EffectRowExpr| r.effects.iter().any(|e| type_expr_has_forall(&e.node));
    match ty {
        TypeExpr::Forall { .. } => true,
        TypeExpr::App(f, a) => type_expr_has_forall(&f.node) || type_expr_has_forall(&a.node),
        TypeExpr::Tuple(xs) => xs.iter().any(|x| type_expr_has_forall(&x.node)),
        TypeExpr::Fun {
            param, effect, ret, ..
        }
        | TypeExpr::DepFun {
            param, effect, ret, ..
        } => {
            type_expr_has_forall(&param.node)
                || effect.as_ref().is_some_and(row)
                || type_expr_has_forall(&ret.node)
        }
        TypeExpr::EffectAnnotated { effect, ty } => row(effect) || type_expr_has_forall(&ty.node),
        TypeExpr::RowArg(r) => row(r),
        TypeExpr::Record { fields, .. } => {
            fields.iter().any(|(_, t)| type_expr_has_forall(&t.node))
        }
        TypeExpr::Constrained { ty: t, .. }
        | TypeExpr::Refined { base: t, .. }
        | TypeExpr::Lazy(t) => type_expr_has_forall(&t.node),
        TypeExpr::Arith { lhs, rhs, .. } => {
            type_expr_has_forall(&lhs.node) || type_expr_has_forall(&rhs.node)
        }
        TypeExpr::Unit
        | TypeExpr::Con(_)
        | TypeExpr::QualifiedCon(_)
        | TypeExpr::Var(_)
        | TypeExpr::IntLit(_)
        | TypeExpr::Lit(_) => false,
    }
}

/// Whether `ty` has a row argument (Emet ADR 0077).
fn ty_has_row_arg(ty: &Ty) -> bool {
    match ty {
        Ty::Row(_) | Ty::RecordRow(_) => true,
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => ty_has_row_arg(a),
        Ty::Tuple(xs) => xs.iter().any(ty_has_row_arg),
        Ty::Fun { param, ret, .. } => ty_has_row_arg(param) || ty_has_row_arg(ret),
        Ty::Eff(_, inner) => ty_has_row_arg(inner),
        Ty::App(f, a) => ty_has_row_arg(f) || ty_has_row_arg(a),
        Ty::SynApp { args, .. } => args.iter().any(ty_has_row_arg),
        _ => false,
    }
}

/// Whether `ty` has an unapplied synonym or a type-level function (Emet ADR 0076).
fn ty_has_type_operator(ty: &Ty) -> bool {
    match ty {
        Ty::SynApp { .. } | Ty::Lam { .. } => true,
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => {
            ty_has_type_operator(a)
        }
        Ty::Tuple(xs) => xs.iter().any(ty_has_type_operator),
        Ty::Fun { param, ret, .. } => ty_has_type_operator(param) || ty_has_type_operator(ret),
        Ty::App(f, a) => ty_has_type_operator(f) || ty_has_type_operator(a),
        Ty::Forall { body, .. } => ty_has_type_operator(body),
        _ => false,
    }
}

/// Whether `ty` is a skolem of `forall` made at a level greater than `level` (Emet ADR 0076).
fn is_inner_forall_skolem(ty: &Ty, level: usize) -> bool {
    matches!(
        ty,
        Ty::Skolem {
            level: l,
            origin: SkolemOrigin::Forall,
            ..
        } if *l > level
    )
}

/// Whether `ty` has a `forall` type anywhere (Emet ADR 0076).
fn ty_has_forall(ty: &Ty) -> bool {
    match ty {
        Ty::Forall { .. } => true,
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => ty_has_forall(a),
        Ty::Tuple(xs) => xs.iter().any(ty_has_forall),
        Ty::Fun {
            param, effect, ret, ..
        } => ty_has_forall(param) || effect.effects.iter().any(ty_has_forall) || ty_has_forall(ret),
        Ty::Eff(eff, inner) => eff.effects.iter().any(ty_has_forall) || ty_has_forall(inner),
        Ty::App(f, a) | Ty::Arith(_, f, a) => ty_has_forall(f) || ty_has_forall(a),
        Ty::Lam { body, .. } => ty_has_forall(body),
        Ty::SynApp { args, .. } => args.iter().any(ty_has_forall),
        Ty::Row(row) => row.effects.iter().any(ty_has_forall),
        _ => false,
    }
}

/// The head and the arguments of the type application `ty`, from the first argument.
fn app_spine(ty: &Ty) -> (&Ty, Vec<&Ty>) {
    let mut args = Vec::new();
    let mut cur = ty;
    while let Ty::App(f, a) = cur {
        args.push(a.as_ref());
        cur = f;
    }
    args.reverse();
    (cur, args)
}

/// The η-reduced form of `\params. body` (Emet ADR 0076): `\x. g x` is `g` when `x` is
/// not free in `g`.
fn eta_reduce_lam(mut params: Vec<(String, Kind)>, mut body: Ty) -> Ty {
    while let Some((last, _)) = params.last() {
        let Some((head, arg)) = decompose_app(&body) else {
            break;
        };
        // The parameter itself: a type variable, or the row `<|p>` (Emet ADR 0077).
        let is_param = match &arg {
            Ty::Var(v) => v == last,
            Ty::Row(EffRow {
                effects,
                tail: RowTail::Var(v),
            }) => effects.is_empty() && v == last,
            _ => false,
        };
        if !is_param {
            break;
        }
        let mut free = BTreeSet::new();
        collect_free_vars(&head, &mut free);
        collect_free_row_vars(&head, &mut free);
        if free.contains(last) {
            break;
        }
        params.pop();
        body = head;
    }
    if params.is_empty() {
        body
    } else {
        Ty::Lam {
            params,
            body: Box::new(body),
        }
    }
}

/// The name in `handler_spans` of the use of `resume`, which a clause of a handler handles.
/// The name of an effect starts with a capital letter.
const RESUME: &str = "resume";

struct TypeEngine<'a> {
    file: &'a str,
    source: &'a str,
    env: &'a TypeEnv,
    bag: &'a mut DiagnosticBag,
    metas: Vec<Option<Ty>>,
    row_metas: Vec<Option<EffRow>>,
    record_row_metas: BTreeMap<usize, RecordRow>,
    /// The labels that each row inference variable and each row skolem lacks (Emet ADR 0149).
    row_lacks: BTreeMap<usize, BTreeSet<String>>,
    skolem_lacks: BTreeMap<usize, BTreeSet<String>>,
    /// Projections from a value whose type was not known when they were checked.
    pending_projections: Vec<PendingProjection>,
    /// The number of errors before this function was checked.
    errors_before: usize,
    next_skolem: usize,
    pending_classes: Vec<PendingClassObligation>,
    /// The constraints in the signatures of the function and of its local functions.
    assumed_classes: Vec<ClassConstraint>,
    /// The inference variables of the last local function that was generalized.
    generalized_vars: BTreeMap<usize, Ty>,
    /// The type variables of these signatures, with the names of the functions.
    signature_vars: BTreeMap<usize, String>,
    /// The type variables of these signatures for which a literal can stand, with the
    /// functions and the names there (Emet ADR 0146).
    literal_vars: BTreeMap<usize, LiteralVar>,
    /// The types of the references to functions that may have literals for them.
    pending_literals: Vec<(ByteRange, LiteralVar, Ty)>,
    /// Constrained scheme instantiations awaiting resolution (Emet ADR 0054).
    pending_calls: Vec<(ByteRange, BTreeMap<String, Ty>)>,
    /// The references to the standard library, by their last name (Emet ADR 0156).
    standard_refs: BTreeMap<ByteRange, String>,
    /// The operand types of `++`, resolved when the function group is checked
    /// (Emet ADR 0157).
    pending_appends: Vec<(ByteRange, Ty)>,
    /// The instantiations of generalized `where` functions (Emet ADR 0157).
    pending_locals: Vec<(ByteRange, LocalInstance)>,
    /// The type variables of each generalized `where` function, by its name, with the
    /// names they have in a [`LocalInstance`] (Emet ADR 0157).
    generalized_locals: BTreeMap<String, BTreeMap<String, String>>,
    /// The names of the inference variables that a `where` function generalized
    /// (Emet ADR 0157).
    named_metas: BTreeMap<usize, String>,
    resolved_class_sites: ResolvedClassSites,
    /// The types of the numbers (Emet ADR 0144).
    numbers: PendingNumbers,
    /// The type that the application being checked should have (Emet ADR 0146).
    expected_result: Option<floats::ExpectedResult>,
    /// The types that have to be types of Haskell, from the references to names whose type
    /// variables stand for them (Emet ADR 0153).
    pending_haskell_args: Vec<PendingHaskellArg>,
    /// The type variables of the signature that stand for a type of Haskell.
    haskell_skolems: BTreeSet<usize>,
    /// Inference variables that became the type variables of a local or top-level function
    /// without a signature, and whether each one stands for a type of Haskell (Emet ADR 0153).
    generalized_metas: BTreeMap<usize, bool>,
    /// The ranges of the applications, and of the type mismatches found so far.
    application_spans: Vec<ByteRange>,
    mismatch_spans: Vec<ByteRange>,
    /// The arguments of Haskell functions and constructors (Emet ADR 0142).
    haskell_args: BTreeSet<ByteRange>,
    /// The bodies of the lambda expressions, the bodies of the handlers with the handled
    /// effects, the clauses of the handlers with [`RESUME`], and the uses of `resume`, which
    /// decide whether an argument may have an effect.
    lambda_spans: Vec<ByteRange>,
    handler_spans: Vec<(ByteRange, BTreeSet<String>)>,
    resume_spans: Vec<ByteRange>,
    /// Row inference variables that a caller of a function without a signature chooses.
    generalized_rows: BTreeSet<usize>,
    pending_indices: Vec<PendingIndexObligation>,
    numeric_metas: BTreeSet<usize>,
    case_scrutinees: BTreeMap<ByteRange, TypeExpr>,
    recorded_local_tys: Vec<(ByteRange, String, Ty)>,
    resume_ty: Option<Ty>,
    locally_handled_effects: BTreeSet<String>,
    effect_sites: Vec<(ByteRange, EffRow, BTreeSet<String>)>,
    pending_effect_labels: Vec<(ByteRange, Ty)>,
    all_handled_effects: BTreeSet<String>,
    /// Dependent parameters in effect at the effect site being compared (ADR 0069).
    effect_dep_labels: BTreeSet<String>,
    /// Fresh names given to dependent parameters of function values (ADR 0064 I4, ADR 0069).
    fresh_dep_labels: BTreeSet<String>,
    /// The depth of the skolemizations of `forall` around the expression being checked
    /// (Emet ADR 0076).
    level: usize,
    /// Applications of inference variables to skolems of `forall` that neither the Miller
    /// rule nor the first-order rule solved, with the range being checked (Emet ADR 0076).
    pending_applications: Vec<(Ty, Ty, ByteRange)>,
    /// The range of the expression whose type is being compared.
    current_span: ByteRange,
    /// Set while the first-order rule is tried for a deferred application, and while the
    /// deferred applications are tried again at the end.
    no_defer: bool,
    /// The kinds of the inference variables and skolems, shared with the kind checks of
    /// the local signatures (Emet ADR 0078).
    kinds: KindChecker,
    /// The kind of each inference variable, by id (Emet ADR 0078).
    meta_kinds: Vec<Kind>,
    /// Recorded parameter multiplicities for checked/inferred `Expr::Lambda` nodes (Emet ADR 0092).
    lambda_param_mults: BTreeMap<usize, Vec<Multiplicity>>,
    /// Recorded argument multiplicities for `Expr::App` arguments (Emet ADR 0092).
    app_arg_mults: BTreeMap<usize, Multiplicity>,
}

/// A projection whose target type was not known when it was checked (Emet ADR 0149).
struct PendingProjection {
    span: ByteRange,
    field: String,
    target: Ty,
    result: Ty,
    assumptions: Vec<Pred>,
    local_eqs: BTreeMap<usize, Ty>,
}

/// The structural record type of the row `row`.
fn record_ty(row: RecordRow) -> Ty {
    Ty::App(
        Box::new(Ty::Con("Record".to_owned())),
        Box::new(Ty::RecordRow(row)),
    )
}

/// The row of a structural record type.
fn record_row_of(ty: &Ty) -> Option<RecordRow> {
    let Ty::App(con, row) = ty else { return None };
    if !matches!(con.as_ref(), Ty::Con(c) if c == "Record") {
        return None;
    }
    match row.as_ref() {
        Ty::RecordRow(row) => Some(row.clone()),
        Ty::Row(row) if row.effects.is_empty() => Some(RecordRow {
            fields: BTreeMap::new(),
            tail: row.tail.clone(),
        }),
        _ => None,
    }
}

/// Calls `f` with each record row in `ty`.
fn visit_record_rows(ty: &Ty, f: &mut dyn FnMut(&RecordRow)) {
    let effects = |row: &EffRow, f: &mut dyn FnMut(&RecordRow)| {
        for e in &row.effects {
            visit_record_rows(e, f);
        }
    };
    match ty {
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => {
            visit_record_rows(a, f);
        }
        Ty::Tuple(xs) | Ty::SynApp { args: xs, .. } => {
            for x in xs {
                visit_record_rows(x, f);
            }
        }
        Ty::Fun {
            param, effect, ret, ..
        } => {
            visit_record_rows(param, f);
            effects(effect, f);
            visit_record_rows(ret, f);
        }
        Ty::Eff(effect, inner) => {
            effects(effect, f);
            visit_record_rows(inner, f);
        }
        Ty::App(a, b) | Ty::Arith(_, a, b) => {
            visit_record_rows(a, f);
            visit_record_rows(b, f);
        }
        Ty::Forall { body, .. } | Ty::Lam { body, .. } => visit_record_rows(body, f),
        Ty::Row(row) => effects(row, f),
        Ty::RecordRow(row) => {
            f(row);
            for v in row.fields.values() {
                visit_record_rows(v, f);
            }
        }
        _ => {}
    }
}

/// The state of the inference variables, to try a unification and undo it.
struct MetaSnapshot {
    metas: Vec<Option<Ty>>,
    row_metas: Vec<Option<EffRow>>,
    record_row_metas: BTreeMap<usize, RecordRow>,
    row_lacks: BTreeMap<usize, BTreeSet<String>>,
    kind_bindings: Vec<Option<Kind>>,
}

impl<'a> TypeEngine<'a> {
    fn new(file: &'a str, source: &'a str, env: &'a TypeEnv, bag: &'a mut DiagnosticBag) -> Self {
        let errors_before = bag.error_count();
        Self {
            file,
            source,
            env,
            bag,
            metas: Vec::new(),
            row_metas: Vec::new(),
            record_row_metas: BTreeMap::new(),
            row_lacks: BTreeMap::new(),
            skolem_lacks: BTreeMap::new(),
            pending_projections: Vec::new(),
            errors_before,
            next_skolem: 1,
            pending_classes: Vec::new(),
            assumed_classes: Vec::new(),
            signature_vars: BTreeMap::new(),
            literal_vars: BTreeMap::new(),
            pending_literals: Vec::new(),
            generalized_vars: BTreeMap::new(),
            pending_calls: Vec::new(),
            standard_refs: BTreeMap::new(),
            pending_appends: Vec::new(),
            expected_result: None,
            pending_locals: Vec::new(),
            generalized_locals: BTreeMap::new(),
            named_metas: BTreeMap::new(),
            numbers: PendingNumbers::default(),
            resolved_class_sites: ResolvedClassSites::default(),
            pending_haskell_args: Vec::new(),
            haskell_skolems: BTreeSet::new(),
            generalized_metas: BTreeMap::new(),
            application_spans: Vec::new(),
            mismatch_spans: Vec::new(),
            haskell_args: BTreeSet::new(),
            lambda_spans: Vec::new(),
            handler_spans: Vec::new(),
            resume_spans: Vec::new(),
            generalized_rows: BTreeSet::new(),
            pending_indices: Vec::new(),
            numeric_metas: BTreeSet::new(),
            case_scrutinees: BTreeMap::new(),
            recorded_local_tys: Vec::new(),
            resume_ty: None,
            locally_handled_effects: BTreeSet::new(),
            effect_sites: Vec::new(),
            pending_effect_labels: Vec::new(),
            all_handled_effects: BTreeSet::new(),
            effect_dep_labels: BTreeSet::new(),
            fresh_dep_labels: BTreeSet::new(),
            level: 0,
            pending_applications: Vec::new(),
            current_span: ByteRange::new(0, 0),
            no_defer: false,
            kinds: KindChecker::new(),
            meta_kinds: Vec::new(),
            lambda_param_mults: BTreeMap::new(),
            app_arg_mults: BTreeMap::new(),
        }
    }

    fn snapshot(&self) -> MetaSnapshot {
        MetaSnapshot {
            metas: self.metas.clone(),
            row_metas: self.row_metas.clone(),
            record_row_metas: self.record_row_metas.clone(),
            row_lacks: self.row_lacks.clone(),
            kind_bindings: self.kinds.bindings.clone(),
        }
    }

    fn restore(&mut self, s: MetaSnapshot) {
        // Variables made after the snapshot stay, unsolved, so that their ids stay valid.
        let n = self.metas.len();
        self.metas = s.metas;
        self.metas.resize(n, None);
        let rn = self.row_metas.len();
        self.row_metas = s.row_metas;
        self.row_metas.resize(rn, None);
        self.record_row_metas = s.record_row_metas;
        self.row_lacks = s.row_lacks;
        let kn = self.kinds.bindings.len();
        self.kinds.bindings = s.kind_bindings;
        self.kinds.bindings.resize(kn, None);
    }

    /// Whether `ty` is a skolem of an inner `forall` (Emet ADR 0076). The skolems of the
    /// head of a signature have level 0 and are not.
    fn is_forall_skolem(&self, ty: &Ty) -> bool {
        is_inner_forall_skolem(ty, 0)
            || matches!(ty, Ty::Row(row) if row.effects.is_empty() && self.is_forall_row_tail(&row.tail))
    }

    fn is_forall_row_tail(&self, tail: &RowTail) -> bool {
        matches!(
            tail,
            RowTail::Skolem {
                level,
                origin: SkolemOrigin::Forall,
                ..
            } if *level > 0
        )
    }

    /// A new skolem of `forall` at the current level (Emet ADR 0076).
    fn fresh_forall_skolem(&mut self, name: &str, kind: Kind) -> Ty {
        self.fresh_skolem(name, kind)
    }

    fn fresh_forall_row_skolem(&mut self, name: &str) -> EffRow {
        self.fresh_row_skolem(name)
    }

    /// The body of the `forall` type with its binders replaced by `binder`'s results.
    fn open_forall(
        &mut self,
        binders: &[(String, Kind)],
        body: &Ty,
        mut ty_of: impl FnMut(&mut Self, &str, Kind) -> Ty,
        mut row_of: impl FnMut(&mut Self, &str) -> EffRow,
    ) -> Ty {
        let kinds = self.forall_binder_kinds(binders);
        let mut map = BTreeMap::new();
        let mut row_map = BTreeMap::new();
        for ((name, kind), k) in binders.iter().zip(kinds) {
            if *kind == Kind::Row {
                let r = row_of(self, name);
                row_map.insert(name.clone(), r);
            } else {
                let t = ty_of(self, name, k);
                map.insert(name.clone(), t);
            }
        }
        let opened = subst_ty_with_rows(body, &map, &row_map);
        if !row_map.is_empty() {
            self.note_row_lacks(&opened);
        }
        opened
    }

    /// The kinds of the binders of a `forall` in this engine (Emet ADR 0078): an annotated
    /// binder has its annotation with the kind variables replaced by new ones, and the kind
    /// of a binder without an annotation is a new kind variable, which the uses solve.
    fn forall_binder_kinds(&mut self, binders: &[(String, Kind)]) -> Vec<Kind> {
        let mut vars = Vec::new();
        for (_, k) in binders {
            k.vars_in_order(&mut vars);
        }
        vars.retain(|v| !self.kinds.from_scheme.contains(v) && !self.kinds.rigid.contains(v));
        let map = self.kinds.instantiation(&vars);
        binders
            .iter()
            .map(|(_, k)| {
                let mut own = Vec::new();
                k.vars_in_order(&mut own);
                if own.is_empty() && matches!(k, Kind::Star | Kind::Arrow(..)) {
                    // The arrow kinds of `*` that ADR 0076 gives a binder without an
                    // annotation are not known to be its kind.
                    self.kinds.fresh()
                } else {
                    k.subst(&map)
                }
            })
            .collect()
    }

    /// Replaces the binders of the `forall` at the head of `ty` by new inference variables,
    /// until the head is not a `forall` (Emet ADR 0076).
    fn instantiate_forall(&mut self, ty: &Ty) -> Ty {
        let mut cur = ty.clone();
        while let Ty::Forall { binders, body } = cur {
            cur = self.open_forall(
                &binders,
                &body,
                |e, _, k| e.fresh_meta_of(k),
                |e, _| e.fresh_row_meta(),
            );
        }
        cur
    }

    /// Replaces the binders of the `forall` `binders. body` by new skolems of the current
    /// level (Emet ADR 0076).
    fn skolemize_forall(&mut self, binders: &[(String, Kind)], body: &Ty) -> Ty {
        self.open_forall(
            binders,
            body,
            Self::fresh_forall_skolem,
            Self::fresh_forall_row_skolem,
        )
    }

    fn record_effect_site(&mut self, span: ByteRange, row: &EffRow) {
        self.effect_sites
            .push((span, row.clone(), self.locally_handled_effects.clone()));
    }

    /// A new inference variable whose kind is a new kind variable (Emet ADR 0078).
    fn fresh_meta(&mut self) -> Ty {
        let kind = self.kinds.fresh();
        self.fresh_meta_at(self.level, kind)
    }

    fn fresh_meta_of(&mut self, kind: Kind) -> Ty {
        self.fresh_meta_at(self.level, kind)
    }

    fn fresh_meta_at(&mut self, level: usize, kind: Kind) -> Ty {
        let id = self.metas.len();
        self.metas.push(None);
        self.meta_kinds.push(kind.clone());
        Ty::Meta { id, level, kind }
    }

    fn fresh_row_tail_meta(&mut self) -> RowTail {
        self.fresh_row_tail_meta_at(self.level)
    }

    fn fresh_row_tail_meta_at(&mut self, level: usize) -> RowTail {
        let id = self.row_metas.len();
        self.row_metas.push(None);
        RowTail::Meta { id, level }
    }

    fn fresh_row_meta(&mut self) -> EffRow {
        EffRow {
            effects: Vec::new(),
            tail: self.fresh_row_tail_meta(),
        }
    }

    /// A new skolem of a skolemization at the current level: of an inner `forall`, or of
    /// the head of a signature at level 0 (Emet ADR 0076).
    fn fresh_skolem(&mut self, name: &str, kind: Kind) -> Ty {
        self.fresh_skolem_at(name, self.level, SkolemOrigin::Forall, kind)
    }

    fn fresh_skolem_at(
        &mut self,
        name: &str,
        level: usize,
        origin: SkolemOrigin,
        kind: Kind,
    ) -> Ty {
        let id = self.next_skolem;
        self.next_skolem += 1;
        Ty::Skolem {
            id,
            name: name.to_owned(),
            level,
            origin,
            kind,
        }
    }

    fn fresh_row_skolem(&mut self, name: &str) -> EffRow {
        let id = self.next_skolem;
        self.next_skolem += 1;
        EffRow {
            effects: Vec::new(),
            tail: RowTail::Skolem {
                id,
                name: name.to_owned(),
                level: self.level,
                origin: SkolemOrigin::Forall,
            },
        }
    }

    fn resolve_row(&self, row: &EffRow) -> EffRow {
        let mut effects = Vec::new();
        let mut cur_tail = row.tail.clone();
        for eff in &row.effects {
            let re = self.resolve(eff);
            if !effects.contains(&re) {
                effects.push(re);
            }
        }
        let mut visited = BTreeSet::new();
        while let RowTail::Meta { id, .. } = cur_tail {
            if !visited.insert(id) {
                break;
            }
            if let Some(bound) = self.row_metas.get(id).and_then(Option::as_ref) {
                for eff in &bound.effects {
                    let re = self.resolve(eff);
                    if !effects.contains(&re) {
                        effects.push(re);
                    }
                }
                cur_tail = bound.tail.clone();
            } else {
                break;
            }
        }
        EffRow {
            effects,
            tail: cur_tail,
        }
    }

    /// Records that the row variables of `ty` lack the labels written before them (Emet ADR
    /// 0149). `ty` comes from a type that the program declares.
    fn note_row_lacks(&mut self, ty: &Ty) {
        let resolved = self.resolve(ty);
        let mut rows = Vec::new();
        visit_record_rows(&resolved, &mut |row| rows.push(row.clone()));
        for row in rows {
            let labels = row.fields.into_keys();
            match row.tail {
                RowTail::Meta { id, .. } => self.row_lacks.entry(id).or_default().extend(labels),
                RowTail::Skolem { id, .. } => {
                    self.skolem_lacks.entry(id).or_default().extend(labels);
                }
                RowTail::Closed | RowTail::Var(_) => {}
            }
        }
    }

    /// Requires that the end `tail` of a row, which is resolved, lacks `labels`.
    fn require_lacks(
        &mut self,
        tail: &RowTail,
        labels: impl IntoIterator<Item = String>,
    ) -> Result<(), TypeErrKind> {
        match tail {
            RowTail::Meta { id, .. } => {
                let mut labels = labels.into_iter().peekable();
                if labels.peek().is_some() {
                    self.row_lacks.entry(*id).or_default().extend(labels);
                }
                Ok(())
            }
            RowTail::Skolem { id, name, .. } => {
                let known = self.skolem_lacks.get(id);
                match labels
                    .into_iter()
                    .find(|l| !known.is_some_and(|k| k.contains(l)))
                {
                    Some(label) => Err(TypeErrKind::UnknownLack {
                        label,
                        row: name.clone(),
                    }),
                    None => Ok(()),
                }
            }
            RowTail::Closed | RowTail::Var(_) => Ok(()),
        }
    }

    /// Solves the row inference variable `id` of a record to `row`, which must not have the
    /// labels that the variable lacks.
    fn bind_record_row(&mut self, id: usize, row: RecordRow) -> Result<(), TypeErrKind> {
        if let Some(lacks) = self.row_lacks.get(&id).cloned() {
            if let Some(label) = lacks.iter().find(|l| row.fields.contains_key(*l)) {
                return Err(TypeErrKind::DuplicateLabel(label.clone()));
            }
            self.require_lacks(&row.tail, lacks)?;
        }
        self.record_row_metas.insert(id, row);
        Ok(())
    }

    fn resolve_record_row(&self, row: &RecordRow) -> RecordRow {
        let mut fields = BTreeMap::new();
        for (k, v) in &row.fields {
            fields.insert(k.clone(), self.resolve(v));
        }
        let mut cur_tail = row.tail.clone();
        let mut visited = BTreeSet::new();
        while let RowTail::Meta { id, .. } = cur_tail {
            if !visited.insert(id) {
                break;
            }
            if let Some(bound) = self.record_row_metas.get(&id) {
                for (k, v) in &bound.fields {
                    fields.entry(k.clone()).or_insert_with(|| self.resolve(v));
                }
                cur_tail = bound.tail.clone();
            } else if let Some(Some(eff_bound)) = self.row_metas.get(id)
                && eff_bound.effects.is_empty()
            {
                cur_tail = eff_bound.tail.clone();
            } else {
                break;
            }
        }
        RecordRow {
            fields,
            tail: cur_tail,
        }
    }

    fn check_escape_record_row(
        &mut self,
        level: usize,
        row: &RecordRow,
    ) -> Result<(), TypeErrKind> {
        for v in row.fields.values() {
            self.check_escape_ty(level, v)?;
        }
        match &row.tail {
            RowTail::Skolem {
                name,
                level: l,
                origin: SkolemOrigin::Forall,
                ..
            } if *l > level => Err(TypeErrKind::Escape(name.clone())),
            RowTail::Meta { id: mid, level: l } if *l > level => {
                let outer = self.fresh_row_tail_meta_at(level);
                self.bind_record_row(
                    *mid,
                    RecordRow {
                        fields: BTreeMap::new(),
                        tail: outer,
                    },
                )
            }
            _ => Ok(()),
        }
    }

    fn unify_record_row(
        &mut self,
        r1: &RecordRow,
        r2: &RecordRow,
        sub: bool,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Result<(), TypeErrKind> {
        let a = self.resolve_record_row(r1);
        let b = self.resolve_record_row(r2);
        let mut only_a = BTreeMap::new();
        let mut only_b = BTreeMap::new();
        for (k, ta) in &a.fields {
            if let Some(tb) = b.fields.get(k) {
                if sub {
                    self.unify_sub(ta, tb, assumptions, local_eqs)?;
                } else {
                    self.unify_exact(ta, tb, assumptions, local_eqs)?;
                }
            } else {
                only_a.insert(k.clone(), ta.clone());
            }
        }
        for (k, tb) in &b.fields {
            if !a.fields.contains_key(k) {
                only_b.insert(k.clone(), tb.clone());
            }
        }
        let a = self.resolve_record_row(&a);
        let b = self.resolve_record_row(&b);
        // The rest of a row lacks the labels written before it (Emet ADR 0149).
        for row in [&a, &b] {
            if let RowTail::Meta { id, .. } = &row.tail
                && !row.fields.is_empty()
            {
                self.row_lacks
                    .entry(*id)
                    .or_default()
                    .extend(row.fields.keys().cloned());
            }
        }
        let err = || TypeErrKind::mismatch(Ty::RecordRow(a.clone()), Ty::RecordRow(b.clone()));
        match (only_a.is_empty(), only_b.is_empty()) {
            (true, true) => match (&a.tail, &b.tail) {
                (RowTail::Closed, RowTail::Closed) => Ok(()),
                (RowTail::Meta { id: id1, .. }, RowTail::Meta { id: id2, .. }) if id1 == id2 => {
                    Ok(())
                }
                (RowTail::Skolem { id: s1, .. }, RowTail::Skolem { id: s2, .. }) if s1 == s2 => {
                    Ok(())
                }
                (RowTail::Var(v1), RowTail::Var(v2)) if v1 == v2 => Ok(()),
                (RowTail::Meta { id, .. }, other) => self.bind_record_row(
                    *id,
                    RecordRow {
                        fields: BTreeMap::new(),
                        tail: other.clone(),
                    },
                ),
                (other, RowTail::Meta { id, .. }) => self.bind_record_row(
                    *id,
                    RecordRow {
                        fields: BTreeMap::new(),
                        tail: other.clone(),
                    },
                ),
                _ => Err(err()),
            },
            (false, true) => {
                let RowTail::Meta { id, .. } = b.tail else {
                    return Err(err());
                };
                if matches!(a.tail, RowTail::Meta { id: id1, .. } if id1 == id) {
                    return Err(err());
                }
                self.bind_record_row(
                    id,
                    RecordRow {
                        fields: only_a,
                        tail: a.tail.clone(),
                    },
                )
            }
            (true, false) => {
                let RowTail::Meta { id, .. } = a.tail else {
                    return Err(err());
                };
                if matches!(b.tail, RowTail::Meta { id: id2, .. } if id2 == id) {
                    return Err(err());
                }
                self.bind_record_row(
                    id,
                    RecordRow {
                        fields: only_b,
                        tail: b.tail.clone(),
                    },
                )
            }
            (false, false) => {
                let (RowTail::Meta { id: id1, .. }, RowTail::Meta { id: id2, .. }) =
                    (&a.tail, &b.tail)
                else {
                    return Err(err());
                };
                if id1 == id2 {
                    return Err(err());
                }
                let shared_tail = self.fresh_row_tail_meta();
                self.bind_record_row(
                    *id1,
                    RecordRow {
                        fields: only_b,
                        tail: shared_tail.clone(),
                    },
                )?;
                self.bind_record_row(
                    *id2,
                    RecordRow {
                        fields: only_a,
                        tail: shared_tail,
                    },
                )
            }
        }
    }

    fn row_occurs(&self, id: usize, row: &EffRow) -> bool {
        let r = self.resolve_row(row);
        matches!(r.tail, RowTail::Meta { id: other, .. } if other == id)
    }

    fn resolve(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Meta { id, .. } => match self.metas.get(*id).and_then(Option::as_ref) {
                Some(bound) => self.resolve(bound),
                None => ty.clone(),
            },
            Ty::List(a) => Ty::List(Box::new(self.resolve(a))),
            Ty::Maybe(a) => Ty::Maybe(Box::new(self.resolve(a))),
            Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| self.resolve(x)).collect()),
            Ty::Fun {
                multiplicity,
                param_name,
                param,
                effect,
                ret,
            } => Ty::Fun {
                multiplicity: *multiplicity,
                param_name: param_name.clone(),
                param: Box::new(self.resolve(param)),
                effect: self.resolve_row(effect),
                ret: Box::new(self.resolve(ret)),
            },
            Ty::Eff(eff, inner) => Ty::Eff(self.resolve_row(eff), Box::new(self.resolve(inner))),
            Ty::Lazy(inner) => Ty::Lazy(Box::new(self.resolve(inner))),
            Ty::App(f, a) => {
                let rf = self.resolve(f);
                let ra = self.resolve(a);
                // β: a type-level function or a synonym applied to its argument
                // (Emet ADR 0076).
                match rf {
                    Ty::Lam { params, body } => {
                        let Some(((first, _), rest)) = params.split_first() else {
                            return self.resolve(&Ty::App(body, Box::new(ra)));
                        };
                        let map = BTreeMap::from([(first.clone(), ra)]);
                        let reduced = if rest.is_empty() {
                            subst_ty(&body, &map)
                        } else {
                            subst_ty(
                                &Ty::Lam {
                                    params: rest.to_vec(),
                                    body,
                                },
                                &map,
                            )
                        };
                        return self.resolve(&reduced);
                    }
                    Ty::SynApp { name, mut args } => {
                        args.push(ra);
                        return match self.env.type_synonyms.get(&name) {
                            Some(syn) if args.len() >= syn.params.len() => {
                                self.resolve(&apply_synonym(&name, syn, args))
                            }
                            _ => Ty::SynApp { name, args },
                        };
                    }
                    _ => {}
                }
                if let Ty::Con(ref cname) = rf {
                    if cname == "List" {
                        return Ty::List(Box::new(ra));
                    }
                    if cname == "Maybe" {
                        return Ty::Maybe(Box::new(ra));
                    }
                }
                if let Ty::App(head, first) = &rf {
                    match head.as_ref() {
                        Ty::Con(name) if name == "__Fun" => {
                            return Ty::Fun {
                                multiplicity: Multiplicity::Many,
                                param_name: None,
                                param: first.clone(),
                                effect: EffRow::pure(),
                                ret: Box::new(ra),
                            };
                        }
                        Ty::Con(name) if name == "__Tuple2" => {
                            return Ty::Tuple(vec![first.as_ref().clone(), ra]);
                        }
                        _ => {}
                    }
                }
                Ty::App(Box::new(rf), Box::new(ra))
            }
            Ty::Refined { var, base, pred } => Ty::Refined {
                var: var.clone(),
                base: Box::new(self.resolve(base)),
                pred: pred.clone(),
            },
            Ty::Arith(op, l, r) => {
                Ty::Arith(*op, Box::new(self.resolve(l)), Box::new(self.resolve(r)))
            }
            Ty::Forall { binders, body } => Ty::Forall {
                binders: binders.clone(),
                body: Box::new(self.resolve(body)),
            },
            Ty::Lam { params, body } => Ty::Lam {
                params: params.clone(),
                body: Box::new(self.resolve(body)),
            },
            Ty::SynApp { name, args } => Ty::SynApp {
                name: name.clone(),
                args: args.iter().map(|a| self.resolve(a)).collect(),
            },
            // Sorted again after the solved tail is spliced in (Emet ADR 0077).
            Ty::Row(row) => {
                let resolved_row = self.resolve_row(row);
                if resolved_row.effects.is_empty()
                    && let RowTail::Meta { id, .. } = resolved_row.tail
                    && let Some(rec) = self.record_row_metas.get(&id)
                {
                    return Ty::RecordRow(self.resolve_record_row(rec));
                }
                Ty::row(resolved_row)
            }
            Ty::RecordRow(row) => Ty::RecordRow(self.resolve_record_row(row)),
            other => other.clone(),
        }
    }

    fn occurs(&self, id: usize, ty: &Ty) -> bool {
        match self.resolve(ty) {
            Ty::Meta { id: other, .. } => id == other,
            Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) => self.occurs(id, &a),
            Ty::Tuple(xs) => xs.iter().any(|x| self.occurs(id, x)),
            Ty::Fun {
                param, effect, ret, ..
            } => {
                self.occurs(id, &param)
                    || effect.effects.iter().any(|e| self.occurs(id, e))
                    || self.occurs(id, &ret)
            }
            Ty::Eff(eff, inner) => {
                eff.effects.iter().any(|e| self.occurs(id, e)) || self.occurs(id, &inner)
            }
            Ty::App(f, a) | Ty::Arith(_, f, a) => self.occurs(id, &f) || self.occurs(id, &a),
            Ty::Refined { base, .. } => self.occurs(id, &base),
            Ty::Forall { body, .. } | Ty::Lam { body, .. } => self.occurs(id, &body),
            Ty::SynApp { args, .. } => args.iter().any(|a| self.occurs(id, a)),
            // `resolve` splices the solved tails, so the elements of the solutions of the
            // row inference variables are visited too (Emet ADR 0077 I12).
            Ty::Row(row) => row.effects.iter().any(|e| self.occurs(id, e)),
            Ty::RecordRow(row) => row.fields.values().any(|v| self.occurs(id, v)),
            _ => false,
        }
    }

    /// Solves the inference variable `id` to `ty` (Emet ADR 0076): `ty` has no `forall`
    /// (predicativity), and no skolem of `forall` of a level inside `id`'s (escape). The
    /// inference variables of `ty` of a level inside `id`'s move out to `id`'s level.
    /// The kind of `id` and the kind of `ty` unify, or it is `E02110` (Emet ADR 0078).
    fn bind_meta(&mut self, id: usize, level: usize, ty: &Ty) -> Result<(), TypeErrKind> {
        let ty = self.resolve(ty);
        let kind = self.meta_kinds[id].clone();
        if ty_has_forall(&ty) {
            return Err(TypeErrKind::mismatch(ty, Ty::Meta { id, level, kind }));
        }
        if let Some(k) = self.kind_of(&ty)
            && let Err((found, expected)) = self.kinds.unify(&k, &kind)
        {
            return Err(TypeErrKind::KindMismatch(Box::new((ty, found, expected))));
        }
        self.check_escape_ty(level, &ty)?;
        self.metas[id] = Some(ty);
        Ok(())
    }

    /// The kind of the type `ty` (Emet ADR 0078), from the kinds of the type constructors
    /// (their kind schemes instantiated), of the inference variables and of the skolems.
    /// `None` when a part of `ty` has no known kind, or the parts do not fit.
    fn kind_of(&mut self, ty: &Ty) -> Option<Kind> {
        self.kind_of_in(ty, &BTreeMap::new())
    }

    fn kind_of_in(&mut self, ty: &Ty, vars: &BTreeMap<String, Kind>) -> Option<Kind> {
        match ty {
            Ty::Nat
            | Ty::Int
            | Ty::Rat
            | Ty::Floating(_)
            | Ty::Bool
            | Ty::Unit
            | Ty::Char
            | Ty::String
            | Ty::Symbol
            | Ty::List(_)
            | Ty::Maybe(_)
            | Ty::Tuple(_)
            | Ty::Fun { .. }
            | Ty::Eff(..)
            | Ty::Forall { .. } => Some(Kind::Star),
            Ty::Lazy(inner) | Ty::Refined { base: inner, .. } => self.kind_of_in(inner, vars),
            Ty::Meta { id, .. } => self.meta_kinds.get(*id).cloned(),
            Ty::Skolem { kind, .. } => Some(kind.clone()),
            Ty::Var(name) => vars.get(name).cloned(),
            Ty::IntLit(_) | Ty::Arith(..) => Some(Kind::Value("Int".to_owned())),
            Ty::Lit(l) => Some(Kind::Value(
                match l {
                    TypeLit::Str(_) => "String",
                    TypeLit::Char(_) => "Char",
                    TypeLit::Rat(_) => "Rat",
                    TypeLit::Symbol(_) => "Symbol",
                }
                .to_owned(),
            )),
            Ty::Row(_) | Ty::RecordRow(_) => Some(Kind::Row),
            Ty::Con(name) => match name.as_str() {
                "List" | "Maybe" => Some(Kind::Arrow(Box::new(Kind::Star), Box::new(Kind::Star))),
                _ if self.env.is_haskell_con(name) => {
                    let k = self.env.haskell_types.kind_of(name)?;
                    Some(self.kinds.instantiate_all(&k))
                }
                _ if name.contains('.') => {
                    let segs: Vec<String> = name.split('.').map(str::to_owned).collect();
                    let k = self.env.qualified_type_kind(&segs)?;
                    Some(self.kinds.instantiate_all(&k))
                }
                _ => self.kinds.con_kind(name, self.env),
            },
            Ty::App(f, a) => {
                let fk = self.kind_of_in(f, vars)?;
                let ak = self.kind_of_in(a, vars)?;
                self.apply_kind(&fk, &ak)
            }
            Ty::SynApp { name, args } => {
                let mut k = self.kinds.con_kind(name, self.env)?;
                for a in args {
                    let ak = self.kind_of_in(a, vars)?;
                    k = self.apply_kind(&k, &ak)?;
                }
                Some(k)
            }
            Ty::Lam { params, body } => {
                let mut inner = vars.clone();
                inner.extend(params.iter().cloned());
                let mut k = self.kind_of_in(body, &inner)?;
                for (_, pk) in params.iter().rev() {
                    k = Kind::Arrow(Box::new(pk.clone()), Box::new(k));
                }
                Some(k)
            }
        }
    }

    /// The kind of a type of kind `fk` applied to one of kind `ak`.
    fn apply_kind(&mut self, fk: &Kind, ak: &Kind) -> Option<Kind> {
        let res = self.kinds.fresh();
        let arrow = Kind::Arrow(Box::new(ak.clone()), Box::new(res.clone()));
        self.kinds.unify(fk, &arrow).ok()?;
        Some(self.kinds.resolve(&res))
    }

    /// Solves the row inference variable `id` to `row`, as [`Self::bind_meta`] does.
    fn bind_row_meta(&mut self, id: usize, level: usize, row: EffRow) -> Result<(), TypeErrKind> {
        let resolved = self.resolve_row(&row);
        if resolved.effects.iter().any(|e| {
            let mut ids = BTreeSet::new();
            self.collect_all_row_meta_ids(e, &mut ids);
            ids.contains(&id)
        }) {
            let own = EffRow {
                effects: Vec::new(),
                tail: RowTail::Meta { id, level },
            };
            return Err(TypeErrKind::effect_mismatch(own, resolved));
        }
        self.check_escape_row(level, &resolved)?;
        if let Some(lacks) = self.row_lacks.get(&id).cloned() {
            let tail = self.resolve_row(&row).tail;
            self.require_lacks(&tail, lacks)?;
        }
        self.row_metas[id] = Some(row);
        Ok(())
    }

    fn check_escape_ty(&mut self, level: usize, ty: &Ty) -> Result<(), TypeErrKind> {
        match ty {
            Ty::Skolem { name, .. } if is_inner_forall_skolem(ty, level) => {
                Err(TypeErrKind::Escape(name.clone()))
            }
            // An inference variable of an inner level moves out by becoming a new
            // variable of `level`.
            Ty::Meta {
                id: mid,
                level: l,
                kind,
            } if *l > level => {
                let outer = self.fresh_meta_at(level, kind.clone());
                self.metas[*mid] = Some(outer);
                Ok(())
            }
            Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => {
                self.check_escape_ty(level, a)
            }
            Ty::Tuple(xs) => xs.iter().try_for_each(|x| self.check_escape_ty(level, x)),
            Ty::Fun {
                param, effect, ret, ..
            } => {
                self.check_escape_ty(level, param)?;
                self.check_escape_row(level, effect)?;
                self.check_escape_ty(level, ret)
            }
            Ty::Eff(eff, inner) => {
                self.check_escape_row(level, eff)?;
                self.check_escape_ty(level, inner)
            }
            Ty::App(f, a) | Ty::Arith(_, f, a) => {
                self.check_escape_ty(level, f)?;
                self.check_escape_ty(level, a)
            }
            Ty::Forall { body, .. } | Ty::Lam { body, .. } => self.check_escape_ty(level, body),
            Ty::SynApp { args, .. } => args.iter().try_for_each(|a| self.check_escape_ty(level, a)),
            Ty::Row(row) => self.check_escape_row(level, row),
            Ty::RecordRow(row) => self.check_escape_record_row(level, row),
            _ => Ok(()),
        }
    }

    fn check_escape_row(&mut self, level: usize, row: &EffRow) -> Result<(), TypeErrKind> {
        for e in &row.effects {
            self.check_escape_ty(level, e)?;
        }
        match &row.tail {
            RowTail::Skolem {
                name,
                level: l,
                origin: SkolemOrigin::Forall,
                ..
            } if *l > level => Err(TypeErrKind::Escape(name.clone())),
            RowTail::Meta { id: mid, level: l } if *l > level => {
                let outer = self.fresh_row_tail_meta_at(level);
                if let Some(lacks) = self.row_lacks.get(mid).cloned() {
                    self.require_lacks(&outer, lacks)?;
                }
                self.row_metas[*mid] = Some(EffRow {
                    effects: Vec::new(),
                    tail: outer,
                });
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// A map from the generalized kind variables of `scheme` to new kind variables in this
    /// engine (rigid when `rigid`), recorded in `self.kinds.from_scheme` (Emet ADR 0078).
    fn scheme_kind_map(&mut self, scheme: &Scheme, rigid: bool) -> BTreeMap<usize, Kind> {
        scheme
            .kind_vars
            .iter()
            .map(|v| {
                let k = if rigid {
                    self.kinds.fresh_rigid()
                } else {
                    self.kinds.fresh()
                };
                if let Kind::Var(id) = k {
                    self.kinds.from_scheme.insert(id);
                }
                (*v, k)
            })
            .collect()
    }

    /// The kinds of the variables `vars` of `scheme`, using `kmap` (Emet ADR 0078). A
    /// variable without a known kind has a new kind variable.
    fn scheme_var_kinds_with(
        &mut self,
        scheme: &Scheme,
        vars: &BTreeSet<String>,
        kmap: &BTreeMap<usize, Kind>,
    ) -> Vec<Kind> {
        vars.iter()
            .map(|v| match scheme.var_kinds.get(v) {
                Some(k) => k.subst(kmap),
                None => self.kinds.fresh(),
            })
            .collect()
    }

    fn instantiate_scheme(&mut self, scheme: &Scheme, span: ByteRange) -> Ty {
        self.instantiate_imported(scheme, span, None).0
    }

    /// Instantiates the scheme of a name. `target` is the path of a Haskell function, all of
    /// whose type variables stand for types of Haskell (Emet ADR 0153). Returns the inference
    /// variable of each type variable too.
    fn instantiate_imported(
        &mut self,
        scheme: &Scheme,
        span: ByteRange,
        target: Option<Arc<str>>,
    ) -> (Ty, BTreeMap<String, Ty>) {
        let (ty, type_args) = self.instantiate_scheme_with_args(scheme, span);
        let vars = match target {
            Some(_) => type_args.keys().cloned().collect(),
            None => self.env.haskell_vars(&scheme.ty),
        };
        self.require_haskell_types(span, target, &vars, &type_args);
        (ty, type_args)
    }

    /// Records that the types of `vars` in `type_args` have to be types of Haskell.
    fn require_haskell_types(
        &mut self,
        span: ByteRange,
        target: Option<Arc<str>>,
        vars: &BTreeSet<String>,
        type_args: &BTreeMap<String, Ty>,
    ) {
        for var in vars {
            if let Some(ty) = type_args.get(var) {
                self.pending_haskell_args.push(PendingHaskellArg {
                    span,
                    target: target.clone(),
                    var: var.clone(),
                    ty: ty.clone(),
                });
            }
        }
    }

    /// Instantiates `scheme`, and returns the inference variable of each of its type variables.
    fn instantiate_scheme_with_args(
        &mut self,
        scheme: &Scheme,
        span: ByteRange,
    ) -> (Ty, BTreeMap<String, Ty>) {
        let mut vars = BTreeSet::new();
        collect_free_vars(&scheme.ty, &mut vars);
        for c in &scheme.constraints {
            for a in &c.args {
                collect_free_vars(a, &mut vars);
            }
        }
        let mut row_vars = BTreeSet::new();
        collect_free_row_vars(&scheme.ty, &mut row_vars);
        // The inference variables have the kinds of the variables, with the generalized
        // kind variables instantiated (Emet ADR 0078).
        let kmap = self.scheme_kind_map(scheme, false);
        let kinds = self.scheme_var_kinds_with(scheme, &vars, &kmap);
        let mut map = BTreeMap::new();
        for (v, k) in vars.into_iter().zip(kinds) {
            map.insert(v, self.fresh_meta_of(k));
        }
        let mut row_map = BTreeMap::new();
        for rv in row_vars {
            row_map.insert(rv, self.fresh_row_meta());
        }
        for c in &scheme.constraints {
            self.pending_classes.push(PendingClassObligation {
                constraint: ClassConstraint {
                    class_name: c.class_name.clone(),
                    args: c.args.iter().map(|a| subst_ty(a, &map)).collect(),
                },
                span,
            });
        }
        self.numbers.reference(span, &map);
        if let Some(function) = &scheme.literals {
            for (name, ty) in &map {
                let var = LiteralVar::new(function, name);
                self.pending_literals.push((span, var, ty.clone()));
            }
        }
        // The types of a local function are those of its numbers (see [`Self::generalize`]).
        let is_local = scheme.constraints.iter().any(|c| {
            let mut vars = BTreeSet::new();
            c.args.iter().for_each(|a| collect_free_vars(a, &mut vars));
            vars.iter().any(|v| v.starts_with(GENERALIZED))
        });
        if self.env.resolved_class_sites.is_some() && !map.is_empty() && !is_local {
            self.pending_calls.push((span, map.clone()));
        }
        let inst = subst_ty_kinds(&subst_ty_with_rows(&scheme.ty, &map, &row_map), &kmap);
        if !row_map.is_empty() {
            self.note_row_lacks(&inst);
        }
        // A variable of a `forall` type, such as a rank-2 parameter, is instantiated
        // where it is used (Emet ADR 0076).
        let inst = self.instantiate_forall(&inst);
        (self.freshen_dep_effect_labels(&inst), map)
    }

    /// Records the instantiation of the generalized `where` function `name` at `span`
    /// (Emet ADR 0157).
    fn record_local_instance(&mut self, name: &str, span: ByteRange, vars: BTreeMap<String, Ty>) {
        if self.env.resolved_class_sites.is_some()
            && !vars.is_empty()
            && let Some(names) = self.generalized_locals.get(name)
        {
            let vars = vars
                .into_iter()
                .filter_map(|(var, ty)| Some((names.get(&var)?.clone(), ty)))
                .collect();
            self.pending_locals.push((span, vars));
        }
    }

    /// Records the names that `scheme` gave to the inference variables of the `where`
    /// function `name`, whose inferred type is `ty` (Emet ADR 0157).
    fn record_generalized_local(
        &mut self,
        id: &str,
        name: &str,
        ty: &Ty,
        env_metas: &BTreeSet<usize>,
    ) {
        let mut metas = BTreeSet::new();
        self.collect_metas(ty, &mut metas);
        let mut names = BTreeMap::new();
        for (idx, meta) in metas.difference(env_metas).enumerate() {
            // A function that an earlier one refers to shares its variables.
            let var = generalized_var_name(idx);
            let shared = self
                .named_metas
                .entry(*meta)
                .or_insert_with(|| format!("{id}/{var}"));
            names.insert(var, shared.clone());
        }
        let mut effect_metas = BTreeSet::new();
        let mut current = ty;
        loop {
            let (row, next) = match current {
                Ty::Fun { effect, ret, .. } => (effect, ret.as_ref()),
                Ty::Eff(row, inner) => (row, inner.as_ref()),
                _ => break,
            };
            for effect in &row.effects {
                self.collect_metas(effect, &mut effect_metas);
            }
            current = next;
        }
        let effect_vars: Vec<String> = effect_metas
            .difference(env_metas)
            .filter_map(|meta| self.named_metas.get(meta).cloned())
            .collect();
        if !effect_vars.is_empty() {
            self.resolved_class_sites
                .local_effect_vars
                .insert(id.to_owned(), effect_vars);
        }
        self.generalized_locals.insert(name.to_owned(), names);
    }

    /// Resolves the recorded `++` operands and `where` instantiations (Emet ADR 0157).
    fn resolve_append_sites(&mut self) {
        let names: BTreeMap<usize, Ty> = self
            .named_metas
            .iter()
            .map(|(id, name)| (*id, Ty::Var(name.clone())))
            .collect();
        for (span, ty) in std::mem::take(&mut self.pending_appends) {
            let ty = replace_metas_with_vars_and_rows(&self.resolve(&ty), &names, &BTreeMap::new());
            self.resolved_class_sites.appends.insert(span, ty);
        }
        for (span, vars) in std::mem::take(&mut self.pending_locals) {
            let vars = vars
                .iter()
                .map(|(var, ty)| {
                    let ty = self.resolve(ty);
                    let ty = replace_metas_with_vars_and_rows(&ty, &names, &BTreeMap::new());
                    (var.clone(), ty)
                })
                .collect();
            self.resolved_class_sites.local_instances.insert(span, vars);
        }
    }

    /// Renames dependent parameters that label effects to fresh names, so that a reference
    /// that is never applied (a function value) only matches the bare effect (ADR 0064 I4).
    fn freshen_dep_effect_labels(&mut self, ty: &Ty) -> Ty {
        match ty {
            Ty::Fun {
                multiplicity,
                param_name: Some(p),
                param,
                effect,
                ret,
            } => {
                let as_fun = Ty::Fun {
                    multiplicity: *multiplicity,
                    param_name: None,
                    param: Box::new(Ty::Unit),
                    effect: effect.clone(),
                    ret: ret.clone(),
                };
                let (name, effect, ret) = if has_dep_effect_label(&as_fun, p) {
                    let fresh = format!("{p}#{}", self.next_skolem);
                    self.next_skolem += 1;
                    self.fresh_dep_labels.insert(fresh.clone());
                    let map = BTreeMap::from([(p.clone(), Ty::Var(fresh.clone()))]);
                    (
                        fresh,
                        subst_row_ty(effect, &map, &BTreeMap::new()),
                        subst_ty(ret, &map),
                    )
                } else {
                    (p.clone(), effect.clone(), (**ret).clone())
                };
                Ty::Fun {
                    multiplicity: *multiplicity,
                    param_name: Some(name),
                    param: param.clone(),
                    effect,
                    ret: Box::new(self.freshen_dep_effect_labels(&ret)),
                }
            }
            Ty::Fun {
                multiplicity,
                param_name: None,
                param,
                effect,
                ret,
            } => Ty::Fun {
                multiplicity: *multiplicity,
                param_name: None,
                param: param.clone(),
                effect: effect.clone(),
                ret: Box::new(self.freshen_dep_effect_labels(ret)),
            },
            other => other.clone(),
        }
    }

    fn rigidify_scheme(
        &mut self,
        scheme: &Scheme,
    ) -> (Vec<ClassConstraint>, Ty, BTreeMap<String, Ty>) {
        let mut vars = BTreeSet::new();
        collect_free_vars(&scheme.ty, &mut vars);
        for c in &scheme.constraints {
            for a in &c.args {
                collect_free_vars(a, &mut vars);
            }
        }
        let mut row_vars = BTreeSet::new();
        collect_free_row_vars(&scheme.ty, &mut row_vars);
        // The skolems have the kinds of the variables, and the generalized kind variables
        // are rigid in the body (Emet ADR 0078).
        let kmap = self.scheme_kind_map(scheme, true);
        let kinds = self.scheme_var_kinds_with(scheme, &vars, &kmap);
        let mut map = BTreeMap::new();
        for (v, k) in vars.into_iter().zip(kinds) {
            let sk = self.fresh_skolem(&v, k);
            map.insert(v, sk);
        }
        let haskell_vars = self
            .env
            .method_haskell_vars
            .clone()
            .unwrap_or_else(|| self.env.haskell_vars(&scheme.ty));
        self.haskell_skolems
            .extend(haskell_vars.iter().filter_map(|v| match map.get(v) {
                Some(Ty::Skolem { id, .. }) => Some(*id),
                _ => None,
            }));
        let mut row_map = BTreeMap::new();
        for rv in row_vars {
            let sk = self.fresh_row_skolem(&rv);
            row_map.insert(rv, sk);
        }
        let assumed = scheme
            .constraints
            .iter()
            .map(|c| ClassConstraint {
                class_name: c.class_name.clone(),
                args: c
                    .args
                    .iter()
                    .map(|a| subst_ty_kinds(&subst_ty(a, &map), &kmap))
                    .collect(),
            })
            .collect();
        let rigid = subst_ty_kinds(&subst_ty_with_rows(&scheme.ty, &map, &row_map), &kmap);
        if !row_map.is_empty() {
            self.note_row_lacks(&rigid);
        }
        (assumed, rigid, map)
    }

    fn collect_metas(&self, ty: &Ty, out: &mut BTreeSet<usize>) {
        match ty {
            Ty::Meta { id, .. } => match self.metas.get(*id).and_then(Option::as_ref) {
                Some(bound) => self.collect_metas(bound, out),
                None => {
                    out.insert(*id);
                }
            },
            Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) => self.collect_metas(a, out),
            Ty::Tuple(xs) => {
                for x in xs {
                    self.collect_metas(x, out);
                }
            }
            Ty::Fun {
                param, effect, ret, ..
            } => {
                self.collect_metas(param, out);
                self.collect_metas_in_row(effect, out);
                self.collect_metas(ret, out);
            }
            Ty::Eff(eff, inner) => {
                self.collect_metas_in_row(eff, out);
                self.collect_metas(inner, out);
            }
            Ty::App(f, a) | Ty::Arith(_, f, a) => {
                self.collect_metas(f, out);
                self.collect_metas(a, out);
            }
            Ty::Refined { base, .. } => self.collect_metas(base, out),
            Ty::Forall { body, .. } | Ty::Lam { body, .. } => self.collect_metas(body, out),
            Ty::SynApp { args, .. } => {
                for a in args {
                    self.collect_metas(a, out);
                }
            }
            Ty::Row(row) => self.collect_metas_in_row(row, out),
            Ty::RecordRow(row) => {
                for v in row.fields.values() {
                    self.collect_metas(v, out);
                }
            }
            _ => {}
        }
    }

    fn collect_metas_in_row(&self, row: &EffRow, out: &mut BTreeSet<usize>) {
        for e in &row.effects {
            self.collect_metas(e, out);
        }
        let mut cur_tail = &row.tail;
        let mut visited = BTreeSet::new();
        while let RowTail::Meta { id, .. } = *cur_tail {
            if !visited.insert(id) {
                break;
            }
            if let Some(Some(bound)) = self.row_metas.get(id) {
                for e in &bound.effects {
                    self.collect_metas(e, out);
                }
                cur_tail = &bound.tail;
            } else {
                break;
            }
        }
    }

    fn collect_all_row_meta_ids(&self, ty: &Ty, out: &mut BTreeSet<usize>) {
        match ty {
            Ty::Meta { id, .. } => {
                if let Some(Some(bound)) = self.metas.get(*id) {
                    self.collect_all_row_meta_ids(bound, out);
                }
            }
            Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) => self.collect_all_row_meta_ids(a, out),
            Ty::Tuple(xs) => {
                for x in xs {
                    self.collect_all_row_meta_ids(x, out);
                }
            }
            Ty::Fun {
                param, effect, ret, ..
            } => {
                self.collect_all_row_meta_ids(param, out);
                self.collect_row_meta_ids_in_row(effect, out);
                self.collect_all_row_meta_ids(ret, out);
            }
            Ty::Eff(eff, inner) => {
                self.collect_row_meta_ids_in_row(eff, out);
                self.collect_all_row_meta_ids(inner, out);
            }
            Ty::App(f, a) | Ty::Arith(_, f, a) => {
                self.collect_all_row_meta_ids(f, out);
                self.collect_all_row_meta_ids(a, out);
            }
            Ty::Refined { base, .. } => self.collect_all_row_meta_ids(base, out),
            Ty::Forall { body, .. } | Ty::Lam { body, .. } => {
                self.collect_all_row_meta_ids(body, out);
            }
            Ty::SynApp { args, .. } => {
                for a in args {
                    self.collect_all_row_meta_ids(a, out);
                }
            }
            Ty::Row(row) => {
                for e in &row.effects {
                    self.collect_all_row_meta_ids(e, out);
                }
                self.collect_row_meta_ids_in_row(row, out);
            }
            Ty::RecordRow(row) => {
                for v in row.fields.values() {
                    self.collect_all_row_meta_ids(v, out);
                }
                if let RowTail::Meta { id, .. } = row.tail {
                    out.insert(id);
                }
            }
            _ => {}
        }
    }

    fn collect_row_meta_ids_in_row(&self, row: &EffRow, out: &mut BTreeSet<usize>) {
        let mut cur_tail = &row.tail;
        let mut visited = BTreeSet::new();
        while let RowTail::Meta { id, .. } = *cur_tail {
            if !visited.insert(id) {
                out.insert(id);
                return;
            }
            if let Some(Some(bound)) = self.row_metas.get(id) {
                cur_tail = &bound.tail;
            } else {
                out.insert(id);
                return;
            }
        }
    }

    /// Records that the callers of a function of type `ty` choose the types `metas`.
    fn note_generalized(&mut self, ty: &Ty, metas: &BTreeSet<usize>) {
        let resolved = self.resolve(ty);
        let mut args = Vec::new();
        self.env
            .visit_haskell_args(&resolved, &mut |_, arg| args.push(arg.clone()));
        let mut haskell = BTreeSet::new();
        for arg in &args {
            self.collect_metas(arg, &mut haskell);
        }
        self.generalized_metas
            .extend(metas.iter().map(|m| (*m, haskell.contains(m))));
    }

    /// Keeps the row variables of `ids` whose lacked labels all appear before them in `ty`.
    /// A use of the generalized type would not know the other labels (Emet ADR 0149).
    fn retain_expressible_rows(&self, ty: &Ty, ids: &mut BTreeSet<usize>) {
        if !ids.iter().any(|id| self.row_lacks.contains_key(id)) {
            return;
        }
        let mut written: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
        visit_record_rows(&self.resolve(ty), &mut |row| {
            if let RowTail::Meta { id, .. } = &row.tail {
                written
                    .entry(*id)
                    .or_default()
                    .extend(row.fields.keys().cloned());
            }
        });
        ids.retain(|id| {
            self.row_lacks
                .get(id)
                .is_none_or(|lacks| written.get(id).is_some_and(|w| lacks.is_subset(w)))
        });
    }

    fn generalize(
        &mut self,
        ty: &Ty,
        env_metas: &BTreeSet<usize>,
        env_row_metas: &BTreeSet<usize>,
    ) -> Scheme {
        let mut ty_metas = BTreeSet::new();
        self.collect_metas(ty, &mut ty_metas);
        let mut map = BTreeMap::new();
        for (idx, m) in ty_metas.difference(env_metas).enumerate() {
            map.insert(*m, Ty::Var(generalized_var_name(idx)));
        }
        self.note_generalized(ty, &map.keys().copied().collect());
        self.generalized_vars.clone_from(&map);
        let constraints = self.comparison_constraints(&map);
        self.numbers.generalized(&map);
        let mut row_ids = BTreeSet::new();
        self.collect_all_row_meta_ids(ty, &mut row_ids);
        self.retain_expressible_rows(ty, &mut row_ids);
        self.generalized_rows
            .extend(row_ids.difference(env_row_metas).copied());
        let row_map: BTreeMap<usize, RowTail> = row_ids
            .difference(env_row_metas)
            .enumerate()
            .map(|(idx, id)| (*id, RowTail::Var(format!("__re{idx}"))))
            .collect();
        let resolved = self.resolve(ty);
        // The kinds of the generalized variables, and the kind variables left in them that
        // no variable of the environment has, generalized with them (Emet ADR 0078 I10).
        let var_kinds: BTreeMap<String, Kind> = map
            .iter()
            .filter_map(|(id, v)| match v {
                Ty::Var(name) => Some((name.clone(), self.kinds.resolve(&self.meta_kinds[*id]))),
                _ => None,
            })
            .collect();
        let env_kinds: Vec<&Kind> = env_metas
            .iter()
            .filter_map(|id| self.meta_kinds.get(*id))
            .collect();
        let env_kind_vars = self.kinds.free_vars(&env_kinds);
        let kind_vars: Vec<usize> = self
            .kinds
            .free_vars(&var_kinds.values().collect::<Vec<_>>())
            .into_iter()
            .filter(|v| !env_kind_vars.contains(v))
            .collect();
        Scheme {
            var_kinds,
            kind_vars,
            constraints,
            ty: replace_metas_with_vars_and_rows(&resolved, &map, &row_map),
            literals: None,
        }
    }

    /// Checks `actual <= expected` (with `Nat <: Int <: Rat`, covariance, and meta unification),
    /// recording index equalities in `index_eqs` if `expected` and `actual` contain index expressions.
    fn unify_sub(
        &mut self,
        actual: &Ty,
        expected: &Ty,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Result<(), TypeErrKind> {
        let a = subst_skolem(&self.resolve(actual), local_eqs);
        let e = subst_skolem(&self.resolve(expected), local_eqs);
        let a = a.strip_refined().clone();
        let e = e.strip_refined().clone();

        if a == e {
            return Ok(());
        }

        // Handle integer index expressions (IntLit / Arith / Meta / value-kinded Vars)
        if is_index_ty(&a) || is_index_ty(&e) {
            if let (Ty::Meta { id, .. }, other) | (other, Ty::Meta { id, .. }) = (&a, &e) {
                if !self.occurs(*id, other) {
                    self.metas[*id] = Some(other.clone());
                }
                return Ok(());
            }
            if let Some((id, solved)) =
                solve_linear_meta(&a, &e).or_else(|| solve_linear_meta(&e, &a))
                && !self.occurs(id, &solved)
            {
                if let Some(lin) = ty_to_lin_expr(&solved)
                    && lin.coeffs.is_empty()
                    && lin.constant < 0
                {
                    return Err(TypeErrKind::index_mismatch(a, e));
                }
                self.metas[id] = Some(solved);
                return Ok(());
            }
            if has_meta(&a) || has_meta(&e) {
                self.pending_indices.push(PendingIndexObligation {
                    lhs: a,
                    rhs: e,
                    assumptions: assumptions.to_vec(),
                    span: ByteRange::new(0, 0),
                });
                return Ok(());
            }
            if let (Some(la), Some(le)) = (ty_to_lin_expr(&a), ty_to_lin_expr(&e)) {
                let goal = Pred::eq(&la, &le);
                if entails(assumptions, &goal) {
                    return Ok(());
                }
                return Err(TypeErrKind::index_mismatch(a, e));
            }
        }

        if let Some(r) = self.unify_higher(&a, &e, true, assumptions, local_eqs) {
            return r;
        }

        match (&a, &e) {
            (Ty::Meta { id: id1, .. }, Ty::Meta { id: id2, .. }) if id1 == id2 => Ok(()),
            (Ty::Meta { id, level, .. }, other) | (other, Ty::Meta { id, level, .. }) => {
                if self.occurs(*id, other) {
                    Err(TypeErrKind::mismatch(a, e))
                } else {
                    self.bind_meta(*id, *level, other)
                }
            }
            // Numeric widening Nat <: Int <: Rat. A `Nat` is a fixed-width integer where its
            // conversion is recorded (Emet ADR 0144).
            (Ty::Nat, Ty::Int | Ty::Rat) | (Ty::Int, Ty::Rat) => Ok(()),
            (Ty::Nat, Ty::Con(w)) if self.numbers.accepts_nat_as(w) => Ok(()),
            (Ty::List(x), Ty::List(y)) => self.unify_sub(x, y, assumptions, local_eqs),
            (Ty::Maybe(x), Ty::Maybe(y)) => self.unify_sub(x, y, assumptions, local_eqs),
            (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => {
                for (x, y) in xs.iter().zip(ys.iter()) {
                    self.unify_sub(x, y, assumptions, local_eqs)?;
                }
                Ok(())
            }
            (Ty::Tuple(xs), Ty::App(head, second))
                if xs.len() == 2 && matches!(head.as_ref(), Ty::App(..)) =>
            {
                let Ty::App(ctor, first) = head.as_ref() else {
                    return Err(TypeErrKind::mismatch(a, e));
                };
                self.unify_exact(
                    &Ty::Con("__Tuple2".to_owned()),
                    ctor,
                    assumptions,
                    local_eqs,
                )?;
                self.unify_sub(&xs[0], first, assumptions, local_eqs)?;
                self.unify_sub(&xs[1], second, assumptions, local_eqs)
            }
            (Ty::App(head, second), Ty::Tuple(xs))
                if xs.len() == 2 && matches!(head.as_ref(), Ty::App(..)) =>
            {
                let Ty::App(ctor, first) = head.as_ref() else {
                    return Err(TypeErrKind::mismatch(a, e));
                };
                self.unify_exact(
                    ctor,
                    &Ty::Con("__Tuple2".to_owned()),
                    assumptions,
                    local_eqs,
                )?;
                self.unify_sub(first, &xs[0], assumptions, local_eqs)?;
                self.unify_sub(second, &xs[1], assumptions, local_eqs)
            }
            (
                Ty::Fun {
                    multiplicity: m1,
                    param: p1,
                    effect: ef1,
                    ret: r1,
                    ..
                },
                Ty::Fun {
                    multiplicity: m2,
                    param: p2,
                    effect: ef2,
                    ret: r2,
                    ..
                },
            ) => {
                if m1 != m2 {
                    return Err(TypeErrKind::mismatch(a, e));
                }
                self.unify_sub(p2, p1, assumptions, local_eqs)?;
                self.unify_row_sub(ef1, ef2, assumptions, local_eqs)?;
                self.unify_sub(r1, r2, assumptions, local_eqs)
            }
            (Ty::Con(n1), Ty::Con(n2)) if n1 == n2 => Ok(()),
            (Ty::Var(v1), Ty::Var(v2)) if v1 == v2 => Ok(()),
            (Ty::Skolem { id: id1, .. }, Ty::Skolem { id: id2, .. }) if id1 == id2 => Ok(()),
            // A row argument is invariant (Emet ADR 0077 I8).
            (Ty::Row(r1), Ty::Row(r2)) => self.unify_row_arg(r1, r2, assumptions, local_eqs),
            (Ty::RecordRow(r1), Ty::RecordRow(r2)) => {
                self.unify_record_row(r1, r2, true, assumptions, local_eqs)
            }
            (Ty::RecordRow(rec), Ty::Row(eff)) | (Ty::Row(eff), Ty::RecordRow(rec))
                if eff.effects.is_empty() =>
            {
                let empty_rec = RecordRow {
                    fields: BTreeMap::new(),
                    tail: eff.tail.clone(),
                };
                self.unify_record_row(rec, &empty_rec, true, assumptions, local_eqs)
            }
            _ if self.haskell_heads_differ(&a, &e) => Err(TypeErrKind::mismatch(a, e)),
            _ => {
                let left_app = self.decompose_app_for_unify(&a, &e, assumptions, local_eqs)?;
                let right_app = self.decompose_app_for_unify(&e, &a, assumptions, local_eqs)?;
                if let (Some((f1, a1)), Some((f2, a2))) = (left_app, right_app) {
                    self.unify_exact(&f1, &f2, assumptions, local_eqs)?;
                    self.unify_sub(&a1, &a2, assumptions, local_eqs)
                } else {
                    Err(TypeErrKind::mismatch(a, e))
                }
            }
        }
    }

    /// Whether `a` and `b` have different constructors at the head and one of them is a type of
    /// Haskell. The mismatch names the whole types, from which the help is chosen (Emet ADR
    /// 0153).
    fn haskell_heads_differ(&self, a: &Ty, b: &Ty) -> bool {
        let names = self.env.haskell_types.names();
        (names::has_haskell_head(a, names) || names::has_haskell_head(b, names))
            && matches!((head_con_name(a), head_con_name(b)), (Some(x), Some(y)) if x != y)
    }

    fn unify_exact(
        &mut self,
        t1: &Ty,
        t2: &Ty,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Result<(), TypeErrKind> {
        let a = subst_skolem(&self.resolve(t1), local_eqs)
            .strip_refined()
            .clone();
        let b = subst_skolem(&self.resolve(t2), local_eqs)
            .strip_refined()
            .clone();
        if a == b {
            return Ok(());
        }
        if is_index_ty(&a) || is_index_ty(&b) {
            if let (Ty::Meta { id, .. }, other) | (other, Ty::Meta { id, .. }) = (&a, &b) {
                if !self.occurs(*id, other) {
                    self.metas[*id] = Some(other.clone());
                }
                return Ok(());
            }
            if let Some((id, solved)) =
                solve_linear_meta(&a, &b).or_else(|| solve_linear_meta(&b, &a))
                && !self.occurs(id, &solved)
            {
                if let Some(lin) = ty_to_lin_expr(&solved)
                    && lin.coeffs.is_empty()
                    && lin.constant < 0
                {
                    return Err(TypeErrKind::index_mismatch(a, b));
                }
                self.metas[id] = Some(solved);
                return Ok(());
            }
            if has_meta(&a) || has_meta(&b) {
                self.pending_indices.push(PendingIndexObligation {
                    lhs: a,
                    rhs: b,
                    assumptions: assumptions.to_vec(),
                    span: ByteRange::new(0, 0),
                });
                return Ok(());
            }
            if let (Some(la), Some(lb)) = (ty_to_lin_expr(&a), ty_to_lin_expr(&b)) {
                if entails(assumptions, &Pred::eq(&la, &lb)) {
                    return Ok(());
                }
                return Err(TypeErrKind::index_mismatch(a, b));
            }
        }
        if let Some(r) = self.unify_higher(&a, &b, false, assumptions, local_eqs) {
            return r;
        }
        match (&a, &b) {
            (Ty::Meta { id, level, .. }, other) | (other, Ty::Meta { id, level, .. }) => {
                if self.occurs(*id, other) {
                    Err(TypeErrKind::mismatch(a, b))
                } else {
                    self.bind_meta(*id, *level, other)
                }
            }
            (Ty::List(x), Ty::List(y)) => self.unify_exact(x, y, assumptions, local_eqs),
            (Ty::Maybe(x), Ty::Maybe(y)) => self.unify_exact(x, y, assumptions, local_eqs),
            (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => {
                for (x, y) in xs.iter().zip(ys.iter()) {
                    self.unify_exact(x, y, assumptions, local_eqs)?;
                }
                Ok(())
            }
            (
                Ty::Fun {
                    multiplicity: m1,
                    param: p1,
                    effect: ef1,
                    ret: r1,
                    ..
                },
                Ty::Fun {
                    multiplicity: m2,
                    param: p2,
                    effect: ef2,
                    ret: r2,
                    ..
                },
            ) => {
                if m1 != m2 {
                    return Err(TypeErrKind::mismatch(a, b));
                }
                self.unify_exact(p1, p2, assumptions, local_eqs)?;
                self.unify_row_exact(ef1, ef2, assumptions, local_eqs)?;
                self.unify_exact(r1, r2, assumptions, local_eqs)
            }
            (Ty::Row(r1), Ty::Row(r2)) => self.unify_row_arg(r1, r2, assumptions, local_eqs),
            (Ty::RecordRow(r1), Ty::RecordRow(r2)) => {
                self.unify_record_row(r1, r2, false, assumptions, local_eqs)
            }
            (Ty::RecordRow(rec), Ty::Row(eff)) | (Ty::Row(eff), Ty::RecordRow(rec))
                if eff.effects.is_empty() =>
            {
                let empty_rec = RecordRow {
                    fields: BTreeMap::new(),
                    tail: eff.tail.clone(),
                };
                self.unify_record_row(rec, &empty_rec, false, assumptions, local_eqs)
            }
            _ if self.haskell_heads_differ(&a, &b) => Err(TypeErrKind::mismatch(a, b)),
            _ => {
                let left_app = self.decompose_app_for_unify(&a, &b, assumptions, local_eqs)?;
                let right_app = self.decompose_app_for_unify(&b, &a, assumptions, local_eqs)?;
                if let (Some((f1, a1)), Some((f2, a2))) = (left_app, right_app) {
                    self.unify_exact(&f1, &f2, assumptions, local_eqs)?;
                    self.unify_exact(&a1, &a2, assumptions, local_eqs)
                } else {
                    Err(TypeErrKind::mismatch(a, b))
                }
            }
        }
    }

    /// The rules of Emet ADR 0076 that come before the first-order rules, for the resolved
    /// types `a` and `e`: two `forall` types are compared by giving their binders the same
    /// new skolems; a `forall` type equals no other type; a type operator (an unapplied
    /// synonym or `Ty::Lam`) is compared by applying both sides to new skolems (η); and
    /// an inference variable applied to skolems of `forall` is solved by the Miller rule,
    /// or else by the first-order rules, or else deferred. `None` leaves the pair to the
    /// first-order rules. `sub` selects `unify_sub` for the parts.
    fn unify_higher(
        &mut self,
        a: &Ty,
        e: &Ty,
        sub: bool,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Option<Result<(), TypeErrKind>> {
        match (a, e) {
            (
                Ty::Forall {
                    binders: b1,
                    body: t1,
                },
                Ty::Forall {
                    binders: b2,
                    body: t2,
                },
            ) => {
                if b1.len() != b2.len()
                    || b1.iter().zip(b2).any(|((_, s1), (_, s2))| {
                        if *s1 == Kind::Row || *s2 == Kind::Row {
                            s1 != s2
                        } else {
                            self.kinds.unify(s1, s2).is_err()
                        }
                    })
                {
                    return Some(Err(TypeErrKind::mismatch(a.clone(), e.clone())));
                }
                self.level += 1;
                let (mut m1, mut m2, mut r1, mut r2) = (
                    BTreeMap::new(),
                    BTreeMap::new(),
                    BTreeMap::new(),
                    BTreeMap::new(),
                );
                let kinds = self.forall_binder_kinds(b1);
                for (((n1, k), (n2, _)), sk_kind) in b1.iter().zip(b2).zip(kinds) {
                    if *k == Kind::Row {
                        let row = self.fresh_forall_row_skolem(n1);
                        r1.insert(n1.clone(), row.clone());
                        r2.insert(n2.clone(), row);
                    } else {
                        let sk = self.fresh_forall_skolem(n1, sk_kind);
                        m1.insert(n1.clone(), sk.clone());
                        m2.insert(n2.clone(), sk);
                    }
                }
                let o1 = subst_ty_with_rows(t1, &m1, &r1);
                let o2 = subst_ty_with_rows(t2, &m2, &r2);
                let r = if sub {
                    self.unify_sub(&o1, &o2, assumptions, local_eqs)
                } else {
                    self.unify_exact(&o1, &o2, assumptions, local_eqs)
                };
                self.level -= 1;
                return Some(r);
            }
            (Ty::Forall { .. }, _) | (_, Ty::Forall { .. }) => {
                return Some(Err(TypeErrKind::mismatch(a.clone(), e.clone())));
            }
            _ => {}
        }

        let remaining = |t: &Ty| match t {
            Ty::SynApp { name, args } => self
                .env
                .type_synonyms
                .get(name)
                .map_or(0, |s| s.params.len().saturating_sub(args.len())),
            Ty::Lam { params, .. } => params.len(),
            _ => 0,
        };
        let n = remaining(a).max(remaining(e));
        if n > 0 && !matches!(a, Ty::Meta { .. }) && !matches!(e, Ty::Meta { .. }) {
            let mut aa = a.clone();
            let mut ee = e.clone();
            for i in 0..n {
                // Level 0: these skolems are never inner `forall` skolems.
                let kind = self.kinds.fresh();
                let sk = self.fresh_skolem_at(&format!("t{i}"), 0, SkolemOrigin::Forall, kind);
                aa = Ty::App(Box::new(aa), Box::new(sk.clone()));
                ee = Ty::App(Box::new(ee), Box::new(sk));
            }
            let (aa, ee) = (self.resolve(&aa), self.resolve(&ee));
            if aa == a.clone() || ee == e.clone() {
                return Some(Err(TypeErrKind::mismatch(a.clone(), e.clone())));
            }
            return Some(self.unify_exact(&aa, &ee, assumptions, local_eqs));
        }

        for lhs in [a, e] {
            let rhs = if std::ptr::eq(lhs, a) { e } else { a };
            let (head, args) = app_spine(lhs);
            let Ty::Meta {
                id: fid,
                level: flevel,
                ..
            } = head
            else {
                continue;
            };
            if !args.iter().any(|t| self.is_forall_skolem(t)) {
                continue;
            }
            if let Some(sol) = self.miller_solution(*fid, *flevel, &args, rhs) {
                return Some(self.bind_meta(*fid, *flevel, &sol));
            }
            if self.no_defer {
                return None;
            }
            let snap = self.snapshot();
            self.no_defer = true;
            let r = if sub {
                self.unify_sub(a, e, assumptions, local_eqs)
            } else {
                self.unify_exact(a, e, assumptions, local_eqs)
            };
            self.no_defer = false;
            if r.is_err() {
                self.restore(snap);
                self.pending_applications
                    .push((a.clone(), e.clone(), self.current_span));
            }
            return Some(Ok(()));
        }
        None
    }

    /// The Miller-pattern solution of `?f args ~ rhs` (Emet ADR 0076): when `args` are
    /// distinct skolems of `forall` of levels inside `?f`'s, `?f` does not occur in
    /// `rhs`, and every skolem of `forall` of a level inside `?f`'s in `rhs` is one of
    /// `args`, it is the η-reduced `\args. rhs`.
    fn miller_solution(&self, fid: usize, flevel: usize, args: &[&Ty], rhs: &Ty) -> Option<Ty> {
        // The skolems with the kinds of the parameters: a row skolem `<|s>` is a parameter
        // of kind `Row` (Emet ADR 0077).
        let mut ids: Vec<usize> = Vec::with_capacity(args.len());
        let mut kinds = Vec::with_capacity(args.len());
        for t in args {
            let (id, kind) = match t {
                // The parameter has the skolem's kind (Emet ADR 0078).
                Ty::Skolem { id, kind, .. } if is_inner_forall_skolem(t, flevel) => {
                    (*id, kind.clone())
                }
                Ty::Row(EffRow {
                    effects,
                    tail:
                        RowTail::Skolem {
                            id,
                            level,
                            origin: SkolemOrigin::Forall,
                            ..
                        },
                }) if effects.is_empty() && *level > flevel => (*id, Kind::Row),
                _ => return None,
            };
            if ids.contains(&id) {
                return None;
            }
            ids.push(id);
            kinds.push(kind);
        }
        let rhs = self.resolve(rhs);
        if self.occurs(fid, &rhs) || ty_has_forall(&rhs) {
            return None;
        }
        let mut inner = BTreeSet::new();
        self.collect_inner_skolems(flevel, &rhs, &mut inner);
        if inner.iter().any(|id| !ids.contains(id)) {
            return None;
        }
        let params: Vec<(String, Kind)> = kinds
            .into_iter()
            .enumerate()
            .map(|(i, k)| (format!("__l{i}"), k))
            .collect();
        let map: BTreeMap<usize, Ty> = ids
            .iter()
            .zip(&params)
            .map(|(id, (p, k))| {
                let v = if *k == Kind::Row {
                    Ty::row_var(p)
                } else {
                    Ty::Var(p.clone())
                };
                (*id, v)
            })
            .collect();
        Some(eta_reduce_lam(params, subst_skolem(&rhs, &map)))
    }

    /// The skolems of `forall` (types and rows) of a level greater than `level` in `ty`.
    fn collect_inner_skolems(&self, level: usize, ty: &Ty, out: &mut BTreeSet<usize>) {
        let visit_tail = |tail: &RowTail, out: &mut BTreeSet<usize>| {
            if let RowTail::Skolem {
                id,
                level: l,
                origin: SkolemOrigin::Forall,
                ..
            } = tail
                && *l > level
            {
                out.insert(*id);
            }
        };
        match ty {
            Ty::Skolem { id, .. } => {
                if is_inner_forall_skolem(ty, level) {
                    out.insert(*id);
                }
            }
            Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => {
                self.collect_inner_skolems(level, a, out);
            }
            Ty::Tuple(xs) => {
                for x in xs {
                    self.collect_inner_skolems(level, x, out);
                }
            }
            Ty::Fun {
                param, effect, ret, ..
            } => {
                self.collect_inner_skolems(level, param, out);
                for x in &effect.effects {
                    self.collect_inner_skolems(level, x, out);
                }
                visit_tail(&effect.tail, out);
                self.collect_inner_skolems(level, ret, out);
            }
            Ty::Eff(eff, inner) => {
                for x in &eff.effects {
                    self.collect_inner_skolems(level, x, out);
                }
                visit_tail(&eff.tail, out);
                self.collect_inner_skolems(level, inner, out);
            }
            Ty::App(f, a) | Ty::Arith(_, f, a) => {
                self.collect_inner_skolems(level, f, out);
                self.collect_inner_skolems(level, a, out);
            }
            Ty::Forall { body, .. } | Ty::Lam { body, .. } => {
                self.collect_inner_skolems(level, body, out);
            }
            Ty::SynApp { args, .. } => {
                for x in args {
                    self.collect_inner_skolems(level, x, out);
                }
            }
            Ty::Row(row) => {
                for x in &row.effects {
                    self.collect_inner_skolems(level, x, out);
                }
                visit_tail(&row.tail, out);
            }
            _ => {}
        }
    }

    /// Tries the deferred applications again (Emet ADR 0076); those that the first-order
    /// rules still do not solve are `E02117`.
    fn resolve_pending_applications(&mut self) {
        let pending = std::mem::take(&mut self.pending_applications);
        self.no_defer = true;
        for (a, e, span) in pending {
            if self.unify_exact(&a, &e, &[], &BTreeMap::new()).is_err() {
                let (a, e) = (self.resolve(&a), self.resolve(&e));
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02117"),
                    span_for(self.file, self.source, span),
                    format!(
                        "cannot solve `{a}` ~ `{e}`: an inference variable is applied to a `forall`-bound type; add a type annotation here"
                    ),
                ));
            }
        }
        self.no_defer = false;
    }

    fn decompose_app_for_unify(
        &mut self,
        ty: &Ty,
        other: &Ty,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Result<Option<(Ty, Ty)>, TypeErrKind> {
        if let Ty::Fun {
            multiplicity,
            effect,
            ..
        } = ty
            && *multiplicity == Multiplicity::Many
            && !effect.is_pure()
            && matches!(other, Ty::App(..))
        {
            self.unify_row_exact(effect, &EffRow::pure(), assumptions, local_eqs)?;
            return Ok(decompose_app(&self.resolve(ty)));
        }
        Ok(decompose_app(ty))
    }

    fn join_tys(
        &mut self,
        t1: &Ty,
        t2: &Ty,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Option<Ty> {
        let a = subst_skolem(&self.resolve(t1), local_eqs)
            .strip_refined()
            .clone();
        let b = subst_skolem(&self.resolve(t2), local_eqs)
            .strip_refined()
            .clone();
        // The caller converts a `Nat` in the values (Emet ADR 0144).
        for (from, to) in [(&a, &b), (&b, &a)] {
            let (result, _) =
                self.with_nat(|engine| engine.unify_sub(from, to, assumptions, local_eqs));
            if result.is_ok() {
                return Some(self.resolve(to));
            }
        }
        if let (Some(ta), Some(tb)) = (a.numeric_tier(), b.numeric_tier()) {
            return Some(match join_numeric_tier(ta, tb) {
                NumericTier::Nat => Ty::Nat,
                NumericTier::Int => Ty::Int,
                NumericTier::Rat => Ty::Rat,
            });
        }
        match (&a, &b) {
            (Ty::List(x), Ty::List(y)) => self
                .join_tys(x, y, assumptions, local_eqs)
                .map(|t| Ty::List(Box::new(t))),
            (Ty::Maybe(x), Ty::Maybe(y)) => self
                .join_tys(x, y, assumptions, local_eqs)
                .map(|t| Ty::Maybe(Box::new(t))),
            (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => {
                let mut out = Vec::with_capacity(xs.len());
                for (x, y) in xs.iter().zip(ys.iter()) {
                    out.push(self.join_tys(x, y, assumptions, local_eqs)?);
                }
                Some(Ty::Tuple(out))
            }
            _ => None,
        }
    }

    fn check_refinement_obligation(
        &mut self,
        expr: &Expr,
        span: ByteRange,
        expected: &Ty,
        assumptions: &[Pred],
        scope: &ScopeEnv<'_>,
    ) {
        let Ty::Refined { var, base, pred } = self.resolve(expected).unlazy().clone() else {
            return;
        };
        let goal = match expr_to_lin_opt(expr) {
            Some(lin) => pred.substitute_var(&var, &lin),
            None => (*pred).clone(),
        };
        let goal = self.refinement_pred(&base, &goal);
        // Also incorporate any refinement predicate from `expr` itself if `expr` is a variable with a refined type
        let mut extra_assumptions = assumptions.to_vec();
        if let Expr::Var(vname) = expr
            && let Some(sc) = scope.get(vname)
        {
            if let Ty::Refined {
                var: rv,
                base: rbase,
                pred: rpred,
            } = self.resolve(&sc.ty).unlazy()
            {
                let known = self.refinement_pred(rbase, rpred);
                extra_assumptions.push(known.substitute_var(rv, &LinExpr::var(vname)));
                if matches!(rbase.strip_refined(), Ty::Nat) {
                    extra_assumptions.push(Pred::ge(&LinExpr::var(vname), &LinExpr::constant(0)));
                }
            } else if matches!(self.resolve(&sc.ty).strip_refined(), Ty::Nat) {
                extra_assumptions.push(Pred::ge(&LinExpr::var(vname), &LinExpr::constant(0)));
            }
        }
        if matches!(base.strip_refined(), Ty::Nat)
            && let Some(lin) = expr_to_lin_opt(expr)
        {
            extra_assumptions.push(Pred::ge(&lin, &LinExpr::constant(0)));
        }
        if !entails(&extra_assumptions, &goal) {
            self.bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02111"),
                span_for(self.file, self.source, span),
                format!("refinement constraint `{var} :: {base}` is not satisfied by expression"),
            ));
        }
    }

    /// Whether a mismatch between `found` and `expected` is one of polymorphism (Emet ADR
    /// 0076): one side is a `forall` type or a skolem of `forall`.
    fn is_polymorphism_mismatch(&self, found: &Ty, expected: &Ty) -> bool {
        let poly = |t: &Ty| matches!(t, Ty::Forall { .. }) || self.is_forall_skolem(t);
        poly(found) || poly(expected)
    }

    fn emit_type_err(&mut self, span: ByteRange, err: TypeErrKind) {
        match err {
            TypeErrKind::Mismatch(pair) if self.is_polymorphism_mismatch(&pair.0, &pair.1) => {
                let (found, expected) = *pair;
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02116"),
                    span_for(self.file, self.source, span),
                    format!(
                        "type is not polymorphic enough: expected `{expected}`, found `{found}`"
                    ),
                ));
            }
            TypeErrKind::EffectMismatch(pair)
                if self.is_forall_row_tail(&pair.0.tail)
                    || self.is_forall_row_tail(&pair.1.tail) =>
            {
                let (found, expected) = *pair;
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02116"),
                    span_for(self.file, self.source, span),
                    format!(
                        "effect row is not polymorphic enough: expected `{expected}`, found `{found}`"
                    ),
                ));
            }
            TypeErrKind::KindMismatch(err) => {
                let (ty, found, expected) = *err;
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02110"),
                    span_for(self.file, self.source, span),
                    format!(
                        "kind mismatch: `{ty}` has kind `{found}`, but the inferred type needs kind `{expected}`"
                    ),
                ));
            }
            TypeErrKind::DuplicateLabel(label) => {
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02108"),
                    span_for(self.file, self.source, span),
                    format!(
                        "duplicate field `{label}`: the rest of this record must not have `{label}`; pass a record without it, or update it with `:=`"
                    ),
                ));
            }
            TypeErrKind::UnknownLack { label, row } => {
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02108"),
                    span_for(self.file, self.source, span),
                    format!(
                        "the row variable `{row}` may have the field `{label}`; write `{label}` before `| {row}` in the type signature"
                    ),
                ));
            }
            TypeErrKind::Escape(name) => {
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02116"),
                    span_for(self.file, self.source, span),
                    format!("the `forall`-bound type `{name}` would escape its scope"),
                ));
            }
            TypeErrKind::Mismatch(pair) => {
                let (found, expected) = *pair;
                self.mismatch_spans.push(span);
                let help = names::mismatch_help(
                    self.resolve(&expected).strip_refined(),
                    self.resolve(&found).strip_refined(),
                    self.env.haskell_types.names(),
                )
                .or_else(|| {
                    floats::conversion_help(&self.resolve(&expected), &self.resolve(&found))
                });
                self.bag.push(with_optional_help(
                    Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        span_for(self.file, self.source, span),
                        format!("type mismatch: expected `{expected}`, found `{found}`"),
                    ),
                    help,
                ));
            }
            TypeErrKind::IndexMismatch(pair) => {
                let (found, expected) = *pair;
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02111"),
                    span_for(self.file, self.source, span),
                    format!("dependent index mismatch: expected `{expected}`, found `{found}`"),
                ));
            }
            TypeErrKind::EffectMismatch(pair) => {
                let (found, expected) = *pair;
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E04001"),
                    span_for(self.file, self.source, span),
                    format!("unhandled algebraic effect: expected `{expected}`, found `{found}`"),
                ));
            }
        }
    }

    /// Compares an effect site's row with the ambient row, with the dependent parameters of
    /// `scope` as the checker state that `unify_row_sub` reads (ADR 0069).
    fn unify_effect_site(
        &mut self,
        scope: &ScopeEnv<'_>,
        actual: &EffRow,
        expected: &EffRow,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Result<(), TypeErrKind> {
        self.effect_dep_labels.clone_from(&scope.dep_labels);
        self.unify_row_sub(actual, expected, assumptions, local_eqs)
    }

    fn unify_row_sub(
        &mut self,
        actual: &EffRow,
        expected: &EffRow,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Result<(), TypeErrKind> {
        let a = self.resolve_row(actual);
        let e = self.resolve_row(expected);

        if a.is_pure() {
            return Ok(());
        }
        if a == e {
            return Ok(());
        }

        let mut missing_from_e = Vec::new();
        for ae in &a.effects {
            let ae_head = head_con_name(ae);
            let mut matched = false;
            for ee in &e.effects {
                if ae_head.is_some()
                    && ae_head == head_con_name(ee)
                    && self.unify_exact(ae, ee, assumptions, local_eqs).is_ok()
                {
                    matched = true;
                    break;
                }
            }
            // ADR 0064: the bare `E` satisfies the labelled requirement `E arg`.
            // ADR 0069: a type-variable argument is a label only for a dependent parameter.
            if !matched
                && let Some(base) = effect_label_base(
                    ae,
                    &self
                        .effect_dep_labels
                        .union(&self.fresh_dep_labels)
                        .cloned()
                        .collect(),
                )
                && e.effects.iter().any(|ee| ee == base)
            {
                matched = true;
            }
            if !matched {
                missing_from_e.push(ae.clone());
            }
        }

        if !missing_from_e.is_empty() {
            if let RowTail::Meta {
                id: e_id,
                level: e_level,
            } = e.tail
            {
                let tail = self.fresh_row_tail_meta();
                self.bind_row_meta(
                    e_id,
                    e_level,
                    EffRow {
                        effects: missing_from_e,
                        tail,
                    },
                )?;
            } else {
                return Err(TypeErrKind::effect_mismatch(a, e));
            }
        }

        let e2 = self.resolve_row(&e);
        match (&a.tail, &e2.tail) {
            (RowTail::Closed, _) => Ok(()),
            (RowTail::Meta { id: id1, .. }, RowTail::Meta { id: id2, .. }) if id1 == id2 => Ok(()),
            (RowTail::Meta { id, level }, RowTail::Closed) => {
                self.bind_row_meta(*id, *level, EffRow::pure())
            }
            (RowTail::Meta { .. }, RowTail::Skolem { .. } | RowTail::Var(_)) => Ok(()),
            (RowTail::Meta { id: id1, level }, RowTail::Meta { .. }) => {
                if !self.row_occurs(*id1, &e2) {
                    self.bind_row_meta(
                        *id1,
                        *level,
                        EffRow {
                            effects: Vec::new(),
                            tail: e2.tail.clone(),
                        },
                    )?;
                }
                Ok(())
            }
            (RowTail::Skolem { id: s1, .. }, RowTail::Skolem { id: s2, .. }) if s1 == s2 => Ok(()),
            (RowTail::Var(v1), RowTail::Var(v2)) if v1 == v2 => Ok(()),
            (_, RowTail::Meta { id: e_id, level }) => {
                let tail_row = EffRow {
                    effects: Vec::new(),
                    tail: a.tail.clone(),
                };
                if !self.row_occurs(*e_id, &tail_row) {
                    self.bind_row_meta(*e_id, *level, tail_row)
                } else {
                    Err(TypeErrKind::effect_mismatch(a, e2))
                }
            }
            _ => Err(TypeErrKind::effect_mismatch(a, e2)),
        }
    }

    /// Unifies the row arguments `r1` and `r2` (Emet ADR 0077). They are invariant: the
    /// elements may be in another order, but no element is left over unless the tail of
    /// the other row is an inference variable. The elements of the same label pair in the
    /// order they were written, so that the solution depends only on that order (I7).
    fn unify_row_arg(
        &mut self,
        r1: &EffRow,
        r2: &EffRow,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Result<(), TypeErrKind> {
        let a = self.resolve_row(r1).sorted_by_label();
        let b = self.resolve_row(r2).sorted_by_label();
        if a == b {
            return Ok(());
        }
        let labels: BTreeSet<Option<String>> = a
            .effects
            .iter()
            .chain(&b.effects)
            .map(head_con_name)
            .collect();
        let mut only_a = Vec::new();
        let mut only_b = Vec::new();
        for label in labels {
            let xs: Vec<&Ty> = a
                .effects
                .iter()
                .filter(|e| head_con_name(e) == label)
                .collect();
            let ys: Vec<&Ty> = b
                .effects
                .iter()
                .filter(|e| head_con_name(e) == label)
                .collect();
            let n = xs.len().min(ys.len());
            for (x, y) in xs.iter().zip(&ys) {
                self.unify_exact(x, y, assumptions, local_eqs)?;
            }
            only_a.extend(xs[n..].iter().map(|t| (*t).clone()));
            only_b.extend(ys[n..].iter().map(|t| (*t).clone()));
        }
        let mismatch = || TypeErrKind::effect_mismatch(a.clone(), b.clone());
        match (&a.tail, &b.tail) {
            (t1, t2) if only_a.is_empty() && only_b.is_empty() && t1 == t2 => Ok(()),
            (RowTail::Meta { id: ida, level: la }, RowTail::Meta { id: idb, level: lb })
                if ida != idb =>
            {
                let tail = self.fresh_row_tail_meta();
                self.bind_row_meta(
                    *ida,
                    *la,
                    EffRow {
                        effects: only_b,
                        tail: tail.clone(),
                    },
                )?;
                self.bind_row_meta(
                    *idb,
                    *lb,
                    EffRow {
                        effects: only_a,
                        tail,
                    },
                )
            }
            (RowTail::Meta { id, level }, other)
                if only_a.is_empty()
                    && !matches!(other, RowTail::Meta { id: o, .. } if o == id) =>
            {
                self.bind_row_meta(
                    *id,
                    *level,
                    EffRow {
                        effects: only_b,
                        tail: other.clone(),
                    },
                )
            }
            (other, RowTail::Meta { id, level })
                if only_b.is_empty()
                    && !matches!(other, RowTail::Meta { id: o, .. } if o == id) =>
            {
                self.bind_row_meta(
                    *id,
                    *level,
                    EffRow {
                        effects: only_a,
                        tail: other.clone(),
                    },
                )
            }
            _ => Err(mismatch()),
        }
    }

    fn unify_row_exact(
        &mut self,
        r1: &EffRow,
        r2: &EffRow,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Result<(), TypeErrKind> {
        let a = self.resolve_row(r1);
        let b = self.resolve_row(r2);
        if a == b {
            return Ok(());
        }
        let mut only_a = Vec::new();
        let mut matched_b = vec![false; b.effects.len()];
        for ae in &a.effects {
            let ae_head = head_con_name(ae);
            let mut found = false;
            for (bi, be) in b.effects.iter().enumerate() {
                if !matched_b[bi]
                    && ae_head.is_some()
                    && ae_head == head_con_name(be)
                    && self.unify_exact(ae, be, assumptions, local_eqs).is_ok()
                {
                    matched_b[bi] = true;
                    found = true;
                    break;
                }
            }
            if !found {
                only_a.push(ae.clone());
            }
        }
        let only_b: Vec<Ty> = b
            .effects
            .iter()
            .zip(matched_b.iter())
            .filter_map(|(be, m)| (!*m).then_some(be.clone()))
            .collect();

        if !only_a.is_empty() {
            let RowTail::Meta { id: b_id, level } = b.tail else {
                return Err(TypeErrKind::effect_mismatch(a, b));
            };
            let tail = self.fresh_row_tail_meta();
            self.bind_row_meta(
                b_id,
                level,
                EffRow {
                    effects: only_a,
                    tail,
                },
            )?;
        }
        if !only_b.is_empty() {
            let RowTail::Meta { id: a_id, level } = a.tail else {
                return Err(TypeErrKind::effect_mismatch(a, b));
            };
            let tail = self.fresh_row_tail_meta();
            self.bind_row_meta(
                a_id,
                level,
                EffRow {
                    effects: only_b,
                    tail,
                },
            )?;
        }

        let a2 = self.resolve_row(&a);
        let b2 = self.resolve_row(&b);
        match (&a2.tail, &b2.tail) {
            (t1, t2) if t1 == t2 => Ok(()),
            (RowTail::Meta { id, level }, other) | (other, RowTail::Meta { id, level }) => {
                let row = EffRow {
                    effects: Vec::new(),
                    tail: other.clone(),
                };
                if !self.row_occurs(*id, &row) {
                    self.bind_row_meta(*id, *level, row)
                } else {
                    Err(TypeErrKind::effect_mismatch(a2, b2))
                }
            }
            _ => Err(TypeErrKind::effect_mismatch(a2, b2)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_expr(
        &mut self,
        expr: &Expr,
        span: ByteRange,
        expected: &Ty,
        scope: &ScopeEnv<'_>,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
        refs: &mut BTreeSet<String>,
        ambient: &EffRow,
    ) -> Ty {
        let exp = subst_skolem(&self.resolve(expected), local_eqs);
        if let Ty::Forall { binders, body } = &exp {
            return self.check_against_forall(
                expr,
                span,
                &exp,
                binders,
                body,
                scope,
                assumptions,
                local_eqs,
                refs,
            );
        }
        let place = floats::Place {
            scope,
            assumptions,
            local_eqs,
            ambient,
        };
        if let Some(ty) = self.check_floating(expr, span, &exp, &place, refs) {
            return ty;
        }
        match expr {
            Expr::Lambda { params, body } => self.check_lambda(
                (&raw const *expr) as usize,
                params,
                body,
                span,
                Some(&exp),
                scope,
                assumptions,
                local_eqs,
                refs,
            ),
            Expr::Assume { cond, body } => {
                let cond_ty = self.infer_expr(
                    &cond.node,
                    cond.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                if let Err(err) = self.unify_sub(&cond_ty, &Ty::Bool, assumptions, local_eqs) {
                    self.emit_type_err(cond.span, err);
                }
                let mut next_assumptions = assumptions.to_vec();
                next_assumptions.push(self.condition_pred(cond));
                self.check_expr(
                    &body.node,
                    body.span,
                    &exp,
                    scope,
                    &next_assumptions,
                    local_eqs,
                    refs,
                    ambient,
                )
            }
            Expr::Ternary {
                cond,
                then_br,
                else_br,
            } => {
                let cond_ty = self.infer_expr(
                    &cond.node,
                    cond.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                if let Err(err) = self.unify_sub(&cond_ty, &Ty::Bool, assumptions, local_eqs) {
                    self.emit_type_err(cond.span, err);
                }
                let p = self.condition_pred(cond);
                let mut then_assumptions = assumptions.to_vec();
                then_assumptions.push(p.clone());
                let _ = self.check_expr(
                    &then_br.node,
                    then_br.span,
                    &exp,
                    scope,
                    &then_assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                let mut else_assumptions = assumptions.to_vec();
                else_assumptions.push(p.not());
                self.check_expr(
                    &else_br.node,
                    else_br.span,
                    &exp,
                    scope,
                    &else_assumptions,
                    local_eqs,
                    refs,
                    ambient,
                )
            }
            Expr::Case {
                scrutinee,
                branches,
            } => {
                let scr_ty = self.infer_expr(
                    &scrutinee.node,
                    scrutinee.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                let resolved_scr = subst_skolem(&self.resolve(&scr_ty), local_eqs);
                if let Some(te) = ty_to_type_expr(&resolved_scr) {
                    self.case_scrutinees.insert(span, te);
                }
                for b in branches {
                    let mut branch_scope = scope.clone();
                    let mut branch_assumptions = assumptions.to_vec();
                    let mut branch_eqs = local_eqs.clone();
                    let reachable = self.bind_pattern(
                        &b.node.pat.node,
                        b.node.pat.span,
                        &resolved_scr,
                        &mut branch_scope,
                        &mut branch_assumptions,
                        &mut branch_eqs,
                    );
                    if reachable {
                        let branch_exp = subst_skolem(&exp, &branch_eqs);
                        let _ = self.check_eq_body(
                            &b.node.body,
                            b.span,
                            Some(&branch_exp),
                            &branch_scope,
                            &branch_assumptions,
                            &branch_eqs,
                            refs,
                            ambient,
                        );
                    }
                }
                exp
            }
            Expr::Handle {
                body,
                return_clauses,
                op_clauses,
            } => self.check_handle_expr(
                body,
                return_clauses,
                op_clauses,
                Some(&exp),
                scope,
                assumptions,
                local_eqs,
                refs,
                ambient,
            ),
            Expr::Neg(inner)
                if matches!(inner.node, Expr::Nat(_))
                    && let Some(ty) = numbers::fixed_ty(&exp)
                    && ty.signed =>
            {
                self.convert(expr, span, &Ty::Nat, &exp);
                exp
            }
            _ => {
                let inferred =
                    self.infer_expr(expr, span, scope, assumptions, local_eqs, refs, ambient);
                // A `forall` type in an inferred position is instantiated (Emet ADR 0076).
                let inferred = self.instantiate_forall(&self.resolve(&inferred));
                self.current_span = span;
                if let Err(err) =
                    self.unify_value(expr, span, &inferred, &exp, assumptions, local_eqs)
                {
                    self.emit_type_err(span, err);
                } else {
                    self.check_refinement_obligation(expr, span, &exp, assumptions, scope);
                }
                self.resolve(&exp)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_expr(
        &mut self,
        expr: &Expr,
        span: ByteRange,
        scope: &ScopeEnv<'_>,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
        refs: &mut BTreeSet<String>,
        ambient: &EffRow,
    ) -> Ty {
        match expr {
            Expr::Unit => Ty::Unit,
            Expr::Nat(_) => Ty::Nat,
            Expr::Rat(_) => Ty::Rat,
            Expr::Char(_) => Ty::Char,
            Expr::String(_) => Ty::String,
            Expr::Symbol(_) => Ty::Symbol,
            Expr::Var(name) => {
                refs.insert(name.clone());
                if let Some(scheme) = scope.get(name) {
                    self.note_standard_name(span, name, scheme);
                    // A local binding hides the imported name, so compare the scheme itself.
                    let is_top = self
                        .env
                        .top_sigs
                        .get(name)
                        .is_some_and(|top| std::ptr::eq(top, scheme));
                    let target = is_top
                        .then(|| self.env.haskell_refs.get(name).cloned())
                        .flatten();
                    let (inst, vars) = self.instantiate_imported(scheme, span, target);
                    self.record_local_instance(name, span, vars);
                    if let Ty::Eff(eff, inner) = inst {
                        self.record_effect_site(span, &eff);
                        if let Err(err) =
                            self.unify_effect_site(scope, &eff, ambient, assumptions, local_eqs)
                        {
                            self.emit_type_err(span, err);
                        }
                        *inner
                    } else {
                        inst
                    }
                } else {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02102"),
                        span_for(self.file, self.source, span),
                        format!("unbound identifier `{name}`"),
                    ));
                    self.fresh_meta()
                }
            }
            Expr::Qualified(segs) => {
                if let Some(spec) = crate::stdlib::lookup_qualified_segs(segs) {
                    self.numbers.standard(span, spec.canonical);
                    self.standard_refs.insert(span, spec.name.to_owned());
                    let scheme = stdlib_scheme(spec.signature, self.env);
                    let inst = self.instantiate_scheme(&scheme, span);
                    if let Ty::Eff(eff, inner) = inst {
                        self.record_effect_site(span, &eff);
                        if let Err(err) =
                            self.unify_effect_site(scope, &eff, ambient, assumptions, local_eqs)
                        {
                            self.emit_type_err(span, err);
                        }
                        return *inner;
                    }
                    return inst;
                }
                if segs.len() >= 2
                    && let Some(sym) = segs.last()
                    && crate::stdlib::is_std_module(&segs[..segs.len() - 1])
                    && sym.chars().next().is_some_and(char::is_uppercase)
                    && let Some(cdef) = self.env.get_ctor(sym)
                {
                    return self.instantiate_ctor_type(cdef, span);
                }
                if segs.len() >= 2
                    && let Some(sym) = segs.last()
                {
                    let mod_key = segs[..segs.len() - 1].join("::");
                    if let Some(mod_map) = self
                        .env
                        .qualified_sigs
                        .get(&mod_key)
                        .or_else(|| self.env.qualified_sigs.get(&segs[0]))
                    {
                        if let Some(scheme) = mod_map.get(sym) {
                            let target = self.env.qualified_haskell_ref(&mod_key, &segs[0], sym);
                            let inst = self.instantiate_imported(scheme, span, target).0;
                            if let Ty::Eff(eff, inner) = inst {
                                self.record_effect_site(span, &eff);
                                if let Err(err) = self.unify_effect_site(
                                    scope,
                                    &eff,
                                    ambient,
                                    assumptions,
                                    local_eqs,
                                ) {
                                    self.emit_type_err(span, err);
                                }
                                return *inner;
                            }
                            return inst;
                        }
                        if sym.chars().next().is_some_and(char::is_uppercase)
                            && let Some(cdef) = self.env.get_ctor(sym)
                        {
                            return self.instantiate_ctor_type(cdef, span);
                        }
                    }
                    if let Some(reason) =
                        self.env
                            .qualified_ineligible_reason(&mod_key, Some(&segs[0]), sym)
                    {
                        self.bag.push(reason.annotate(Diagnostic::error(
                            DiagnosticCode::from_static("E03006"),
                            span_for(self.file, self.source, span),
                            format!(
                                "Haskell symbol `{}` cannot cross the Emet boundary: {reason}",
                                segs.join(".")
                            ),
                        )));
                        return self.fresh_meta();
                    }
                }
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02102"),
                    span_for(self.file, self.source, span),
                    format!("unbound qualified symbol `{}`", segs.join(".")),
                ));
                self.fresh_meta()
            }
            Expr::Con(name) => {
                if let Some(cdef) = self.env.get_ctor(name) {
                    self.instantiate_ctor_type(cdef, span)
                } else {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02102"),
                        span_for(self.file, self.source, span),
                        format!("unbound constructor `{name}`"),
                    ));
                    self.fresh_meta()
                }
            }
            Expr::Tuple(elems) => {
                let ts = elems
                    .iter()
                    .map(|e| {
                        self.infer_expr(
                            &e.node,
                            e.span,
                            scope,
                            assumptions,
                            local_eqs,
                            refs,
                            ambient,
                        )
                    })
                    .collect();
                Ty::Tuple(ts)
            }
            Expr::List(elems) => {
                let mut elem_ty: Option<Ty> = None;
                let mut elem_tys = Vec::with_capacity(elems.len());
                for e in elems {
                    let et = self.infer_expr(
                        &e.node,
                        e.span,
                        scope,
                        assumptions,
                        local_eqs,
                        refs,
                        ambient,
                    );
                    elem_tys.push(et.clone());
                    elem_ty = Some(match elem_ty {
                        None => et,
                        Some(prev) => match self.join_tys(&prev, &et, assumptions, local_eqs) {
                            Some(j) => j,
                            None => {
                                self.bag.push(Diagnostic::error(
                                    DiagnosticCode::from_static("E02101"),
                                    span_for(self.file, self.source, e.span),
                                    format!("list element type `{et}` mismatches `{prev}`"),
                                ));
                                prev
                            }
                        },
                    });
                }
                let elem_ty = elem_ty.unwrap_or_else(|| self.fresh_meta());
                for (elem, ty) in elems.iter().zip(&elem_tys) {
                    self.convert(&elem.node, elem.span, ty, &elem_ty);
                }
                Ty::List(Box::new(elem_ty))
            }
            Expr::AnonRecord { fields } => {
                let mut seen = BTreeSet::new();
                let mut f_map = BTreeMap::new();
                for (fname, fexpr) in fields {
                    if !seen.insert(fname.clone()) {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02108"),
                            span_for(self.file, self.source, fexpr.span),
                            format!("duplicate field `{fname}` in record literal"),
                        ));
                    }
                    let fty = self.infer_expr(
                        &fexpr.node,
                        fexpr.span,
                        scope,
                        assumptions,
                        local_eqs,
                        refs,
                        ambient,
                    );
                    f_map.insert(fname.clone(), fty);
                }
                Ty::App(
                    Box::new(Ty::Con("Record".to_owned())),
                    Box::new(Ty::RecordRow(RecordRow {
                        fields: f_map,
                        tail: RowTail::Closed,
                    })),
                )
            }
            Expr::RecordUpdate { base, ops } => {
                let base_ty = self.infer_expr(
                    &base.node,
                    base.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                let base_ty = subst_skolem(&self.resolve(&base_ty), local_eqs);
                self.note_record_site(span, RecordTarget::Structural, &base_ty);
                let base_ty = base_ty.strip_refined().clone();
                let mut seen = BTreeSet::new();
                for op in ops {
                    if !seen.insert(op.field.clone()) {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02108"),
                            span_for(self.file, self.source, op.value.span),
                            format!("duplicate field `{}` in record update", op.field),
                        ));
                    }
                }
                // The updated fields have the types that they have in the base, which the
                // values are checked against (Emet ADR 0149).
                let updated: BTreeMap<String, Ty> = ops
                    .iter()
                    .filter(|op| op.is_update)
                    .map(|op| (op.field.clone(), self.fresh_meta()))
                    .collect();
                let required = record_ty(RecordRow {
                    fields: updated.clone(),
                    tail: self.fresh_row_tail_meta(),
                });
                if let Err(err) = self.unify_exact(&base_ty, &required, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return self.fresh_meta();
                }
                let mut extended = BTreeMap::new();
                for op in ops {
                    if op.is_update {
                        self.check_expr(
                            &op.value.node,
                            op.value.span,
                            &updated[&op.field],
                            scope,
                            assumptions,
                            local_eqs,
                            refs,
                            ambient,
                        );
                    } else {
                        let ty = self.infer_expr(
                            &op.value.node,
                            op.value.span,
                            scope,
                            assumptions,
                            local_eqs,
                            refs,
                            ambient,
                        );
                        extended.insert(op.field.clone(), ty);
                    }
                }
                let resolved_base = self.resolve(&base_ty);
                let Some(mut row) = record_row_of(&resolved_base) else {
                    return resolved_base;
                };
                for (label, ty) in extended {
                    if row.fields.contains_key(&label) {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02108"),
                            span_for(self.file, self.source, span),
                            format!("duplicate field `{label}` in record extension"),
                        ));
                        continue;
                    }
                    if let Err(err) = self.require_lacks(&row.tail, [label.clone()]) {
                        self.emit_type_err(span, err);
                    }
                    row.fields.insert(label, ty);
                }
                record_ty(row)
            }
            Expr::Record { name, fields } => {
                if self.env.haskell_ctors.contains_key(name) {
                    self.haskell_args.extend(fields.iter().map(|(_, e)| e.span));
                }
                let Some(cdef) = self.env.get_ctor(name) else {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02102"),
                        span_for(self.file, self.source, span),
                        format!("unbound record constructor `{name}`"),
                    ));
                    return self.fresh_meta();
                };
                let Some(declared) = &cdef.field_names else {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02108"),
                        span_for(self.file, self.source, span),
                        format!("constructor `{name}` is not a record"),
                    ));
                    return self.fresh_meta();
                };
                let mut map = BTreeMap::new();
                for (q, m) in self.ctor_metas(cdef) {
                    map.insert(q, m);
                }
                let row_map = self.ctor_row_map(cdef);
                let mut seen = BTreeSet::new();
                for (fname, fexpr) in fields {
                    if !seen.insert(fname.clone()) {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02108"),
                            span_for(self.file, self.source, fexpr.span),
                            format!("duplicate field `{fname}` in record `{name}`"),
                        ));
                    }
                    if let Some(pos) = declared.iter().position(|d| d == fname) {
                        let expected_fty =
                            subst_ty_with_rows(&cdef.field_types[pos], &map, &row_map);
                        self.check_expr(
                            &fexpr.node,
                            fexpr.span,
                            &expected_fty,
                            scope,
                            assumptions,
                            local_eqs,
                            refs,
                            ambient,
                        );
                    } else {
                        let _ = self.infer_expr(
                            &fexpr.node,
                            fexpr.span,
                            scope,
                            assumptions,
                            local_eqs,
                            refs,
                            ambient,
                        );
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02108"),
                            span_for(self.file, self.source, fexpr.span),
                            format!("unknown field `{fname}` on record `{name}`"),
                        ));
                    }
                }
                for req in declared {
                    if !seen.contains(req) {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02108"),
                            span_for(self.file, self.source, span),
                            format!("missing field `{req}` in record `{name}`"),
                        ));
                    }
                }
                subst_ty(&cdef.ret_type, &map)
            }
            Expr::FieldAccess { target, field } => {
                if let Some((root_var, rest_segs)) = extract_field_chain_ty(&target.node, field)
                    && !scope.contains_key(root_var)
                    && !self.env.top_sigs.contains_key(root_var)
                {
                    let mod_key = if rest_segs.len() >= 2 {
                        format!(
                            "{root_var}::{}",
                            rest_segs[..rest_segs.len() - 1].join("::")
                        )
                    } else {
                        root_var.to_owned()
                    };
                    let fallback_alias = rest_segs
                        .len()
                        .checked_sub(2)
                        .and_then(|idx| rest_segs.get(idx).copied())
                        .unwrap_or(root_var);
                    if let Some(mod_map) = self
                        .env
                        .qualified_sigs
                        .get(&mod_key)
                        .or_else(|| self.env.qualified_sigs.get(fallback_alias))
                    {
                        if let Some(scheme) = mod_map.get(field) {
                            self.note_standard_path(span, root_var, &rest_segs);
                            let target =
                                self.env
                                    .qualified_haskell_ref(&mod_key, fallback_alias, field);
                            let inst = self.instantiate_imported(scheme, span, target).0;
                            if let Ty::Eff(eff, inner) = inst {
                                self.record_effect_site(span, &eff);
                                if let Err(err) = self.unify_effect_site(
                                    scope,
                                    &eff,
                                    ambient,
                                    assumptions,
                                    local_eqs,
                                ) {
                                    self.emit_type_err(span, err);
                                }
                                return *inner;
                            }
                            return inst;
                        }
                        if field.chars().next().is_some_and(char::is_uppercase)
                            && let Some(cdef) = self.env.get_ctor(field)
                        {
                            return self.instantiate_ctor_type(cdef, span);
                        }
                        if self
                            .env
                            .qualified_private
                            .get(&mod_key)
                            .or_else(|| self.env.qualified_private.get(fallback_alias))
                            .is_some_and(|privs| privs.contains(field))
                        {
                            self.bag.push(Diagnostic::error(
                                DiagnosticCode::from_static("E03002"),
                                span_for(self.file, self.source, span),
                                format!("cannot access private symbol `{mod_key}.{field}`"),
                            ));
                            return self.fresh_meta();
                        }
                        if let Some(reason) = self.env.qualified_ineligible_reason(
                            &mod_key,
                            Some(fallback_alias),
                            field,
                        ) {
                            self.bag.push(reason.annotate(Diagnostic::error(
                                DiagnosticCode::from_static("E03006"),
                                span_for(self.file, self.source, span),
                                format!(
                                    "Haskell symbol `{mod_key}.{field}` cannot cross the Emet boundary: {reason}"
                                ),
                            )));
                            return self.fresh_meta();
                        }
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02102"),
                            span_for(self.file, self.source, span),
                            format!("unbound qualified symbol `{mod_key}.{field}`"),
                        ));
                        return self.fresh_meta();
                    }
                }
                let target_ty = self.infer_expr(
                    &target.node,
                    target.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                if let Some(ty) =
                    self.project_field(span, field, &target_ty, assumptions, local_eqs)
                {
                    return ty;
                }
                let result = self.fresh_meta();
                self.pending_projections.push(PendingProjection {
                    span,
                    field: field.clone(),
                    target: target_ty,
                    result: result.clone(),
                    assumptions: assumptions.to_vec(),
                    local_eqs: local_eqs.clone(),
                });
                result
            }
            Expr::Neg(inner) => {
                let inner_ty = self.infer_expr(
                    &inner.node,
                    inner.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                let resolved = subst_skolem(&self.resolve(&inner_ty), local_eqs);
                self.note_operands(span, &resolved, None);
                match resolved.numeric_tier() {
                    Some(NumericTier::Nat | NumericTier::Int) => Ty::Int,
                    Some(NumericTier::Rat) => Ty::Rat,
                    None if floats::width_of(&resolved).is_some() => resolved,
                    None if matches!(
                        resolved.strip_refined(),
                        Ty::Con(w)
                            if matches!(w.as_str(), "Int8" | "Int16" | "Int32" | "Int64" | "Ratio")
                    ) =>
                    {
                        resolved
                    }
                    None if matches!(
                        resolved.strip_refined(),
                        Ty::Meta { .. } | Ty::Skolem { .. } | Ty::Var(_)
                    ) =>
                    {
                        if let Ty::Meta { id, .. } = resolved.strip_refined() {
                            self.numeric_metas.insert(*id);
                        }
                        resolved
                    }
                    None => {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02101"),
                            span_for(self.file, self.source, inner.span),
                            format!("unary `-` requires numeric operand, found `{resolved}`"),
                        ));
                        self.fresh_meta()
                    }
                }
            }
            Expr::Lazy(inner) => {
                let t = self.infer_expr(
                    &inner.node,
                    inner.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                Ty::Lazy(Box::new(t))
            }
            Expr::App(fun_e, arg_e) => {
                self.application_spans.push(span);
                // The arguments of the application, from the first, with the range of
                // the application that each one completes.
                let mut apps: Vec<(&Spanned<Expr>, ByteRange)> = vec![(arg_e, span)];
                let mut head = fun_e.as_ref();
                while let Expr::App(f, a) = &head.node {
                    apps.push((a, head.span));
                    head = f;
                }
                apps.reverse();
                if self.is_haskell_callee(&head.node, scope) {
                    self.haskell_args.extend(apps.iter().map(|(a, _)| a.span));
                }
                // A lambda before the last argument is checked after the other
                // arguments, so that its parameters receive the types they fix
                // (Emet ADR 0079): `map (\x -> x + 1) xs`.
                let defer = apps.split_last().is_some_and(|(_, init)| {
                    init.iter()
                        .any(|(a, _)| matches!(a.node, Expr::Lambda { .. }))
                });
                if !defer {
                    let fty = self.infer_expr(
                        &fun_e.node,
                        fun_e.span,
                        scope,
                        assumptions,
                        local_eqs,
                        refs,
                        ambient,
                    );
                    if !matches!(fun_e.node, Expr::App(..)) {
                        self.use_expected_result(fun_e.span, &fty, assumptions, local_eqs);
                        self.note_rounded_literal(span, fun_e.span, arg_e);
                    }
                    return self.apply_arg(
                        &fty,
                        fun_e.span,
                        arg_e,
                        span,
                        None,
                        scope,
                        assumptions,
                        local_eqs,
                        refs,
                        ambient,
                    );
                }
                let mut fty = self.infer_expr(
                    &head.node,
                    head.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                self.use_expected_result(head.span, &fty, assumptions, local_eqs);
                let mut fun_span = head.span;
                let mut pending = Vec::new();
                let mut deferred_effs = Vec::new();
                for (arg, app_span) in &apps {
                    fty = self.apply_arg(
                        &fty,
                        fun_span,
                        arg,
                        *app_span,
                        Some((&mut pending, &mut deferred_effs)),
                        scope,
                        assumptions,
                        local_eqs,
                        refs,
                        ambient,
                    );
                    fun_span = *app_span;
                }
                for (arg, param) in pending {
                    let _ = self.check_expr(
                        &arg.node,
                        arg.span,
                        &param,
                        scope,
                        assumptions,
                        local_eqs,
                        refs,
                        ambient,
                    );
                }
                for (eff_span, eff) in deferred_effs {
                    self.record_effect_site(eff_span, &eff);
                    if let Err(err) =
                        self.unify_effect_site(scope, &eff, ambient, assumptions, local_eqs)
                    {
                        self.emit_type_err(eff_span, err);
                    }
                }
                self.resolve(&fty)
            }
            Expr::BinOp { op, lhs, rhs } => {
                let place = floats::Place {
                    scope,
                    assumptions,
                    local_eqs,
                    ambient,
                };
                let (lt, rt) = self.infer_operands(*op, lhs, rhs, &place, refs);
                let ty = self.check_binop(*op, &lt, &rt, span, assumptions, local_eqs);
                if let (BinOp::Cons | BinOp::Concat, Ty::List(elem)) = (op, &ty) {
                    let left = if *op == BinOp::Cons { elem } else { &ty };
                    self.convert(&lhs.node, lhs.span, &lt, left);
                    self.convert(&rhs.node, rhs.span, &rt, &ty);
                }
                ty
            }
            Expr::Ternary {
                cond,
                then_br,
                else_br,
            } => {
                let ct = self.infer_expr(
                    &cond.node,
                    cond.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                if let Err(err) = self.unify_sub(&ct, &Ty::Bool, assumptions, local_eqs) {
                    self.emit_type_err(cond.span, err);
                }
                let p = self.condition_pred(cond);
                let mut t_assump = assumptions.to_vec();
                t_assump.push(p.clone());
                let tt = self.infer_expr(
                    &then_br.node,
                    then_br.span,
                    scope,
                    &t_assump,
                    local_eqs,
                    refs,
                    ambient,
                );
                let mut e_assump = assumptions.to_vec();
                e_assump.push(p.not());
                let et = self.infer_expr(
                    &else_br.node,
                    else_br.span,
                    scope,
                    &e_assump,
                    local_eqs,
                    refs,
                    ambient,
                );
                match self.join_tys(&tt, &et, assumptions, local_eqs) {
                    Some(j) => {
                        self.convert(&then_br.node, then_br.span, &tt, &j);
                        self.convert(&else_br.node, else_br.span, &et, &j);
                        j
                    }
                    None => {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02101"),
                            span_for(self.file, self.source, span),
                            format!("ternary branches have incompatible types `{tt}` and `{et}`"),
                        ));
                        tt
                    }
                }
            }
            Expr::Case {
                scrutinee,
                branches,
            } => {
                let scr_ty = self.infer_expr(
                    &scrutinee.node,
                    scrutinee.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                let resolved_scr = subst_skolem(&self.resolve(&scr_ty), local_eqs);
                if let Some(te) = ty_to_type_expr(&resolved_scr) {
                    self.case_scrutinees.insert(span, te);
                }
                let mut acc: Option<Ty> = None;
                let mut branch_tys = Vec::with_capacity(branches.len());
                for b in branches {
                    let mut branch_scope = scope.clone();
                    let mut branch_assumptions = assumptions.to_vec();
                    let mut branch_eqs = local_eqs.clone();
                    let reachable = self.bind_pattern(
                        &b.node.pat.node,
                        b.node.pat.span,
                        &resolved_scr,
                        &mut branch_scope,
                        &mut branch_assumptions,
                        &mut branch_eqs,
                    );
                    if !reachable {
                        continue;
                    }
                    if let Some(bt) = self.check_eq_body(
                        &b.node.body,
                        b.span,
                        None,
                        &branch_scope,
                        &branch_assumptions,
                        &branch_eqs,
                        refs,
                        ambient,
                    ) {
                        branch_tys.push((&b.node.body, bt.clone()));
                        acc = Some(match acc {
                            None => bt,
                            Some(prev) => self.join_part(
                                "branches",
                                prev,
                                &bt,
                                joins::body_span(&b.node.body, b.span),
                                Known {
                                    assumptions,
                                    local_eqs,
                                },
                                Known {
                                    assumptions: &branch_assumptions,
                                    local_eqs: &branch_eqs,
                                },
                            ),
                        });
                    }
                }
                if let Some(ty) = &acc {
                    for (body, branch_ty) in &branch_tys {
                        self.convert_body(body, branch_ty, ty);
                    }
                }
                acc.unwrap_or_else(|| self.fresh_meta())
            }
            Expr::Assume { cond, body } => {
                let ct = self.infer_expr(
                    &cond.node,
                    cond.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                if let Err(err) = self.unify_sub(&ct, &Ty::Bool, assumptions, local_eqs) {
                    self.emit_type_err(cond.span, err);
                }
                let mut next = assumptions.to_vec();
                next.push(self.condition_pred(cond));
                self.infer_expr(
                    &body.node, body.span, scope, &next, local_eqs, refs, ambient,
                )
            }
            Expr::Lambda { params, body } => self.check_lambda(
                (&raw const *expr) as usize,
                params,
                body,
                span,
                None,
                scope,
                assumptions,
                local_eqs,
                refs,
            ),
            Expr::Perform { effect, op, args } => self.infer_perform_expr(
                effect.as_deref(),
                op,
                args,
                span,
                scope,
                assumptions,
                local_eqs,
                refs,
                ambient,
            ),
            Expr::Handle {
                body,
                return_clauses,
                op_clauses,
            } => self.check_handle_expr(
                body,
                return_clauses,
                op_clauses,
                None,
                scope,
                assumptions,
                local_eqs,
                refs,
                ambient,
            ),
            Expr::Resume => {
                self.resume_spans.push(span);
                if let Some(rty) = self.resume_ty.clone() {
                    rty
                } else {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E04007"),
                        span_for(self.file, self.source, span),
                        "`resume` can only be used inside an effect handler operation clause",
                    ));
                    self.fresh_meta()
                }
            }
        }
    }

    fn resolve_effect_op(
        &mut self,
        effect: Option<&str>,
        op: &str,
        span: ByteRange,
    ) -> Option<(String, EffectOpInfo)> {
        if let Some(eff_name) = effect {
            let Some(einfo) = self.env.get_effect(eff_name) else {
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E04002"),
                    span_for(self.file, self.source, span),
                    format!("unknown effect `{eff_name}`"),
                ));
                return None;
            };
            let Some(op_info) = einfo.ops.get(op) else {
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E04002"),
                    span_for(self.file, self.source, span),
                    format!("effect `{eff_name}` has no operation `{op}`"),
                ));
                return None;
            };
            Some((eff_name.to_owned(), op_info.clone()))
        } else {
            let mut matches = Vec::new();
            for (eff_name, einfo) in self.env.iter_effects() {
                if let Some(op_info) = einfo.ops.get(op) {
                    matches.push((eff_name.clone(), op_info.clone()));
                }
            }
            match matches.len() {
                0 => {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E04002"),
                        span_for(self.file, self.source, span),
                        format!("unknown effect operation `{op}`"),
                    ));
                    None
                }
                1 => matches.into_iter().next(),
                _ => {
                    let names: Vec<String> = matches.into_iter().map(|(n, _)| n).collect();
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E04008"),
                        span_for(self.file, self.source, span),
                        format!(
                            "ambiguous effect operation `{op}` (candidates: {}); qualify with `Effect.{op}`",
                            names.join(", ")
                        ),
                    ));
                    None
                }
            }
        }
    }

    /// The type of applying a function of type `fty` (the expression at `fun_span`) to `arg_e`,
    /// where `span` is the range of the application. With `deferred`, a lambda argument
    /// is not checked here but added to `deferred` with its parameter type (Emet ADR 0079).
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn apply_arg<'e>(
        &mut self,
        fty: &Ty,
        fun_span: ByteRange,
        arg_e: &'e Spanned<Expr>,
        span: ByteRange,
        mut deferred: Option<(
            &mut Vec<(&'e Spanned<Expr>, Ty)>,
            &mut Vec<(ByteRange, EffRow)>,
        )>,
        scope: &ScopeEnv<'_>,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
        refs: &mut BTreeSet<String>,
        ambient: &EffRow,
    ) -> Ty {
        let f_resolved = subst_skolem(&self.resolve(fty), local_eqs);
        let f_resolved = self.instantiate_forall(&f_resolved);
        match f_resolved.unlazy() {
            Ty::Fun {
                multiplicity,
                param_name,
                param,
                effect,
                ret,
            } => {
                self.app_arg_mults
                    .insert((&raw const arg_e.node) as usize, *multiplicity);
                if let Some((ref mut pending, _)) = deferred
                    && matches!(arg_e.node, Expr::Lambda { .. })
                {
                    pending.push((arg_e, (**param).clone()));
                } else {
                    let _ = self.check_expr(
                        &arg_e.node,
                        arg_e.span,
                        param,
                        scope,
                        assumptions,
                        local_eqs,
                        refs,
                        ambient,
                    );
                }
                let (effect, ret) = match param_name {
                    Some(pname) => {
                        let label = effect_label_of_arg(&arg_e.node, scope);
                        (
                            subst_dep_effect_label_row(effect, pname, label.as_ref()),
                            subst_dep_effect_label(ret, pname, label.as_ref()),
                        )
                    }
                    None => (effect.clone(), (**ret).clone()),
                };
                if let Some((_, ref mut deferred_effs)) = deferred {
                    deferred_effs.push((span, effect));
                } else {
                    self.record_effect_site(span, &effect);
                    if let Err(err) =
                        self.unify_effect_site(scope, &effect, ambient, assumptions, local_eqs)
                    {
                        self.emit_type_err(span, err);
                    }
                }
                let mut final_ret = ret;
                if let Some(pname) = param_name
                    && let Some(idx_ty) = expr_to_index_ty(&arg_e.node)
                {
                    let mut map = BTreeMap::new();
                    map.insert(pname.clone(), idx_ty);
                    final_ret = subst_ty(&final_ret, &map);
                }
                self.resolve(&final_ret)
            }
            inferred
                if matches!(inferred, Ty::Meta { .. })
                    || has_unresolved_type_constructor(inferred) =>
            {
                let aty = self.infer_expr(
                    &arg_e.node,
                    arg_e.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                let eff_meta = self.fresh_row_meta();
                let rty = self.fresh_meta();
                let fun_ty = Ty::Fun {
                    multiplicity: Multiplicity::Many,
                    param_name: None,
                    param: Box::new(aty),
                    effect: eff_meta.clone(),
                    ret: Box::new(rty.clone()),
                };
                if let Err(err) = self.unify_sub(&f_resolved, &fun_ty, assumptions, local_eqs) {
                    self.emit_type_err(fun_span, err);
                }
                if let Some((_, ref mut deferred_effs)) = deferred {
                    deferred_effs.push((span, eff_meta));
                } else {
                    self.record_effect_site(span, &eff_meta);
                    if let Err(err) =
                        self.unify_effect_site(scope, &eff_meta, ambient, assumptions, local_eqs)
                    {
                        self.emit_type_err(span, err);
                    }
                }
                self.resolve(&rty)
            }
            other => {
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02101"),
                    span_for(self.file, self.source, fun_span),
                    format!("cannot apply non-function of type `{other}`"),
                ));
                self.fresh_meta()
            }
        }
    }

    /// Checks `expr` against the `forall` type `exp` (Emet ADR 0076): its binders become
    /// new skolems one level inside, and `expr` is checked against the body. Evaluating
    /// `expr` must be pure (`E02122`), since the value is shared by every instantiation.
    #[allow(clippy::too_many_arguments)]
    fn check_against_forall(
        &mut self,
        expr: &Expr,
        span: ByteRange,
        exp: &Ty,
        binders: &[(String, Kind)],
        body: &Ty,
        scope: &ScopeEnv<'_>,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
        refs: &mut BTreeSet<String>,
    ) -> Ty {
        self.level += 1;
        let skolemized = self.skolemize_forall(binders, body);
        let eval_row = self.fresh_row_meta();
        let _ = self.check_expr(
            expr,
            span,
            &skolemized,
            scope,
            assumptions,
            local_eqs,
            refs,
            &eval_row,
        );
        self.level -= 1;
        self.require_pure_evaluation(&eval_row, span);
        exp.clone()
    }

    /// Reports `E02122` unless the row `row` of evaluating the expression at `span` is
    /// pure; an open row without effects is closed (Emet ADR 0076).
    fn require_pure_evaluation(&mut self, row: &EffRow, span: ByteRange) {
        let row = self.resolve_row(row);
        if row.effects.is_empty() {
            if let RowTail::Meta { id, .. } = row.tail {
                self.row_metas[id] = Some(EffRow::pure());
                return;
            }
            if row.tail == RowTail::Closed {
                return;
            }
        }
        self.bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E02122"),
            span_for(self.file, self.source, span),
            format!(
                "an expression checked against a `forall` type must be pure, but evaluating it has the effect `{row}`"
            ),
        ));
    }

    /// The parameter types, the effect of the last arrow and the result type of the
    /// first `n` arrows of `expected`, or `None` when `expected` does not have `n` arrows.
    /// An inference variable met on the way is solved to an arrow of new inference
    /// variables (Emet ADR 0079).
    #[allow(clippy::type_complexity)]
    fn peel_lambda_arrows(
        &mut self,
        expected: &Ty,
        n: usize,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Option<(Vec<(Multiplicity, Ty)>, EffRow, Ty)> {
        let mut params = Vec::with_capacity(n);
        let mut cur = subst_skolem(&self.resolve(expected), local_eqs);
        loop {
            if matches!(cur.strip_refined(), Ty::Meta { .. }) {
                let arrow = Ty::Fun {
                    multiplicity: Multiplicity::Many,
                    param_name: None,
                    param: Box::new(self.fresh_meta()),
                    effect: self.fresh_row_meta(),
                    ret: Box::new(self.fresh_meta()),
                };
                self.unify_sub(&arrow, &cur, assumptions, local_eqs).ok()?;
                cur = self.resolve(&cur);
            }
            let Ty::Fun {
                multiplicity,
                param,
                effect,
                ret,
                ..
            } = cur.strip_refined().clone()
            else {
                return None;
            };
            params.push((multiplicity, *param));
            if params.len() == n {
                return Some((params, effect, *ret));
            }
            cur = subst_skolem(&self.resolve(&ret), local_eqs);
        }
    }

    /// Checks `\p1 … pn -> body` against `expected`, or infers its type without one
    /// (Emet ADR 0079). The inner `n - 1` arrows are pure, and the effect of the body is
    /// the effect of the last arrow.
    #[allow(clippy::too_many_arguments)]
    fn check_lambda(
        &mut self,
        expr_id: usize,
        params: &[Spanned<Pattern>],
        body: &Spanned<Expr>,
        span: ByteRange,
        expected: Option<&Ty>,
        scope: &ScopeEnv<'_>,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
        refs: &mut BTreeSet<String>,
    ) -> Ty {
        self.lambda_spans.push(body.span);
        let peeled = expected
            .and_then(|exp| self.peel_lambda_arrows(exp, params.len(), assumptions, local_eqs));
        let (param_mults, param_tys, lambda_ambient, ret) = match peeled {
            Some((ps, eff, r)) => {
                let (mults, tys): (Vec<_>, Vec<_>) = ps.into_iter().unzip();
                (mults, tys, eff, Some(r))
            }
            None => (
                vec![Multiplicity::Many; params.len()],
                params.iter().map(|_| self.fresh_meta()).collect(),
                self.fresh_row_meta(),
                None,
            ),
        };
        self.lambda_param_mults.insert(expr_id, param_mults.clone());
        let mut lambda_scope = scope.clone();
        let mut lambda_assumptions = assumptions.to_vec();
        let mut lambda_eqs = local_eqs.clone();
        for (p, ty) in params.iter().zip(&param_tys) {
            self.bind_pattern(
                &p.node,
                p.span,
                ty,
                &mut lambda_scope,
                &mut lambda_assumptions,
                &mut lambda_eqs,
            );
        }
        let body_ty = match &ret {
            Some(r) => self.check_expr(
                &body.node,
                body.span,
                r,
                &lambda_scope,
                &lambda_assumptions,
                &lambda_eqs,
                refs,
                &lambda_ambient,
            ),
            None => self.infer_expr(
                &body.node,
                body.span,
                &lambda_scope,
                &lambda_assumptions,
                &lambda_eqs,
                refs,
                &lambda_ambient,
            ),
        };
        let last = param_tys.len().saturating_sub(1);
        let mut ty = body_ty;
        for (idx, (mult, p)) in param_mults.iter().zip(&param_tys).enumerate().rev() {
            let effect = if idx == last {
                self.resolve_row(&lambda_ambient)
            } else {
                EffRow::pure()
            };
            ty = Ty::Fun {
                multiplicity: *mult,
                param_name: None,
                param: Box::new(self.resolve(p)),
                effect,
                ret: Box::new(ty),
            };
        }
        match expected {
            Some(exp) => {
                if let Err(err) = self.unify_sub(&ty, exp, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                }
                self.resolve(exp)
            }
            None => ty,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_perform_expr(
        &mut self,
        effect: Option<&str>,
        op: &str,
        args: &[Spanned<Expr>],
        span: ByteRange,
        scope: &ScopeEnv<'_>,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
        refs: &mut BTreeSet<String>,
        ambient: &EffRow,
    ) -> Ty {
        let Some((eff_name, op_info)) = self.resolve_effect_op(effect, op, span) else {
            for arg in args {
                let _ = self.infer_expr(
                    &arg.node,
                    arg.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
            }
            return self.fresh_meta();
        };

        let mut map = BTreeMap::new();
        let mut eff_param_tys = Vec::with_capacity(op_info.effect_params.len());
        for p in &op_info.effect_params {
            let m = self.fresh_meta();
            map.insert(p.clone(), m.clone());
            eff_param_tys.push(m);
        }
        for ev in &op_info.extra_vars {
            map.entry(ev.clone()).or_insert_with(|| self.fresh_meta());
        }

        if args.len() != op_info.arg_tys.len() {
            self.bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02105"),
                span_for(self.file, self.source, span),
                format!(
                    "operation `{eff_name}.{op}` expects {} argument(s), found {}",
                    op_info.arg_tys.len(),
                    args.len()
                ),
            ));
        }

        for (idx, arg) in args.iter().enumerate() {
            if let Some(exp_ty) = op_info.arg_tys.get(idx) {
                let inst_arg = subst_ty(exp_ty, &map);
                let _ = self.check_expr(
                    &arg.node,
                    arg.span,
                    &inst_arg,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
            } else {
                let _ = self.infer_expr(
                    &arg.node,
                    arg.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
            }
        }

        let eff_ty = build_app_ty(&eff_name, &eff_param_tys);
        // ADR 0064 I8: `perform E.op x ...` with a dependent parameter `x` requires `E x`.
        let eff_ty = match args.first().map(|a| &a.node) {
            Some(Expr::Var(x)) if scope.dep_labels.contains(x) => {
                Ty::App(Box::new(eff_ty), Box::new(Ty::Var(x.clone())))
            }
            _ => eff_ty,
        };
        let needed = EffRow {
            effects: vec![eff_ty.clone()],
            tail: RowTail::Closed,
        };
        if self.env.resolved_class_sites.is_some() {
            self.pending_effect_labels.push((span, eff_ty));
        }
        self.record_effect_site(span, &needed);
        if let Err(err) = self.unify_effect_site(scope, &needed, ambient, assumptions, local_eqs) {
            self.emit_type_err(span, err);
        }

        self.resolve(&subst_ty(&op_info.ret_ty, &map))
    }

    #[allow(clippy::too_many_arguments)]
    fn check_handle_expr(
        &mut self,
        body: &Spanned<Expr>,
        return_clauses: &[Spanned<crate::syntax::HandleReturnClause>],
        op_clauses: &[Spanned<crate::syntax::HandleOpClause>],
        expected: Option<&Ty>,
        scope: &ScopeEnv<'_>,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
        refs: &mut BTreeSet<String>,
        ambient: &EffRow,
    ) -> Ty {
        if return_clauses.len() > 1 {
            for dup in &return_clauses[1..] {
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E04005"),
                    span_for(self.file, self.source, dup.span),
                    "duplicate `return` clause in `handle` block (at most one is allowed)",
                ));
            }
        }

        let mut handled_params: BTreeMap<String, Vec<Ty>> = BTreeMap::new();
        let mut resolved_clauses: Vec<Option<(String, EffectOpInfo)>> =
            Vec::with_capacity(op_clauses.len());

        for oc in op_clauses {
            let resolved = self.resolve_effect_op(oc.node.effect.as_deref(), &oc.node.op, oc.span);
            if let Some((ref eff_name, ref op_info)) = resolved {
                if is_protected_host_effect(eff_name)
                    || self.env.get_effect(eff_name).is_some_and(|e| e.is_host)
                {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E04006"),
                        span_for(self.file, self.source, oc.span),
                        format!(
                            "cannot handle protected built-in host effect `{eff_name}` in user code"
                        ),
                    ));
                }
                handled_params.entry(eff_name.clone()).or_insert_with(|| {
                    op_info
                        .effect_params
                        .iter()
                        .map(|_| self.fresh_meta())
                        .collect()
                });
            }
            resolved_clauses.push(resolved);
        }

        let mut inner_effects: Vec<Ty> = handled_params
            .iter()
            .map(|(name, params)| build_app_ty(name, params))
            .collect();
        let resolved_ambient = self.resolve_row(ambient);
        inner_effects.extend(resolved_ambient.effects.iter().cloned());
        let inner_ambient = EffRow {
            effects: inner_effects,
            tail: resolved_ambient.tail.clone(),
        };

        let saved_handled = self.locally_handled_effects.clone();
        for eff_name in handled_params.keys() {
            if !is_protected_host_effect(eff_name)
                && !self.env.get_effect(eff_name).is_some_and(|e| e.is_host)
            {
                self.locally_handled_effects.insert(eff_name.clone());
                self.all_handled_effects.insert(eff_name.clone());
            }
        }

        self.handler_spans
            .push((body.span, handled_params.keys().cloned().collect()));
        let body_ty = self.infer_expr(
            &body.node,
            body.span,
            scope,
            assumptions,
            local_eqs,
            refs,
            &inner_ambient,
        );
        self.locally_handled_effects = saved_handled;

        let result_ty = expected.cloned().unwrap_or_else(|| self.fresh_meta());
        let saved_resume = self.resume_ty.take();

        if let Some(rc) = return_clauses.first() {
            let mut ret_scope = scope.clone();
            let mut ret_assumptions = assumptions.to_vec();
            let mut ret_eqs = local_eqs.clone();
            let resolved_body = subst_skolem(&self.resolve(&body_ty), local_eqs);
            let _ = self.bind_pattern(
                &rc.node.pat.node,
                rc.node.pat.span,
                &resolved_body,
                &mut ret_scope,
                &mut ret_assumptions,
                &mut ret_eqs,
            );
            let ret_exp = subst_skolem(&self.resolve(&result_ty), &ret_eqs);
            let _ = self.check_expr(
                &rc.node.body.node,
                rc.node.body.span,
                &ret_exp,
                &ret_scope,
                &ret_assumptions,
                &ret_eqs,
                refs,
                ambient,
            );
        } else if let Err(err) = self.unify_value(
            &body.node,
            body.span,
            &body_ty,
            &result_ty,
            assumptions,
            local_eqs,
        ) {
            self.emit_type_err(body.span, err);
        }

        for (oc, res_opt) in op_clauses.iter().zip(resolved_clauses) {
            self.handler_spans
                .push((oc.node.body.span, BTreeSet::from([RESUME.to_owned()])));
            let Some((eff_name, op_info)) = res_opt else {
                let _ = self.infer_expr(
                    &oc.node.body.node,
                    oc.node.body.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                continue;
            };
            if self.env.resolved_class_sites.is_some() {
                if let Some(params) = handled_params.get(&eff_name) {
                    self.pending_effect_labels
                        .push((oc.span, build_app_ty(&eff_name, params)));
                }
                if op_info.effect_params.is_empty() {
                    self.resolved_class_sites
                        .effect_wide_handlers
                        .insert(oc.span);
                }
            }
            let mut map = BTreeMap::new();
            if let Some(p_tys) = handled_params.get(&eff_name) {
                for (pname, pty) in op_info.effect_params.iter().zip(p_tys.iter()) {
                    map.insert(pname.clone(), pty.clone());
                }
            }
            for ev in &op_info.extra_vars {
                map.entry(ev.clone()).or_insert_with(|| self.fresh_meta());
            }

            if oc.node.params.len() != op_info.arg_tys.len() {
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02105"),
                    span_for(self.file, self.source, oc.span),
                    format!(
                        "handler clause for `{eff_name}.{}` expects {} argument(s), found {}",
                        oc.node.op,
                        op_info.arg_tys.len(),
                        oc.node.params.len()
                    ),
                ));
            }

            let mut op_scope = scope.clone();
            let mut op_assumptions = assumptions.to_vec();
            let mut op_eqs = local_eqs.clone();
            for (idx, pat) in oc.node.params.iter().enumerate() {
                let pty = op_info
                    .arg_tys
                    .get(idx)
                    .map_or_else(|| self.fresh_meta(), |t| subst_ty(t, &map));
                let _ = self.bind_pattern(
                    &pat.node,
                    pat.span,
                    &pty,
                    &mut op_scope,
                    &mut op_assumptions,
                    &mut op_eqs,
                );
            }

            let op_ret_ty = subst_ty(&op_info.ret_ty, &map);
            self.resume_ty = Some(Ty::Fun {
                multiplicity: Multiplicity::Many,
                param_name: None,
                param: Box::new(op_ret_ty),
                effect: ambient.clone(),
                ret: Box::new(self.resolve(&result_ty)),
            });
            let op_exp = subst_skolem(&self.resolve(&result_ty), &op_eqs);
            let _ = self.check_expr(
                &oc.node.body.node,
                oc.node.body.span,
                &op_exp,
                &op_scope,
                &op_assumptions,
                &op_eqs,
                refs,
                ambient,
            );
        }

        self.resume_ty = saved_resume;
        self.resolve(&result_ty)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_eq_body(
        &mut self,
        body: &EqBody,
        _span: ByteRange,
        expected: Option<&Ty>,
        scope: &ScopeEnv<'_>,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
        refs: &mut BTreeSet<String>,
        ambient: &EffRow,
    ) -> Option<Ty> {
        match body {
            EqBody::Simple(e) => Some(match expected {
                Some(exp) => self.check_expr(
                    &e.node,
                    e.span,
                    exp,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                ),
                None => self.infer_expr(
                    &e.node,
                    e.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                ),
            }),
            EqBody::With {
                scrutinee,
                branches,
            } => {
                let scr_ty = self.infer_expr(
                    &scrutinee.node,
                    scrutinee.span,
                    scope,
                    assumptions,
                    local_eqs,
                    refs,
                    ambient,
                );
                let resolved_scr = subst_skolem(&self.resolve(&scr_ty), local_eqs);
                if let Some(te) = ty_to_type_expr(&resolved_scr) {
                    self.case_scrutinees.insert(scrutinee.span, te);
                }
                let mut joined: Option<Ty> = None;
                let mut branch_tys = Vec::with_capacity(branches.len());
                for b in branches {
                    let mut branch_scope = scope.clone();
                    let mut branch_assumptions = assumptions.to_vec();
                    let mut branch_eqs = local_eqs.clone();
                    if let Pattern::Bool(val) = b.node.pat.node {
                        let p = self.condition_pred(scrutinee);
                        branch_assumptions.push(if val { p } else { p.not() });
                    }
                    let reachable = self.bind_pattern(
                        &b.node.pat.node,
                        b.node.pat.span,
                        &resolved_scr,
                        &mut branch_scope,
                        &mut branch_assumptions,
                        &mut branch_eqs,
                    );
                    if reachable {
                        let branch_exp = expected.map(|e| subst_skolem(e, &branch_eqs));
                        if let Some(bt) = self.check_eq_body(
                            &b.node.body,
                            b.span,
                            branch_exp.as_ref(),
                            &branch_scope,
                            &branch_assumptions,
                            &branch_eqs,
                            refs,
                            ambient,
                        ) {
                            branch_tys.push((&b.node.body, bt.clone()));
                            joined = Some(match joined {
                                None => bt,
                                // The check of each branch reported a mismatch.
                                Some(prev) if expected.is_some() => prev,
                                Some(prev) => self.join_part(
                                    "branches",
                                    prev,
                                    &bt,
                                    joins::body_span(&b.node.body, b.span),
                                    Known {
                                        assumptions,
                                        local_eqs,
                                    },
                                    Known {
                                        assumptions: &branch_assumptions,
                                        local_eqs: &branch_eqs,
                                    },
                                ),
                            });
                        }
                    }
                }
                if let (Some(ty), None) = (&joined, expected) {
                    for (body, branch_ty) in &branch_tys {
                        self.convert_body(body, branch_ty, ty);
                    }
                }
                joined.or_else(|| expected.cloned())
            }
            EqBody::Guarded(branches) => {
                let mut running_assumptions = assumptions.to_vec();
                let mut joined: Option<Ty> = None;
                let mut branch_tys = Vec::with_capacity(branches.len());
                for b in branches {
                    let branch_assumptions = match &b.node.cond.node {
                        GuardCond::Otherwise => running_assumptions.clone(),
                        GuardCond::Expr(ce) => {
                            let ct = self.infer_expr(
                                &ce.node,
                                ce.span,
                                scope,
                                &running_assumptions,
                                local_eqs,
                                refs,
                                ambient,
                            );
                            if let Err(err) =
                                self.unify_sub(&ct, &Ty::Bool, &running_assumptions, local_eqs)
                            {
                                self.emit_type_err(ce.span, err);
                            }
                            let p = self.condition_pred(ce);
                            let mut next = running_assumptions.clone();
                            next.push(p.clone());
                            running_assumptions.push(p.not());
                            next
                        }
                    };
                    let bt = match expected {
                        Some(exp) => self.check_expr(
                            &b.node.body.node,
                            b.node.body.span,
                            exp,
                            scope,
                            &branch_assumptions,
                            local_eqs,
                            refs,
                            ambient,
                        ),
                        None => self.infer_expr(
                            &b.node.body.node,
                            b.node.body.span,
                            scope,
                            &branch_assumptions,
                            local_eqs,
                            refs,
                            ambient,
                        ),
                    };
                    branch_tys.push((&b.node.body, bt.clone()));
                    joined = Some(match joined {
                        None => bt,
                        // The check of each branch reported a mismatch.
                        Some(prev) if expected.is_some() => prev,
                        Some(prev) => self.join_part(
                            "branches",
                            prev,
                            &bt,
                            b.node.body.span,
                            Known {
                                assumptions,
                                local_eqs,
                            },
                            Known {
                                assumptions: &branch_assumptions,
                                local_eqs,
                            },
                        ),
                    });
                }
                if let (Some(ty), None) = (&joined, expected) {
                    for (body, branch_ty) in &branch_tys {
                        self.convert(&body.node, body.span, branch_ty, ty);
                    }
                }
                joined
            }
        }
    }

    fn check_binop(
        &mut self,
        op: BinOp,
        lhs: &Ty,
        rhs: &Ty,
        span: ByteRange,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Ty {
        let l = subst_skolem(&self.resolve(lhs), local_eqs)
            .strip_refined()
            .clone();
        let r = subst_skolem(&self.resolve(rhs), local_eqs)
            .strip_refined()
            .clone();
        if !matches!(op, BinOp::And | BinOp::Or | BinOp::Concat | BinOp::Cons) {
            self.note_operands(span, &l, Some(&r));
        }
        if op == BinOp::Div && self.reject_fixed_division(span, &l, &r) {
            return self.fresh_meta();
        }

        if op == BinOp::Concat && self.env.resolved_class_sites.is_some() {
            // The two operands have one type once the match below has unified them.
            let operand = if matches!(l, Ty::Meta { .. }) { &r } else { &l };
            self.pending_appends.push((span, operand.clone()));
        }

        match op {
            BinOp::And | BinOp::Or => {
                if let Err(err) = self.unify_sub(&l, &Ty::Bool, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                }
                if let Err(err) = self.unify_sub(&r, &Ty::Bool, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                }
                Ty::Bool
            }
            BinOp::Concat => match (&l, &r) {
                (Ty::String, Ty::String) => Ty::String,
                (Ty::List(a), Ty::List(b)) => {
                    let known = Known {
                        assumptions,
                        local_eqs,
                    };
                    Ty::List(Box::new(self.join_elements(a, b, span, known)))
                }
                (Ty::Meta { .. }, _) | (_, Ty::Meta { .. }) => {
                    let known = Known {
                        assumptions,
                        local_eqs,
                    };
                    let (open, other) = if matches!(l, Ty::Meta { .. }) {
                        (&l, &r)
                    } else {
                        (&r, &l)
                    };
                    self.join_open_operand(open, other, span, known)
                }
                _ => {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        span_for(self.file, self.source, span),
                        format!("operator `++` requires matching `String` or `List` operands, found `{l}` and `{r}`"),
                    ));
                    self.fresh_meta()
                }
            },
            BinOp::Cons => {
                let elem_meta = self.fresh_meta();
                let list_ty = Ty::List(Box::new(elem_meta.clone()));
                if let Err(err) = self.unify_sub(&r, &list_ty, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return self.fresh_meta();
                }
                let elem_resolved = self.resolve(&elem_meta);
                if let Some(joined) = self.join_tys(&l, &elem_resolved, assumptions, local_eqs) {
                    Ty::List(Box::new(joined))
                } else {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        span_for(self.file, self.source, span),
                        format!("cannot cons `{l}` onto `List {elem_resolved}`"),
                    ));
                    self.fresh_meta()
                }
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let joined = self.join_tys(&l, &r, assumptions, local_eqs);
                let Some(cmp_ty) = joined else {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        span_for(self.file, self.source, span),
                        format!("cannot compare `{l}` with `{r}`"),
                    ));
                    return Ty::Bool;
                };
                self.require_comparable(op, cmp_ty, span);
                Ty::Bool
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
                if let Some(ty) =
                    self.check_floating_arithmetic(op, &l, &r, span, assumptions, local_eqs)
                {
                    return ty;
                }
                match (l.numeric_tier(), r.numeric_tier()) {
                    (Some(lt), Some(rt)) => {
                        let tier = join_numeric_tier(lt, rt);
                        let res_tier = match op {
                            BinOp::Div => NumericTier::Rat,
                            BinOp::Sub if tier == NumericTier::Nat => NumericTier::Int,
                            _ => tier,
                        };
                        match res_tier {
                            NumericTier::Nat => Ty::Nat,
                            NumericTier::Int => Ty::Int,
                            NumericTier::Rat => Ty::Rat,
                        }
                    }
                    _ => {
                        if let Ty::Meta { id, .. } = l {
                            self.numeric_metas.insert(id);
                        }
                        if let Ty::Meta { id, .. } = r {
                            self.numeric_metas.insert(id);
                        }
                        if matches!(l, Ty::Meta { .. } | Ty::Skolem { .. } | Ty::Var(_))
                            || matches!(r, Ty::Meta { .. } | Ty::Skolem { .. } | Ty::Var(_))
                        {
                            if let Err(err) = self.unify_sub(&l, &r, assumptions, local_eqs)
                                && self.unify_sub(&r, &l, assumptions, local_eqs).is_err()
                            {
                                self.emit_type_err(span, err);
                            }
                            let res = self.resolve(&l);
                            if matches!(op, BinOp::Div) && res.numeric_tier().is_some() {
                                Ty::Rat
                            } else {
                                res
                            }
                        } else if let (Ty::Con(wl), Ty::Con(wr)) =
                            (l.strip_refined(), r.strip_refined())
                            && wl == wr
                            && (wl == "Ratio" || FixedTy::from_name(wl).is_some())
                        {
                            Ty::Con(wl.clone())
                        } else if let (Ty::Con(w), Ty::Nat) | (Ty::Nat, Ty::Con(w)) = (&l, &r)
                            && FixedTy::from_name(w).is_some()
                        {
                            Ty::Con(w.clone())
                        } else {
                            self.mismatch_spans.push(span);
                            let types = self.env.haskell_types.names();
                            let help = [&l, &r]
                                .into_iter()
                                .find_map(|t| names::operand_help(t.strip_refined(), types));
                            self.bag.push(with_optional_help(
                                Diagnostic::error(
                                    DiagnosticCode::from_static("E02101"),
                                    span_for(self.file, self.source, span),
                                    format!("arithmetic `{op}` requires numeric operands, found `{l}` and `{r}`"),
                                ),
                                help,
                            ));
                            self.fresh_meta()
                        }
                    }
                }
            }
        }
    }

    /// New row inference variables for the row variables of the result type of the
    /// constructor `cdef`, its parameters of kind `Row` (Emet ADR 0077).
    fn ctor_row_map(&mut self, cdef: &CtorDef) -> BTreeMap<String, EffRow> {
        let mut rows = BTreeSet::new();
        collect_free_row_vars(&cdef.ret_type, &mut rows);
        let rows: BTreeMap<String, EffRow> = rows
            .into_iter()
            .map(|r| (r, self.fresh_row_meta()))
            .collect();
        if !rows.is_empty() {
            for field in &cdef.field_types {
                self.note_row_lacks(&subst_ty_with_rows(field, &BTreeMap::new(), &rows));
            }
        }
        rows
    }

    /// The kinds of the variables of the constructor `cdef` that are parameters of its
    /// type, with the type's kind scheme instantiated (Emet ADR 0078).
    fn ctor_var_kinds(&mut self, cdef: &CtorDef) -> BTreeMap<String, Kind> {
        let Some(info) = self.env.get_type(&cdef.type_name) else {
            return BTreeMap::new();
        };
        let map = self.kinds.instantiation(&info.kind.vars);
        info.params
            .iter()
            .map(|(p, k)| (p.clone(), k.subst(&map)))
            .collect()
    }

    /// New inference variables for the variables of the constructor `cdef`, of their kinds
    /// (Emet ADR 0078).
    fn ctor_metas(&mut self, cdef: &CtorDef) -> Vec<(String, Ty)> {
        let mut kinds = self.ctor_var_kinds(cdef);
        cdef.quantified_vars
            .iter()
            .map(|q| {
                let kind = kinds.remove(q).unwrap_or_else(|| self.kinds.fresh());
                (q.clone(), self.fresh_meta_of(kind))
            })
            .collect()
    }

    fn instantiate_ctor_type(&mut self, cdef: &CtorDef, span: ByteRange) -> Ty {
        let mut map = BTreeMap::new();
        for (q, m) in self.ctor_metas(cdef) {
            map.insert(q, m);
        }
        let mut haskell_vars = self.env.haskell_vars(&cdef.ret_type);
        for field in &cdef.field_types {
            haskell_vars.append(&mut self.env.haskell_vars(field));
        }
        self.require_haskell_types(span, None, &haskell_vars, &map);
        let row_map = self.ctor_row_map(cdef);
        let mut ty = subst_ty_with_rows(&cdef.ret_type, &map, &row_map);
        for ft in cdef.field_types.iter().rev() {
            let f = subst_ty_with_rows(ft, &map, &row_map);
            ty = Ty::Fun {
                multiplicity: Multiplicity::Many,
                param_name: None,
                param: Box::new(f),
                effect: EffRow::pure(),
                ret: Box::new(ty),
            };
        }
        ty
    }

    fn bind_pattern(
        &mut self,
        pat: &Pattern,
        span: ByteRange,
        expected: &Ty,
        scope: &mut ScopeEnv<'_>,
        assumptions: &mut Vec<Pred>,
        local_eqs: &mut BTreeMap<usize, Ty>,
    ) -> bool {
        let exp = subst_skolem(&self.resolve(expected), local_eqs);
        // A variable receives a `forall` type as it is; another pattern matches an
        // instance of it (Emet ADR 0076).
        let exp = if matches!(pat, Pattern::Var(_) | Pattern::Wildcard | Pattern::Lazy(_)) {
            exp
        } else {
            self.instantiate_forall(&exp)
        };
        match pat {
            Pattern::Wildcard => {
                self.add_value_type_assumptions(None, &exp, assumptions);
                true
            }
            Pattern::Var(name) => {
                self.add_value_type_assumptions(Some(name), &exp, assumptions);
                let bound_ty = exp.unlazy().clone();
                self.recorded_local_tys
                    .push((span, name.clone(), bound_ty.clone()));
                scope.insert(
                    name.clone(),
                    Scheme {
                        var_kinds: BTreeMap::new(),
                        kind_vars: Vec::new(),
                        constraints: Vec::new(),
                        ty: bound_ty,
                        literals: None,
                    },
                );
                true
            }
            Pattern::Lazy(inner) => {
                self.bind_pattern(&inner.node, inner.span, &exp, scope, assumptions, local_eqs)
            }
            Pattern::Unit => {
                // `()` is `Unit` when `exp` is `Unit` (or an unresolved meta), and an `absurd`
                // pattern when `exp` is a non-Unit type (ADR 0087); `pattern.rs` verifies
                // static uninhabitedness.
                if matches!(exp, Ty::Unit | Ty::Meta { .. })
                    && let Err(err) = self.unify_sub(&Ty::Unit, &exp, assumptions, local_eqs)
                {
                    self.emit_type_err(span, err);
                    return false;
                }
                true
            }
            Pattern::Or(pats) => {
                let mut any_reachable = false;
                let mut first_scope: Option<ScopeEnv<'_>> = None;
                for p in pats {
                    let mut sub_scope = scope.clone();
                    let mut sub_assumptions = assumptions.to_vec();
                    let mut sub_eqs = local_eqs.clone();
                    if self.bind_pattern(
                        &p.node,
                        p.span,
                        &exp,
                        &mut sub_scope,
                        &mut sub_assumptions,
                        &mut sub_eqs,
                    ) {
                        any_reachable = true;
                        if first_scope.is_none() {
                            first_scope = Some(sub_scope);
                        }
                    }
                }
                if let Some(s) = first_scope {
                    *scope = s;
                }
                any_reachable
            }
            Pattern::Bool(_) => {
                if let Err(err) = self.unify_sub(&Ty::Bool, &exp, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return false;
                }
                true
            }
            Pattern::Nat(_) | Pattern::NegNat(_) => {
                let pty = if matches!(pat, Pattern::Nat(_)) {
                    Ty::Nat
                } else {
                    Ty::Int
                };
                self.note_operands(span, &exp, None);
                if let Some(width) = floats::width_of(&exp) {
                    return self.check_floating_pattern(width, pat, span);
                }
                if self.literal_at(&exp, false) {
                    return true;
                }
                if numbers::fixed_ty(&exp).is_some_and(|ty| ty.signed || pty == Ty::Nat) {
                    return true;
                }
                if let Err(err) = self.unify_sub(&pty, &exp, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return false;
                }
                true
            }
            Pattern::Rat(_) | Pattern::NegRat(_) => {
                if let Some(width) = floats::width_of(&exp) {
                    self.note_operands(span, &exp, None);
                    return self.check_floating_pattern(width, pat, span);
                }
                if self.literal_at(&exp, true) {
                    self.note_operands(span, &exp, None);
                    return true;
                }
                if let Err(err) = self.unify_sub(&Ty::Rat, &exp, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return false;
                }
                true
            }
            Pattern::Char(_) => {
                if let Err(err) = self.unify_sub(&Ty::Char, &exp, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return false;
                }
                true
            }
            Pattern::String(_) => {
                if let Err(err) = self.unify_sub(&Ty::String, &exp, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return false;
                }
                true
            }
            Pattern::Symbol(_) => {
                if let Err(err) = self.unify_sub(&Ty::Symbol, &exp, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return false;
                }
                true
            }
            Pattern::Tuple(elems) => {
                let elem_tys: Vec<Ty> = match exp.strip_refined() {
                    Ty::Tuple(ts) if ts.len() == elems.len() => ts.clone(),
                    Ty::Tuple(ts) => {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02101"),
                            span_for(self.file, self.source, span),
                            format!(
                                "tuple pattern has {} elements, expected {}",
                                elems.len(),
                                ts.len()
                            ),
                        ));
                        return false;
                    }
                    _ => {
                        let ts: Vec<Ty> = (0..elems.len()).map(|_| self.fresh_meta()).collect();
                        let tuple_ty = Ty::Tuple(ts.clone());
                        if let Err(err) = self.unify_sub(&tuple_ty, &exp, assumptions, local_eqs) {
                            self.emit_type_err(span, err);
                            return false;
                        }
                        ts
                    }
                };
                for (el, ty) in elems.iter().zip(elem_tys.iter()) {
                    self.bind_pattern(&el.node, el.span, ty, scope, assumptions, local_eqs);
                }
                true
            }
            Pattern::List(elems) => {
                let elem_ty = self.fresh_meta();
                let list_ty = Ty::List(Box::new(elem_ty.clone()));
                if let Err(err) = self.unify_sub(&list_ty, &exp, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return false;
                }
                let et = self.resolve(&elem_ty);
                for el in elems {
                    self.bind_pattern(&el.node, el.span, &et, scope, assumptions, local_eqs);
                }
                true
            }
            Pattern::Cons(h, t) => {
                let elem_ty = self.fresh_meta();
                let list_ty = Ty::List(Box::new(elem_ty.clone()));
                if let Err(err) = self.unify_sub(&list_ty, &exp, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return false;
                }
                let et = self.resolve(&elem_ty);
                self.bind_pattern(&h.node, h.span, &et, scope, assumptions, local_eqs);
                let lt = self.resolve(&list_ty);
                self.bind_pattern(&t.node, t.span, &lt, scope, assumptions, local_eqs);
                true
            }
            Pattern::Con { name, args } => {
                let Some(cdef) = self.env.get_ctor(name).cloned() else {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02102"),
                        span_for(self.file, self.source, span),
                        format!("unbound constructor `{name}` in pattern"),
                    ));
                    return false;
                };
                if args.len() != cdef.field_types.len() {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        span_for(self.file, self.source, span),
                        format!(
                            "constructor `{name}` expects {} arguments, found {}",
                            cdef.field_types.len(),
                            args.len()
                        ),
                    ));
                    return false;
                }
                let Some(inst_fields) =
                    self.unify_gadt_pattern(&cdef, &exp, span, assumptions, local_eqs)
                else {
                    return false;
                };
                for (arg_pat, fty) in args.iter().zip(inst_fields.iter()) {
                    let resolved_fty = subst_skolem(&self.resolve(fty), local_eqs);
                    self.bind_pattern(
                        &arg_pat.node,
                        arg_pat.span,
                        &resolved_fty,
                        scope,
                        assumptions,
                        local_eqs,
                    );
                }
                true
            }
            Pattern::AnonRecord { fields, rest } => {
                self.note_record_site(span, RecordTarget::Structural, &exp);
                let exp = exp.strip_refined().clone();
                let mut pat_fields = BTreeMap::new();
                for (fname, fpat) in fields {
                    if pat_fields.contains_key(fname) {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02108"),
                            span_for(self.file, self.source, fpat.span),
                            format!("duplicate field `{fname}` in record pattern"),
                        ));
                    }
                    pat_fields.insert(fname.clone(), self.fresh_meta());
                }
                let tail = if rest.is_some() {
                    self.fresh_row_tail_meta()
                } else {
                    RowTail::Closed
                };
                let expected_rec = Ty::App(
                    Box::new(Ty::Con("Record".to_owned())),
                    Box::new(Ty::RecordRow(RecordRow {
                        fields: pat_fields.clone(),
                        tail: tail.clone(),
                    })),
                );
                if let Err(err) = self.unify_exact(&expected_rec, &exp, assumptions, local_eqs) {
                    self.emit_type_err(span, err);
                    return false;
                }
                for (fname, fpat) in fields {
                    let fty = self.resolve(&pat_fields[fname]);
                    self.bind_pattern(&fpat.node, fpat.span, &fty, scope, assumptions, local_eqs);
                }
                if let Some(rname) = rest {
                    let rest_row = self.resolve(&Ty::RecordRow(RecordRow {
                        fields: BTreeMap::new(),
                        tail,
                    }));
                    let rest_ty =
                        Ty::App(Box::new(Ty::Con("Record".to_owned())), Box::new(rest_row));
                    self.recorded_local_tys
                        .push((span, rname.clone(), rest_ty.clone()));
                    scope.insert(
                        rname.clone(),
                        Scheme {
                            var_kinds: BTreeMap::new(),
                            kind_vars: Vec::new(),
                            constraints: Vec::new(),
                            ty: rest_ty,
                            literals: None,
                        },
                    );
                }
                true
            }
            Pattern::Record { name, fields } => {
                let Some(cdef) = self.env.get_ctor(name).cloned() else {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02102"),
                        span_for(self.file, self.source, span),
                        format!("unbound record constructor `{name}` in pattern"),
                    ));
                    return false;
                };
                let Some(declared_fields) = &cdef.field_names else {
                    self.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02108"),
                        span_for(self.file, self.source, span),
                        format!("constructor `{name}` is not a record"),
                    ));
                    return false;
                };
                let Some(inst_fields) =
                    self.unify_gadt_pattern(&cdef, &exp, span, assumptions, local_eqs)
                else {
                    return false;
                };
                let mut seen = BTreeSet::new();
                for (fname, fpat) in fields {
                    if !seen.insert(fname.clone()) {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02108"),
                            span_for(self.file, self.source, fpat.span),
                            format!("duplicate field `{fname}` in record pattern `{name}`"),
                        ));
                    }
                    if let Some(pos) = declared_fields.iter().position(|d| d == fname) {
                        let fty = subst_skolem(&self.resolve(&inst_fields[pos]), local_eqs);
                        self.bind_pattern(
                            &fpat.node,
                            fpat.span,
                            &fty,
                            scope,
                            assumptions,
                            local_eqs,
                        );
                    } else {
                        self.bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02108"),
                            span_for(self.file, self.source, fpat.span),
                            format!("unknown field `{fname}` on record `{name}`"),
                        ));
                    }
                }
                true
            }
        }
    }

    fn add_value_type_assumptions(
        &self,
        var_name: Option<&str>,
        ty: &Ty,
        assumptions: &mut Vec<Pred>,
    ) {
        let resolved = self.resolve(ty);
        if let Ty::Refined { var, base, pred } = resolved.unlazy() {
            let known = self.refinement_pred(base, pred);
            if let Some(v) = var_name {
                assumptions.push(known.substitute_var(var, &LinExpr::var(v)));
            } else {
                assumptions.push(known);
            }
            if matches!(base.strip_refined(), Ty::Nat) {
                let target = var_name.unwrap_or(var);
                assumptions.push(Pred::ge(&LinExpr::var(target), &LinExpr::constant(0)));
            }
        } else if matches!(resolved.strip_refined(), Ty::Nat)
            && let Some(v) = var_name
        {
            assumptions.push(Pred::ge(&LinExpr::var(v), &LinExpr::constant(0)));
        }

        // Inductive non-negative index invariant (e.g. Vec n a => n >= 0)
        if let Some(dname) = head_con_name(&resolved)
            && let Some(dinfo) = self.env.get_type(&dname)
            && !dinfo.nonneg_indices.is_empty()
        {
            let args = collect_ty_args(&resolved);
            for &idx in &dinfo.nonneg_indices {
                if let Some(arg) = args.get(idx)
                    && let Some(lin) = ty_to_lin_expr(arg)
                {
                    assumptions.push(Pred::ge(&lin, &LinExpr::constant(0)));
                }
            }
        }
    }

    fn unify_gadt_pattern(
        &mut self,
        cdef: &CtorDef,
        scrutinee_ty: &Ty,
        span: ByteRange,
        assumptions: &mut Vec<Pred>,
        local_eqs: &mut BTreeMap<usize, Ty>,
    ) -> Option<Vec<Ty>> {
        // Instantiate constructor quantified variables with fresh skolem-like pattern vars
        let mut kinds = self.ctor_var_kinds(cdef);
        let mut map = BTreeMap::new();
        for q in &cdef.quantified_vars {
            let kind = kinds.remove(q).unwrap_or_else(|| self.kinds.fresh());
            let sk = self.fresh_skolem_at(q, self.level, SkolemOrigin::Gadt, kind);
            map.insert(q.clone(), sk);
        }
        // The rows of the parameters of kind `Row` come from the scrutinee (Emet ADR 0077).
        let row_map = self.ctor_row_map(cdef);
        let ctor_ret = subst_ty_with_rows(&cdef.ret_type, &map, &row_map);
        let ctor_fields: Vec<Ty> = cdef
            .field_types
            .iter()
            .map(|f| subst_ty_with_rows(f, &map, &row_map))
            .collect();

        // Add inductive nonneg invariants for constructor recursive fields (e.g. Vec (n - 1) a => n - 1 >= 0)
        for f in &ctor_fields {
            self.add_value_type_assumptions(None, f, assumptions);
        }
        self.add_value_type_assumptions(None, scrutinee_ty, assumptions);

        // Unify ctor_ret with scrutinee_ty to extract local type equalities & index equalities
        if !self.match_gadt_return(&ctor_ret, scrutinee_ty, assumptions, local_eqs) {
            let help = names::mismatch_help(
                self.resolve(&ctor_ret).strip_refined(),
                self.resolve(scrutinee_ty).strip_refined(),
                self.env.haskell_types.names(),
            );
            self.bag.push(with_optional_help(
                Diagnostic::warning(
                    DiagnosticCode::from_static("E07100"),
                    span_for(self.file, self.source, span),
                    format!("pattern branch is unreachable for type `{scrutinee_ty}`"),
                ),
                help,
            ));
            return None;
        }
        Some(ctor_fields)
    }

    fn match_gadt_return(
        &mut self,
        ctor_ret: &Ty,
        scr_ty: &Ty,
        assumptions: &mut Vec<Pred>,
        local_eqs: &mut BTreeMap<usize, Ty>,
    ) -> bool {
        let cr = subst_skolem(&self.resolve(ctor_ret), local_eqs)
            .strip_refined()
            .clone();
        let st = subst_skolem(&self.resolve(scr_ty), local_eqs)
            .strip_refined()
            .clone();

        if cr == st {
            return true;
        }
        if is_index_ty(&cr) && is_index_ty(&st) {
            if let (Some(lc), Some(ls)) = (ty_to_lin_expr(&cr), ty_to_lin_expr(&st)) {
                let eq_pred = Pred::eq(&lc, &ls);
                let mut test = assumptions.clone();
                test.push(eq_pred.clone());
                if !is_conjunction_of_preds_sat(&test) {
                    return false;
                }
                assumptions.push(eq_pred);
                return true;
            }
            return true;
        }

        match (&cr, &st) {
            (Ty::Skolem { id, .. }, other) => {
                local_eqs.insert(*id, other.clone());
                true
            }
            (other, Ty::Skolem { id, .. }) => {
                local_eqs.insert(*id, other.clone());
                true
            }
            (Ty::Meta { id, .. }, other) | (other, Ty::Meta { id, .. }) => {
                if self.occurs(*id, other) {
                    false
                } else {
                    self.metas[*id] = Some(other.clone());
                    true
                }
            }
            (Ty::List(a), Ty::List(b)) | (Ty::Maybe(a), Ty::Maybe(b)) => {
                self.match_gadt_return(a, b, assumptions, local_eqs)
            }
            (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => xs
                .iter()
                .zip(ys.iter())
                .all(|(x, y)| self.match_gadt_return(x, y, assumptions, local_eqs)),
            (
                Ty::Fun {
                    multiplicity: m1,
                    param: p1,
                    ret: r1,
                    ..
                },
                Ty::Fun {
                    multiplicity: m2,
                    param: p2,
                    ret: r2,
                    ..
                },
            ) => {
                m1 == m2
                    && self.match_gadt_return(p1, p2, assumptions, local_eqs)
                    && self.match_gadt_return(r1, r2, assumptions, local_eqs)
            }
            (Ty::Con(a), Ty::Con(b)) => a == b,
            (Ty::Row(a), Ty::Row(b)) => self
                .unify_row_arg(a, b, assumptions, &local_eqs.clone())
                .is_ok(),
            _ => {
                if let (Some((f1, a1)), Some((f2, a2))) = (decompose_app(&cr), decompose_app(&st)) {
                    self.match_gadt_return(&f1, &f2, assumptions, local_eqs)
                        && self.match_gadt_return(&a1, &a2, assumptions, local_eqs)
                } else {
                    false
                }
            }
        }
    }

    fn resolve_pending_indices(&mut self) {
        let obligations = std::mem::take(&mut self.pending_indices);
        for ob in obligations {
            let lhs = self.resolve(&ob.lhs);
            let rhs = self.resolve(&ob.rhs);
            if let (Some(la), Some(lb)) = (ty_to_lin_expr(&lhs), ty_to_lin_expr(&rhs))
                && !entails(&ob.assumptions, &Pred::eq(&la, &lb))
            {
                self.emit_type_err(ob.span, TypeErrKind::index_mismatch(lhs, rhs));
            }
        }
    }

    /// The type of the field `field` of a value of type `target`, recording the projection at
    /// `span`, or `None` while the type of the value is not known (Emet ADR 0149).
    fn project_field(
        &mut self,
        span: ByteRange,
        field: &str,
        target: &Ty,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Option<Ty> {
        let target = subst_skolem(&self.resolve(target), local_eqs);
        let ty = target.strip_refined().clone();
        if matches!(ty, Ty::Meta { .. }) {
            return None;
        }
        if let Some(row) = record_row_of(&ty) {
            self.note_record_site(span, RecordTarget::Structural, &target);
            if let Some(fty) = row.fields.get(field) {
                return Some(fty.clone());
            }
            if !matches!(row.tail, RowTail::Meta { .. }) {
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02108"),
                    span_for(self.file, self.source, span),
                    format!("unknown field `{field}` on record `{ty}`"),
                ));
                return Some(self.fresh_meta());
            }
            let fty = self.fresh_meta();
            let required = record_ty(RecordRow {
                fields: BTreeMap::from([(field.to_owned(), fty.clone())]),
                tail: self.fresh_row_tail_meta(),
            });
            if let Err(err) = self.unify_sub(&ty, &required, assumptions, local_eqs) {
                self.emit_type_err(span, err);
            }
            return Some(self.resolve(&fty));
        }
        if let Some(tname) = head_con_name(&ty) {
            for (_, cdef) in self.env.iter_ctors() {
                if cdef.type_name == tname
                    && let Some(fnames) = &cdef.field_names
                    && let Some(idx) = fnames.iter().position(|f| f == field)
                {
                    let name = match self.env.type_modules.get(&tname) {
                        Some(module) => declared_name(&tname, module),
                        None => tname,
                    };
                    self.note_record_site(span, RecordTarget::Nominal(name), &target);
                    let map: BTreeMap<String, Ty> = self.ctor_metas(cdef).into_iter().collect();
                    let row_map = self.ctor_row_map(cdef);
                    let ret = subst_ty_with_rows(&cdef.ret_type, &map, &row_map);
                    let _ = self.unify_sub(&ty, &ret, assumptions, local_eqs);
                    return Some(self.resolve(&subst_ty_with_rows(
                        &cdef.field_types[idx],
                        &map,
                        &row_map,
                    )));
                }
            }
        }
        self.bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E02108"),
            span_for(self.file, self.source, span),
            format!("unknown field `{field}` on type `{ty}`"),
        ));
        Some(self.fresh_meta())
    }

    fn note_record_site(&mut self, span: ByteRange, target: RecordTarget, ty: &Ty) {
        let lazy = matches!(ty, Ty::Lazy(_));
        self.resolved_class_sites
            .records
            .insert(span, RecordSite { target, lazy });
    }

    /// Types the projections whose target has become known. With `last`, reports the others.
    fn resolve_projections(&mut self, last: bool) {
        loop {
            let pending = std::mem::take(&mut self.pending_projections);
            let before = pending.len();
            for p in pending {
                match self.project_field(p.span, &p.field, &p.target, &p.assumptions, &p.local_eqs)
                {
                    Some(ty) => {
                        if let Err(err) =
                            self.unify_sub(&ty, &p.result, &p.assumptions, &p.local_eqs)
                        {
                            self.emit_type_err(p.span, err);
                        }
                    }
                    None => self.pending_projections.push(p),
                }
            }
            if self.pending_projections.len() == before || self.pending_projections.is_empty() {
                break;
            }
        }
        // An error found before can be the reason why a type is not known.
        if !last || self.bag.error_count() > self.errors_before {
            return;
        }
        for p in std::mem::take(&mut self.pending_projections) {
            self.bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02108"),
                span_for(self.file, self.source, p.span),
                format!(
                    "cannot determine the record type for field `{}`; add a type annotation",
                    p.field
                ),
            ));
        }
    }

    fn resolve_class_constraints(&mut self) {
        // Default ambiguous numeric metas via module `default (...)` (default `Rat`).
        let num_ids: Vec<usize> = self.numeric_metas.iter().copied().collect();
        for id in num_ids {
            if matches!(
                self.resolve(&Ty::Meta {
                    id,
                    level: 0,
                    kind: self.meta_kinds[id].clone(),
                }),
                Ty::Meta { .. }
            ) && let Some(def) = self
                .env
                .default_types
                .iter()
                .find(|t| t.numeric_tier().is_some())
            {
                self.metas[id] = Some(def.clone());
            }
        }

        let named_call_metas: BTreeMap<usize, Ty> = self
            .named_metas
            .iter()
            .map(|(id, name)| (*id, Ty::Var(name.clone())))
            .collect();
        for (span, vars) in std::mem::take(&mut self.pending_calls) {
            let resolved: BTreeMap<String, Ty> = vars
                .iter()
                .map(|(var, ty)| {
                    let ty = self.resolve(ty);
                    let ty =
                        replace_metas_with_vars_and_rows(&ty, &named_call_metas, &BTreeMap::new());
                    (
                        var.clone(),
                        with_declared_names(&ty, &self.env.type_modules),
                    )
                })
                .collect();
            if !resolved.is_empty() {
                self.resolved_class_sites.calls.insert(span, resolved);
            }
        }
        let obligations = std::mem::take(&mut self.pending_classes);
        for ob in obligations {
            let resolved_args: Vec<Ty> =
                ob.constraint.args.iter().map(|a| self.resolve(a)).collect();
            let c = ClassConstraint {
                class_name: ob.constraint.class_name,
                args: resolved_args,
            };
            let declared = self
                .env
                .get_class(&c.class_name)
                .and_then(|class| class.declared.as_ref());
            let recorded = self.env.resolved_class_sites.is_some();
            if recorded && let Some(class) = declared {
                let args = c
                    .args
                    .iter()
                    .map(|ty| with_declared_names(ty, &self.env.type_modules))
                    .collect();
                self.resolved_class_sites
                    .methods
                    .entry(ob.span)
                    .or_default()
                    .entry(class.clone())
                    .or_insert(args);
            }
            // Skip if any arg is still an unresolved meta (could be unconstrained phantom)
            if c.args.iter().any(|a| matches!(a, Ty::Meta { .. })) {
                continue;
            }
            if recorded
                && declared.is_none()
                && let [ty] = c.args.as_slice()
            {
                let ty = with_declared_names(ty, &self.env.type_modules);
                if !ty_has_skolem(&ty) && is_lowered_standard_class(&c.class_name) {
                    let concrete = concretize(&c.class_name, &ty);
                    if !concrete.is_empty() {
                        self.resolved_class_sites
                            .concrete
                            .entry(ob.span)
                            .or_default()
                            .extend(concrete);
                    }
                }
                self.resolved_class_sites
                    .methods
                    .entry(ob.span)
                    .or_default()
                    .insert(comparisons::shown_class(&c.class_name).to_owned(), vec![ty]);
            }
            if let [ty] = c.args.as_slice()
                && self.env.is_standard_comparison(&c.class_name)
            {
                self.check_comparable(&c.class_name, ty, ob.span);
                continue;
            }
            if !self.entails_class(&c, &self.assumed_classes, 0) {
                let args_str: Vec<String> = c.args.iter().map(ToString::to_string).collect();
                let types = self.env.haskell_types.names();
                let help = c
                    .args
                    .iter()
                    .find_map(|a| names::operand_help(self.resolve(a).strip_refined(), types));
                self.bag.push(with_optional_help(
                    Diagnostic::error(
                        DiagnosticCode::from_static("E02114"),
                        span_for(self.file, self.source, ob.span),
                        format!("no instance for `{} {}`", c.class_name, args_str.join(" ")),
                    ),
                    help,
                ));
            } else if let Some(message) = self.lacking_method(ob.span, &c) {
                self.bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02114"),
                    span_for(self.file, self.source, ob.span),
                    message,
                ));
            }
        }
    }

    /// The message for a reference at `span` to a method that the instance which `goal`
    /// selects does not write, and which has no default (Emet ADR 0156).
    fn lacking_method(&self, span: ByteRange, goal: &ClassConstraint) -> Option<String> {
        let method = self.standard_refs.get(&span)?;
        let class = self.env.get_class(&goal.class_name)?;
        if class.declared.is_some()
            || !class.methods.contains_key(method)
            || !standard_classes::is_class(&goal.class_name)
            || standard_classes::has_default(&goal.class_name, method)
        {
            return None;
        }
        let instance = self.env.iter_instances(&goal.class_name).find(|instance| {
            let mut subst = BTreeMap::new();
            instance.args.len() == goal.args.len()
                && instance
                    .args
                    .iter()
                    .zip(&goal.args)
                    .all(|(pat, arg)| match_instance_arg(pat, arg, &mut subst))
        })?;
        if instance.methods.as_ref()?.contains(method) {
            return None;
        }
        let args: Vec<String> = goal.args.iter().map(ToString::to_string).collect();
        Some(standard_classes::lacking_method(
            &goal.class_name,
            &args.join(" "),
            method,
        ))
    }

    /// Rejects the Emet types that stand for a type variable of Haskell (Emet ADR 0153 I7).
    fn resolve_haskell_args(&mut self) {
        for pending in std::mem::take(&mut self.pending_haskell_args) {
            let ty = self.resolve(&pending.ty);
            let is_allowed_var = |ty: &Ty| match ty {
                Ty::Skolem { id, .. } => self.haskell_skolems.contains(id),
                // An undecided type has no value, unless a caller chooses it.
                Ty::Meta { id, .. } => self.generalized_metas.get(id).copied().unwrap_or(true),
                _ => true,
            };
            let types = self.env.haskell_types.names();
            if names::is_haskell_type(&ty, types, &is_allowed_var)
                || self.is_part_of_mismatch(pending.span)
            {
                continue;
            }
            let owner = match &pending.target {
                Some(path) => path.to_string(),
                None => self
                    .source
                    .get(pending.span.start..pending.span.end)
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
            };
            let var = &pending.var;
            let shown = normalize_display_ty(self, &ty);
            let (what, help) = match &ty {
                Ty::Skolem { name, .. } => (
                    format!("the type variable `{name}`, which may be an Emet type"),
                    "use a concrete Haskell type".to_owned(),
                ),
                Ty::Meta { .. } => (
                    format!("the type variable `{shown}`, which may be an Emet type"),
                    "use a concrete Haskell type".to_owned(),
                ),
                _ => (
                    format!("`{shown}`, which is not a Haskell type"),
                    names::conversion_help(ty.strip_refined(), types),
                ),
            };
            self.bag.push(
                Diagnostic::error(
                    DiagnosticCode::from_static("E03006"),
                    span_for(self.file, self.source, pending.span),
                    format!("type variable `{var}` of `{owner}` is {what}"),
                )
                .with_help(help),
            );
        }
    }

    /// Whether `head` names a function or a constructor of Haskell.
    fn is_haskell_callee(&self, head: &Expr, scope: &ScopeEnv<'_>) -> bool {
        match head {
            Expr::Var(name) => {
                self.env.haskell_refs.contains_key(name)
                    && match (scope.get(name), self.env.top_sigs.get(name)) {
                        (Some(used), Some(top)) => std::ptr::eq(used, top),
                        _ => true,
                    }
            }
            Expr::Con(name) => self.env.haskell_ctors.contains_key(name),
            Expr::Qualified(_) | Expr::FieldAccess { .. } => {
                self.env.names_haskell_function(head).is_some()
            }
            _ => false,
        }
    }

    /// The arguments of Haskell functions and constructors that may have an effect. The
    /// effects in the body of a lambda and those that a handler inside the argument handles
    /// are not effects of the argument (Emet ADR 0142).
    fn eager_haskell_args(&self) -> BTreeSet<ByteRange> {
        if self.haskell_args.is_empty() {
            return BTreeSet::new();
        }
        let contains = |outer: ByteRange, inner: ByteRange| {
            outer.start <= inner.start && inner.end <= outer.end
        };
        let mut sites: Vec<(ByteRange, Vec<String>, bool)> = Vec::new();
        for (span, row, _) in &self.effect_sites {
            let row = self.resolve_row(row);
            let has_open_tail = match &row.tail {
                RowTail::Closed => false,
                RowTail::Meta { id, .. } => self.generalized_rows.contains(id),
                RowTail::Var(_) | RowTail::Skolem { .. } => true,
            };
            let names: Vec<String> = row
                .effects
                .iter()
                .map(|e| head_con_name(e).unwrap_or_default())
                .collect();
            if has_open_tail || !names.is_empty() {
                sites.push((*span, names, has_open_tail));
            }
        }
        let resume = || vec![RESUME.to_owned()];
        sites.extend(self.resume_spans.iter().map(|s| (*s, resume(), false)));
        self.haskell_args
            .iter()
            .copied()
            .filter(|arg| {
                sites.iter().any(|(site, names, has_open_tail)| {
                    let within = |span: ByteRange| contains(*arg, span) && contains(span, *site);
                    contains(*arg, *site)
                        && !self.lambda_spans.iter().any(|l| within(*l))
                        && (*has_open_tail
                            || names.iter().any(|name| {
                                !self
                                    .handler_spans
                                    .iter()
                                    .any(|(h, handled)| within(*h) && handled.contains(name))
                            }))
                })
            })
            .collect()
    }

    /// Whether a type mismatch was reported in the same application as `span`.
    fn is_part_of_mismatch(&self, span: ByteRange) -> bool {
        let contains = |outer: &ByteRange, inner: &ByteRange| {
            outer.start <= inner.start && inner.end <= outer.end
        };
        self.mismatch_spans.iter().any(|error| {
            contains(error, &span)
                || contains(&span, error)
                || self
                    .application_spans
                    .iter()
                    .any(|app| contains(app, &span) && contains(app, error))
        })
    }

    fn entails_class(
        &self,
        goal: &ClassConstraint,
        assumed: &[ClassConstraint],
        depth: usize,
    ) -> bool {
        if depth > 16 {
            return false;
        }
        if goal.class_name == "Coercible" && goal.args.len() == 2 {
            return are_coercible(self.env, &goal.args[0], &goal.args[1]);
        }
        if let [ty] = goal.args.as_slice()
            && self.env.is_standard_comparison(&goal.class_name)
        {
            let found = self.comparable(&goal.class_name, ty, assumed, depth, &mut Vec::new());
            return matches!(found, comparisons::Comparable::Yes);
        }
        // 1. Direct or superclass match in `assumed`
        for a in assumed {
            if a == goal {
                return true;
            }
            if self.is_superclass_of(goal, a, depth + 1) {
                return true;
            }
        }
        // 2. Match against instances in scope
        for inst in self.env.iter_instances(&goal.class_name) {
            if inst.args.len() != goal.args.len() {
                continue;
            }
            let mut subst = BTreeMap::new();
            let mut matched = true;
            for (pat, arg) in inst.args.iter().zip(goal.args.iter()) {
                if !match_instance_arg(pat, arg, &mut subst) {
                    matched = false;
                    break;
                }
            }
            if matched
                && inst.constraints.iter().all(|sub_c| {
                    let sub_goal = ClassConstraint {
                        class_name: sub_c.class_name.clone(),
                        args: sub_c.args.iter().map(|a| subst_ty(a, &subst)).collect(),
                    };
                    self.entails_class(&sub_goal, assumed, depth + 1)
                })
            {
                return true;
            }
        }
        false
    }

    fn is_superclass_of(
        &self,
        target: &ClassConstraint,
        sub: &ClassConstraint,
        depth: usize,
    ) -> bool {
        if depth > 8 {
            return false;
        }
        let Some(cls) = self.env.get_class(&sub.class_name) else {
            return false;
        };
        if cls.params.len() != sub.args.len() {
            return false;
        }
        let map: BTreeMap<String, Ty> = cls
            .params
            .iter()
            .map(|(n, _)| n.clone())
            .zip(sub.args.iter().cloned())
            .collect();
        for sup in &cls.supers {
            let instantiated = ClassConstraint {
                class_name: sup.class_name.clone(),
                args: sup.args.iter().map(|a| subst_ty(a, &map)).collect(),
            };
            if &instantiated == target || self.is_superclass_of(target, &instantiated, depth + 1) {
                return true;
            }
        }
        false
    }
}

fn with_optional_help(diag: Diagnostic, help: Option<String>) -> Diagnostic {
    match help {
        Some(help) => diag.with_help(help),
        None => diag,
    }
}

/// A type that has to be a type of Haskell: the one that the type variable `var` of the name
/// at `span` stands for (Emet ADR 0153).
struct PendingHaskellArg {
    span: ByteRange,
    /// The path of a Haskell function. The source has the name of the others.
    target: Option<Arc<str>>,
    var: String,
    ty: Ty,
}

#[derive(Debug, Clone)]
enum TypeErrKind {
    Mismatch(Box<(Ty, Ty)>),
    IndexMismatch(Box<(Ty, Ty)>),
    EffectMismatch(Box<(EffRow, EffRow)>),
    /// The skolem of `forall` named here would leave its scope (Emet ADR 0076).
    Escape(String),
    /// A type of the kind `found` for an inference variable of the kind `expected` (Emet
    /// ADR 0078).
    KindMismatch(Box<(Ty, Kind, Kind)>),
    /// The rest of a record has this label, which the type writes before it (Emet ADR 0149).
    DuplicateLabel(String),
    /// The row variable `row` of a signature may have `label`.
    UnknownLack {
        label: String,
        row: String,
    },
}

impl TypeErrKind {
    fn mismatch(found: Ty, expected: Ty) -> Self {
        Self::Mismatch(Box::new((found, expected)))
    }

    fn index_mismatch(found: Ty, expected: Ty) -> Self {
        Self::IndexMismatch(Box::new((found, expected)))
    }

    fn effect_mismatch(found: EffRow, expected: EffRow) -> Self {
        Self::EffectMismatch(Box::new((found, expected)))
    }
}

/// Returns `true` for the value argument of an effect row element (ADR 0064): a literal, a
/// tuple of literals, or a dependent parameter.
fn is_effect_label_arg(ty: &Ty) -> bool {
    match ty {
        Ty::Lit(_) | Ty::IntLit(_) | Ty::Var(_) => true,
        Ty::Tuple(xs) => xs.iter().all(|x| matches!(x, Ty::Lit(_) | Ty::IntLit(_))),
        _ => false,
    }
}

/// Returns the element without its value argument for `E arg` (ADR 0064). A `Ty::Var`
/// argument is removed only when it names a dependent parameter in `dep_labels` (ADR 0069).
fn effect_label_base<'t>(ty: &'t Ty, dep_labels: &BTreeSet<String>) -> Option<&'t Ty> {
    match ty {
        Ty::App(f, a) => match a.as_ref() {
            Ty::Var(v) => dep_labels.contains(v).then_some(f.as_ref()),
            other => is_effect_label_arg(other).then_some(f.as_ref()),
        },
        _ => None,
    }
}

/// Returns `true` when `x` occurs as the value argument `E x` of an effect row element in `ty`.
fn has_dep_effect_label(ty: &Ty, x: &str) -> bool {
    let in_row = |row: &EffRow| {
        row.effects
            .iter()
            .any(|e| matches!(e, Ty::App(_, a) if matches!(a.as_ref(), Ty::Var(v) if v == x)))
    };
    match ty {
        Ty::Fun {
            param_name,
            param,
            effect,
            ret,
            ..
        } => {
            has_dep_effect_label(param, x)
                || (param_name.as_deref() != Some(x)
                    && (in_row(effect) || has_dep_effect_label(ret, x)))
        }
        Ty::Eff(row, inner) => in_row(row) || has_dep_effect_label(inner, x),
        Ty::Row(row) => in_row(row),
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) => has_dep_effect_label(a, x),
        Ty::Tuple(xs) => xs.iter().any(|t| has_dep_effect_label(t, x)),
        Ty::App(f, a) => has_dep_effect_label(f, x) || has_dep_effect_label(a, x),
        _ => false,
    }
}

/// Replaces the dependent effect label `E x` with `E label`, or with the bare `E` when `label`
/// is `None` (ADR 0064 I4).
fn subst_dep_effect_label(ty: &Ty, x: &str, label: Option<&Ty>) -> Ty {
    let go = |t: &Ty| subst_dep_effect_label(t, x, label);
    match ty {
        Ty::Fun {
            multiplicity,
            param_name,
            param,
            effect,
            ret,
        } => {
            let shadowed = param_name.as_deref() == Some(x);
            Ty::Fun {
                multiplicity: *multiplicity,
                param_name: param_name.clone(),
                param: Box::new(go(param)),
                effect: if shadowed {
                    effect.clone()
                } else {
                    subst_dep_effect_label_row(effect, x, label)
                },
                ret: Box::new(if shadowed { (**ret).clone() } else { go(ret) }),
            }
        }
        Ty::Eff(row, inner) => Ty::Eff(
            subst_dep_effect_label_row(row, x, label),
            Box::new(go(inner)),
        ),
        Ty::Row(row) => Ty::row(subst_dep_effect_label_row(row, x, label)),
        Ty::List(a) => Ty::List(Box::new(go(a))),
        Ty::Maybe(a) => Ty::Maybe(Box::new(go(a))),
        Ty::Lazy(a) => Ty::Lazy(Box::new(go(a))),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(go).collect()),
        Ty::App(f, a) => Ty::App(Box::new(go(f)), Box::new(go(a))),
        other => other.clone(),
    }
}

fn subst_dep_effect_label_row(row: &EffRow, x: &str, label: Option<&Ty>) -> EffRow {
    let effects = row
        .effects
        .iter()
        .map(|e| match e {
            Ty::App(f, a) if matches!(a.as_ref(), Ty::Var(v) if v == x) => match label {
                Some(l) => Ty::App(f.clone(), Box::new(l.clone())),
                None => (**f).clone(),
            },
            other => subst_dep_effect_label(other, x, label),
        })
        .fold(Vec::new(), |mut acc, e| {
            if !acc.contains(&e) {
                acc.push(e);
            }
            acc
        });
    EffRow {
        effects,
        tail: row.tail.clone(),
    }
}

/// Returns the effect label an application argument gives to a dependent parameter (ADR 0064):
/// a literal, or a dependent parameter of the caller; `None` means the bare effect.
fn effect_label_of_arg(expr: &Expr, scope: &ScopeEnv<'_>) -> Option<Ty> {
    let lit = |l: TypeLit| match l {
        TypeLit::Rat(r) => r
            .to_integer()
            .map_or_else(|| Ty::Lit(TypeLit::Rat(r.clone())), |n| lower_int_lit(&n)),
        other => Ty::Lit(other),
    };
    match expr {
        Expr::String(v) => Some(lit(TypeLit::Str(v.clone()))),
        Expr::Char(c) => Some(lit(TypeLit::Char(*c))),
        Expr::Symbol(v) => Some(lit(TypeLit::Symbol(v.clone()))),
        Expr::Nat(n) => Some(lower_int_lit(&BigInt::from_nat(n.clone()))),
        Expr::Rat(r) => Some(lit(TypeLit::Rat(r.clone()))),
        Expr::Neg(inner) => match &inner.node {
            Expr::Nat(n) => Some(lower_int_lit(&BigInt::from_nat(n.clone()).negate())),
            Expr::Rat(r) => Some(lit(TypeLit::Rat(r.negate()))),
            _ => None,
        },
        Expr::Var(y) if scope.dep_labels.contains(y) => Some(Ty::Var(y.clone())),
        _ => None,
    }
}

fn build_app_ty(name: &str, args: &[Ty]) -> Ty {
    let mut acc = Ty::Con(name.to_owned());
    for arg in args {
        acc = Ty::App(Box::new(acc), Box::new(arg.clone()));
    }
    acc
}

fn is_index_ty(ty: &Ty) -> bool {
    matches!(ty, Ty::IntLit(_) | Ty::Arith(_, _, _))
}

fn has_meta(ty: &Ty) -> bool {
    match ty {
        Ty::Meta { .. } => true,
        Ty::Arith(_, l, r) | Ty::App(l, r) => has_meta(l) || has_meta(r),
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) => has_meta(a),
        _ => false,
    }
}

fn solve_linear_meta(lhs: &Ty, rhs: &Ty) -> Option<(usize, Ty)> {
    fn go(lhs: &Ty, rhs: &Ty) -> Option<(usize, Ty)> {
        match lhs {
            Ty::Meta { id, .. } => Some((*id, rhs.clone())),
            Ty::Arith(TypeArithOp::Sub, l, r) if !has_meta(r) => go(
                l,
                &Ty::Arith(
                    TypeArithOp::Add,
                    Box::new(rhs.clone()),
                    Box::new((**r).clone()),
                ),
            ),
            Ty::Arith(TypeArithOp::Add, l, r) => {
                if !has_meta(r) {
                    go(
                        l,
                        &Ty::Arith(
                            TypeArithOp::Sub,
                            Box::new(rhs.clone()),
                            Box::new((**r).clone()),
                        ),
                    )
                } else if !has_meta(l) {
                    go(
                        r,
                        &Ty::Arith(
                            TypeArithOp::Sub,
                            Box::new(rhs.clone()),
                            Box::new((**l).clone()),
                        ),
                    )
                } else {
                    None
                }
            }
            _ => None,
        }
    }
    if matches!(lhs, Ty::Arith(..)) {
        go(lhs, rhs)
    } else {
        None
    }
}

fn expr_to_index_ty(expr: &Expr) -> Option<Ty> {
    match expr {
        Expr::Nat(n) => Some(Ty::IntLit(i128::from(n.to_u64()?))),
        Expr::Neg(inner) => match expr_to_index_ty(&inner.node)? {
            Ty::IntLit(n) => Some(Ty::IntLit(-n)),
            other => Some(Ty::Arith(
                TypeArithOp::Sub,
                Box::new(Ty::IntLit(0)),
                Box::new(other),
            )),
        },
        Expr::Var(name) => Some(Ty::Var(name.clone())),
        Expr::BinOp {
            op: BinOp::Add,
            lhs,
            rhs,
        } => Some(Ty::Arith(
            TypeArithOp::Add,
            Box::new(expr_to_index_ty(&lhs.node)?),
            Box::new(expr_to_index_ty(&rhs.node)?),
        )),
        Expr::BinOp {
            op: BinOp::Sub,
            lhs,
            rhs,
        } => Some(Ty::Arith(
            TypeArithOp::Sub,
            Box::new(expr_to_index_ty(&lhs.node)?),
            Box::new(expr_to_index_ty(&rhs.node)?),
        )),
        Expr::BinOp {
            op: BinOp::Mul,
            lhs,
            rhs,
        } => Some(Ty::Arith(
            TypeArithOp::Mul,
            Box::new(expr_to_index_ty(&lhs.node)?),
            Box::new(expr_to_index_ty(&rhs.node)?),
        )),
        _ => None,
    }
}

fn collect_ty_args(ty: &Ty) -> Vec<Ty> {
    match ty.unlazy() {
        Ty::List(a) | Ty::Maybe(a) => vec![(**a).clone()],
        Ty::App(f, a) => {
            let mut args = collect_ty_args(f);
            args.push((**a).clone());
            args
        }
        _ => Vec::new(),
    }
}

fn replace_metas_with_vars_and_rows(
    ty: &Ty,
    map: &BTreeMap<usize, Ty>,
    row_map: &BTreeMap<usize, RowTail>,
) -> Ty {
    match ty {
        Ty::Meta { id, .. } => map.get(id).cloned().unwrap_or_else(|| ty.clone()),
        Ty::List(a) => Ty::List(Box::new(replace_metas_with_vars_and_rows(a, map, row_map))),
        Ty::Maybe(a) => Ty::Maybe(Box::new(replace_metas_with_vars_and_rows(a, map, row_map))),
        Ty::Tuple(xs) => Ty::Tuple(
            xs.iter()
                .map(|x| replace_metas_with_vars_and_rows(x, map, row_map))
                .collect(),
        ),
        Ty::Fun {
            multiplicity,
            param_name,
            param,
            effect,
            ret,
        } => Ty::Fun {
            multiplicity: *multiplicity,
            param_name: param_name.clone(),
            param: Box::new(replace_metas_with_vars_and_rows(param, map, row_map)),
            effect: EffRow {
                effects: effect
                    .effects
                    .iter()
                    .map(|e| replace_metas_with_vars_and_rows(e, map, row_map))
                    .collect(),
                tail: match &effect.tail {
                    RowTail::Meta { id, .. } => row_map
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| effect.tail.clone()),
                    other => other.clone(),
                },
            },
            ret: Box::new(replace_metas_with_vars_and_rows(ret, map, row_map)),
        },
        Ty::Eff(eff, inner) => Ty::Eff(
            EffRow {
                effects: eff
                    .effects
                    .iter()
                    .map(|e| replace_metas_with_vars_and_rows(e, map, row_map))
                    .collect(),
                tail: match &eff.tail {
                    RowTail::Meta { id, .. } => {
                        row_map.get(id).cloned().unwrap_or_else(|| eff.tail.clone())
                    }
                    other => other.clone(),
                },
            },
            Box::new(replace_metas_with_vars_and_rows(inner, map, row_map)),
        ),
        Ty::Lazy(inner) => Ty::Lazy(Box::new(replace_metas_with_vars_and_rows(
            inner, map, row_map,
        ))),
        Ty::App(f, a) => Ty::App(
            Box::new(replace_metas_with_vars_and_rows(f, map, row_map)),
            Box::new(replace_metas_with_vars_and_rows(a, map, row_map)),
        ),
        Ty::Refined { var, base, pred } => Ty::Refined {
            var: var.clone(),
            base: Box::new(replace_metas_with_vars_and_rows(base, map, row_map)),
            pred: pred.clone(),
        },
        Ty::Arith(op, l, r) => Ty::Arith(
            *op,
            Box::new(replace_metas_with_vars_and_rows(l, map, row_map)),
            Box::new(replace_metas_with_vars_and_rows(r, map, row_map)),
        ),
        Ty::Row(row) => Ty::row(EffRow {
            effects: row
                .effects
                .iter()
                .map(|e| replace_metas_with_vars_and_rows(e, map, row_map))
                .collect(),
            tail: match &row.tail {
                RowTail::Meta { id, .. } => {
                    row_map.get(id).cloned().unwrap_or_else(|| row.tail.clone())
                }
                other => other.clone(),
            },
        }),
        other => other.clone(),
    }
}

fn match_instance_arg(pat: &Ty, arg: &Ty, subst: &mut BTreeMap<String, Ty>) -> bool {
    let p = pat.strip_refined();
    let a = arg.strip_refined();
    match (p, a) {
        (Ty::Var(v), other) => {
            if let Some(prev) = subst.get(v) {
                prev == other
            } else {
                subst.insert(v.clone(), other.clone());
                true
            }
        }
        (Ty::Nat, Ty::Nat)
        | (Ty::Int, Ty::Int)
        | (Ty::Rat, Ty::Rat)
        | (Ty::Bool, Ty::Bool)
        | (Ty::Unit, Ty::Unit)
        | (Ty::Char, Ty::Char)
        | (Ty::String, Ty::String)
        | (Ty::Symbol, Ty::Symbol) => true,
        (Ty::Floating(x), Ty::Floating(y)) => x == y,
        (Ty::Con(x), Ty::Con(y)) => x == y,
        (Ty::List(x), Ty::List(y)) | (Ty::Maybe(x), Ty::Maybe(y)) => {
            match_instance_arg(x, y, subst)
        }
        (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => xs
            .iter()
            .zip(ys.iter())
            .all(|(x, y)| match_instance_arg(x, y, subst)),
        _ => {
            if let (Some((f1, a1)), Some((f2, a2))) = (decompose_app(p), decompose_app(a)) {
                match_instance_arg(&f1, &f2, subst) && match_instance_arg(&a1, &a2, subst)
            } else {
                false
            }
        }
    }
}

fn instance_heads_overlap(a: &[Ty], b: &[Ty]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut subst_a = BTreeMap::new();
    let mut subst_b = BTreeMap::new();
    a.iter()
        .zip(b.iter())
        .all(|(x, y)| unify_instance_heads(x, y, &mut subst_a, &mut subst_b))
}

fn unify_instance_heads(
    a: &Ty,
    b: &Ty,
    sa: &mut BTreeMap<String, Ty>,
    sb: &mut BTreeMap<String, Ty>,
) -> bool {
    let a = a.strip_refined();
    let b = b.strip_refined();
    match (a, b) {
        (Ty::Var(va), other) => {
            if let Some(prev) = sa.get(va) {
                unify_instance_heads(&prev.clone(), other, sa, sb)
            } else {
                sa.insert(va.clone(), other.clone());
                true
            }
        }
        (other, Ty::Var(vb)) => {
            if let Some(prev) = sb.get(vb) {
                unify_instance_heads(other, &prev.clone(), sa, sb)
            } else {
                sb.insert(vb.clone(), other.clone());
                true
            }
        }
        (Ty::Nat, Ty::Nat)
        | (Ty::Int, Ty::Int)
        | (Ty::Rat, Ty::Rat)
        | (Ty::Bool, Ty::Bool)
        | (Ty::Unit, Ty::Unit)
        | (Ty::Char, Ty::Char)
        | (Ty::String, Ty::String)
        | (Ty::Symbol, Ty::Symbol) => true,
        (Ty::Floating(x), Ty::Floating(y)) => x == y,
        (Ty::Con(x), Ty::Con(y)) => x == y,
        (Ty::List(x), Ty::List(y)) | (Ty::Maybe(x), Ty::Maybe(y)) => {
            unify_instance_heads(x, y, sa, sb)
        }
        (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => xs
            .iter()
            .zip(ys.iter())
            .all(|(x, y)| unify_instance_heads(x, y, sa, sb)),
        _ => {
            if let (Some((f1, a1)), Some((f2, a2))) = (decompose_app(a), decompose_app(b)) {
                unify_instance_heads(&f1, &f2, sa, sb) && unify_instance_heads(&a1, &a2, sa, sb)
            } else {
                a == b
            }
        }
    }
}

fn ty_to_type_expr(ty: &Ty) -> Option<TypeExpr> {
    let sp = ByteRange::new(0, 0);
    match ty.unlazy() {
        Ty::Nat => Some(TypeExpr::Con("Nat".to_owned())),
        Ty::Int => Some(TypeExpr::Con("Int".to_owned())),
        Ty::Rat => Some(TypeExpr::Con("Rat".to_owned())),
        Ty::Floating(width) => Some(TypeExpr::Con(width.name().to_owned())),
        Ty::Bool => Some(TypeExpr::Con("Bool".to_owned())),
        Ty::Unit => Some(TypeExpr::Unit),
        Ty::Char => Some(TypeExpr::Con("Char".to_owned())),
        Ty::String => Some(TypeExpr::Con("String".to_owned())),
        Ty::Symbol => Some(TypeExpr::Con("Symbol".to_owned())),
        Ty::List(a) => Some(TypeExpr::App(
            Box::new(Spanned::new(TypeExpr::Con("List".to_owned()), sp)),
            Box::new(Spanned::new(ty_to_type_expr(a)?, sp)),
        )),
        Ty::Maybe(a) => Some(TypeExpr::App(
            Box::new(Spanned::new(TypeExpr::Con("Maybe".to_owned()), sp)),
            Box::new(Spanned::new(ty_to_type_expr(a)?, sp)),
        )),
        Ty::Tuple(xs) => {
            let items = xs
                .iter()
                .map(|x| ty_to_type_expr(x).map(|te| Spanned::new(te, sp)))
                .collect::<Option<Vec<_>>>()?;
            Some(TypeExpr::Tuple(items))
        }
        Ty::Con(n) => Some(TypeExpr::Con(n.clone())),
        Ty::Var(v) | Ty::Skolem { name: v, .. } => Some(TypeExpr::Var(v.clone())),
        Ty::App(f, a) => Some(TypeExpr::App(
            Box::new(Spanned::new(ty_to_type_expr(f)?, sp)),
            Box::new(Spanned::new(ty_to_type_expr(a)?, sp)),
        )),
        Ty::IntLit(n) => Some(TypeExpr::IntLit(BigInt::from_i64(*n as i64))),
        Ty::Lit(l) => Some(TypeExpr::Lit(l.clone())),
        Ty::Arith(op, l, r) => Some(TypeExpr::Arith {
            op: *op,
            lhs: Box::new(Spanned::new(ty_to_type_expr(l)?, sp)),
            rhs: Box::new(Spanned::new(ty_to_type_expr(r)?, sp)),
        }),
        Ty::Refined { base, .. } => ty_to_type_expr(base),
        _ => None,
    }
}

// ============================================================================
// Module & Multi-Module Checking Entry Points
// ============================================================================

/// Returns top-level binding names declared with exact type `TestTree` in source order.
#[must_use]
pub fn test_tree_binding_names(module: &Module) -> Vec<String> {
    let mut out = Vec::new();
    for decl in &module.decls {
        if let Decl::TypeSig { name, ty, .. } = &decl.node
            && matches!(&ty.node, TypeExpr::Con(t) if t == "TestTree")
        {
            out.push(name.clone());
        }
    }
    out
}

/// Prepared external module metadata for REPL type checking (ADR 0022).
#[derive(Debug, Clone)]
pub struct ReplImportedModule<'a> {
    pub module_key: &'a str,
    pub aliases: &'a [String],
    pub file: &'a str,
    pub source: &'a str,
    pub module: &'a Module,
    pub import_all: bool,
    pub import_named: Option<&'a [String]>,
}

/// Checks REPL declarations against resolved imported modules (ADR 0022).
pub fn check_repl_decls(
    file: &str,
    source: &str,
    module: &Module,
    imported: &[ReplImportedModule<'_>],
    bag: &mut DiagnosticBag,
) {
    if !standard_library_is_parsed(bag) {
        return;
    }
    let mut env = build_repl_type_env(imported, bag);
    let artifacts = check_module_with_env_repl(file, source, module, &mut env, bag, None);
    let ctx = PatternCheckContext {
        external_data: build_external_data_specs(&env, module, &artifacts.case_scrutinee_types),
        case_scrutinee_types: artifacts.case_scrutinee_types,
        fn_param_refinements: artifacts.fn_param_refinements,
    };
    check_all_patterns_with_context(file, source, module, &ctx, bag);
}

/// Checks a REPL expression wrapped as `expr_name` against `module`, `imported` modules,
/// and `allowed_effects`, returning the inferred display type on success (ADR 0022).
pub fn check_repl_expr(
    file: &str,
    source: &str,
    module: &Module,
    imported: &[ReplImportedModule<'_>],
    expr_name: &str,
    allowed_effects: &[String],
    bag: &mut DiagnosticBag,
) -> Option<String> {
    if !standard_library_is_parsed(bag) {
        return None;
    }
    let mut env = build_repl_type_env(imported, bag);
    let artifacts = check_module_with_env_repl(
        file,
        source,
        module,
        &mut env,
        bag,
        Some((expr_name, allowed_effects)),
    );
    let ctx = PatternCheckContext {
        external_data: build_external_data_specs(&env, module, &artifacts.case_scrutinee_types),
        case_scrutinee_types: artifacts.case_scrutinee_types,
        fn_param_refinements: artifacts.fn_param_refinements,
    };
    check_all_patterns_with_context(file, source, module, &ctx, bag);
    artifacts.repl_expr_type
}

fn build_repl_type_env(imported: &[ReplImportedModule<'_>], bag: &mut DiagnosticBag) -> TypeEnv {
    let mut mod_envs: BTreeMap<String, (TypeEnv, &Module)> = BTreeMap::new();
    for imp in imported {
        let mut dep_env = TypeEnv::new(None);
        for decl in &imp.module.decls {
            if let Decl::Import {
                target: ImportTarget::ModulePath(segs),
                empty: false,
                ..
            } = &decl.node
            {
                let dep_key = segs.join("::");
                let last_seg = segs.last().map(String::as_str).unwrap_or("");
                let matched = mod_envs.get(&dep_key).or_else(|| {
                    mod_envs
                        .iter()
                        .find(|(k, _)| k.rsplit("::").next().unwrap_or(k.as_str()) == last_seg)
                        .map(|(_, v)| v)
                });
                if let Some((prev_env, prev_mod)) = matched {
                    prev_env.export_public_into(&mut dep_env, prev_mod);
                    let mut pub_sigs = BTreeMap::new();
                    for d in &prev_mod.decls {
                        if let Decl::TypeSig { vis, name, .. } = &d.node
                            && *vis != VisibilitySpec::Private
                            && let Some(sc) = prev_env.top_sigs.get(name)
                        {
                            pub_sigs.insert(name.clone(), sc.clone());
                        }
                    }
                    dep_env
                        .qualified_sigs
                        .entry(dep_key)
                        .or_default()
                        .extend(pub_sigs.clone());
                    if !last_seg.is_empty() {
                        dep_env
                            .qualified_sigs
                            .entry(last_seg.to_owned())
                            .or_default()
                            .extend(pub_sigs);
                    }
                }
            }
        }
        let artifacts = check_module_with_env(imp.file, imp.source, imp.module, &mut dep_env, bag);
        let ctx = PatternCheckContext {
            external_data: build_external_data_specs(
                &dep_env,
                imp.module,
                &artifacts.case_scrutinee_types,
            ),
            case_scrutinee_types: artifacts.case_scrutinee_types,
            fn_param_refinements: artifacts.fn_param_refinements,
        };
        check_all_patterns_with_context(imp.file, imp.source, imp.module, &ctx, bag);
        mod_envs.insert(imp.module_key.to_owned(), (dep_env, imp.module));
    }

    let mut env = TypeEnv::new(None);
    for imp in imported {
        if imp.aliases.is_empty() && !imp.import_all && imp.import_named.is_none() {
            continue;
        }
        let Some((dep_env, _)) = mod_envs.get(imp.module_key) else {
            continue;
        };
        let saved_top = env.top_sigs.clone();
        dep_env.export_public_into(&mut env, imp.module);
        env.top_sigs = saved_top;

        let mut pub_sigs = BTreeMap::new();
        let mut priv_sigs = BTreeSet::new();
        let mut pub_types_and_ctors = BTreeSet::new();
        for d in &imp.module.decls {
            match &d.node {
                Decl::TypeSig { vis, name, .. } => {
                    if *vis != VisibilitySpec::Private {
                        if let Some(sc) = dep_env.top_sigs.get(name) {
                            pub_sigs.insert(name.clone(), sc.clone());
                        }
                    } else {
                        priv_sigs.insert(name.clone());
                    }
                }
                Decl::Data {
                    vis, name, ctors, ..
                } if *vis != VisibilitySpec::Private => {
                    pub_types_and_ctors.insert(name.clone());
                    for c in ctors {
                        pub_types_and_ctors.insert(c.node.name.clone());
                    }
                }
                Decl::TypeAlias { vis, name, .. }
                | Decl::Class { vis, name, .. }
                | Decl::Effect { vis, name, .. }
                    if *vis != VisibilitySpec::Private =>
                {
                    pub_types_and_ctors.insert(name.clone());
                }
                _ => {}
            }
        }
        for alias in imp.aliases {
            env.qualified_sigs
                .entry(alias.clone())
                .or_default()
                .extend(pub_sigs.clone());
            env.qualified_private
                .entry(alias.clone())
                .or_default()
                .extend(priv_sigs.clone());
        }

        if imp.import_all {
            env.top_sigs.extend(pub_sigs);
        } else if let Some(named) = imp.import_named {
            for sym in named {
                if let Some(sc) = pub_sigs.get(sym) {
                    env.top_sigs.insert(sym.clone(), sc.clone());
                } else if priv_sigs.contains(sym) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E03002"),
                        Span::new("<repl>", 1, 1, ByteRange::new(0, 0)),
                        format!(
                            "cannot import private symbol `{sym}` from `{}`",
                            imp.module_key
                        ),
                    ));
                } else if !pub_types_and_ctors.contains(sym) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E03002"),
                        Span::new("<repl>", 1, 1, ByteRange::new(0, 0)),
                        format!("symbol `{sym}` is not exported by `{}`", imp.module_key),
                    ));
                }
            }
        }
    }
    env
}

/// Runs full ADR 0001 + ADR 0003 static checking on a single module.
pub fn check_module_full(file: &str, source: &str, module: &Module, bag: &mut DiagnosticBag) {
    check_module_full_profiled(file, source, module, bag, None);
}

/// Runs full static checking on a single module with optional phase profiling (`ADR 0039`).
pub(crate) fn check_module_full_profiled(
    file: &str,
    source: &str,
    module: &Module,
    bag: &mut DiagnosticBag,
    profile: Option<&mut TypeCheckProfile>,
) {
    crate::module::check_duplicate_and_conflicting_imports_in_module(file, source, module, bag);
    crate::module::check_standalone_explicit_import_collisions(file, source, module, bag);
    let _ = check_module_with_artifacts_profiled(file, source, module, bag, profile);
}

/// Runs full ADR 0001 + ADR 0003 static checking on a single module and returns collected
/// type-checking artifacts (inferred top-level signatures and span-indexed local types).
pub fn check_module_with_artifacts(
    file: &str,
    source: &str,
    module: &Module,
    bag: &mut DiagnosticBag,
) -> TypeCheckArtifacts {
    check_module_with_artifacts_profiled(file, source, module, bag, None)
}

/// Checks a single module like [`check_module_with_artifacts`], within `boundary`. The modules
/// of the standard library can import `std::builtin` (Emet ADR 0156).
pub fn check_module_with_boundary(
    file: &str,
    source: &str,
    module: &Module,
    boundary: &CompileBoundary,
    bag: &mut DiagnosticBag,
) -> TypeCheckArtifacts {
    check_module_artifacts_internal_with_boundary(file, source, module, bag, None, false, boundary)
        .0
}

/// Runs full static checking on a single module with optional phase profiling (`ADR 0039`).
pub(crate) fn check_module_with_artifacts_profiled(
    file: &str,
    source: &str,
    module: &Module,
    bag: &mut DiagnosticBag,
    profile: Option<&mut TypeCheckProfile>,
) -> TypeCheckArtifacts {
    check_module_artifacts_internal(file, source, module, bag, profile, false).0
}

/// Whether the standard library is parsed, which the base environment needs. Reports why the
/// parser could not run otherwise.
fn standard_library_is_parsed(bag: &mut DiagnosticBag) -> bool {
    match crate::stdlib::parsed_stdlib_modules() {
        Ok(_) => true,
        Err(errors) => {
            bag.extend_bag(errors);
            false
        }
    }
}

/// Runs static checking on a single module with registered host modules and
/// optional load-time `allowed_effects` enforcement (ADR 0122).
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_module_with_host_and_allowed_profiled(
    file: &str,
    source: &str,
    module: &Module,
    mod_id: Option<&ModuleId>,
    host_modules: &[HostModuleSpec],
    allowed_effects: Option<&BTreeSet<String>>,
    bag: &mut DiagnosticBag,
    mut profile: Option<&mut TypeCheckProfile>,
) -> TypeCheckArtifacts {
    let total_timer = profile
        .as_ref()
        .map(|_| crate::profiler::ProfileTimer::start());
    if !standard_library_is_parsed(bag) {
        return TypeCheckArtifacts::default();
    }
    let mut env = TypeEnv::new(mod_id.cloned());
    if !host_modules.is_empty() {
        let host_by_name: BTreeMap<&str, &HostModuleSpec> = host_modules
            .iter()
            .map(|h| (h.module_name.as_str(), h))
            .collect();
        for decl in &module.decls {
            if let Decl::Import {
                target: ImportTarget::ModulePath(segs),
                items,
                empty,
                ..
            } = &decl.node
                && !*empty
                && let Some(hspec) = host_by_name.get(segs.join("::").as_str())
            {
                let sp = span_for(file, source, decl.span);
                let mod_items = match items {
                    crate::syntax::ImportItems::Module => ImportItems::Module,
                    crate::syntax::ImportItems::All => ImportItems::All,
                    crate::syntax::ImportItems::Named(names) => {
                        ImportItems::Named(names.iter().map(|n| (n.clone(), sp.clone())).collect())
                    }
                    crate::syntax::ImportItems::Empty => ImportItems::Empty,
                };
                if !matches!(mod_items, ImportItems::Empty) {
                    env.load_host_module(hspec, &mod_items);
                }
            }
        }
    }
    let artifacts = check_module_with_env_repl_allowed_and_profile(
        file,
        source,
        module,
        &mut env,
        bag,
        None,
        allowed_effects,
        profile.as_deref_mut(),
    );
    if let (Some(t), Some(p)) = (total_timer, profile) {
        p.total_us = p.total_us.saturating_add(t.elapsed_us());
    }
    artifacts
}

pub(crate) fn check_module_for_lowering(
    file: &str,
    source: &str,
    module: &Module,
    bag: &mut DiagnosticBag,
    profile: Option<&mut TypeCheckProfile>,
) -> ResolvedClassSites {
    check_module_for_lowering_with_boundary(
        file,
        source,
        module,
        bag,
        profile,
        &CompileBoundary::Standard,
    )
}

pub(crate) fn check_module_for_lowering_with_boundary(
    file: &str,
    source: &str,
    module: &Module,
    bag: &mut DiagnosticBag,
    profile: Option<&mut TypeCheckProfile>,
    boundary: &CompileBoundary,
) -> ResolvedClassSites {
    crate::module::check_duplicate_and_conflicting_imports_in_module(file, source, module, bag);
    crate::module::check_standalone_explicit_import_collisions(file, source, module, bag);
    let (_, mut sites) = check_module_artifacts_internal_with_boundary(
        file, source, module, bag, profile, true, boundary,
    );
    sites.is_standard = matches!(boundary, CompileBoundary::StdlibSelf { .. });
    sites
}

fn check_module_artifacts_internal(
    file: &str,
    source: &str,
    module: &Module,
    bag: &mut DiagnosticBag,
    profile: Option<&mut TypeCheckProfile>,
    for_lowering: bool,
) -> (TypeCheckArtifacts, ResolvedClassSites) {
    check_module_artifacts_internal_with_boundary(
        file,
        source,
        module,
        bag,
        profile,
        for_lowering,
        &CompileBoundary::Standard,
    )
}

fn check_module_artifacts_internal_with_boundary(
    file: &str,
    source: &str,
    module: &Module,
    bag: &mut DiagnosticBag,
    mut profile: Option<&mut TypeCheckProfile>,
    for_lowering: bool,
    boundary: &CompileBoundary,
) -> (TypeCheckArtifacts, ResolvedClassSites) {
    let total_timer = profile
        .as_ref()
        .map(|_| crate::profiler::ProfileTimer::start());
    if !standard_library_is_parsed(bag) {
        return Default::default();
    }
    let mut env = TypeEnv::new(None);
    env.boundary = boundary.clone();
    env.resolved_class_sites = for_lowering.then(ResolvedClassSites::default);
    let artifacts = check_module_with_env_repl_allowed_and_profile(
        file,
        source,
        module,
        &mut env,
        bag,
        None,
        None,
        profile.as_deref_mut(),
    );
    let ctx = PatternCheckContext {
        external_data: build_external_data_specs(&env, module, &artifacts.case_scrutinee_types),
        case_scrutinee_types: artifacts.case_scrutinee_types.clone(),
        fn_param_refinements: artifacts.fn_param_refinements.clone(),
    };
    crate::profiler::measure_opt_us(
        profile
            .as_deref_mut()
            .map(|p| &mut p.pattern_exhaustiveness_us),
        || check_all_patterns_with_context(file, source, module, &ctx, bag),
    );
    if let (Some(t), Some(p)) = (total_timer, profile) {
        p.total_us = p.total_us.saturating_add(t.elapsed_us());
    }
    let mut sites = env.resolved_class_sites.unwrap_or_default();
    numbers::settle(std::iter::once(&mut sites));
    (artifacts, sites)
}

/// Output of resolving and checking all modules in an `emet.toml` project.
pub(crate) struct ProjectCheckOutput {
    pub resolution: ProjectResolution,
    pub parsed: BTreeMap<ModuleId, (String, String, Module)>,
    pub artifacts: BTreeMap<ModuleId, TypeCheckArtifacts>,
    pub(crate) resolved_class_sites: BTreeMap<String, ResolvedClassSites>,
    pub compiled_haskell: CompiledHaskellBundle,
    pub bag: DiagnosticBag,
}

/// Resolves and checks all modules in an `emet.toml` project directory,
/// including cross-module HKT type classes, instances, and orphan detection (`E02113`).
#[must_use]
pub fn check_project_dir(dir: &Path) -> DiagnosticBag {
    check_project_with_provider(dir, &OsSourceProvider::new())
}

/// Resolves and checks all modules in an `emet.toml` project via `provider`.
#[must_use]
pub fn check_project_with_provider(dir: &Path, provider: &dyn SourceProvider) -> DiagnosticBag {
    check_project_modules_with_provider_and_overlay(dir, &BTreeMap::new(), provider).bag
}

/// Resolves and typechecks all modules in an `emet.toml` project via `provider` and `overlay`.
pub(crate) fn check_project_modules_with_provider_and_overlay(
    dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
) -> ProjectCheckOutput {
    check_project_modules_with_provider_overlay_and_host(dir, overlay, provider, &[])
}

/// Resolves and typechecks all modules in an `emet.toml` project via `provider`, `overlay`,
/// and custom host modules.
pub(crate) fn check_project_modules_with_provider_overlay_and_host(
    dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
    host_modules: &[HostModuleSpec],
) -> ProjectCheckOutput {
    check_project_modules_with_provider_overlay_host_and_options(
        dir,
        overlay,
        provider,
        host_modules,
        false,
        None,
    )
}

/// Resolves and typechecks all modules in an `emet.toml` project with `closure_only` and
/// load-time `allowed_effects` enforcement (ADR 0035).
pub(crate) fn check_project_modules_with_provider_overlay_host_and_options(
    dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
    host_modules: &[HostModuleSpec],
    closure_only: bool,
    allowed_effects: Option<&BTreeSet<String>>,
) -> ProjectCheckOutput {
    check_project_modules_with_provider_overlay_host_options_and_profile(
        dir,
        overlay,
        provider,
        host_modules,
        closure_only,
        allowed_effects,
        None,
    )
}

/// Resolves and typechecks all modules in an `emet.toml` project with optional
/// phase profiling (`ADR 0039`).
pub(crate) fn check_project_modules_with_provider_overlay_host_options_and_profile(
    dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
    host_modules: &[HostModuleSpec],
    closure_only: bool,
    allowed_effects: Option<&BTreeSet<String>>,
    profile: Option<&mut TypeCheckProfile>,
) -> ProjectCheckOutput {
    check_project_modules_with_provider_overlay_host_options_profile_and_parallel(
        dir,
        overlay,
        provider,
        host_modules,
        closure_only,
        allowed_effects,
        profile,
        true,
        &[],
    )
}

/// Resolves and typechecks all modules in an `emet.toml` project with optional
/// phase profiling (`ADR 0039`) and explicit parallel parsing control (`ADR 0098`).
/// When `roots` is not empty, only the modules reachable from those files are checked
/// (Emet ADR 0145).
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_project_modules_with_provider_overlay_host_options_profile_and_parallel(
    dir: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    provider: &dyn SourceProvider,
    host_modules: &[HostModuleSpec],
    closure_only: bool,
    allowed_effects: Option<&BTreeSet<String>>,
    mut profile: Option<&mut TypeCheckProfile>,
    parallel_parse: bool,
    roots: &[PathBuf],
) -> ProjectCheckOutput {
    let total_timer = profile
        .as_ref()
        .map(|_| crate::profiler::ProfileTimer::start());
    let host_names: BTreeSet<String> = host_modules.iter().map(|h| h.module_name.clone()).collect();
    let host_by_name: BTreeMap<&str, &HostModuleSpec> = host_modules
        .iter()
        .map(|h| (h.module_name.as_str(), h))
        .collect();
    let mut res = resolve_project_with_options_and_parallel(
        dir,
        overlay,
        provider,
        host_modules,
        closure_only,
        parallel_parse,
        roots,
    );
    let mut bag = res.diagnostics.clone();
    let mut parsed: BTreeMap<ModuleId, (String, String, Module)> = BTreeMap::new();
    let mut resolved_class_sites = BTreeMap::new();
    let mut artifacts_map: BTreeMap<ModuleId, TypeCheckArtifacts> = BTreeMap::new();
    let Some(order) = res.topological_order.clone() else {
        return ProjectCheckOutput {
            resolution: res,
            parsed,
            artifacts: artifacts_map,
            resolved_class_sites,
            compiled_haskell: CompiledHaskellBundle::default(),
            bag,
        };
    };

    let mut mod_envs: BTreeMap<ModuleId, TypeEnv> = BTreeMap::new();
    let mut root_asts = std::mem::take(&mut res.roots.asts);

    let to_parse: Vec<(ModuleId, String, &str)> = order
        .iter()
        .filter_map(|mod_id| {
            if matches!(
                &mod_id.package,
                PackageOrigin::Dependency(dep_name) if res.haskell_deps.contains_key(dep_name)
            ) {
                return None;
            }
            let file_label = res.module_files.get(mod_id).cloned().or_else(|| {
                (mod_id.package == PackageOrigin::Current).then(|| module_id_file_label(mod_id))
            })?;
            let src = res.sources.get(&file_label)?;
            if let Some(ast) = root_asts.remove(mod_id) {
                parsed.insert(mod_id.clone(), (file_label, src.to_owned(), ast));
                return None;
            }
            Some((mod_id.clone(), file_label, src))
        })
        .collect();
    let parsed_results = crate::syntax::map_in_order_maybe_parallel(
        &to_parse,
        parallel_parse,
        |(_, file_label, src)| {
            let mut parse_bag = DiagnosticBag::new();
            let parsed_mod = parse_module(file_label, src, &mut parse_bag);
            (parsed_mod, parse_bag)
        },
    );
    for ((mod_id, file_label, src), (parsed_mod, parse_bag)) in
        to_parse.into_iter().zip(parsed_results)
    {
        bag.extend_bag(parse_bag);
        if let Some(m) = parsed_mod {
            parsed.insert(mod_id, (file_label, src.to_owned(), m));
        }
    }

    // A type of `hs::` can be named without importing its module (Emet ADR 0153).
    let mut hs_std_modules = res.hs_std_modules.clone();
    for (_, src, _) in parsed.values() {
        hs_std_modules.extend(crate::haskell_import::named_hs_std_modules(src));
    }
    let compiled_haskell = if res.haskell_deps.is_empty() && hs_std_modules.is_empty() {
        CompiledHaskellBundle::default()
    } else {
        let ext_syms = if res.haskell_deps.is_empty() {
            Vec::new()
        } else {
            crate::haskell_import::extract_emet_external_symbols(
                &parsed,
                &res.module_imports,
                &res.entry_module,
                &res.manifest.package.name,
            )
        };
        match crate::haskell_import::compile_haskell_deps_and_std(
            &res.haskell_deps,
            &hs_std_modules,
            &ext_syms,
        ) {
            Ok(bundle) => bundle,
            Err(hs_bag) => {
                bag.extend_bag(hs_bag);
                return ProjectCheckOutput {
                    resolution: res,
                    parsed,
                    artifacts: artifacts_map,
                    resolved_class_sites,
                    compiled_haskell: CompiledHaskellBundle::default(),
                    bag,
                };
            }
        }
    };

    if !standard_library_is_parsed(&mut bag) {
        return ProjectCheckOutput {
            resolution: res,
            parsed,
            artifacts: artifacts_map,
            resolved_class_sites,
            compiled_haskell,
            bag,
        };
    }
    let haskell_types = Arc::new(HaskellTypes::new(&compiled_haskell));
    for mod_id in &order {
        let Some((file_label, src, module)) = parsed.get(mod_id) else {
            continue;
        };
        let mut env = TypeEnv::new(Some(mod_id.clone()));
        let diagnostics_before = bag.len();
        env.haskell_types = Arc::clone(&haskell_types);
        env.resolved_class_sites = Some(ResolvedClassSites::default());
        if let Some(imports) = res.module_imports.get(mod_id) {
            for imp in imports {
                if matches!(imp.items, ImportItems::Empty) {
                    continue;
                }
                let key = imp.path.segments.join("::");
                if let Some(hspec) = host_by_name.get(key.as_str()) {
                    env.load_host_module(hspec, &imp.items);
                }
                if let Some(dep_id) = res.resolve_import_target(mod_id, imp, &host_names) {
                    if let PackageOrigin::Dependency(dep_name) = &dep_id.package
                        && compiled_haskell.deps.contains_key(dep_name)
                    {
                        let target_mods =
                            compiled_haskell.resolve_dep_modules(dep_name, &dep_id.segments);
                        env.load_haskell_dep_modules(
                            &target_mods,
                            &imp.items,
                            imp.relative_path.is_none(),
                            &mut bag,
                        );
                    } else if dep_id.package == PackageOrigin::HsStd
                        && let Some(hs_dep) = compiled_haskell
                            .hs_std_modules
                            .get(&dep_id.segments.join("."))
                    {
                        env.load_haskell_dep_modules(
                            &[hs_dep],
                            &imp.items,
                            imp.relative_path.is_none(),
                            &mut bag,
                        );
                    } else if let (Some(dep_env), Some((_, _, dep_mod))) =
                        (mod_envs.get(&dep_id), parsed.get(&dep_id))
                    {
                        dep_env.export_public_into(&mut env, dep_mod);
                        if imp.relative_path.is_none()
                            && let Some(last_seg) = dep_id.segments.last()
                        {
                            let mut pub_sigs = BTreeMap::new();
                            for d in &dep_mod.decls {
                                if let Decl::TypeSig { vis, name, .. } = &d.node
                                    && *vis != VisibilitySpec::Private
                                    && let Some(sc) = dep_env.top_sigs.get(name)
                                {
                                    pub_sigs.insert(name.clone(), sc.clone());
                                }
                            }
                            let mut pub_kinds = BTreeMap::new();
                            for d in &dep_mod.decls {
                                match &d.node {
                                    Decl::Data { vis, name, .. }
                                        if *vis != VisibilitySpec::Private =>
                                    {
                                        if let Some(info) = dep_env.get_type(name) {
                                            pub_kinds.insert(name.clone(), info.kind.kind.clone());
                                        }
                                    }
                                    Decl::TypeAlias { vis, name, .. }
                                        if *vis != VisibilitySpec::Private =>
                                    {
                                        if let Some(syn) = dep_env.type_synonyms.get(name) {
                                            pub_kinds.insert(name.clone(), syn.kind.clone());
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            env.qualified_sigs
                                .entry(last_seg.clone())
                                .or_default()
                                .extend(pub_sigs.clone());
                            env.qualified_type_kinds
                                .entry(last_seg.clone())
                                .or_default()
                                .extend(pub_kinds.clone());
                            let mut chars = last_seg.chars();
                            if let Some(first) = chars.next() {
                                let cap =
                                    format!("{}{}", first.to_ascii_uppercase(), chars.as_str());
                                env.qualified_sigs
                                    .entry(cap.clone())
                                    .or_default()
                                    .extend(pub_sigs);
                                env.qualified_type_kinds
                                    .entry(cap)
                                    .or_default()
                                    .extend(pub_kinds);
                            }
                        }
                    }
                }
            }
        }
        let artifacts = check_module_with_env_repl_allowed_and_profile(
            file_label,
            src,
            module,
            &mut env,
            &mut bag,
            None,
            allowed_effects,
            profile.as_deref_mut(),
        );
        let ctx = PatternCheckContext {
            external_data: build_external_data_specs(&env, module, &artifacts.case_scrutinee_types),
            case_scrutinee_types: artifacts.case_scrutinee_types.clone(),
            fn_param_refinements: artifacts.fn_param_refinements.clone(),
        };
        crate::profiler::measure_opt_us(
            profile
                .as_deref_mut()
                .map(|p| &mut p.pattern_exhaustiveness_us),
            || check_all_patterns_with_context(file_label, src, module, &ctx, &mut bag),
        );
        env.render_haskell_types(&mut bag, diagnostics_before);
        artifacts_map.insert(mod_id.clone(), artifacts);
        if let Some(sites) = env.resolved_class_sites.take()
            && !sites.is_empty()
        {
            resolved_class_sites.insert(mod_id.to_string(), sites);
        }
        mod_envs.insert(mod_id.clone(), env);
    }

    if let (Some(t), Some(p)) = (total_timer, profile) {
        p.total_us = p.total_us.saturating_add(t.elapsed_us());
    }

    numbers::settle(resolved_class_sites.values_mut());
    ProjectCheckOutput {
        resolution: res,
        parsed,
        artifacts: artifacts_map,
        resolved_class_sites,
        compiled_haskell,
        bag,
    }
}

fn module_id_file_label(id: &ModuleId) -> String {
    if id.segments.is_empty() {
        "src/main.emet".to_owned()
    } else {
        format!("src/{}.emet", id.segments.join("/"))
    }
}

fn check_module_with_env(
    file: &str,
    source: &str,
    module: &Module,
    env: &mut TypeEnv,
    bag: &mut DiagnosticBag,
) -> TypeCheckArtifacts {
    check_module_with_env_repl(file, source, module, env, bag, None)
}

fn check_module_with_env_repl(
    file: &str,
    source: &str,
    module: &Module,
    env: &mut TypeEnv,
    bag: &mut DiagnosticBag,
    repl_expr: Option<(&str, &[String])>,
) -> TypeCheckArtifacts {
    check_module_with_env_repl_and_allowed(file, source, module, env, bag, repl_expr, None)
}

struct TcPhaseTimer {
    timer: crate::profiler::ProfileTimer,
    last_us: u64,
}

impl TcPhaseTimer {
    fn start() -> Self {
        Self {
            timer: crate::profiler::ProfileTimer::start(),
            last_us: 0,
        }
    }

    fn record(&mut self, slot: &mut u64) {
        let now = self.timer.elapsed_us().max(self.last_us);
        let delta = now - self.last_us;
        self.last_us = now;
        *slot = slot.saturating_add(delta);
    }
}

fn check_module_with_env_repl_and_allowed(
    file: &str,
    source: &str,
    module: &Module,
    env: &mut TypeEnv,
    bag: &mut DiagnosticBag,
    repl_expr: Option<(&str, &[String])>,
    allowed_effects: Option<&BTreeSet<String>>,
) -> TypeCheckArtifacts {
    check_module_with_env_repl_allowed_and_profile(
        file,
        source,
        module,
        env,
        bag,
        repl_expr,
        allowed_effects,
        None,
    )
}

/// The `class` declarations of `module`, each after the local classes that it names as
/// superclasses (Emet ADR 0076); declarations of the same name keep their order.
fn class_decls_in_dependency_order(module: &Module) -> Vec<&Spanned<Decl>> {
    let classes: Vec<&Spanned<Decl>> = module
        .decls
        .iter()
        .filter(|d| matches!(d.node, Decl::Class { .. }))
        .collect();
    let mut names = Vec::new();
    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for d in &classes {
        if let Decl::Class { name, supers, .. } = &d.node
            && !edges.contains_key(name)
        {
            names.push(name.clone());
            edges.insert(
                name.clone(),
                supers.iter().map(|s| s.node.class_name.clone()).collect(),
            );
        }
    }
    for refs in edges.values_mut() {
        refs.retain(|r| names.contains(r));
    }
    let order: Vec<String> = strongly_connected(&names, &edges)
        .into_iter()
        .flatten()
        .collect();
    let rank = |d: &Spanned<Decl>| match &d.node {
        Decl::Class { name, .. } => order.iter().position(|n| n == name).unwrap_or(usize::MAX),
        _ => usize::MAX,
    };
    let mut sorted = classes;
    sorted.sort_by_key(|d| rank(d));
    sorted
}

/// The parameters of a declaration with their kinds, and the kind of a synonym's body.
type DeclKinds = (Vec<(String, Kind)>, Option<Kind>);

/// A local `data` or `type` declaration (Emet ADR 0076).
enum LocalTypeDecl<'m> {
    Data {
        params: &'m [TypeParam],
        ctors: &'m [Spanned<DataCtor>],
    },
    Synonym {
        params: &'m [TypeParam],
        body: &'m Spanned<TypeExpr>,
        span: ByteRange,
    },
}

impl LocalTypeDecl<'_> {
    fn params(&self) -> &[TypeParam] {
        match self {
            Self::Data { params, .. } | Self::Synonym { params, .. } => params,
        }
    }

    /// The type expressions of the declaration: the fields of its constructors, or the
    /// body of the synonym.
    fn type_exprs(&self) -> Vec<&Spanned<TypeExpr>> {
        match self {
            Self::Data { ctors, .. } => ctors
                .iter()
                .flat_map(|c| match &c.node.kind {
                    CtorKind::Positional(tys) => tys.iter().collect::<Vec<_>>(),
                    CtorKind::Record(fields) => fields.iter().map(|f| &f.node.ty).collect(),
                    CtorKind::Gadt(ty) => vec![ty],
                })
                .collect(),
            Self::Synonym { body, .. } => vec![body],
        }
    }
}

/// The names of the type constructors that `ty` mentions.
fn collect_type_con_names(ty: &TypeExpr, out: &mut BTreeSet<String>) {
    let row = |r: &EffectRowExpr, out: &mut BTreeSet<String>| {
        for e in &r.effects {
            collect_type_con_names(&e.node, out);
        }
    };
    match ty {
        TypeExpr::Con(n) => {
            out.insert(n.clone());
        }
        TypeExpr::App(f, a) => {
            collect_type_con_names(&f.node, out);
            collect_type_con_names(&a.node, out);
        }
        TypeExpr::Tuple(xs) => {
            for x in xs {
                collect_type_con_names(&x.node, out);
            }
        }
        TypeExpr::Fun {
            param, effect, ret, ..
        }
        | TypeExpr::DepFun {
            param, effect, ret, ..
        } => {
            collect_type_con_names(&param.node, out);
            if let Some(r) = effect {
                row(r, out);
            }
            collect_type_con_names(&ret.node, out);
        }
        TypeExpr::EffectAnnotated { effect, ty } => {
            row(effect, out);
            collect_type_con_names(&ty.node, out);
        }
        TypeExpr::RowArg(r) => row(r, out),
        TypeExpr::Record { fields, .. } => {
            out.insert("Record".to_owned());
            for (_, t) in fields {
                collect_type_con_names(&t.node, out);
            }
        }
        TypeExpr::Constrained { constraints, ty } => {
            for c in constraints {
                for a in &c.node.args {
                    collect_type_con_names(&a.node, out);
                }
            }
            collect_type_con_names(&ty.node, out);
        }
        TypeExpr::Refined { base: t, .. } | TypeExpr::Lazy(t) | TypeExpr::Forall { ty: t, .. } => {
            collect_type_con_names(&t.node, out);
        }
        TypeExpr::Arith { lhs, rhs, .. } => {
            collect_type_con_names(&lhs.node, out);
            collect_type_con_names(&rhs.node, out);
        }
        TypeExpr::Unit
        | TypeExpr::QualifiedCon(_)
        | TypeExpr::Var(_)
        | TypeExpr::IntLit(_)
        | TypeExpr::Lit(_) => {}
    }
}

/// The strongly connected components of the graph `edges` over `nodes`, each component
/// after the components it depends on (Tarjan's algorithm).
fn strongly_connected(
    nodes: &[String],
    edges: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<Vec<String>> {
    struct Tarjan<'g> {
        edges: &'g BTreeMap<String, BTreeSet<String>>,
        index: BTreeMap<String, usize>,
        low: BTreeMap<String, usize>,
        stack: Vec<String>,
        on_stack: BTreeSet<String>,
        out: Vec<Vec<String>>,
    }
    impl Tarjan<'_> {
        fn visit(&mut self, v: &str) {
            let i = self.index.len();
            self.index.insert(v.to_owned(), i);
            self.low.insert(v.to_owned(), i);
            self.stack.push(v.to_owned());
            self.on_stack.insert(v.to_owned());
            let succs: Vec<String> = self
                .edges
                .get(v)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            for w in succs {
                if !self.index.contains_key(&w) {
                    self.visit(&w);
                    let lw = self.low[&w];
                    let lv = self.low.get_mut(v).expect("visited");
                    *lv = (*lv).min(lw);
                } else if self.on_stack.contains(&w) {
                    let iw = self.index[&w];
                    let lv = self.low.get_mut(v).expect("visited");
                    *lv = (*lv).min(iw);
                }
            }
            if self.low[v] == self.index[v] {
                let mut comp = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack.remove(&w);
                    let done = w == v;
                    comp.push(w);
                    if done {
                        break;
                    }
                }
                comp.reverse();
                self.out.push(comp);
            }
        }
    }
    let mut t = Tarjan {
        edges,
        index: BTreeMap::new(),
        low: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        out: Vec::new(),
    };
    for n in nodes {
        if !t.index.contains_key(n) {
            t.visit(n);
        }
    }
    t.out
}

/// Registers the local `data` and `type` declarations of `module` (Emet ADR 0076). A
/// synonym that refers to itself through synonyms is `E02120` and stays opaque; the other
/// synonyms are lowered after the synonyms they use. The kinds of the declarations are
/// inferred for each strongly connected component of their dependencies, and the kind
/// variables that a component leaves open are generalized (Emet ADR 0078). The kind errors
/// of the declarations are reported later, when their constructors and uses are checked;
/// for that, each declaration is returned with its component and the kind variables
/// written in it.
fn register_type_decls(
    file: &str,
    source: &str,
    module: &Module,
    env: &mut TypeEnv,
    kc: &mut KindChecker,
    bag: &mut DiagnosticBag,
) -> BTreeMap<String, DeclKindScope> {
    let mut scopes = BTreeMap::new();
    let mut decls: Vec<(String, LocalTypeDecl<'_>)> = Vec::new();
    let mut seen = BTreeSet::new();
    for decl in &module.decls {
        match &decl.node {
            Decl::Data {
                name,
                params,
                ctors,
                ..
            } if seen.insert(name.clone()) => {
                decls.push((name.clone(), LocalTypeDecl::Data { params, ctors }))
            }
            Decl::TypeAlias {
                name, params, ty, ..
            } if seen.insert(name.clone()) => decls.push((
                name.clone(),
                LocalTypeDecl::Synonym {
                    params,
                    body: ty,
                    span: decl.span,
                },
            )),
            _ => {}
        }
    }
    let by_name: BTreeMap<&str, &LocalTypeDecl<'_>> =
        decls.iter().map(|(n, d)| (n.as_str(), d)).collect();
    let names: Vec<String> = decls.iter().map(|(n, _)| n.clone()).collect();
    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, d) in &decls {
        let mut refs = BTreeSet::new();
        for te in d.type_exprs() {
            collect_type_con_names(&te.node, &mut refs);
        }
        refs.retain(|r| by_name.contains_key(r.as_str()));
        edges.insert(name.clone(), refs);
    }

    // Synonyms: placeholders, the cycles through synonyms only, and the bodies.
    let syn_names: Vec<String> = decls
        .iter()
        .filter(|(_, d)| matches!(d, LocalTypeDecl::Synonym { .. }))
        .map(|(n, _)| n.clone())
        .collect();
    for (name, d) in &decls {
        if let LocalTypeDecl::Synonym { params, .. } = d {
            let params: Vec<(String, Kind)> = params
                .iter()
                .map(|p| (p.name.clone(), Kind::Star))
                .collect();
            let kind = build_arrow_kind(&params);
            env.type_synonyms.insert(
                name.clone(),
                SynonymInfo {
                    params,
                    body: Ty::Con(name.clone()),
                    kind,
                },
            );
        }
    }
    let syn_edges: BTreeMap<String, BTreeSet<String>> = syn_names
        .iter()
        .map(|n| {
            let refs = edges[n]
                .iter()
                .filter(|r| syn_names.contains(r))
                .cloned()
                .collect();
            (n.clone(), refs)
        })
        .collect();
    // Kinds, by strongly connected component of all the declarations.
    let mut scratch = DiagnosticBag::new();
    for scc in strongly_connected(&names, &edges) {
        let mut results: BTreeMap<String, DeclKinds> = BTreeMap::new();
        let mut kind_var_names: BTreeMap<String, BTreeMap<String, Kind>> = BTreeMap::new();
        // The declarations of the component are used as they are (Emet ADR 0078).
        kc.mono = scc.iter().cloned().collect();
        for n in &scc {
            let d = by_name[n.as_str()];
            kc.begin_kind_scope();
            let params: Vec<(String, Kind)> = d
                .params()
                .iter()
                .map(|p| {
                    let k = match &p.kind {
                        Some(ke) => kc.lower_kind_expr(&ke.node),
                        None => kc.fresh(),
                    };
                    (p.name.clone(), k)
                })
                .collect();
            kind_var_names.insert(n.clone(), kc.kind_var_names.clone());
            match d {
                LocalTypeDecl::Data { .. } => {
                    env.types.insert(
                        n.clone(),
                        DataInfo {
                            kind: KindScheme::mono(build_arrow_kind(&params)),
                            params: params.clone(),
                            nonneg_indices: BTreeSet::new(),
                        },
                    );
                    results.insert(n.clone(), (params, None));
                }
                LocalTypeDecl::Synonym { .. } => {
                    let res = kc.fresh();
                    let kind = params.iter().rev().fold(res.clone(), |acc, (_, k)| {
                        Kind::Arrow(Box::new(k.clone()), Box::new(acc))
                    });
                    if let Some(syn) = env.type_synonyms.get_mut(n) {
                        syn.params.clone_from(&params);
                        syn.kind = kind;
                    }
                    results.insert(n.clone(), (params, Some(res)));
                }
            }
        }
        for n in &scc {
            let (params, res) = &results[n];
            let param_map: BTreeMap<String, Kind> = params.iter().cloned().collect();
            // The parameters are declared, so that one at the tail of an effect row has
            // kind `Row` (Emet ADR 0077).
            let declared = kc.declared.len();
            kc.declared.extend(params.iter().map(|(p, _)| p.clone()));
            kc.kind_var_names = kind_var_names[n].clone();
            match by_name[n.as_str()] {
                LocalTypeDecl::Data { ctors, .. } => {
                    for c in *ctors {
                        let (mut vk, tys): (BTreeMap<String, Kind>, Vec<&Spanned<TypeExpr>>) =
                            match &c.node.kind {
                                CtorKind::Positional(tys) => {
                                    (param_map.clone(), tys.iter().collect())
                                }
                                CtorKind::Record(fields) => (
                                    param_map.clone(),
                                    fields.iter().map(|f| &f.node.ty).collect(),
                                ),
                                CtorKind::Gadt(ty) => (BTreeMap::new(), vec![ty]),
                            };
                        for t in tys {
                            if let Some(k) = kc.infer_type_expr_kind(
                                file,
                                source,
                                &t.node,
                                t.span,
                                env,
                                &mut vk,
                                &mut scratch,
                            ) {
                                let _ = kc.unify(&k, &Kind::Star);
                            }
                        }
                    }
                }
                LocalTypeDecl::Synonym { body, .. } => {
                    let mut vk = param_map;
                    if let Some(k) = kc.infer_type_expr_kind(
                        file,
                        source,
                        &body.node,
                        body.span,
                        env,
                        &mut vk,
                        &mut scratch,
                    ) && let Some(r) = res
                    {
                        let _ = kc.unify(&k, r);
                    }
                }
            }
            kc.declared.truncate(declared);
        }
        // The kind variables left open are generalized, not defaulted to `*` (Emet ADR
        // 0078 I1).
        for n in &scc {
            let (params, res) = &results[n];
            let params: Vec<(String, Kind)> = params
                .iter()
                .map(|(p, k)| (p.clone(), kc.resolve(k)))
                .collect();
            match res {
                None => {
                    let kind = build_arrow_kind(&params);
                    let vars = kc.generalize(&[&kind]);
                    if let Some(info) = env.types.get_mut(n) {
                        info.kind = KindScheme { vars, kind };
                        info.params = params;
                    }
                }
                Some(r) => {
                    let kind = params.iter().rev().fold(kc.resolve(r), |acc, (_, k)| {
                        Kind::Arrow(Box::new(k.clone()), Box::new(acc))
                    });
                    let _ = kc.generalize(&[&kind]);
                    if let Some(syn) = env.type_synonyms.get_mut(n) {
                        syn.params = params;
                        syn.kind = kind;
                    }
                }
            }
            scopes.insert(
                n.clone(),
                DeclKindScope {
                    component: scc.clone(),
                    kind_var_names: kind_var_names[n].clone(),
                },
            );
        }
    }
    kc.mono.clear();
    // The bodies of the synonyms, after the kinds of their parameters (Emet ADR 0077).
    for scc in strongly_connected(&syn_names, &syn_edges) {
        let cyclic = scc.len() > 1 || syn_edges[&scc[0]].contains(&scc[0]);
        for n in &scc {
            let Some(LocalTypeDecl::Synonym { body, span, .. }) = by_name.get(n.as_str()) else {
                continue;
            };
            if cyclic {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02120"),
                    span_for(file, source, *span),
                    format!("type synonym `{n}` refers to itself"),
                ));
            } else {
                // The parameters of kind `Row` are rows in the body (Emet ADR 0077).
                let row_params: BTreeSet<String> = env
                    .type_synonyms
                    .get(n)
                    .map(|syn| {
                        syn.params
                            .iter()
                            .filter(|(_, k)| *k == Kind::Row)
                            .map(|(p, _)| p.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                let lowered = lower_type_expr_with_rows(&body.node, env, row_params);
                if let Some(syn) = env.type_synonyms.get_mut(n) {
                    syn.body = lowered;
                }
            }
        }
    }
    scopes
}

/// A `data` or `type` declaration's strongly connected component and the kind variables
/// written in it, to check its constructors again (Emet ADR 0078).
struct DeclKindScope {
    component: Vec<String>,
    kind_var_names: BTreeMap<String, Kind>,
}

/// The type variables that the constraints of the signature of `method` mention, without
/// those of the class, and their names in the body that an instance for `head` writes. A name
/// that the head also has gets another one (Emet ADR 0156).
fn own_method_vars(class: &ClassInfo, method: &str, head: &[Ty]) -> BTreeMap<String, String> {
    let mut own = BTreeSet::new();
    for constraint in class.method_constraints.get(method).into_iter().flatten() {
        constraint
            .args
            .iter()
            .for_each(|arg| collect_free_vars(arg, &mut own));
    }
    for (param, _) in &class.params {
        own.remove(param);
    }
    if own.is_empty() {
        return BTreeMap::new();
    }
    let mut taken = BTreeSet::new();
    head.iter().for_each(|ty| collect_free_vars(ty, &mut taken));
    let in_head = taken.clone();
    if let Some(ty) = class.methods.get(method) {
        collect_free_vars(ty, &mut taken);
    }
    own.into_iter()
        .map(|var| {
            let mut name = var.clone();
            while in_head.contains(&var) && taken.contains(&name) {
                name.push('\'');
            }
            taken.insert(name.clone());
            (var, name)
        })
        .collect()
}

/// The instances of the standard classes that the compiler implements, without those that an
/// import adds (Emet ADR 0156).
pub(crate) fn builtin_instances() -> Vec<CheckedInstance> {
    let env = TypeEnv::new(None);
    env.base
        .instances
        .values()
        .flatten()
        .filter(|instance| standard_classes::is_class(&instance.class_name))
        .map(|instance| CheckedInstance {
            class: instance.class_name.clone(),
            head: instance.args.clone(),
            context: instance
                .constraints
                .iter()
                .map(|c| (c.class_name.clone(), c.args.clone()))
                .collect(),
            ..CheckedInstance::default()
        })
        .collect()
}

/// `constraints` with the [`declared_name`]s of their classes and types.
fn declared_constraints(constraints: &[ClassConstraint], env: &TypeEnv) -> Vec<(String, Vec<Ty>)> {
    constraints
        .iter()
        .map(|c| {
            let class = env
                .get_class(&c.class_name)
                .and_then(|class| class.declared.as_ref())
                .unwrap_or(&c.class_name);
            let args = c
                .args
                .iter()
                .map(|ty| with_declared_names(ty, &env.type_modules))
                .collect();
            (class.clone(), args)
        })
        .collect()
}

/// The `data` types whose constructors `env` has, by their [`declared_name`].
fn declared_data(env: &TypeEnv) -> BTreeMap<String, CheckedData> {
    let mut data: BTreeMap<String, CheckedData> = BTreeMap::new();
    let named = |ty: &Ty| with_declared_names(ty, &env.type_modules);
    for (name, ctor) in env.iter_ctors() {
        let Some(ty) = head_con_name(&named(&ctor.ret_type)) else {
            continue;
        };
        data.entry(ty)
            .or_insert_with(|| CheckedData {
                module: ctor.type_module.clone(),
                ctors: Vec::new(),
                is_newtype: [&env.newtypes, &env.base.newtypes]
                    .iter()
                    .any(|types| types.contains_key(&ctor.type_name)),
                via: ["Eq", "Ord", "Semigroup"]
                    .into_iter()
                    .filter_map(|class| {
                        let key = (class.to_owned(), ctor.type_name.clone());
                        Some((class.to_owned(), named(env.derived_via.get(&key)?)))
                    })
                    .collect(),
            })
            .ctors
            .push(CheckedCtor {
                name: name.clone(),
                fields: ctor.field_types.iter().map(named).collect(),
                result: named(&ctor.ret_type),
            });
    }
    data
}

/// Records for the lowerings which classes the names of a module mean (Emet ADR 0155).
fn record_declared_classes(
    file: &str,
    source: &str,
    signatures: &BTreeMap<String, Scheme>,
    env: &mut TypeEnv,
) {
    if env.resolved_class_sites.is_none() {
        return;
    }
    let functions = signatures
        .iter()
        .map(|(name, scheme)| (name.clone(), declared_constraints(&scheme.constraints, env)))
        .filter(|(_, constraints)| {
            constraints
                .iter()
                .any(|(class, _)| is_declared_class(class))
        })
        .collect();
    let methods = env.method_classes.clone();
    let data = declared_data(env);
    let uppers = env
        .classes
        .values()
        .filter_map(|class| {
            let params = class.params.iter().map(|(name, _)| name.clone()).collect();
            let uppers = declared_constraints(&class.supers, env);
            Some((class.declared.clone()?, (params, uppers)))
        })
        .collect();
    let own = env
        .classes
        .values()
        .filter_map(|class| {
            let constraints = class.method_constraints.iter();
            let own = constraints.map(|(m, own)| (m.clone(), declared_constraints(own, env)));
            Some((class.declared.clone()?, own.collect()))
        })
        .collect();
    if let Some(sites) = env.resolved_class_sites.as_mut() {
        sites.declared.uppers = uppers;
        sites.declared.own = own;
        sites.declared.functions = functions;
        sites.declared.methods = methods;
        sites.declared.data = data;
        sites.declared.source = Some((file.to_owned(), Arc::from(source)));
    }
}

#[allow(clippy::too_many_arguments)]
fn check_module_with_env_repl_allowed_and_profile(
    file: &str,
    source: &str,
    module: &Module,
    env: &mut TypeEnv,
    bag: &mut DiagnosticBag,
    repl_expr: Option<(&str, &[String])>,
    allowed_effects: Option<&BTreeSet<String>>,
    mut profile: Option<&mut TypeCheckProfile>,
) -> TypeCheckArtifacts {
    let mut phase_timer = profile.as_ref().map(|_| TcPhaseTimer::start());
    if let Some(p) = profile.as_deref_mut() {
        p.checked_modules = p.checked_modules.saturating_add(1);
        p.checked_decls = p.checked_decls.saturating_add(module.decls.len());
    }
    // Non-productive cycles between 0-arity bindings (Emet ADR 0135).
    // The arguments of Haskell functions are checked for effects first (Emet ADR 0142).
    let has_haskell_types = !env.haskell_types.names().is_empty();
    if !has_haskell_types {
        cycles::check_non_productive_cycles(file, source, module, env, &BTreeSet::new(), bag);
    }
    let mut kc = KindChecker::new();
    let mut defined_types_here = BTreeSet::new();
    let mut defined_classes_here = BTreeSet::new();

    for decl in &module.decls {
        if let Decl::Import {
            target: ImportTarget::ModulePath(segs),
            empty,
            ..
        } = &decl.node
            && segs.first().is_some_and(|s| s == "std")
        {
            let is_hidden = matches!(env.boundary, CompileBoundary::StdlibSelf { .. })
                && segs[1..] == [crate::stdlib::BUILTIN_MODULE];
            if !is_hidden && (segs.len() < 2 || !crate::stdlib::is_std_module(&segs[1..])) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E03006"),
                    span_for(file, source, decl.span),
                    format!("unresolved standard library module `{}`", segs.join("::")),
                ));
            } else if !*empty {
                env.load_std_module_imports(&segs[1..].join("."));
            }
        }
    }
    if let (Some(pt), Some(p)) = (phase_timer.as_mut(), profile.as_deref_mut()) {
        pt.record(&mut p.std_imports_us);
    }

    if let CompileBoundary::StdlibSelf { self_module } = &env.boundary {
        let self_mod = self_module.clone();
        env.register_adr0085_std_module(&self_mod);
        let local_data_types: BTreeSet<&str> = module
            .decls
            .iter()
            .filter_map(|d| match &d.node {
                Decl::Data { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        env.ctors
            .retain(|_, c| !local_data_types.contains(c.type_name.as_str()));
    }

    // Pre-register `data` and `type` names, lower the synonyms, and infer the kinds of
    // both by strongly connected component (Emet ADR 0076)
    let mut seen_local_types = BTreeSet::new();
    for decl in &module.decls {
        if let Decl::TypeAlias { name, .. } | Decl::Data { name, .. } = &decl.node {
            // The name of a builtin type always carries the module (Emet ADR 0146).
            let hides_builtin = FloatWidth::from_name(name).is_some();
            if matches!(decl.node, Decl::Data { .. })
                && let Some(module) = env
                    .current_module
                    .clone()
                    .or_else(|| hides_builtin.then(String::new))
            {
                env.type_modules.insert(name.clone(), module);
            }
            if !seen_local_types.insert(name.clone()) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02104"),
                    span_for(file, source, decl.span),
                    format!("duplicate type definition `{name}`"),
                ));
            }
            defined_types_here.insert(name.clone());
        }
    }
    let decl_scopes = register_type_decls(file, source, module, env, &mut kc, bag);

    // 1. Kind-check `data` constructors & infer parameter kinds, and register constructors
    for decl in &module.decls {
        if let Decl::Data {
            name,
            params,
            ctors,
            deriving,
            deriving_via,
            is_newtype,
            ..
        } = &decl.node
        {
            let mut param_map = BTreeMap::new();
            if let Some(dinfo) = env.get_type(name) {
                for (pn, pk) in &dinfo.params {
                    param_map.insert(pn.clone(), pk.clone());
                }
            }
            let mut ctor_defs_for_type = Vec::new();
            // The parameters of kind `Row` are rows in the fields (Emet ADR 0077).
            let row_params: BTreeSet<String> = param_map
                .iter()
                .filter(|(_, k)| **k == Kind::Row)
                .map(|(n, _)| n.clone())
                .collect();
            // The parameters are declared for the fields (Emet ADR 0077). The declarations
            // of the component are used as they are, and the kind variables written in the
            // declaration are its own (Emet ADR 0078).
            let declared = kc.declared.len();
            kc.declared.extend(param_map.keys().cloned());
            if let Some(scope) = decl_scopes.get(name) {
                kc.mono = scope.component.iter().cloned().collect();
                kc.kind_var_names.clone_from(&scope.kind_var_names);
            }
            for c in ctors {
                let mut ctor_vk = param_map.clone();
                let (field_names, field_types, ret_type, quantified_vars) = match &c.node.kind {
                    CtorKind::Positional(tys) => {
                        for t in tys {
                            if let Some(tk) = kc.infer_type_expr_kind(
                                file,
                                source,
                                &t.node,
                                t.span,
                                env,
                                &mut ctor_vk,
                                bag,
                            ) && let Err((a, b)) = kc.unify(&tk, &Kind::Star)
                            {
                                bag.push(Diagnostic::error(
                                    DiagnosticCode::from_static("E02110"),
                                    span_for(file, source, t.span),
                                    format!("constructor field must have kind `{b}`, found `{a}`"),
                                ));
                            }
                        }
                        let ftys: Vec<Ty> = tys
                            .iter()
                            .map(|t| lower_type_expr_with_rows(&t.node, env, row_params.clone()))
                            .collect();
                        let ret = build_data_ret_ty(name, params, &row_params);
                        let mut qv = BTreeSet::new();
                        for f in &ftys {
                            collect_free_vars(f, &mut qv);
                        }
                        collect_free_vars(&ret, &mut qv);
                        (None, ftys, ret, qv)
                    }
                    CtorKind::Record(fields) => {
                        let mut seen_fields = BTreeSet::new();
                        let mut fnames = Vec::with_capacity(fields.len());
                        let mut ftys = Vec::with_capacity(fields.len());
                        for f in fields {
                            if !seen_fields.insert(f.node.name.clone()) {
                                bag.push(Diagnostic::error(
                                    DiagnosticCode::from_static("E02104"),
                                    span_for(file, source, f.span),
                                    format!(
                                        "duplicate field `{}` in record `{}`",
                                        f.node.name, c.node.name
                                    ),
                                ));
                            }
                            if let Some(tk) = kc.infer_type_expr_kind(
                                file,
                                source,
                                &f.node.ty.node,
                                f.node.ty.span,
                                env,
                                &mut ctor_vk,
                                bag,
                            ) && let Err((a, b)) = kc.unify(&tk, &Kind::Star)
                            {
                                bag.push(Diagnostic::error(
                                    DiagnosticCode::from_static("E02110"),
                                    span_for(file, source, f.node.ty.span),
                                    format!("record field must have kind `{b}`, found `{a}`"),
                                ));
                            }
                            fnames.push(f.node.name.clone());
                            ftys.push(lower_type_expr_with_rows(
                                &f.node.ty.node,
                                env,
                                row_params.clone(),
                            ));
                        }
                        let ret = build_data_ret_ty(name, params, &row_params);
                        let mut qv = BTreeSet::new();
                        for f in &ftys {
                            collect_free_vars(f, &mut qv);
                        }
                        collect_free_vars(&ret, &mut qv);
                        (Some(fnames), ftys, ret, qv)
                    }
                    CtorKind::Gadt(ty) => {
                        let mut gadt_vk = BTreeMap::new();
                        if let Some(tk) = kc.infer_type_expr_kind(
                            file,
                            source,
                            &ty.node,
                            ty.span,
                            env,
                            &mut gadt_vk,
                            bag,
                        ) && let Err((a, b)) = kc.unify(&tk, &Kind::Star)
                        {
                            bag.push(Diagnostic::error(
                                DiagnosticCode::from_static("E02110"),
                                span_for(file, source, ty.span),
                                format!("GADT constructor type must have kind `{b}`, found `{a}`"),
                            ));
                        }
                        let lowered = lower_type_expr(&ty.node, env);
                        let (ftys, ret) = split_fun_ty(&lowered);
                        if head_con_name(&ret).as_deref() != Some(name.as_str()) {
                            bag.push(Diagnostic::error(
                                DiagnosticCode::from_static("E02101"),
                                span_for(file, source, ty.span),
                                format!(
                                    "GADT constructor `{}` must return `{name}`, found `{ret}`",
                                    c.node.name
                                ),
                            ));
                        }
                        let mut qv = BTreeSet::new();
                        for f in &ftys {
                            collect_free_vars(f, &mut qv);
                        }
                        collect_free_vars(&ret, &mut qv);
                        (None, ftys, ret, qv)
                    }
                };
                let is_self_builtin_ctor = !env.ctors.contains_key(&c.node.name)
                    && matches!(
                        &env.boundary,
                        CompileBoundary::StdlibSelf { self_module }
                            if env.base.ctors.get(&c.node.name).is_some_and(|base_c| {
                                is_stdlib_builtin_ctor_owner(self_module, &base_c.type_name)
                            })
                    );
                if env.contains_ctor(&c.node.name) && !is_self_builtin_ctor {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02104"),
                        span_for(file, source, c.span),
                        format!("duplicate constructor `{}`", c.node.name),
                    ));
                } else {
                    let cdef = CtorDef {
                        type_name: name.clone(),
                        type_module: env.current_module.clone(),
                        quantified_vars,
                        field_names,
                        field_types,
                        ret_type,
                    };
                    ctor_defs_for_type.push(cdef.clone());
                    env.ctors.insert(c.node.name.clone(), cdef);
                }
            }

            kc.declared.truncate(declared);
            kc.mono.clear();
            kc.begin_kind_scope();

            // Inductive non-negative index invariants. The kinds are the kind schemes that
            // the components generalized (Emet ADR 0078).
            let nonneg = infer_nonneg_indices(name, params.len(), &ctor_defs_for_type);
            if let Some(dinfo) = env.get_type_mut(name) {
                dinfo.nonneg_indices = nonneg;
            }

            if ctors.is_empty() {
                env.empty_adts.insert(name.clone());
            }

            if *is_newtype {
                if ctor_defs_for_type.len() == 1 && ctor_defs_for_type[0].field_types.len() == 1 {
                    let pnames: Vec<String> = params.iter().map(|p| p.name.clone()).collect();
                    env.newtypes.insert(
                        name.clone(),
                        (pnames, ctor_defs_for_type[0].field_types[0].clone()),
                    );
                } else {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02115"),
                        span_for(file, source, decl.span),
                        format!(
                            "`newtype {name}` must have exactly one constructor with one field"
                        ),
                    ));
                }
            }

            // Handle `deriving` clauses
            register_deriving(
                file,
                source,
                decl.span,
                name,
                params,
                deriving,
                deriving_via,
                env,
                bag,
            );
        }
    }
    if let (Some(pt), Some(p)) = (phase_timer.as_mut(), profile.as_deref_mut()) {
        pt.record(&mut p.type_and_data_kinds_us);
    }

    env.infer_haskell_params();

    // 2. Collect `effect` declarations (before `class` and `TypeSig` so signatures can reference them)
    let mut seen_local_effects = BTreeSet::new();
    for decl in &module.decls {
        if let Decl::Effect {
            name, params, ops, ..
        } = &decl.node
        {
            let is_self_host_effect = matches!(
                &env.boundary,
                CompileBoundary::StdlibSelf { self_module } if self_module == name
            );
            if (is_protected_host_effect(name) || env.get_effect(name).is_some_and(|e| e.is_host))
                && !is_self_host_effect
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E04006"),
                    span_for(file, source, decl.span),
                    format!("cannot declare or redefine protected built-in host effect `{name}`"),
                ));
                continue;
            }
            if !seen_local_effects.insert(name.clone()) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02104"),
                    span_for(file, source, decl.span),
                    format!("duplicate effect declaration `{name}`"),
                ));
                continue;
            }
            let param_kinds: Vec<(String, Kind)> = params
                .iter()
                .map(|p| {
                    let k = match &p.kind {
                        Some(ke) => reject_row_kind(file, source, "effect", ke, &mut kc, bag),
                        None => Kind::Star,
                    };
                    (p.name.clone(), k)
                })
                .collect();
            let eff_param_names: Vec<String> = param_kinds.iter().map(|(n, _)| n.clone()).collect();
            let eff_param_set: BTreeSet<String> = eff_param_names.iter().cloned().collect();
            let base_vk: BTreeMap<String, Kind> = param_kinds.iter().cloned().collect();
            let mut op_map = BTreeMap::new();
            for op in ops {
                let mut op_vk = base_vk.clone();
                if let Some(ok) = kc.infer_type_expr_kind(
                    file,
                    source,
                    &op.node.ty.node,
                    op.node.ty.span,
                    env,
                    &mut op_vk,
                    bag,
                ) && let Err((a, b)) = kc.unify(&ok, &Kind::Star)
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02110"),
                        span_for(file, source, op.node.ty.span),
                        format!(
                            "effect operation `{}` must have kind `{b}`, found `{a}`",
                            op.node.name
                        ),
                    ));
                }
                let lowered_op = lower_type_expr(&op.node.ty.node, env);
                let (arg_tys, ret_ty) = split_fun_ty(&lowered_op);
                let mut extra_vars = BTreeSet::new();
                for at in &arg_tys {
                    collect_free_vars(at, &mut extra_vars);
                }
                collect_free_vars(&ret_ty, &mut extra_vars);
                for ep in &eff_param_set {
                    extra_vars.remove(ep);
                }
                op_map.insert(
                    op.node.name.clone(),
                    EffectOpInfo {
                        effect_name: name.clone(),
                        effect_params: eff_param_names.clone(),
                        arg_tys,
                        ret_ty,
                        extra_vars,
                    },
                );
            }
            let mut is_host_effect = false;
            if is_self_host_effect
                && let Some(base_eff) = env.base.effects.get(name)
                && base_eff.is_host
            {
                let ops_match = op_map.len() == base_eff.ops.len()
                    && base_eff.ops.iter().all(|(op_name, base_op)| {
                        op_map.get(op_name).is_some_and(|decl_op| {
                            decl_op.arg_tys == base_op.arg_tys && decl_op.ret_ty == base_op.ret_ty
                        })
                    });
                if !ops_match {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E04006"),
                        span_for(file, source, decl.span),
                        format!(
                            "host effect `{name}` declaration does not match built-in operation signatures"
                        ),
                    ));
                    continue;
                }
                is_host_effect = true;
            }
            env.effects.insert(
                name.clone(),
                EffectInfo {
                    name: name.clone(),
                    params: param_kinds,
                    is_host: is_host_effect,
                    ops: op_map,
                },
            );
        }
    }

    // 2b. Collect `class` declarations, each after its local superclasses, so that the
    // kinds do not depend on the order of the declarations (Emet ADR 0076)
    let mut seen_local_classes = BTreeSet::new();
    let mut default_methods: Vec<(Scheme, Vec<(&FunEq, ByteRange)>)> = Vec::new();
    for decl in class_decls_in_dependency_order(module) {
        if let Decl::Class {
            supers,
            name,
            params,
            methods,
            defaults,
            ..
        } = &decl.node
        {
            if !seen_local_classes.insert(name.clone()) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02104"),
                    span_for(file, source, decl.span),
                    format!("duplicate type class `{name}`"),
                ));
            }
            // The kind variables written in the class are its own (Emet ADR 0078).
            kc.begin_kind_scope();
            let mut param_kinds: Vec<(String, Kind)> = params
                .iter()
                .map(|p| {
                    let k = match &p.kind {
                        Some(ke) => reject_row_kind(file, source, "class", ke, &mut kc, bag),
                        None => kc.fresh(),
                    };
                    (p.name.clone(), k)
                })
                .collect();
            let mut class_vk: BTreeMap<String, Kind> = param_kinds.iter().cloned().collect();

            // Pre-insert class so recursive/method references can look up param kinds
            let temp_kind = build_arrow_kind(&param_kinds);
            let mut method_map = BTreeMap::new();
            let mut method_constraints = BTreeMap::new();
            let mut method_var_kinds = BTreeMap::new();
            for m in methods {
                let mut m_vk = class_vk.clone();
                if let Err((a, b)) =
                    kc.check_signature_kind(file, source, &m.node.ty, env, &mut m_vk, bag)
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02110"),
                        span_for(file, source, m.node.ty.span),
                        format!(
                            "class method `{}` must have kind `{b}`, found `{a}`",
                            m.node.name
                        ),
                    ));
                }
                for (pn, pk) in &mut param_kinds {
                    if let Some(updated) = m_vk.get(pn) {
                        *pk = kc.resolve(updated);
                    }
                }
                class_vk = param_kinds.iter().cloned().collect();
                method_var_kinds.insert(m.node.name.clone(), m_vk);
                let cx = LowerCx {
                    kind_var_names: Some(&kc.kind_var_names),
                    ..LowerCx::of_type(&m.node.ty.node, env)
                };
                let mscheme = lower_scheme_cx(&m.node.ty.node, &cx);
                method_map.insert(m.node.name.clone(), mscheme.ty);
                method_constraints.insert(m.node.name.clone(), mscheme.constraints);
            }

            // The superclass constraints take part in the kinds of the parameters.
            let mut sup_constraints = Vec::new();
            let mut sup_vk: BTreeMap<String, Kind> = param_kinds.iter().cloned().collect();
            for s in supers {
                kc.check_constraint_kind(file, source, s, env, &mut sup_vk, bag);
                sup_constraints.push(ClassConstraint {
                    class_name: s.node.class_name.clone(),
                    args: s
                        .node
                        .args
                        .iter()
                        .map(|a| lower_type_expr(&a.node, env))
                        .collect(),
                });
            }
            // The kind variables left open are generalized, not defaulted to `*` (Emet ADR
            // 0078).
            let resolved_params: Vec<(String, Kind)> = param_kinds
                .iter()
                .map(|(n, k)| (n.clone(), kc.resolve(k)))
                .collect();
            let class_kind_vars =
                kc.generalize(&resolved_params.iter().map(|(_, k)| k).collect::<Vec<_>>());
            kc.begin_kind_scope();

            let default_names: BTreeSet<String> =
                defaults.iter().map(|d| d.node.name.clone()).collect();
            // The classes that the standard library declares keep their names, also when it
            // compiles itself.
            let declared = (env.boundary == CompileBoundary::Standard)
                .then(|| declared_name(name, env.current_module.as_deref().unwrap_or_default()));

            // Register each method into `top_sigs` with the class constraint prefixed
            let class_constraint = ClassConstraint {
                class_name: name.clone(),
                args: resolved_params
                    .iter()
                    .map(|(n, _)| Ty::Var(n.clone()))
                    .collect(),
            };
            // The default methods of the standard library are checked when it compiles itself
            // (Emet ADR 0156).
            let keeps_defaults = declared.is_some()
                || (matches!(env.boundary, CompileBoundary::StdlibSelf { .. })
                    && standard_classes::is_class(name));
            for (mname, mty) in &method_map {
                let mut constraints = vec![class_constraint.clone()];
                if let Some(extra) = method_constraints.get(mname) {
                    constraints.extend(extra.iter().cloned());
                }
                // The method's variables have the kinds of its signature, with the class's
                // parameters (Emet ADR 0078).
                let var_kinds: BTreeMap<String, Kind> = method_var_kinds
                    .get(mname)
                    .map(|vk| vk.iter().map(|(n, k)| (n.clone(), kc.resolve(k))).collect())
                    .unwrap_or_default();
                let mut kind_vars = kc.generalize(&var_kinds.values().collect::<Vec<_>>());
                collect_ty_kind_vars(mty, &mut kind_vars);
                kc.rigid.extend(kind_vars.iter().copied());
                let mut dedup = Vec::new();
                for v in kind_vars {
                    if !dedup.contains(&v) {
                        dedup.push(v);
                    }
                }
                env.haskell_refs.remove(mname);
                let scheme = Scheme {
                    var_kinds,
                    kind_vars: dedup,
                    constraints,
                    ty: mty.clone(),
                    literals: None,
                };
                if let Some(class) = &declared {
                    env.method_classes.insert(mname.clone(), class.clone());
                }
                if keeps_defaults {
                    let bodies: Vec<(&FunEq, ByteRange)> = defaults
                        .iter()
                        .filter(|d| d.node.name == *mname)
                        .map(|d| (&d.node, d.span))
                        .collect();
                    if !bodies.is_empty() {
                        default_methods.push((scheme.clone(), bodies));
                    }
                }
                env.top_sigs.insert(mname.clone(), scheme);
            }

            let _ = temp_kind;
            env.hide_standard_class(name);
            env.clear_instances(name);
            env.classes.insert(
                name.clone(),
                ClassInfo {
                    supers: sup_constraints,
                    params: resolved_params,
                    kind_vars: class_kind_vars,
                    methods: method_map,
                    defaults: default_names,
                    method_constraints,
                    declared: declared.clone(),
                },
            );
            if keeps_defaults && let Some(sites) = env.resolved_class_sites.as_mut() {
                let class = declared.unwrap_or_else(|| name.clone());
                sites.declared.classes.insert(decl.span, class);
            }
            defined_classes_here.insert(name.clone());
        }
    }
    if let (Some(pt), Some(p)) = (phase_timer.as_mut(), profile.as_deref_mut()) {
        pt.record(&mut p.effect_and_class_collect_us);
    }

    // 3. Collect `default` declarations
    for decl in &module.decls {
        if let Decl::Default { types, .. } = &decl.node {
            let mut valid = Vec::new();
            for t in types {
                let lowered = lower_type_expr(&t.node, env);
                if lowered.numeric_tier().is_some() {
                    valid.push(lowered);
                } else {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02115"),
                        span_for(file, source, t.span),
                        format!(
                            "`default` type `{lowered}` must be numeric (`Nat`, `Int`, or `Rat`)"
                        ),
                    ));
                }
            }
            if !valid.is_empty() {
                env.default_types = valid;
            }
        }
    }
    if let (Some(pt), Some(p)) = (phase_timer.as_mut(), profile.as_deref_mut()) {
        pt.record(&mut p.defaults_collect_us);
    }

    // 4. Collect and validate `instance` declarations (kinds, orphan, duplicate, superclasses, methods)
    // The compiler writes the `Functor`, `Foldable`, and `Traversable` instances of
    // `deriving` (Emet ADR 0156).
    let mut derived = BTreeMap::new();
    if env.boundary == CompileBoundary::Standard {
        for item in deriving::derived_instances(module, source, env) {
            match &item.instance {
                Ok(decl) => {
                    derived.insert(decl.span, item);
                }
                Err(reason) => bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02115"),
                    span_for(file, source, item.at),
                    format!(
                        "cannot derive `{}` for `{}`: {reason}",
                        item.class, item.type_name
                    ),
                )),
            }
        }
    }
    let derived_decls: Vec<Spanned<Decl>> = derived
        .values()
        .filter_map(|item| item.instance.clone().ok())
        .collect();
    if let Some(sites) = env.resolved_class_sites.as_mut() {
        sites.declared.derived.clone_from(&derived_decls);
    }
    let mut instance_items = Vec::new();
    for decl in module.decls.iter().chain(&derived_decls) {
        if let Decl::Instance {
            constraints,
            class_name,
            args,
            methods,
            ..
        } = &decl.node
        {
            let Some(cinfo) = env.get_class(class_name).cloned() else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02102"),
                    span_for(file, source, decl.span),
                    format!("unbound type class `{class_name}` in `instance`"),
                ));
                continue;
            };

            let mut inst_vk = BTreeMap::new();
            for c in constraints {
                kc.check_constraint_kind(file, source, c, env, &mut inst_vk, bag);
            }
            let mut kind_ok = true;
            if args.len() != cinfo.params.len() {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02110"),
                    span_for(file, source, decl.span),
                    format!(
                        "instance `{class_name}` expects {} type arguments, found {}",
                        cinfo.params.len(),
                        args.len()
                    ),
                ));
                kind_ok = false;
            } else {
                // The head is checked at the class's kind scheme instantiated (Emet ADR
                // 0078 I5).
                let kmap = kc.instantiation(&cinfo.kind_vars);
                let expected: Vec<Kind> =
                    cinfo.params.iter().map(|(_, k)| k.subst(&kmap)).collect();
                for (arg, exp_k) in args.iter().zip(expected.iter()) {
                    if let Some(ak) = kc.infer_type_expr_kind(
                        file,
                        source,
                        &arg.node,
                        arg.span,
                        env,
                        &mut inst_vk,
                        bag,
                    ) && let Err((k1, k2)) = kc.unify(&ak, exp_k)
                    {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02110"),
                            span_for(file, source, arg.span),
                            format!(
                                "kind mismatch in `instance {class_name}`: expected `{k2}`, found `{k1}`"
                            ),
                        ));
                        kind_ok = false;
                    }
                }
            }
            if !kind_ok {
                continue;
            }

            let lowered_args: Vec<Ty> =
                args.iter().map(|a| lower_type_expr(&a.node, env)).collect();
            // The head of an instance is matched generatively, so a type operator that
            // is not a constructor cannot be one (Emet ADR 0076).
            if let Some((arg, _)) = args
                .iter()
                .zip(&lowered_args)
                .find(|(_, t)| ty_has_type_operator(t))
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02118"),
                    span_for(file, source, arg.span),
                    format!(
                        "the head of `instance {class_name}` has a type synonym without all its arguments"
                    ),
                ));
                continue;
            }
            // The head of an instance is matched by the names of its type variables, which
            // does not reorder the elements of a row (Emet ADR 0077).
            if let Some((arg, _)) = args
                .iter()
                .zip(&lowered_args)
                .find(|(_, t)| ty_has_row_arg(t))
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02123"),
                    span_for(file, source, arg.span),
                    format!(
                        "the head of `instance {class_name}` has a row argument; an instance head cannot take an effect row"
                    ),
                ));
                continue;
            }
            let lowered_constraints: Vec<ClassConstraint> = constraints
                .iter()
                .map(|c| ClassConstraint {
                    class_name: c.node.class_name.clone(),
                    args: c
                        .node
                        .args
                        .iter()
                        .map(|a| lower_type_expr(&a.node, env))
                        .collect(),
                })
                .collect();

            // Orphan check: class or at least one head type constructor must be defined in this module
            let derived = derived.get(&decl.span);
            let place = derived.map_or(decl.span, |item| item.at);
            // The environment has the instances whose bodies the compiler writes.
            let is_builtin =
                derived.is_some() || standard_classes::is_builtin_bodies(&env.boundary);
            if derived.is_some()
                && let Some(info) = env
                    .instances
                    .get_mut(class_name)
                    .and_then(|all| all.iter_mut().find(|info| info.args == lowered_args))
            {
                info.constraints.clone_from(&lowered_constraints);
                info.methods = Some(methods.iter().map(|m| m.node.name.clone()).collect());
            }
            let class_local = is_builtin || defined_classes_here.contains(class_name);
            let type_local = lowered_args
                .iter()
                .filter_map(head_con_name)
                .any(|t| defined_types_here.contains(&t));
            if !class_local && !type_local {
                let head_str = lowered_args
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ");
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02113"),
                    span_for(file, source, decl.span),
                    format!(
                        "orphan instance `{class_name} {head_str}`: neither `{class_name}` nor head type is defined in this module"
                    ),
                ));
            }

            let provided: BTreeSet<String> = methods.iter().map(|m| m.node.name.clone()).collect();

            // Duplicate / overlapping instance check
            if !is_builtin
                && env
                    .iter_instances(class_name)
                    .any(|e| instance_heads_overlap(&e.args, &lowered_args))
            {
                let head_str = lowered_args
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ");
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02112"),
                    span_for(file, source, decl.span),
                    format!("duplicate or overlapping instance `{class_name} {head_str}`"),
                ));
            } else {
                if !is_builtin {
                    env.instances
                        .entry(class_name.clone())
                        .or_default()
                        .push(InstanceInfo {
                            constraints: lowered_constraints.clone(),
                            class_name: class_name.clone(),
                            args: lowered_args.clone(),
                            span: decl.span,
                            is_written: true,
                            methods: Some(provided.clone()),
                        });
                }
                // The other instances that the standard library writes stay builtin.
                let is_recorded = is_builtin
                    || env.boundary == CompileBoundary::Standard
                    || !standard_classes::is_class(class_name);
                if is_recorded && env.resolved_class_sites.is_some() {
                    let instance = CheckedInstance {
                        class: cinfo.declared.as_ref().unwrap_or(class_name).clone(),
                        head: lowered_args
                            .iter()
                            .map(|ty| with_declared_names(ty, &env.type_modules))
                            .collect(),
                        context: declared_constraints(&lowered_constraints, env),
                        own_vars: provided
                            .iter()
                            .map(|method| {
                                (
                                    method.clone(),
                                    own_method_vars(&cinfo, method, &lowered_args),
                                )
                            })
                            .filter(|(_, vars)| !vars.is_empty())
                            .collect(),
                        methods: provided.clone(),
                        // The compiler also shows a value without the generated body.
                        is_implemented: class_name == "Show"
                            && derived.is_some_and(|item| !item.is_via),
                    };
                    if let Some(sites) = env.resolved_class_sites.as_mut() {
                        sites.declared.instances.insert(decl.span, instance);
                    }
                }
            }

            // Check superclasses are satisfied
            let param_map: BTreeMap<String, Ty> = cinfo
                .params
                .iter()
                .map(|(n, _)| n.clone())
                .zip(lowered_args.iter().cloned())
                .collect();
            let engine_ro = TypeEngine::new(file, source, env, bag);
            let mut missing_supers = Vec::new();
            for sup in &cinfo.supers {
                let sub_goal = ClassConstraint {
                    class_name: sup.class_name.clone(),
                    args: sup.args.iter().map(|a| subst_ty(a, &param_map)).collect(),
                };
                if !engine_ro.entails_class(&sub_goal, &lowered_constraints, 0) {
                    missing_supers.push(sub_goal);
                }
            }
            drop(engine_ro);
            for ms in missing_supers {
                let s_args = ms
                    .args
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ");
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02114"),
                    span_for(file, source, place),
                    format!(
                        "missing superclass instance `{} {}` required by `instance {class_name}`",
                        ms.class_name, s_args
                    ),
                ));
            }

            // Check method completeness. Only a reference to a method that an instance of a
            // standard class lacks is an error (Emet ADR 0156).
            let may_lack_methods = cinfo.declared.is_none()
                && env.boundary == CompileBoundary::Standard
                && standard_classes::is_class(class_name);
            for mname in cinfo.methods.keys() {
                if !may_lack_methods && !cinfo.defaults.contains(mname) && !provided.contains(mname)
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02114"),
                        span_for(file, source, decl.span),
                        format!("instance `{class_name}` is missing method `{mname}`"),
                    ));
                }
            }
            for m in methods {
                if !cinfo.methods.contains_key(&m.node.name) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02102"),
                        span_for(file, source, m.span),
                        format!("`{}` is not a method of class `{class_name}`", m.node.name),
                    ));
                }
            }

            instance_items.push((
                cinfo,
                param_map,
                lowered_constraints,
                methods.as_slice(),
                derived,
            ));
        }
    }
    if let (Some(pt), Some(p)) = (phase_timer.as_mut(), profile.as_deref_mut()) {
        pt.record(&mut p.instances_resolve_us);
    }

    comparisons::check_derived_comparisons(file, source, module, env, bag);

    // 5. Collect top-level `TypeSig`s and check their kinds
    let mut top_sig_exprs: BTreeMap<String, (TypeExpr, ByteRange)> = BTreeMap::new();
    let mut seen_local_sigs: BTreeSet<String> = BTreeSet::new();
    for decl in &module.decls {
        if let Decl::TypeSig { name, ty, .. } = &decl.node {
            let mut sig_vk = BTreeMap::new();
            kc.begin_kind_scope();
            if let Err((a, b)) = kc.check_signature_kind(file, source, ty, env, &mut sig_vk, bag) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02110"),
                    span_for(file, source, ty.span),
                    format!("signature for `{name}` must have kind `{b}`, found `{a}`"),
                ));
            }
            if !seen_local_sigs.insert(name.clone()) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02104"),
                    span_for(file, source, decl.span),
                    format!("duplicate type signature for `{name}`"),
                ));
            } else {
                let mut scheme = signature_scheme(&kc, &ty.node, env, &sig_vk);
                scheme.literals = Some(Arc::default());
                env.haskell_refs.remove(name);
                env.top_sigs.insert(name.clone(), scheme);
                env.method_classes.remove(name);
                top_sig_exprs.insert(name.clone(), (ty.node.clone(), decl.span));
            }
        }
    }

    // Resolve omitted body rows before checking callers. Revisit groups until effects
    // passed through forward references and recursive calls reach a fixed point.
    let mut inferred_groups = Vec::new();
    let mut decl_index = 0;
    while decl_index < module.decls.len() {
        if let Decl::FunEq(eq) = &module.decls[decl_index].node {
            let start = decl_index;
            let name = eq.name.clone();
            while decl_index < module.decls.len()
                && matches!(&module.decls[decl_index].node, Decl::FunEq(next) if next.name == name)
            {
                decl_index += 1;
            }
            if top_sig_exprs
                .get(&name)
                .is_some_and(|(ty, _)| body_row_is_omitted(ty, eq.params.len()))
            {
                inferred_groups.push((name, start, decl_index, eq.params.len()));
            }
        } else {
            decl_index += 1;
        }
    }
    let inferred_by_name: BTreeMap<_, _> = inferred_groups
        .iter()
        .map(|group| (group.0.clone(), group))
        .collect();
    let names: Vec<_> = inferred_by_name.keys().cloned().collect();
    let mut edges = BTreeMap::new();
    for (name, start, end, _) in &inferred_groups {
        let mut refs = BTreeSet::new();
        for decl in &module.decls[*start..*end] {
            if let Decl::FunEq(eq) = &decl.node {
                collect_function_refs_in_body(&eq.body, &mut refs);
                for clause in &eq.where_clauses {
                    for item in &clause.node {
                        if let WhereItem::Eq(local) = &item.node {
                            collect_function_refs_in_body(&local.body, &mut refs);
                        }
                    }
                }
            }
        }
        refs.retain(|reference| inferred_by_name.contains_key(reference));
        edges.insert(name.clone(), refs);
    }
    for component in strongly_connected(&names, &edges) {
        for _ in 0..=component.len() {
            let mut changed = false;
            for name in &component {
                let (_, start, end, arity) = inferred_by_name[name];
                let Some(scheme) = env.top_sigs.get(name).cloned() else {
                    continue;
                };
                let group: Vec<_> = module.decls[*start..*end]
                    .iter()
                    .filter_map(|decl| match &decl.node {
                        Decl::FunEq(eq) => Some((eq, decl.span)),
                        _ => None,
                    })
                    .collect();
                let mut probe_diagnostics = DiagnosticBag::new();
                let output = check_fun_group_with_ambient_and_allowed(
                    file,
                    source,
                    &group,
                    Some(&scheme),
                    env,
                    &mut probe_diagnostics,
                    None,
                    true,
                    None,
                );
                if let Some(row) = output.inferred_body_row {
                    let updated = with_body_row(scheme.ty.clone(), *arity, row);
                    if updated != scheme.ty {
                        let mut scheme = scheme;
                        scheme.ty = updated;
                        env.top_sigs.insert(name.clone(), scheme);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    let mut all_case_scrutinees = BTreeMap::new();
    let mut fn_param_refinements: BTreeMap<String, Vec<Pred>> = BTreeMap::new();
    let mut repl_expr_type: Option<String> = None;
    let mut top_level_schemes: BTreeMap<String, Scheme> = BTreeMap::new();
    let mut local_types: BTreeMap<ByteRange, (String, Ty)> = BTreeMap::new();

    for name in top_sig_exprs.keys() {
        if let Some(sc) = env.top_sigs.get(name) {
            top_level_schemes.insert(name.clone(), sc.clone());
        }
    }
    if let (Some(pt), Some(p)) = (phase_timer.as_mut(), profile.as_deref_mut()) {
        pt.record(&mut p.top_sigs_collect_us);
    }

    record_declared_classes(file, source, &top_level_schemes, env);

    // 6. Type-check instance method implementations
    for (cinfo, param_map, inst_constraints, methods, derived) in instance_items {
        // An error in a generated body is one of the `deriving` clause.
        let mut derived_bag = DiagnosticBag::new();
        let mut grouped: BTreeMap<String, Vec<(&FunEq, ByteRange)>> = BTreeMap::new();
        for m in methods {
            grouped
                .entry(m.node.name.clone())
                .or_default()
                .push((&m.node, m.span));
        }
        for (mname, group) in grouped {
            if let Some(mty) = cinfo.methods.get(&mname) {
                // The constraints of the method hold in its body too (Emet ADR 0156).
                let head: Vec<Ty> = param_map.values().cloned().collect();
                let mut var_map = param_map.clone();
                for (var, name) in own_method_vars(&cinfo, &mname, &head) {
                    var_map.insert(var, Ty::Var(name));
                }
                let mut constraints = inst_constraints.clone();
                for own in cinfo.method_constraints.get(&mname).into_iter().flatten() {
                    constraints.push(ClassConstraint {
                        class_name: own.class_name.clone(),
                        args: own.args.iter().map(|arg| subst_ty(arg, &var_map)).collect(),
                    });
                }
                let inst_scheme = Scheme {
                    var_kinds: BTreeMap::new(),
                    kind_vars: Vec::new(),
                    constraints,
                    ty: subst_ty(mty, &var_map),
                    literals: None,
                };
                if let Some(allowed) = allowed_effects {
                    let sp = group[0].1;
                    check_ty_allowed_effects(file, source, sp, &inst_scheme.ty, allowed, bag);
                }
                // The class decides which type variables of the method stand for a type of
                // Haskell, and the head of the instance which of its own do (Emet ADR 0153).
                let mut haskell_vars = env.haskell_vars(mty);
                for ty in param_map.values() {
                    haskell_vars.append(&mut env.haskell_vars(ty));
                }
                env.method_haskell_vars = Some(haskell_vars);
                let fun_out = check_fun_group_with_ambient_and_allowed(
                    file,
                    source,
                    &group,
                    Some(&inst_scheme),
                    env,
                    if derived.is_some() {
                        &mut derived_bag
                    } else {
                        &mut *bag
                    },
                    None,
                    false,
                    allowed_effects,
                );
                env.method_haskell_vars = None;
                if derived.is_none() {
                    all_case_scrutinees.extend(fun_out.case_scrutinees);
                    local_types.extend(fun_out.local_types);
                }
                if let Some(sites) = env.resolved_class_sites.as_mut() {
                    sites.extend(fun_out.resolved_class_sites);
                }
            }
        }
        if let Some(item) = derived
            && let Some(cause) = derived_bag
                .resolve()
                .iter()
                .find(|d| d.severity() == crate::diagnostic::Severity::Error)
        {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02114"),
                span_for(file, source, item.at),
                format!(
                    "cannot derive `{}` for `{}`: {}",
                    item.class,
                    item.type_name,
                    cause.message()
                ),
            ));
        }
    }
    if let (Some(pt), Some(p)) = (phase_timer.as_mut(), profile.as_deref_mut()) {
        pt.record(&mut p.instance_methods_check_us);
    }

    // 6b. Type-check the default methods, whether or not an instance uses them (Emet ADR
    // 0155). The signature is the one of the method, so its constraints hold.
    for (scheme, group) in default_methods {
        if let Some(allowed) = allowed_effects {
            check_ty_allowed_effects(file, source, group[0].1, &scheme.ty, allowed, bag);
        }
        let fun_out = check_fun_group_with_ambient_and_allowed(
            file,
            source,
            &group,
            Some(&scheme),
            env,
            bag,
            None,
            false,
            allowed_effects,
        );
        all_case_scrutinees.extend(fun_out.case_scrutinees);
        local_types.extend(fun_out.local_types);
        if let Some(sites) = env.resolved_class_sites.as_mut() {
            sites.extend(fun_out.resolved_class_sites);
        }
    }

    // 7. Check top-level equation contiguity, missing sigs, arity, `where`, and types
    let mut fn_eq_arities: BTreeMap<String, usize> = BTreeMap::new();
    let mut finished_fns: BTreeSet<String> = BTreeSet::new();
    let mut active_fn: Option<String> = None;
    let mut idx = 0usize;
    while idx < module.decls.len() {
        let decl = &module.decls[idx];
        match &decl.node {
            Decl::FunEq(first_eq) => {
                if let Some(p) = profile.as_deref_mut() {
                    p.checked_fun_groups = p.checked_fun_groups.saturating_add(1);
                }
                let fn_name = first_eq.name.clone();
                if finished_fns.contains(&fn_name) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02106"),
                        span_for(file, source, decl.span),
                        format!("equations for `{fn_name}` must be contiguous"),
                    ));
                }
                if let Some(prev) = active_fn.replace(fn_name.clone())
                    && prev != fn_name
                {
                    finished_fns.insert(prev);
                }

                let mut group = Vec::new();
                let mut scan = idx;
                while scan < module.decls.len() {
                    if let Decl::FunEq(eq) = &module.decls[scan].node
                        && eq.name == fn_name
                    {
                        group.push((eq, module.decls[scan].span));
                        scan += 1;
                    } else {
                        break;
                    }
                }
                finished_fns.insert(fn_name.clone());
                active_fn = None;

                let is_repl_wrapper = repl_expr.is_some_and(|(w, _)| w == fn_name);
                let sig = env.top_sigs.get(&fn_name).cloned();
                if sig.is_none() && !is_repl_wrapper {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E01005"),
                        span_for(file, source, group[0].1),
                        format!("missing top-level type signature for `{fn_name}`"),
                    ));
                }

                let first_arity = group[0].0.params.len();
                fn_eq_arities.insert(fn_name.clone(), first_arity);
                if let Some((sig_expr, _)) = top_sig_exprs.get(&fn_name) {
                    check_partial_app_effects(file, source, sig_expr, first_arity, bag);
                    check_qtt_group(file, source, sig_expr, &group, &top_sig_exprs, bag);
                }
                if let Some(ref sig_scheme) = sig {
                    let max_arity = ty_fun_arity(&sig_scheme.ty);
                    if first_arity > max_arity {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02105"),
                            span_for(file, source, group[0].1),
                            format!(
                                "equation for `{fn_name}` binds {first_arity} arguments, exceeding signature arity {max_arity}"
                            ),
                        ));
                    }
                }

                for (i, (eq, span)) in group.iter().enumerate() {
                    if eq.params.len() != first_arity {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02105"),
                            span_for(file, source, *span),
                            format!(
                                "equation for `{fn_name}` has {} arguments, expected {first_arity}",
                                eq.params.len()
                            ),
                        ));
                    }
                    if i + 1 < group.len() && !eq.where_clauses.is_empty() {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E01008"),
                            span_for(file, source, eq.where_clauses[0].span),
                            "`where` clause is only allowed at the end of the final equation",
                        ));
                    }
                }

                let ambient_override = if is_repl_wrapper {
                    repl_expr.map(|(_, effs)| EffRow {
                        effects: effs.iter().map(|e| Ty::Con(e.clone())).collect(),
                        tail: RowTail::Closed,
                    })
                } else {
                    None
                };
                let infer_body_row = sig.is_some()
                    && top_sig_exprs
                        .get(&fn_name)
                        .is_some_and(|(ty, _)| body_row_is_omitted(ty, first_arity));

                let fun_out = check_fun_group_with_ambient_and_allowed(
                    file,
                    source,
                    &group,
                    sig.as_ref(),
                    env,
                    bag,
                    ambient_override,
                    infer_body_row,
                    allowed_effects,
                );
                if is_repl_wrapper {
                    repl_expr_type = fun_out.inferred_ret;
                }
                all_case_scrutinees.extend(fun_out.case_scrutinees);
                local_types.extend(fun_out.local_types);
                if let Some(sites) = env.resolved_class_sites.as_mut() {
                    sites.extend(fun_out.resolved_class_sites);
                }
                if let Some(inferred_sc) = fun_out.inferred_scheme {
                    top_level_schemes
                        .entry(fn_name.clone())
                        .or_insert(inferred_sc);
                }
                if let (Some(row), Some(mut resolved)) = (fun_out.inferred_body_row, sig) {
                    resolved.ty = with_body_row(resolved.ty, first_arity, row);
                    env.top_sigs.insert(fn_name.clone(), resolved.clone());
                    top_level_schemes.insert(fn_name.clone(), resolved);
                }
                if !fun_out.param_preds.is_empty() {
                    fn_param_refinements.insert(fn_name, fun_out.param_preds);
                }
                idx = scan;
            }
            _ => {
                if let Some(prev) = active_fn.take() {
                    finished_fns.insert(prev);
                }
                idx += 1;
            }
        }
    }
    if let (Some(pt), Some(p)) = (phase_timer.as_mut(), profile.as_deref_mut()) {
        pt.record(&mut p.fun_groups_infer_us);
    }
    floats::check_literal_refs(file, source, env.literal_refs.take(), bag);

    if has_haskell_types {
        let eager_args = env
            .resolved_class_sites
            .as_ref()
            .map(|sites| sites.eager_args.clone())
            .unwrap_or_default();
        cycles::check_non_productive_cycles(file, source, module, env, &eager_args, bag);
    }

    // 8. Verify entry point `main` does not retain unhandled non-host effects (ADR 0004 I2)
    if let (Some(main_scheme), Some((_, main_sig_span))) =
        (env.top_sigs.get("main"), top_sig_exprs.get("main"))
    {
        let main_arity = fn_eq_arities
            .get("main")
            .copied()
            .unwrap_or_else(|| ty_fun_arity(&main_scheme.ty));
        let (_, main_eff, _) = split_ty_fun_params_with_eff(&main_scheme.ty, main_arity);
        if main_eff.tail != RowTail::Closed {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E04001"),
                span_for(file, source, *main_sig_span),
                format!("unhandled polymorphic effect row `{main_eff}` in entry point `main`"),
            ));
        }
        for eff in &main_eff.effects {
            let is_host = head_con_name(eff).is_some_and(|n| {
                is_protected_host_effect(&n) || env.get_effect(&n).is_some_and(|e| e.is_host)
            });
            if !is_host {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E04001"),
                    span_for(file, source, *main_sig_span),
                    format!(
                        "unhandled effect `{eff}` in entry point `main`; handle it with `handle ... with`"
                    ),
                ));
            }
        }
    }

    // 9. Enforce load-time `allowed_effects` across all declarations in the module (ADR 0035 P9)
    if let Some(allowed) = allowed_effects {
        for (name, (_, sig_span)) in &top_sig_exprs {
            if let Some(sc) = env.top_sigs.get(name) {
                check_ty_allowed_effects(file, source, *sig_span, &sc.ty, allowed, bag);
            }
        }
        for decl in &module.decls {
            if let Decl::Class { methods, .. } = &decl.node {
                for m in methods {
                    if let Some(sc) = env.top_sigs.get(&m.node.name) {
                        check_ty_allowed_effects(file, source, m.span, &sc.ty, allowed, bag);
                    }
                }
            }
        }
    }
    if let (Some(pt), Some(p)) = (phase_timer.as_mut(), profile) {
        pt.record(&mut p.main_and_allowed_effects_us);
    }

    let mut type_kinds = BTreeMap::new();
    let mut type_kind_schemes = BTreeMap::new();
    let mut type_param_kinds = BTreeMap::new();
    for name in &defined_types_here {
        if let Some(info) = env.types.get(name) {
            type_kinds.insert(name.clone(), info.kind.kind.clone());
            type_kind_schemes.insert(name.clone(), info.kind.clone());
            type_param_kinds.insert(name.clone(), info.params.clone());
        } else if let Some(syn) = env.type_synonyms.get(name) {
            type_kinds.insert(name.clone(), syn.kind.clone());
            let mut vars = Vec::new();
            syn.kind.vars_in_order(&mut vars);
            type_kind_schemes.insert(
                name.clone(),
                KindScheme {
                    vars,
                    kind: syn.kind.clone(),
                },
            );
            type_param_kinds.insert(name.clone(), syn.params.clone());
        }
    }
    let class_kind_schemes = defined_classes_here
        .iter()
        .filter_map(|name| {
            let info = env.classes.get(name)?;
            let kinds = info
                .params
                .iter()
                .map(|(n, k)| (n.clone(), k.clone()))
                .collect();
            Some((name.clone(), (info.kind_vars.clone(), kinds)))
        })
        .collect();

    if let Some(sites) = env.resolved_class_sites.as_mut() {
        fn collect_effect_vars(
            ty: &Ty,
            bound_values: &BTreeSet<String>,
            out: &mut BTreeSet<String>,
        ) {
            match ty {
                Ty::Fun {
                    param_name,
                    param,
                    effect,
                    ret,
                    ..
                } => {
                    collect_effect_vars(param, bound_values, out);
                    let mut inner_bound = bound_values.clone();
                    if let Some(name) = param_name {
                        inner_bound.insert(name.clone());
                    }
                    for label in &effect.effects {
                        let mut vars = BTreeSet::new();
                        collect_free_vars(label, &mut vars);
                        out.extend(vars.difference(&inner_bound).cloned());
                    }
                    collect_effect_vars(ret, &inner_bound, out);
                }
                Ty::Eff(effect, inner) => {
                    for label in &effect.effects {
                        let mut vars = BTreeSet::new();
                        collect_free_vars(label, &mut vars);
                        out.extend(vars.difference(bound_values).cloned());
                    }
                    collect_effect_vars(inner, bound_values, out);
                }
                Ty::App(f, a) => {
                    collect_effect_vars(f, bound_values, out);
                    collect_effect_vars(a, bound_values, out);
                }
                Ty::List(a)
                | Ty::Maybe(a)
                | Ty::Lazy(a)
                | Ty::Refined { base: a, .. }
                | Ty::Forall { body: a, .. } => collect_effect_vars(a, bound_values, out),
                Ty::Tuple(xs) => {
                    for x in xs {
                        collect_effect_vars(x, bound_values, out);
                    }
                }
                _ => {}
            }
        }
        for (name, scheme) in &top_level_schemes {
            let mut vars = BTreeSet::new();
            collect_effect_vars(&scheme.ty, &BTreeSet::new(), &mut vars);
            sites
                .function_effect_vars
                .insert(name.clone(), vars.into_iter().collect());
        }
    }
    for scheme in top_level_schemes.values_mut() {
        env.show_haskell_names(&mut scheme.ty);
        for arg in scheme.constraints.iter_mut().flat_map(|c| &mut c.args) {
            env.show_haskell_names(arg);
        }
    }
    for (_, ty) in local_types.values_mut() {
        env.show_haskell_names(ty);
    }

    TypeCheckArtifacts {
        case_scrutinee_types: all_case_scrutinees,
        fn_param_refinements,
        repl_expr_type,
        top_level_schemes,
        local_types,
        type_kinds,
        type_param_kinds,
        type_kind_schemes,
        class_kind_schemes,
    }
}

#[cfg(test)]
thread_local! {
    /// The solutions of the inference variables of each checked function group, for the
    /// unit test of Emet ADR 0076 I2.
    static META_SOLUTIONS: std::cell::RefCell<Vec<Ty>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct FunGroupCheckOutput {
    resolved_class_sites: ResolvedClassSites,
    case_scrutinees: BTreeMap<ByteRange, TypeExpr>,
    param_preds: Vec<Pred>,
    local_types: BTreeMap<ByteRange, (String, Ty)>,
    inferred_scheme: Option<Scheme>,
    inferred_ret: Option<String>,
    inferred_body_row: Option<EffRow>,
}

fn collect_function_refs_in_body(body: &EqBody, refs: &mut BTreeSet<String>) {
    match body {
        EqBody::Simple(expr) => collect_function_refs_in_expr(&expr.node, refs),
        EqBody::Guarded(branches) => {
            for branch in branches {
                if let crate::syntax::GuardCond::Expr(cond) = &branch.node.cond.node {
                    collect_function_refs_in_expr(&cond.node, refs);
                }
                collect_function_refs_in_expr(&branch.node.body.node, refs);
            }
        }
        EqBody::With {
            scrutinee,
            branches,
        } => {
            collect_function_refs_in_expr(&scrutinee.node, refs);
            for branch in branches {
                collect_function_refs_in_body(&branch.node.body, refs);
            }
        }
    }
}

fn collect_function_refs_in_expr(expr: &Expr, refs: &mut BTreeSet<String>) {
    match expr {
        Expr::Var(name) => {
            refs.insert(name.clone());
        }
        Expr::Tuple(items) | Expr::List(items) => {
            for item in items {
                collect_function_refs_in_expr(&item.node, refs);
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, value) in fields {
                collect_function_refs_in_expr(&value.node, refs);
            }
        }
        Expr::RecordUpdate { base, ops } => {
            collect_function_refs_in_expr(&base.node, refs);
            for op in ops {
                collect_function_refs_in_expr(&op.value.node, refs);
            }
        }
        Expr::FieldAccess { target, .. } | Expr::Neg(target) | Expr::Lazy(target) => {
            collect_function_refs_in_expr(&target.node, refs);
        }
        Expr::App(fun, arg) => {
            collect_function_refs_in_expr(&fun.node, refs);
            collect_function_refs_in_expr(&arg.node, refs);
        }
        Expr::BinOp { lhs, rhs, .. } => {
            collect_function_refs_in_expr(&lhs.node, refs);
            collect_function_refs_in_expr(&rhs.node, refs);
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            collect_function_refs_in_expr(&cond.node, refs);
            collect_function_refs_in_expr(&then_br.node, refs);
            collect_function_refs_in_expr(&else_br.node, refs);
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            collect_function_refs_in_expr(&scrutinee.node, refs);
            for branch in branches {
                collect_function_refs_in_body(&branch.node.body, refs);
            }
        }
        Expr::Assume { cond, body } => {
            collect_function_refs_in_expr(&cond.node, refs);
            collect_function_refs_in_expr(&body.node, refs);
        }
        Expr::Perform { args, .. } => {
            for arg in args {
                collect_function_refs_in_expr(&arg.node, refs);
            }
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            collect_function_refs_in_expr(&body.node, refs);
            for clause in return_clauses {
                collect_function_refs_in_expr(&clause.node.body.node, refs);
            }
            for clause in op_clauses {
                collect_function_refs_in_expr(&clause.node.body.node, refs);
            }
        }
        Expr::Lambda { body, .. } => collect_function_refs_in_expr(&body.node, refs),
        Expr::Qualified(path) => {
            if let Some(name) = path.last() {
                refs.insert(name.clone());
            }
        }
        Expr::Con(_)
        | Expr::Unit
        | Expr::Nat(_)
        | Expr::Rat(_)
        | Expr::Char(_)
        | Expr::String(_)
        | Expr::Symbol(_)
        | Expr::Resume => {}
    }
}

/// Only the arrow that executes a function's equations may infer an omitted row.
fn body_row_is_omitted(ty: &TypeExpr, arity: usize) -> bool {
    let mut current = strip_prenex_foralls(ty);
    while let TypeExpr::Constrained { ty, .. } = current {
        current = strip_prenex_foralls(&ty.node);
    }
    if arity == 0 {
        return !matches!(current, TypeExpr::EffectAnnotated { .. });
    }
    for index in 0..arity {
        match current {
            TypeExpr::Fun { effect, ret, .. } | TypeExpr::DepFun { effect, ret, .. } => {
                if index + 1 == arity {
                    return effect.is_none()
                        && !matches!(ret.node, TypeExpr::EffectAnnotated { .. });
                }
                current = &ret.node;
            }
            _ => return false,
        }
    }
    false
}

fn with_body_row(ty: Ty, arity: usize, row: EffRow) -> Ty {
    if arity == 0 {
        let value = match ty {
            Ty::Eff(_, inner) => *inner,
            value => value,
        };
        return if row.is_pure() {
            value
        } else {
            Ty::Eff(row, Box::new(value))
        };
    }
    match ty {
        Ty::Fun {
            multiplicity,
            param_name,
            param,
            effect,
            ret,
        } => Ty::Fun {
            multiplicity,
            param_name,
            param,
            effect: if arity == 1 { row.clone() } else { effect },
            ret: if arity == 1 {
                ret
            } else {
                Box::new(with_body_row(*ret, arity - 1, row))
            },
        },
        other => other,
    }
}

/// Return rigid variables from a checked signature to their source names before
/// storing the inferred row in the reusable scheme.
fn inferred_row_as_scheme(row: EffRow) -> EffRow {
    fn tail(value: RowTail) -> RowTail {
        match value {
            RowTail::Skolem { name, .. } => RowTail::Var(name),
            other => other,
        }
    }
    fn restore(value: Ty) -> Ty {
        match value {
            Ty::Skolem { name, .. } => Ty::Var(name),
            Ty::App(fun, arg) => Ty::App(Box::new(restore(*fun)), Box::new(restore(*arg))),
            Ty::Tuple(items) => Ty::Tuple(items.into_iter().map(restore).collect()),
            Ty::List(item) => Ty::List(Box::new(restore(*item))),
            Ty::Maybe(item) => Ty::Maybe(Box::new(restore(*item))),
            Ty::Lazy(item) => Ty::Lazy(Box::new(restore(*item))),
            Ty::SynApp { name, args } => Ty::SynApp {
                name,
                args: args.into_iter().map(restore).collect(),
            },
            Ty::Fun {
                multiplicity,
                param_name,
                param,
                effect,
                ret,
            } => Ty::Fun {
                multiplicity,
                param_name,
                param: Box::new(restore(*param)),
                effect: inferred_row_as_scheme(effect),
                ret: Box::new(restore(*ret)),
            },
            Ty::Eff(effect, value) => {
                Ty::Eff(inferred_row_as_scheme(effect), Box::new(restore(*value)))
            }
            Ty::Arith(op, lhs, rhs) => {
                Ty::Arith(op, Box::new(restore(*lhs)), Box::new(restore(*rhs)))
            }
            Ty::Refined { var, base, pred } => Ty::Refined {
                var,
                base: Box::new(restore(*base)),
                pred,
            },
            Ty::Forall { binders, body } => Ty::Forall {
                binders,
                body: Box::new(restore(*body)),
            },
            Ty::Lam { params, body } => Ty::Lam {
                params,
                body: Box::new(restore(*body)),
            },
            Ty::Row(row) => Ty::Row(inferred_row_as_scheme(row)),
            Ty::RecordRow(row) => Ty::RecordRow(RecordRow {
                fields: row
                    .fields
                    .into_iter()
                    .map(|(name, ty)| (name, restore(ty)))
                    .collect(),
                tail: tail(row.tail),
            }),
            other => other,
        }
    }
    EffRow {
        effects: row.effects.into_iter().map(restore).collect(),
        tail: tail(row.tail),
    }
}

/// The name of the generalized type variable with the index `idx`.
const GENERALIZED: &str = "__g";

fn generalized_var_name(idx: usize) -> String {
    format!("{GENERALIZED}{idx}")
}

fn normalize_display_ty(engine: &TypeEngine<'_>, ty: &Ty) -> Ty {
    let resolved = engine.resolve(ty);
    let mut metas = BTreeSet::new();
    let mut row_metas = BTreeSet::new();
    engine.collect_metas(&resolved, &mut metas);
    engine.collect_all_row_meta_ids(&resolved, &mut row_metas);
    let mut map = BTreeMap::new();
    for (idx, id) in metas.into_iter().enumerate() {
        let letter = char::from(b'a' + u8::try_from(idx % 26).unwrap_or(0));
        let vname = if idx < 26 {
            letter.to_string()
        } else {
            format!("{letter}{}", idx / 26)
        };
        map.insert(id, Ty::Var(vname));
    }
    let mut row_map = BTreeMap::new();
    for id in row_metas {
        row_map.insert(id, RowTail::Closed);
    }
    replace_metas_with_vars_and_rows(&resolved, &map, &row_map)
}

#[allow(clippy::too_many_arguments)]
fn check_fun_group_with_ambient_and_allowed(
    file: &str,
    source: &str,
    group: &[(&FunEq, ByteRange)],
    sig: Option<&Scheme>,
    env: &TypeEnv,
    bag: &mut DiagnosticBag,
    ambient_override: Option<EffRow>,
    infer_body_row: bool,
    allowed_effects: Option<&BTreeSet<String>>,
) -> FunGroupCheckOutput {
    let mut engine = TypeEngine::new(file, source, env, bag);
    let inferred_ambient = infer_body_row.then(|| EffRow {
        effects: Vec::new(),
        tail: engine.fresh_row_tail_meta(),
    });
    let function_name = group.first().map_or("", |(eq, _)| eq.name.as_str());
    let mut base_scope = ScopeEnv::new(&env.base.builtin_sigs, &env.builtin_sigs, &env.top_sigs);

    let rigid_sig_ty = match sig {
        Some(s) => engine.assume_signature(function_name, s).0,
        None => engine.fresh_meta(),
    };

    // Extract parameter refinement predicates from the signature (in source variable names)
    let sig_param_preds = sig.map_or_else(Vec::new, |s| collect_sig_param_preds(&s.ty));

    // 1. Collect `where` items
    let mut where_sigs: BTreeMap<String, Scheme> = BTreeMap::new();
    let mut where_sig_exprs: BTreeMap<String, TypeExpr> = BTreeMap::new();
    let mut where_zero_arg_spans: BTreeMap<String, ByteRange> = BTreeMap::new();
    let mut where_item_spans: Vec<(String, ByteRange)> = Vec::new();
    let mut where_eqs: Vec<(&FunEq, ByteRange)> = Vec::new();

    for (eq, _) in group {
        for wc in &eq.where_clauses {
            for item in &wc.node {
                match &item.node {
                    WhereItem::Sig { name, ty, .. } => {
                        // The kinds are checked by the engine's kind checker, which the
                        // inference variables share (Emet ADR 0078).
                        let mut vk = BTreeMap::new();
                        engine.kinds.begin_kind_scope();
                        if let Err((a, b)) = engine
                            .kinds
                            .check_signature_kind(file, source, ty, env, &mut vk, engine.bag)
                        {
                            engine.bag.push(Diagnostic::error(
                                DiagnosticCode::from_static("E02110"),
                                span_for(file, source, ty.span),
                                format!("signature for `{name}` must have kind `{b}`, found `{a}`"),
                            ));
                        }
                        let mut sc = signature_scheme(&engine.kinds, &ty.node, env, &vk);
                        sc.literals = Some(Arc::default());
                        where_sigs.insert(name.clone(), sc.clone());
                        where_sig_exprs.insert(name.clone(), ty.node.clone());
                        base_scope.insert(name.clone(), sc);
                        where_item_spans.push((name.clone(), item.span));
                    }
                    WhereItem::Eq(weq) => {
                        if weq.params.is_empty() {
                            where_zero_arg_spans
                                .entry(weq.name.clone())
                                .or_insert(item.span);
                        }
                        where_item_spans.push((weq.name.clone(), item.span));
                        where_eqs.push((weq, item.span));
                    }
                }
            }
        }
    }

    // A local function can have the name of a function outside, which has another type.
    let mut unsigned: BTreeSet<&str> = BTreeSet::new();
    for (weq, _) in &where_eqs {
        if !where_sigs.contains_key(&weq.name) && unsigned.insert(&weq.name) {
            let placeholder = engine.fresh_meta();
            base_scope.insert(
                weq.name.clone(),
                Scheme {
                    var_kinds: BTreeMap::new(),
                    kind_vars: Vec::new(),
                    constraints: Vec::new(),
                    ty: placeholder,
                    literals: None,
                },
            );
        }
    }

    // Group `where` equations by name so multi-equation local helpers work
    let mut where_grouped: Vec<(String, Vec<(&FunEq, ByteRange)>)> = Vec::new();
    for (weq, span) in &where_eqs {
        if let Some((_, list)) = where_grouped.iter_mut().find(|(n, _)| n == &weq.name) {
            list.push((*weq, *span));
        } else {
            where_grouped.push((weq.name.clone(), vec![(*weq, *span)]));
        }
    }

    let mut env_metas = BTreeSet::new();
    let mut env_row_metas = BTreeSet::new();
    if !where_grouped.is_empty() {
        for sc in base_scope.locals.values() {
            if ty_has_meta(&sc.ty) {
                engine.collect_metas(&sc.ty, &mut env_metas);
                engine.collect_all_row_meta_ids(&sc.ty, &mut env_row_metas);
            }
        }
        for sc in env.top_sigs.values() {
            if ty_has_meta(&sc.ty) {
                engine.collect_metas(&sc.ty, &mut env_metas);
                engine.collect_all_row_meta_ids(&sc.ty, &mut env_row_metas);
            }
        }
    }

    let mut where_refs_in_where: BTreeSet<String> = BTreeSet::new();
    let mut generalized: Vec<(String, BTreeMap<usize, Ty>)> = Vec::new();
    for (wname, weq_list) in &where_grouped {
        let mut inferred_fn: Option<joins::Equations<'_>> = None;
        let errors_before = engine.bag.error_count();
        let expected_scheme = where_sigs.get(wname).cloned();
        let expected_rigid = expected_scheme.as_ref().map(|s| {
            let (ty, vars) = engine.assume_signature(wname, s);
            engine.note_local_function(function_name, wname, Some(&vars));
            ty
        });
        let infer_local_row = expected_rigid.is_some()
            && weq_list.first().is_some_and(|(first, _)| {
                where_sig_exprs
                    .get(wname)
                    .is_some_and(|ty| body_row_is_omitted(ty, first.params.len()))
            });
        let local_ambient = infer_local_row.then(|| EffRow {
            effects: Vec::new(),
            tail: engine.fresh_row_tail_meta(),
        });
        if let (Some(w_sig_expr), Some((first_weq, _))) =
            (where_sig_exprs.get(wname), weq_list.first())
        {
            check_partial_app_effects(file, source, w_sig_expr, first_weq.params.len(), engine.bag);
        }

        for (weq, span) in weq_list {
            let mut local_scope = base_scope.clone();
            let mut local_assumptions = Vec::new();
            let mut local_eqs = BTreeMap::new();
            let (param_tys, w_ambient, ret_ty) = match &expected_rigid {
                Some(t) => {
                    let (ps, eff, r) = split_ty_fun_params_with_eff(t, weq.params.len());
                    (ps, eff, Some(r))
                }
                None => {
                    let ps: Vec<Ty> = (0..weq.params.len()).map(|_| engine.fresh_meta()).collect();
                    (ps, engine.fresh_row_meta(), None)
                }
            };
            for (idx, pat) in weq.params.iter().enumerate() {
                engine.bind_pattern(
                    &pat.node,
                    pat.span,
                    &param_tys[idx],
                    &mut local_scope,
                    &mut local_assumptions,
                    &mut local_eqs,
                );
            }
            let w_ambient = match &expected_rigid {
                Some(t) => bind_dep_effect_labels(t, &weq.params, &w_ambient, &mut local_scope),
                None => w_ambient,
            };
            // A binding without parameters whose signature has `forall` is generalized
            // explicitly, so evaluating it must be pure (Emet ADR 0076).
            let explicit_poly = weq.params.is_empty()
                && where_sig_exprs.get(wname).is_some_and(type_expr_has_forall);
            let w_ambient = if explicit_poly {
                engine.fresh_row_meta()
            } else {
                local_ambient.clone().unwrap_or(w_ambient)
            };
            let mut refs = BTreeSet::new();
            let body_ty = engine.check_eq_body(
                &weq.body,
                *span,
                ret_ty.as_ref(),
                &local_scope,
                &local_assumptions,
                &local_eqs,
                &mut refs,
                &w_ambient,
            );
            where_refs_in_where.extend(refs);
            if explicit_poly {
                engine.require_pure_evaluation(&w_ambient, *span);
            }
            if let Some(bt) = body_ty
                && expected_rigid.is_none()
            {
                let fn_ty = if param_tys.is_empty() {
                    let resolved_eff = engine.resolve_row(&w_ambient);
                    if resolved_eff.is_pure() {
                        bt
                    } else {
                        Ty::Eff(resolved_eff, Box::new(bt))
                    }
                } else {
                    let mut acc = bt;
                    for (idx, p) in param_tys.iter().enumerate().rev() {
                        let arrow_eff = if idx + 1 == param_tys.len() {
                            engine.resolve_row(&w_ambient)
                        } else {
                            EffRow::pure()
                        };
                        acc = Ty::Fun {
                            multiplicity: Multiplicity::Many,
                            param_name: None,
                            param: Box::new(engine.resolve(p)),
                            effect: arrow_eff,
                            ret: Box::new(acc),
                        };
                    }
                    acc
                };
                let inside = Known {
                    assumptions: &local_assumptions,
                    local_eqs: &local_eqs,
                };
                match &mut inferred_fn {
                    Some(prev) => engine.join_equation(prev, weq, &fn_ty, *span, inside),
                    None => inferred_fn = Some(joins::Equations::new(weq, fn_ty)),
                }
            }
        }

        if let (Some(row), Some(mut scheme), Some((first, _))) =
            (local_ambient, expected_scheme, weq_list.first())
        {
            let row = match normalize_display_ty(&engine, &Ty::Row(row)) {
                Ty::Row(row) => row,
                _ => unreachable!(),
            };
            scheme.ty = with_body_row(scheme.ty, first.params.len(), inferred_row_as_scheme(row));
            base_scope.insert(wname.clone(), scheme.clone());
            where_sigs.insert(wname.clone(), scheme);
        }

        if let Some(equations) = inferred_fn {
            engine.convert_equations(&equations);
            // An error in the function can be the reason of a mismatch with its uses.
            if engine.bag.error_count() == errors_before
                && let Some(placeholder) = base_scope.get(wname).map(|s| s.ty.clone())
            {
                engine.check_earlier_uses(&equations, &placeholder, weq_list[0].1);
            }
            let inf_ty = equations.ty;
            let gen_scheme = if weq_list.first().is_some_and(|(e, _)| e.params.is_empty()) {
                Scheme {
                    var_kinds: BTreeMap::new(),
                    kind_vars: Vec::new(),
                    constraints: Vec::new(),
                    ty: engine.resolve(&inf_ty),
                    literals: None,
                }
            } else {
                engine.resolve_projections(false);
                let id = format!("{}:{wname}", weq_list[0].1.start);
                engine.record_generalized_local(&id, wname, &inf_ty, &env_metas);
                let scheme = engine.generalize(&inf_ty, &env_metas, &env_row_metas);
                let vars = std::mem::take(&mut engine.generalized_vars);
                generalized.push((wname.clone(), vars));
                scheme
            };
            engine.note_local_function(function_name, wname, None);
            base_scope.insert(wname.clone(), gen_scheme);
        }
    }

    // A function may refer to one whose constraints were not known yet.
    for (wname, vars) in generalized {
        if let Some(mut scheme) = base_scope.get(&wname).cloned() {
            scheme.constraints = engine.comparison_constraints(&vars);
            base_scope.insert(wname, scheme);
        }
    }

    for (wname, wspan) in where_item_spans {
        if let Some(sc) = base_scope.get(&wname) {
            engine
                .recorded_local_tys
                .push((wspan, wname, sc.ty.clone()));
        }
    }

    // 2. Check each top-level equation in the group
    let mut referenced_vars: BTreeSet<String> = where_refs_in_where;
    let mut last_body_ty: Option<Ty> = None;
    let mut inferred_top_fn: Option<joins::Equations<'_>> = None;
    for (eq, span) in group {
        let mut eq_scope = base_scope.clone();
        let mut eq_assumptions = Vec::new();
        let mut eq_eqs = BTreeMap::new();

        let (mut param_tys, body_ambient, mut ret_ty) = if sig.is_some() {
            let (ps, eff, r) = split_ty_fun_params_with_eff(&rigid_sig_ty, eq.params.len());
            (ps, eff, Some(r))
        } else {
            let ps: Vec<Ty> = (0..eq.params.len()).map(|_| engine.fresh_meta()).collect();
            (
                ps,
                ambient_override.clone().unwrap_or_else(EffRow::pure),
                None,
            )
        };
        if sig.is_some() {
            let mut dep_skolem_map = BTreeMap::new();
            let mut cur = &rigid_sig_ty;
            for _ in 0..eq.params.len() {
                if let Ty::Fun {
                    param_name, ret, ..
                } = cur.unlazy()
                {
                    if let Some(pname) = param_name {
                        let sk = engine.fresh_skolem(pname, Kind::Star);
                        dep_skolem_map.insert(pname.clone(), sk);
                    }
                    cur = ret;
                } else {
                    break;
                }
            }
            if !dep_skolem_map.is_empty() {
                for pty in &mut param_tys {
                    *pty = subst_ty(pty, &dep_skolem_map);
                }
                if let Some(r) = ret_ty.as_mut() {
                    *r = subst_ty(r, &dep_skolem_map);
                }
            }
        }

        for (idx, pat) in eq.params.iter().enumerate() {
            let pty = param_tys
                .get(idx)
                .cloned()
                .unwrap_or_else(|| engine.fresh_meta());
            engine.bind_pattern(
                &pat.node,
                pat.span,
                &pty,
                &mut eq_scope,
                &mut eq_assumptions,
                &mut eq_eqs,
            );
            // If dependent parameter `(n :: T)` had a name and pattern is `Var(v)` with different name,
            // alias the index variable `n == v` (or replace `n` with `v` in `ret_ty`!)
        }

        let body_ambient = if sig.is_some() {
            bind_dep_effect_labels(&rigid_sig_ty, &eq.params, &body_ambient, &mut eq_scope)
        } else {
            body_ambient
        };
        let body_ambient = inferred_ambient.clone().unwrap_or(body_ambient);

        // Map dependent parameter names from signature into actual pattern var names when needed
        let adjusted_ret = ret_ty.map(|r| {
            let mut dep_map = BTreeMap::new();
            let sig_pnames = sig
                .map(|s| collect_dep_param_names(&s.ty, eq.params.len()))
                .unwrap_or_default();
            for (pname_opt, pat) in sig_pnames.into_iter().zip(eq.params.iter()) {
                if let Some(pname) = pname_opt
                    && let Pattern::Var(v) = &pat.node
                    && pname != *v
                {
                    dep_map.insert(pname, Ty::Var(v.clone()));
                }
            }
            let r_sub = if dep_map.is_empty() {
                r
            } else {
                subst_ty(&r, &dep_map)
            };
            subst_skolem(&r_sub, &eq_eqs)
        });

        let body_ty = engine.check_eq_body(
            &eq.body,
            *span,
            adjusted_ret.as_ref(),
            &eq_scope,
            &eq_assumptions,
            &eq_eqs,
            &mut referenced_vars,
            &body_ambient,
        );
        last_body_ty = body_ty.clone();
        if sig.is_none()
            && let Some(bt) = body_ty
        {
            let fn_ty = if param_tys.is_empty() {
                bt
            } else {
                let mut acc = bt;
                for p in param_tys.iter().rev() {
                    acc = Ty::Fun {
                        multiplicity: Multiplicity::Many,
                        param_name: None,
                        param: Box::new(engine.resolve(p)),
                        effect: EffRow::pure(),
                        ret: Box::new(acc),
                    };
                }
                acc
            };
            let inside = Known {
                assumptions: &eq_assumptions,
                local_eqs: &eq_eqs,
            };
            match &mut inferred_top_fn {
                Some(prev) => engine.join_equation(prev, eq, &fn_ty, *span, inside),
                None => inferred_top_fn = Some(joins::Equations::new(eq, fn_ty)),
            }
        }
    }

    if let Some(equations) = &inferred_top_fn {
        engine.convert_equations(equations);
    }
    let inferred_top_fn_ty = inferred_top_fn.map(|equations| equations.ty);

    // 3. Resolve deferred index obligations, class constraints, and default numeric ambiguities
    engine.resolve_projections(false);
    engine.resolve_pending_applications();
    engine.resolve_pending_indices();
    engine.note_number_classes();
    engine.resolve_projections(true);
    engine.resolve_class_constraints();
    if let Some(fn_ty) = &inferred_top_fn_ty {
        // The caller chooses the types left undecided in a function without a signature.
        let mut undecided = BTreeSet::new();
        engine.collect_metas(fn_ty, &mut undecided);
        engine.note_generalized(fn_ty, &undecided);
        let mut rows = BTreeSet::new();
        engine.collect_all_row_meta_ids(fn_ty, &mut rows);
        engine.generalized_rows.extend(rows);
    }
    engine.resolve_haskell_args();
    engine.resolved_class_sites.eager_args = engine.eager_haskell_args();
    engine.resolve_append_sites();
    engine.note_literal_refs();
    engine.resolved_class_sites.numbers =
        engine.finish_numbers(function_name, &rigid_sig_ty, group);

    // 3b. Higher-order QTT multiplicity & closure capture checks (ADR 0092)
    {
        let qtt_cx = QttCheckCx {
            file,
            source,
            top_sigs: None,
            env: Some(env),
            where_sigs: Some(&where_sigs),
            lambda_param_mults: &engine.lambda_param_mults,
            app_arg_mults: &engine.app_arg_mults,
            erased_code: "E02124",
            linear_code: "E02124",
            check_closures: true,
        };
        for (wname, weq_list) in &where_grouped {
            if let Some(w_sig_expr) = where_sig_exprs.get(wname) {
                check_qtt_group_with_cx(&qtt_cx, w_sig_expr, weq_list, engine.bag);
            } else {
                let empty_env = BTreeMap::new();
                for (weq, _) in weq_list {
                    let _ = qtt_usage_eq_body(&weq.body, false, &empty_env, &qtt_cx, engine.bag);
                }
            }
        }
        let top_mults = sig
            .map(|s| extract_ty_param_multiplicities(&s.ty))
            .unwrap_or_default();
        for (eq, _) in group {
            let mut eq_qtt_env = BTreeMap::new();
            for (idx, pat) in eq.params.iter().enumerate() {
                let mult = top_mults.get(idx).copied().unwrap_or(Multiplicity::Many);
                if mult != Multiplicity::Many {
                    qtt_bind_pattern(
                        &pat.node,
                        QttVar {
                            mult,
                            check_self: false,
                        },
                        &mut eq_qtt_env,
                    );
                }
            }
            let _ = qtt_usage_eq_body(&eq.body, false, &eq_qtt_env, &qtt_cx, engine.bag);
        }
    }

    if let Some(allowed) = allowed_effects {
        let mut emitted: BTreeSet<(usize, usize, String)> = BTreeSet::new();
        for (site_span, row, locally_handled) in &engine.effect_sites {
            let resolved_row = engine.resolve_row(row);
            for eff_ty in &resolved_row.effects {
                if let Some(eff_name) = head_con_name(eff_ty)
                    && !allowed.contains(&eff_name)
                    && !locally_handled.contains(&eff_name)
                    && emitted.insert((site_span.start, site_span.end, eff_name.clone()))
                {
                    engine.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E04010"),
                        span_for(file, source, *site_span),
                        format!("effect `{eff_name}` is not permitted by `allowed_effects` policy"),
                    ));
                }
            }
        }
        if sig.is_none()
            && let Some(ref raw_fn) = inferred_top_fn_ty
        {
            let resolved_fn = engine.resolve(raw_fn);
            let fallback_span = group.first().map_or(ByteRange::new(0, 0), |(_, s)| *s);
            let mut found = BTreeSet::new();
            collect_concrete_effects_in_ty(&resolved_fn, &mut found);
            for eff_name in found {
                if !allowed.contains(&eff_name)
                    && !engine.all_handled_effects.contains(&eff_name)
                    && emitted.insert((fallback_span.start, fallback_span.end, eff_name.clone()))
                {
                    engine.bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E04010"),
                        span_for(file, source, fallback_span),
                        format!("effect `{eff_name}` is not permitted by `allowed_effects` policy"),
                    ));
                }
            }
        }
    }

    let named_effect_metas: BTreeMap<usize, Ty> = engine
        .named_metas
        .iter()
        .map(|(id, name)| (*id, Ty::Var(name.clone())))
        .collect();
    for (span, ty) in std::mem::take(&mut engine.pending_effect_labels) {
        let resolved = engine.resolve(&ty);
        let resolved =
            replace_metas_with_vars_and_rows(&resolved, &named_effect_metas, &BTreeMap::new());
        let resolved = normalize_display_ty(&engine, &resolved);
        engine
            .resolved_class_sites
            .effect_labels
            .insert(span, resolved);
    }
    let recorded = std::mem::take(&mut engine.recorded_local_tys);
    let mut local_types = BTreeMap::new();
    for (span, name, raw_ty) in recorded {
        let normalized = normalize_display_ty(&engine, &raw_ty);
        local_types.insert(span, (name, normalized));
    }

    let inferred_scheme = if sig.is_none() {
        inferred_top_fn_ty.map(|raw_fn| Scheme {
            var_kinds: BTreeMap::new(),
            kind_vars: Vec::new(),
            constraints: Vec::new(),
            ty: normalize_display_ty(&engine, &raw_fn),
            literals: None,
        })
    } else {
        None
    };
    let inferred_body_row =
        inferred_ambient.map(|row| match normalize_display_ty(&engine, &Ty::Row(row)) {
            Ty::Row(row) => inferred_row_as_scheme(row),
            _ => unreachable!(),
        });

    // 4. Notice for unused 0-arg `where` bindings (E02109)
    for (wname, wspan) in where_zero_arg_spans {
        if !referenced_vars.contains(&wname) {
            engine.bag.push(Diagnostic::notice(
                DiagnosticCode::from_static("E02109"),
                span_for(file, source, wspan),
                format!("unused `where` binding `{wname}`"),
            ));
        }
    }

    #[cfg(test)]
    META_SOLUTIONS.with(|m| {
        m.borrow_mut()
            .extend(engine.metas.iter().flatten().map(|t| engine.resolve(t)));
    });

    // The kind variables left unsolved are in no generalized type: they become `*` (Emet
    // ADR 0078).
    engine.kinds.default_unsolved_to_star();
    let resolved_ret_str = last_body_ty.map(|t| engine.resolve(&t).to_string());
    FunGroupCheckOutput {
        resolved_class_sites: engine.resolved_class_sites,
        case_scrutinees: engine.case_scrutinees,
        param_preds: sig_param_preds,
        local_types,
        inferred_scheme,
        inferred_ret: resolved_ret_str,
        inferred_body_row,
    }
}

fn extract_field_chain_ty<'a>(
    target: &'a Expr,
    last_field: &'a str,
) -> Option<(&'a str, Vec<&'a str>)> {
    let mut segs = vec![last_field];
    let mut cur = target;
    while let Expr::FieldAccess {
        target: inner,
        field,
    } = cur
    {
        segs.push(field.as_str());
        cur = &inner.node;
    }
    if let Expr::Var(root) = cur {
        segs.reverse();
        Some((root.as_str(), segs))
    } else {
        None
    }
}

fn attach_required_effect(ty: Ty, arity: usize, req_eff: &str) -> Ty {
    fn add_eff_to_row(mut row: EffRow, req_eff: &str) -> EffRow {
        let already = row
            .effects
            .iter()
            .any(|e| head_con_name(e).as_deref() == Some(req_eff));
        if !already {
            row.effects.push(Ty::Con(req_eff.to_owned()));
        }
        row
    }

    fn walk_arrow(ty: Ty, remaining: usize, req_eff: &str) -> Ty {
        match ty {
            Ty::Fun {
                multiplicity,
                param_name,
                param,
                effect,
                ret,
            } => {
                if remaining <= 1 || !matches!(ret.as_ref(), Ty::Fun { .. }) {
                    Ty::Fun {
                        multiplicity,
                        param_name,
                        param,
                        effect: add_eff_to_row(effect, req_eff),
                        ret,
                    }
                } else {
                    Ty::Fun {
                        multiplicity,
                        param_name,
                        param,
                        effect,
                        ret: Box::new(walk_arrow(*ret, remaining - 1, req_eff)),
                    }
                }
            }
            other => other,
        }
    }

    if arity == 0 {
        match ty {
            Ty::Eff(row, inner) => Ty::Eff(add_eff_to_row(row, req_eff), inner),
            other => Ty::Eff(
                EffRow {
                    effects: vec![Ty::Con(req_eff.to_owned())],
                    tail: RowTail::Closed,
                },
                Box::new(other),
            ),
        }
    } else {
        walk_arrow(ty, arity, req_eff)
    }
}

fn collect_concrete_effects_in_ty(ty: &Ty, out: &mut BTreeSet<String>) {
    match ty {
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) => collect_concrete_effects_in_ty(a, out),
        Ty::Tuple(xs) => {
            for x in xs {
                collect_concrete_effects_in_ty(x, out);
            }
        }
        Ty::Fun {
            param, effect, ret, ..
        } => {
            collect_concrete_effects_in_ty(param, out);
            for e in &effect.effects {
                if let Some(name) = head_con_name(e) {
                    out.insert(name);
                }
            }
            collect_concrete_effects_in_ty(ret, out);
        }
        Ty::Eff(row, inner) => {
            for e in &row.effects {
                if let Some(name) = head_con_name(e) {
                    out.insert(name);
                }
            }
            collect_concrete_effects_in_ty(inner, out);
        }
        Ty::App(f, a) => {
            collect_concrete_effects_in_ty(f, out);
            collect_concrete_effects_in_ty(a, out);
        }
        Ty::Refined { base, .. } => collect_concrete_effects_in_ty(base, out),
        _ => {}
    }
}

fn check_ty_allowed_effects(
    file: &str,
    source: &str,
    span: ByteRange,
    ty: &Ty,
    allowed: &BTreeSet<String>,
    bag: &mut DiagnosticBag,
) {
    let mut found = BTreeSet::new();
    collect_concrete_effects_in_ty(ty, &mut found);
    for eff_name in found {
        if !allowed.contains(&eff_name) {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E04010"),
                span_for(file, source, span),
                format!("effect `{eff_name}` is not permitted by `allowed_effects` policy"),
            ));
        }
    }
}

fn external_ctor_spec(
    name: &str,
    field_names: Option<Vec<String>>,
    field_types: &[Ty],
    ret_type: &Ty,
    in_scope: bool,
) -> ExternalCtorSpec {
    ExternalCtorSpec {
        name: name.to_owned(),
        field_names,
        arg_types: field_types
            .iter()
            .map(|t| ty_to_type_expr(t).unwrap_or_else(|| TypeExpr::Var("_".to_owned())))
            .collect(),
        ret_type: ty_to_type_expr(ret_type),
        in_scope,
    }
}

/// The type `name` applied to its own parameters.
fn applied_to_params(name: &str, params: &[(String, Kind)]) -> Ty {
    params.iter().fold(Ty::Con(name.to_owned()), |ty, (p, _)| {
        Ty::App(Box::new(ty), Box::new(Ty::Var(p.clone())))
    })
}

/// The cases of the Haskell type `type_name`. They do not depend on what `env` imports (Emet
/// ADR 0151).
fn haskell_data_spec(env: &TypeEnv, type_name: String) -> ExternalDataSpec {
    let Some(data) = env.haskell_types.data(&type_name) else {
        return ExternalDataSpec {
            type_name,
            type_param_count: 0,
            ctors: Vec::new(),
            nonneg_indices: BTreeSet::new(),
            is_gadt: false,
            needs_wildcard: true,
        };
    };
    let plain_ret = applied_to_params(&type_name, &data.params);
    let ctors = data
        .constructors
        .iter()
        .map(|c| {
            external_ctor_spec(
                &c.name,
                (!c.fields.is_empty()).then(|| c.fields.clone()),
                &c.emet_field_tys,
                &c.emet_ret_ty,
                env.ctors
                    .get(&c.name)
                    .is_some_and(|def| def.type_name == type_name),
            )
        })
        .collect();
    ExternalDataSpec {
        type_param_count: data.params.len(),
        ctors,
        nonneg_indices: BTreeSet::new(),
        is_gadt: data.constructors.iter().any(|c| c.emet_ret_ty != plain_ret),
        needs_wildcard: data.needs_wildcard,
        type_name,
    }
}

/// The data types that are not declared in `module`. Those of Haskell are the ones of the
/// constructors in scope and of the `scrutinees`.
fn build_external_data_specs(
    env: &TypeEnv,
    module: &Module,
    scrutinees: &BTreeMap<ByteRange, TypeExpr>,
) -> Vec<ExternalDataSpec> {
    let mut local_data: BTreeSet<String> = BTreeSet::new();
    for decl in &module.decls {
        if let Decl::Data { name, .. } = &decl.node {
            local_data.insert(name.clone());
        }
    }
    let builtin_registered = [
        "Unit", "Bool", "Maybe", "List", "Nat", "Int", "Rat", "Char", "String", "Symbol",
    ];
    let mut grouped: BTreeMap<String, Vec<ExternalCtorSpec>> = BTreeMap::new();
    let mut gadt_flags: BTreeMap<String, bool> = BTreeMap::new();
    let mut haskell: BTreeSet<String> = scrutinees
        .values()
        .filter_map(head_type_name)
        .filter(|name| env.is_haskell_con(name))
        .collect();

    for (cname, cdef) in env.iter_ctors() {
        if env.is_haskell_con(&cdef.type_name) {
            haskell.insert(cdef.type_name.clone());
            continue;
        }
        if local_data.contains(&cdef.type_name)
            || builtin_registered.contains(&cdef.type_name.as_str())
        {
            continue;
        }
        let is_non_trivial_ret = env.get_type(&cdef.type_name).is_some_and(|dinfo| {
            cdef.ret_type != applied_to_params(&cdef.type_name, &dinfo.params)
                || !dinfo.nonneg_indices.is_empty()
        });
        if is_non_trivial_ret {
            gadt_flags.insert(cdef.type_name.clone(), true);
        }
        grouped
            .entry(cdef.type_name.clone())
            .or_default()
            .push(external_ctor_spec(
                cname,
                cdef.field_names.clone(),
                &cdef.field_types,
                &cdef.ret_type,
                true,
            ));
    }

    let mut specs: Vec<ExternalDataSpec> = grouped
        .into_iter()
        .map(|(type_name, ctors)| {
            let dinfo = env.get_type(&type_name);
            let type_param_count = dinfo.map_or(0, |d| d.params.len());
            let nonneg_indices = dinfo.map(|d| d.nonneg_indices.clone()).unwrap_or_default();
            let is_gadt = gadt_flags.get(&type_name).copied().unwrap_or(false);
            ExternalDataSpec {
                type_name,
                type_param_count,
                ctors,
                nonneg_indices,
                is_gadt,
                needs_wildcard: false,
            }
        })
        .collect();

    for type_name in &env.empty_adts {
        if local_data.contains(type_name)
            || builtin_registered.contains(&type_name.as_str())
            || specs.iter().any(|s| &s.type_name == type_name)
        {
            continue;
        }
        let dinfo = env.get_type(type_name);
        let type_param_count = dinfo.map_or(0, |d| d.params.len());
        let nonneg_indices = dinfo.map(|d| d.nonneg_indices.clone()).unwrap_or_default();
        specs.push(ExternalDataSpec {
            type_name: type_name.clone(),
            type_param_count,
            ctors: Vec::new(),
            nonneg_indices,
            is_gadt: false,
            needs_wildcard: false,
        });
    }

    specs.extend(haskell.into_iter().map(|name| haskell_data_spec(env, name)));
    specs
}

fn build_arrow_kind(params: &[(String, Kind)]) -> Kind {
    let mut k = Kind::Star;
    for (_, pk) in params.iter().rev() {
        k = Kind::Arrow(Box::new(pk.clone()), Box::new(k));
    }
    k
}

/// `T p1 .. pn` for the `data` declaration `T` and its parameters; a parameter of kind
/// `Row` (one of `row_params`) is the row `<|p>` (Emet ADR 0077).
fn build_data_ret_ty(name: &str, params: &[TypeParam], row_params: &BTreeSet<String>) -> Ty {
    let mut ty = Ty::Con(name.to_owned());
    for p in params {
        let arg = if row_params.contains(&p.name) {
            Ty::row_var(&p.name)
        } else {
            Ty::Var(p.name.clone())
        };
        ty = Ty::App(Box::new(ty), Box::new(arg));
    }
    ty
}

fn split_fun_ty(ty: &Ty) -> (Vec<Ty>, Ty) {
    let mut fields = Vec::new();
    let mut cur = ty.clone();
    while let Ty::Fun { param, ret, .. } = cur {
        fields.push(*param);
        cur = *ret;
    }
    (fields, cur)
}

fn ty_fun_arity(ty: &Ty) -> usize {
    match ty.unlazy() {
        Ty::Eff(_, inner) => ty_fun_arity(inner),
        Ty::Fun { ret, .. } => 1 + ty_fun_arity(ret),
        _ => 0,
    }
}

fn split_ty_fun_params_with_eff(ty: &Ty, count: usize) -> (Vec<Ty>, EffRow, Ty) {
    let mut params = Vec::with_capacity(count);
    let mut cur = ty.unlazy().clone();
    let mut eff = EffRow::pure();
    if let Ty::Eff(lead_eff, inner) = cur {
        if count == 0 {
            eff = lead_eff;
        }
        cur = *inner;
    }
    for idx in 0..count {
        if let Ty::Fun {
            param, effect, ret, ..
        } = cur
        {
            params.push(*param);
            if idx + 1 == count {
                eff = effect;
            }
            cur = *ret;
            if idx + 1 == count
                && let Ty::Eff(ret_eff, inner) = cur
            {
                for e in ret_eff.effects {
                    if !eff.effects.contains(&e) {
                        eff.effects.push(e);
                    }
                }
                if eff.tail == RowTail::Closed {
                    eff.tail = ret_eff.tail;
                }
                cur = *inner;
            }
        } else {
            break;
        }
    }
    (params, eff, cur)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QttUsage {
    Zero,
    One,
    Many,
    Inconsistent,
}

impl QttUsage {
    fn add(self, other: Self) -> Self {
        match (self, other) {
            (Self::Zero, x) | (x, Self::Zero) => x,
            (Self::Inconsistent, _) | (_, Self::Inconsistent) => Self::Inconsistent,
            _ => Self::Many,
        }
    }

    fn join_branch(self, other: Self) -> Self {
        if self == other {
            self
        } else if self == Self::Zero || other == Self::Zero {
            Self::Inconsistent
        } else {
            Self::Many
        }
    }
}

fn extract_param_multiplicities(mut ty: &TypeExpr) -> Vec<Multiplicity> {
    let mut out = Vec::new();
    loop {
        match ty {
            TypeExpr::Forall { ty: inner, .. }
            | TypeExpr::Constrained { ty: inner, .. }
            | TypeExpr::EffectAnnotated { ty: inner, .. } => ty = &inner.node,
            TypeExpr::Fun {
                multiplicity, ret, ..
            }
            | TypeExpr::DepFun {
                multiplicity, ret, ..
            } => {
                out.push(*multiplicity);
                ty = &ret.node;
            }
            _ => break,
        }
    }
    out
}

fn extract_ty_param_multiplicities(mut ty: &Ty) -> Vec<Multiplicity> {
    let mut out = Vec::new();
    loop {
        match ty.unlazy() {
            Ty::Forall { body, .. } | Ty::Eff(_, body) => ty = body,
            Ty::Fun {
                multiplicity, ret, ..
            } => {
                out.push(*multiplicity);
                ty = ret;
            }
            _ => break,
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct QttVar {
    mult: Multiplicity,
    check_self: bool,
}

struct QttCheckCx<'a> {
    file: &'a str,
    source: &'a str,
    top_sigs: Option<&'a BTreeMap<String, (TypeExpr, ByteRange)>>,
    env: Option<&'a TypeEnv>,
    where_sigs: Option<&'a BTreeMap<String, Scheme>>,
    lambda_param_mults: &'a BTreeMap<usize, Vec<Multiplicity>>,
    app_arg_mults: &'a BTreeMap<usize, Multiplicity>,
    erased_code: &'static str,
    linear_code: &'static str,
    check_closures: bool,
}

impl QttCheckCx<'_> {
    fn callee_mults(&self, name: &str) -> Vec<Multiplicity> {
        if let Some(ws) = self.where_sigs
            && let Some(sc) = ws.get(name)
        {
            return extract_ty_param_multiplicities(&sc.ty);
        }
        if let Some(ts) = self.top_sigs
            && let Some((ty, _)) = ts.get(name)
        {
            return extract_param_multiplicities(ty);
        }
        if let Some(env) = self.env
            && let Some(sc) = env.top_sigs.get(name)
        {
            return extract_ty_param_multiplicities(&sc.ty);
        }
        Vec::new()
    }
}

fn pat_has_wildcard(pat: &Pattern) -> bool {
    match pat {
        Pattern::Wildcard => true,
        Pattern::Lazy(inner) => pat_has_wildcard(&inner.node),
        Pattern::Tuple(ps)
        | Pattern::List(ps)
        | Pattern::Con { args: ps, .. }
        | Pattern::Or(ps) => ps.iter().any(|p| pat_has_wildcard(&p.node)),
        Pattern::Cons(h, t) => pat_has_wildcard(&h.node) || pat_has_wildcard(&t.node),
        Pattern::Record { fields, .. } | Pattern::AnonRecord { fields, .. } => {
            fields.iter().any(|(_, p)| pat_has_wildcard(&p.node))
        }
        _ => false,
    }
}

fn qtt_bind_pattern<V: Copy>(pat: &Pattern, val: V, env: &mut BTreeMap<String, V>) {
    match pat {
        Pattern::Var(name) => {
            env.insert(name.clone(), val);
        }
        Pattern::Lazy(inner) => qtt_bind_pattern(&inner.node, val, env),
        Pattern::Tuple(ps) | Pattern::List(ps) | Pattern::Con { args: ps, .. } => {
            for p in ps {
                qtt_bind_pattern(&p.node, val, env);
            }
        }
        Pattern::Cons(h, t) => {
            qtt_bind_pattern(&h.node, val, env);
            qtt_bind_pattern(&t.node, val, env);
        }
        Pattern::Record { fields, .. } => {
            for (_, p) in fields {
                qtt_bind_pattern(&p.node, val, env);
            }
        }
        Pattern::AnonRecord { fields, rest } => {
            for (_, p) in fields {
                qtt_bind_pattern(&p.node, val, env);
            }
            if let Some(rest_name) = rest {
                env.insert(rest_name.clone(), val);
            }
        }
        Pattern::Or(ps) => {
            for p in ps {
                qtt_bind_pattern(&p.node, val, env);
            }
        }
        Pattern::Wildcard
        | Pattern::Unit
        | Pattern::Bool(_)
        | Pattern::Nat(_)
        | Pattern::NegNat(_)
        | Pattern::Rat(_)
        | Pattern::NegRat(_)
        | Pattern::Char(_)
        | Pattern::String(_)
        | Pattern::Symbol(_) => {}
    }
}

fn qtt_add_maps(
    a: BTreeMap<String, QttUsage>,
    b: BTreeMap<String, QttUsage>,
) -> BTreeMap<String, QttUsage> {
    let mut out = a;
    for (k, v) in b {
        let next = out.get(&k).copied().unwrap_or(QttUsage::Zero).add(v);
        out.insert(k, next);
    }
    out
}

fn qtt_join_branches(branches: Vec<BTreeMap<String, QttUsage>>) -> BTreeMap<String, QttUsage> {
    let Some((first, rest)) = branches.split_first() else {
        return BTreeMap::new();
    };
    let mut keys: BTreeSet<String> = first.keys().cloned().collect();
    for b in rest {
        keys.extend(b.keys().cloned());
    }
    let mut out = BTreeMap::new();
    for k in keys {
        let mut acc = first.get(&k).copied().unwrap_or(QttUsage::Zero);
        for b in rest {
            let u = b.get(&k).copied().unwrap_or(QttUsage::Zero);
            acc = acc.join_branch(u);
        }
        out.insert(k, acc);
    }
    out
}

fn qtt_collect_pat_vars(pat: &Pattern, out: &mut BTreeSet<String>) {
    match pat {
        Pattern::Var(v) => {
            out.insert(v.clone());
        }
        Pattern::Lazy(inner) => qtt_collect_pat_vars(&inner.node, out),
        Pattern::Tuple(ps)
        | Pattern::List(ps)
        | Pattern::Con { args: ps, .. }
        | Pattern::Or(ps) => {
            for p in ps {
                qtt_collect_pat_vars(&p.node, out);
            }
        }
        Pattern::Cons(h, t) => {
            qtt_collect_pat_vars(&h.node, out);
            qtt_collect_pat_vars(&t.node, out);
        }
        Pattern::Record { fields, .. } => {
            for (_, p) in fields {
                qtt_collect_pat_vars(&p.node, out);
            }
        }
        Pattern::AnonRecord { fields, rest } => {
            for (_, p) in fields {
                qtt_collect_pat_vars(&p.node, out);
            }
            if let Some(rest_name) = rest {
                out.insert(rest_name.clone());
            }
        }
        _ => {}
    }
}

fn qtt_emit_linear_error(
    cx: &QttCheckCx<'_>,
    code: &'static str,
    span: ByteRange,
    var_name: &str,
    usage: QttUsage,
    bag: &mut DiagnosticBag,
) {
    let msg = match usage {
        QttUsage::Zero => format!("linear (`1`-multiplicity) variable `{var_name}` is never used"),
        QttUsage::Many => {
            format!("linear (`1`-multiplicity) variable `{var_name}` is used more than once")
        }
        QttUsage::Inconsistent => format!(
            "linear (`1`-multiplicity) variable `{var_name}` is not used consistently across all branches"
        ),
        QttUsage::One => return,
    };
    bag.push(Diagnostic::error(
        DiagnosticCode::from_static(code),
        span_for(cx.file, cx.source, span),
        msg,
    ));
}

fn qtt_check_param_pattern(
    cx: &QttCheckCx<'_>,
    pat: &Spanned<Pattern>,
    mult: Multiplicity,
    bag: &mut DiagnosticBag,
) {
    if mult == Multiplicity::Zero && !matches!(pat.node, Pattern::Var(_) | Pattern::Wildcard) {
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static(cx.erased_code),
            span_for(cx.file, cx.source, pat.span),
            "cannot pattern match on erased (`0`-multiplicity) parameter",
        ));
    } else if mult == Multiplicity::One && pat_has_wildcard(&pat.node) {
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static(cx.linear_code),
            span_for(cx.file, cx.source, pat.span),
            "linear (`1`-multiplicity) parameter cannot be discarded with `_`",
        ));
    }
}

fn qtt_usage_expr(
    expr: &Expr,
    span: ByteRange,
    erased: bool,
    immediate_apps_left: usize,
    env: &BTreeMap<String, QttVar>,
    cx: &QttCheckCx<'_>,
    bag: &mut DiagnosticBag,
) -> BTreeMap<String, QttUsage> {
    match expr {
        Expr::Var(name) => {
            let mut out = BTreeMap::new();
            if !erased && let Some(&qv) = env.get(name) {
                if qv.mult == Multiplicity::Zero && qv.check_self {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static(cx.erased_code),
                        span_for(cx.file, cx.source, span),
                        format!(
                            "erased (`0`-multiplicity) variable `{name}` cannot be used at runtime"
                        ),
                    ));
                }
                out.insert(name.clone(), QttUsage::One);
            }
            out
        }
        Expr::Neg(e) | Expr::Lazy(e) | Expr::FieldAccess { target: e, .. } => {
            qtt_usage_expr(&e.node, e.span, erased, 0, env, cx, bag)
        }
        Expr::Tuple(xs) | Expr::List(xs) => {
            let mut out = BTreeMap::new();
            for x in xs {
                let u = qtt_usage_expr(&x.node, x.span, erased, 0, env, cx, bag);
                out = qtt_add_maps(out, u);
            }
            out
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            let mut out = BTreeMap::new();
            for (_, x) in fields {
                let u = qtt_usage_expr(&x.node, x.span, erased, 0, env, cx, bag);
                out = qtt_add_maps(out, u);
            }
            out
        }
        Expr::RecordUpdate { base, ops } => {
            let mut out = qtt_usage_expr(&base.node, base.span, erased, 0, env, cx, bag);
            for op in ops {
                let u = qtt_usage_expr(&op.value.node, op.value.span, erased, 0, env, cx, bag);
                out = qtt_add_maps(out, u);
            }
            out
        }
        Expr::BinOp { lhs, rhs, .. } => {
            let ul = qtt_usage_expr(&lhs.node, lhs.span, erased, 0, env, cx, bag);
            let ur = qtt_usage_expr(&rhs.node, rhs.span, erased, 0, env, cx, bag);
            qtt_add_maps(ul, ur)
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            let uc = qtt_usage_expr(&cond.node, cond.span, erased, 0, env, cx, bag);
            let ut = qtt_usage_expr(&then_br.node, then_br.span, erased, 0, env, cx, bag);
            let ue = qtt_usage_expr(&else_br.node, else_br.span, erased, 0, env, cx, bag);
            qtt_add_maps(uc, qtt_join_branches(vec![ut, ue]))
        }
        Expr::App(_, _) => {
            let mut args = Vec::new();
            let mut head = expr;
            let mut head_span = span;
            while let Expr::App(f, a) = head {
                args.push(a.as_ref());
                head = &f.node;
                head_span = f.span;
            }
            args.reverse();
            let mut out = qtt_usage_expr(head, head_span, erased, args.len(), env, cx, bag);
            let callee_mults = if let Expr::Var(fname) = head {
                cx.callee_mults(fname)
            } else {
                Vec::new()
            };
            for (idx, a) in args.iter().enumerate() {
                let arg_id = (&raw const a.node) as usize;
                let arg_mult = cx
                    .app_arg_mults
                    .get(&arg_id)
                    .copied()
                    .or_else(|| callee_mults.get(idx).copied())
                    .unwrap_or(Multiplicity::Many);
                let arg_erased = erased || arg_mult == Multiplicity::Zero;
                let ua = qtt_usage_expr(&a.node, a.span, arg_erased, 0, env, cx, bag);
                if !arg_erased {
                    out = qtt_add_maps(out, ua);
                }
            }
            out
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            let us = qtt_usage_expr(&scrutinee.node, scrutinee.span, erased, 0, env, cx, bag);
            let mut b_maps = Vec::with_capacity(branches.len());
            for b in branches {
                let mut shadowed = env.clone();
                let mut bound = BTreeSet::new();
                qtt_collect_pat_vars(&b.node.pat.node, &mut bound);
                for v in bound {
                    shadowed.remove(&v);
                }
                b_maps.push(qtt_usage_eq_body(&b.node.body, erased, &shadowed, cx, bag));
            }
            qtt_add_maps(us, qtt_join_branches(b_maps))
        }
        Expr::Lambda { params, body } => {
            let expr_id = (&raw const *expr) as usize;
            let param_mults = cx.lambda_param_mults.get(&expr_id);
            let mut lambda_env = env.clone();
            let mut local_bindings: BTreeMap<String, Multiplicity> = BTreeMap::new();
            let mut shadowed_names = BTreeSet::new();
            for p in params {
                qtt_collect_pat_vars(&p.node, &mut shadowed_names);
            }
            for v in &shadowed_names {
                lambda_env.remove(v);
            }
            for (idx, p) in params.iter().enumerate() {
                let mult = param_mults
                    .and_then(|ms| ms.get(idx).copied())
                    .unwrap_or(Multiplicity::Many);
                if mult != Multiplicity::Many && !erased {
                    qtt_check_param_pattern(cx, p, mult, bag);
                    qtt_bind_pattern(&p.node, mult, &mut local_bindings);
                    qtt_bind_pattern(
                        &p.node,
                        QttVar {
                            mult,
                            check_self: true,
                        },
                        &mut lambda_env,
                    );
                }
            }
            let next_immediate = if immediate_apps_left >= params.len()
                && matches!(body.node, Expr::Lambda { .. })
            {
                immediate_apps_left - params.len()
            } else {
                0
            };
            let mut body_usages = qtt_usage_expr(
                &body.node,
                body.span,
                erased,
                next_immediate,
                &lambda_env,
                cx,
                bag,
            );
            for (var_name, mult) in &local_bindings {
                let u = body_usages.remove(var_name).unwrap_or(QttUsage::Zero);
                if *mult == Multiplicity::One && !erased {
                    qtt_emit_linear_error(cx, "E02124", span, var_name, u, bag);
                }
            }
            for v in &shadowed_names {
                body_usages.remove(v);
            }
            let single_use = immediate_apps_left >= params.len()
                || cx.app_arg_mults.get(&expr_id) == Some(&Multiplicity::One);
            if !erased && cx.check_closures && !single_use {
                for (var_name, usage) in &body_usages {
                    if *usage != QttUsage::Zero
                        && env
                            .get(var_name)
                            .is_some_and(|qv| qv.mult == Multiplicity::One)
                    {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02125"),
                            span_for(cx.file, cx.source, span),
                            format!(
                                "linear (`1`-multiplicity) variable `{var_name}` cannot be captured by a non-linear closure"
                            ),
                        ));
                    }
                }
            }
            body_usages
        }
        Expr::Assume { body, .. } => qtt_usage_expr(&body.node, body.span, erased, 0, env, cx, bag),
        Expr::Perform { args, .. } => {
            let mut out = BTreeMap::new();
            for a in args {
                let u = qtt_usage_expr(&a.node, a.span, erased, 0, env, cx, bag);
                out = qtt_add_maps(out, u);
            }
            out
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            let mut out = qtt_usage_expr(&body.node, body.span, erased, 0, env, cx, bag);
            for rc in return_clauses {
                let mut shadowed = env.clone();
                let mut bound = BTreeSet::new();
                qtt_collect_pat_vars(&rc.node.pat.node, &mut bound);
                for v in bound {
                    shadowed.remove(&v);
                }
                let ur = qtt_usage_expr(
                    &rc.node.body.node,
                    rc.node.body.span,
                    erased,
                    0,
                    &shadowed,
                    cx,
                    bag,
                );
                out = qtt_add_maps(out, ur);
            }
            for oc in op_clauses {
                let mut shadowed = env.clone();
                let mut bound = BTreeSet::new();
                for p in &oc.node.params {
                    qtt_collect_pat_vars(&p.node, &mut bound);
                }
                for v in bound {
                    shadowed.remove(&v);
                }
                let uo = qtt_usage_expr(
                    &oc.node.body.node,
                    oc.node.body.span,
                    erased,
                    0,
                    &shadowed,
                    cx,
                    bag,
                );
                out = qtt_add_maps(out, uo);
            }
            out
        }
        Expr::Qualified(_)
        | Expr::Con(_)
        | Expr::Unit
        | Expr::Nat(_)
        | Expr::Rat(_)
        | Expr::Char(_)
        | Expr::String(_)
        | Expr::Symbol(_)
        | Expr::Resume => BTreeMap::new(),
    }
}

fn qtt_usage_eq_body(
    body: &EqBody,
    erased: bool,
    env: &BTreeMap<String, QttVar>,
    cx: &QttCheckCx<'_>,
    bag: &mut DiagnosticBag,
) -> BTreeMap<String, QttUsage> {
    match body {
        EqBody::Simple(e) => qtt_usage_expr(&e.node, e.span, erased, 0, env, cx, bag),
        EqBody::Guarded(branches) => {
            let mut b_maps = Vec::with_capacity(branches.len());
            for b in branches {
                let uc = match &b.node.cond.node {
                    GuardCond::Otherwise => BTreeMap::new(),
                    GuardCond::Expr(c) => qtt_usage_expr(&c.node, c.span, erased, 0, env, cx, bag),
                };
                let ub =
                    qtt_usage_expr(&b.node.body.node, b.node.body.span, erased, 0, env, cx, bag);
                b_maps.push(qtt_add_maps(uc, ub));
            }
            qtt_join_branches(b_maps)
        }
        EqBody::With {
            scrutinee,
            branches,
        } => {
            let us = qtt_usage_expr(&scrutinee.node, scrutinee.span, erased, 0, env, cx, bag);
            let mut b_maps = Vec::with_capacity(branches.len());
            for b in branches {
                let mut shadowed = env.clone();
                let mut bound = BTreeSet::new();
                qtt_collect_pat_vars(&b.node.pat.node, &mut bound);
                for v in bound {
                    shadowed.remove(&v);
                }
                b_maps.push(qtt_usage_eq_body(&b.node.body, erased, &shadowed, cx, bag));
            }
            qtt_add_maps(us, qtt_join_branches(b_maps))
        }
    }
}

fn check_qtt_group_with_cx(
    cx: &QttCheckCx<'_>,
    sig_expr: &TypeExpr,
    group: &[(&FunEq, ByteRange)],
    bag: &mut DiagnosticBag,
) {
    let mults = extract_param_multiplicities(sig_expr);
    let has_non_many = mults.iter().any(|m| *m != Multiplicity::Many);
    if !has_non_many && !cx.check_closures {
        return;
    }
    for (eq, span) in group {
        let mut qtt_env = BTreeMap::new();
        for (idx, pat) in eq.params.iter().enumerate() {
            let mult = mults.get(idx).copied().unwrap_or(Multiplicity::Many);
            if mult != Multiplicity::Many {
                qtt_check_param_pattern(cx, pat, mult, bag);
                qtt_bind_pattern(
                    &pat.node,
                    QttVar {
                        mult,
                        check_self: true,
                    },
                    &mut qtt_env,
                );
            }
        }
        let usages = qtt_usage_eq_body(&eq.body, false, &qtt_env, cx, bag);
        for (var_name, qv) in qtt_env {
            if qv.mult == Multiplicity::One {
                let u = usages.get(&var_name).copied().unwrap_or(QttUsage::Zero);
                qtt_emit_linear_error(cx, cx.linear_code, *span, &var_name, u, bag);
            }
        }
    }
}

fn check_qtt_group(
    file: &str,
    source: &str,
    sig_expr: &TypeExpr,
    group: &[(&FunEq, ByteRange)],
    top_sigs: &BTreeMap<String, (TypeExpr, ByteRange)>,
    bag: &mut DiagnosticBag,
) {
    let empty_lambdas = BTreeMap::new();
    let empty_args = BTreeMap::new();
    let cx = QttCheckCx {
        file,
        source,
        top_sigs: Some(top_sigs),
        env: None,
        where_sigs: None,
        lambda_param_mults: &empty_lambdas,
        app_arg_mults: &empty_args,
        erased_code: "E02117",
        linear_code: "E02118",
        check_closures: false,
    };
    check_qtt_group_with_cx(&cx, sig_expr, group, bag);
}

fn check_partial_app_effects(
    file: &str,
    source: &str,
    mut ty: &TypeExpr,
    arity: usize,
    bag: &mut DiagnosticBag,
) {
    while let TypeExpr::Constrained { ty: inner, .. } = ty {
        ty = &inner.node;
    }
    if arity == 0 {
        return;
    }
    if let TypeExpr::EffectAnnotated { effect, ty: inner } = ty {
        if !effect.is_empty() {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E04004"),
                span_for(file, source, inner.span),
                "effect annotation is not allowed before the function's equation arguments",
            ));
        }
        ty = &inner.node;
    }
    for idx in 0..arity {
        match ty {
            TypeExpr::Fun { effect, ret, .. } | TypeExpr::DepFun { effect, ret, .. } => {
                if idx + 1 < arity
                    && let Some(row) = effect
                    && !row.is_empty()
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E04004"),
                        span_for(file, source, ret.span),
                        format!(
                            "effect annotation on partial-application arrow {} of {arity}-argument function is not allowed",
                            idx + 1
                        ),
                    ));
                }
                ty = &ret.node;
                if idx + 1 < arity
                    && let TypeExpr::EffectAnnotated {
                        effect: r,
                        ty: inner,
                    } = ty
                {
                    if !r.is_empty() {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E04004"),
                            span_for(file, source, inner.span),
                            format!(
                                "effect annotation on partial-application arrow {} of {arity}-argument function is not allowed",
                                idx + 1
                            ),
                        ));
                    }
                    ty = &inner.node;
                }
            }
            _ => break,
        }
    }
}

/// Marks the pattern variables bound to dependent parameters as effect labels and renames the
/// signature's names in the body's ambient row to them (ADR 0064 I4, I8).
fn bind_dep_effect_labels(
    sig_ty: &Ty,
    params: &[Spanned<Pattern>],
    ambient: &EffRow,
    scope: &mut ScopeEnv<'_>,
) -> EffRow {
    let pairs: Vec<(String, String)> = collect_dep_param_names(sig_ty, params.len())
        .into_iter()
        .zip(params.iter())
        .filter_map(|(pname, pat)| match (pname, &pat.node) {
            (Some(pname), Pattern::Var(v)) => Some((pname, v.clone())),
            _ => None,
        })
        .collect();
    scope
        .dep_labels
        .extend(pairs.iter().map(|(_, v)| v.clone()));
    let map: BTreeMap<String, Ty> = pairs
        .into_iter()
        .filter(|(pname, v)| pname != v)
        .map(|(pname, v)| (pname, Ty::Var(v)))
        .collect();
    if map.is_empty() {
        ambient.clone()
    } else {
        subst_row_ty(ambient, &map, &BTreeMap::new())
    }
}

fn collect_dep_param_names(ty: &Ty, count: usize) -> Vec<Option<String>> {
    let mut out = Vec::with_capacity(count);
    let mut cur = ty;
    for _ in 0..count {
        if let Ty::Fun {
            param_name, ret, ..
        } = cur
        {
            out.push(param_name.clone());
            cur = ret;
        } else {
            out.push(None);
        }
    }
    out
}

fn collect_sig_param_preds(ty: &Ty) -> Vec<Pred> {
    let mut out = Vec::new();
    let mut cur = ty;
    while let Ty::Forall { body, .. } = cur {
        cur = body;
    }
    while let Ty::Fun {
        param_name,
        param,
        ret,
        ..
    } = cur
    {
        match param.unlazy() {
            Ty::Refined { var, pred, .. } => {
                let target = param_name.as_deref().unwrap_or(var.as_str());
                let known = pred.settle(&|_| false);
                out.push(known.substitute_var(var, &LinExpr::var(target)));
            }
            Ty::Nat => {
                if let Some(target) = param_name.as_deref() {
                    out.push(Pred::ge(&LinExpr::var(target), &LinExpr::constant(0)));
                }
            }
            _ => {}
        }
        cur = ret;
    }
    out
}

/// Infers which value-kinded parameter indices of a GADT are provably non-negative (`>= 0`)
/// by structural induction over all constructors (e.g. `Vec 0 a` and `Vec (n - 1) a -> Vec n a`).
fn infer_nonneg_indices(type_name: &str, arity: usize, ctors: &[CtorDef]) -> BTreeSet<usize> {
    let mut result = BTreeSet::new();
    if ctors.is_empty() {
        return result;
    }
    for idx in 0..arity {
        let mut all_ok = true;
        let mut has_int_index = false;
        for c in ctors {
            let ret_args = collect_ty_args(&c.ret_type);
            let Some(ret_idx) = ret_args.get(idx) else {
                all_ok = false;
                break;
            };
            let Some(ret_lin) = ty_to_lin_expr(ret_idx) else {
                all_ok = false;
                break;
            };
            // Check recursive occurrences of `type_name` in fields
            let mut rec_lins = Vec::new();
            for ft in &c.field_types {
                if head_con_name(ft).as_deref() == Some(type_name) {
                    let f_args = collect_ty_args(ft);
                    if let Some(f_idx) = f_args.get(idx)
                        && let Some(f_lin) = ty_to_lin_expr(f_idx)
                    {
                        rec_lins.push(f_lin);
                    }
                }
            }
            if rec_lins.is_empty() {
                // Base case: must have constant >= 0
                if let Some(cval) = ret_lin.as_constant()
                    && cval >= 0
                {
                    has_int_index = true;
                } else {
                    all_ok = false;
                    break;
                }
            } else {
                // Inductive step: `ret_lin - f_lin >= 0` for at least one recursive field
                let monotone = rec_lins.iter().any(|f_lin| {
                    ret_lin
                        .sub(f_lin)
                        .and_then(|d| d.as_constant())
                        .is_some_and(|c| c >= 0)
                });
                if monotone {
                    has_int_index = true;
                } else {
                    all_ok = false;
                    break;
                }
            }
        }
        if all_ok && has_int_index {
            result.insert(idx);
        }
    }
    result
}

fn unwrap_newtypes(env: &TypeEnv, ty: &Ty, depth: usize) -> Ty {
    if depth > 16 {
        return ty.clone();
    }
    let mut args = Vec::new();
    let mut head = ty;
    while let Ty::App(f, a) = head {
        args.push((**a).clone());
        head = f;
    }
    args.reverse();
    if let Ty::Con(name) = head
        && let Some((params, underlying)) = env.get_newtype(name)
        && params.len() == args.len()
    {
        let map: BTreeMap<String, Ty> = params.iter().cloned().zip(args).collect();
        let unwrapped = subst_ty(underlying, &map);
        return unwrap_newtypes(env, &unwrapped, depth + 1);
    }
    match ty {
        Ty::App(f, a) => Ty::App(
            Box::new(unwrap_newtypes(env, f, depth + 1)),
            Box::new(unwrap_newtypes(env, a, depth + 1)),
        ),
        Ty::List(a) => Ty::List(Box::new(unwrap_newtypes(env, a, depth + 1))),
        Ty::Maybe(a) => Ty::Maybe(Box::new(unwrap_newtypes(env, a, depth + 1))),
        Ty::Tuple(xs) => Ty::Tuple(
            xs.iter()
                .map(|x| unwrap_newtypes(env, x, depth + 1))
                .collect(),
        ),
        _ => ty.clone(),
    }
}

fn are_coercible(env: &TypeEnv, a: &Ty, b: &Ty) -> bool {
    unwrap_newtypes(env, a, 0) == unwrap_newtypes(env, b, 0)
}

#[allow(clippy::too_many_arguments)]
fn register_deriving(
    file: &str,
    source: &str,
    span: ByteRange,
    type_name: &str,
    params: &[TypeParam],
    deriving: &[String],
    deriving_via: &[crate::syntax::DerivingViaClause],
    env: &mut TypeEnv,
    bag: &mut DiagnosticBag,
) {
    let mut derived_set = BTreeSet::new();
    for cls in deriving {
        if !matches!(
            cls.as_str(),
            "Eq" | "Ord" | "Show" | "Generic" | "Functor" | "Foldable" | "Traversable"
        ) {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02115"),
                span_for(file, source, span),
                format!("cannot derive unsupported class `{cls}` on `{type_name}`"),
            ));
            continue;
        }
        derived_set.insert(cls.clone());
    }
    // A parameter of kind `Row` takes no constraint (Emet ADR 0077).
    let row_params: BTreeSet<String> = env
        .get_type(type_name)
        .map(|i| {
            i.params
                .iter()
                .filter(|(_, k)| *k == Kind::Row)
                .map(|(n, _)| n.clone())
                .collect()
        })
        .unwrap_or_default();
    let head = build_data_ret_ty(type_name, params, &row_params);
    for cls in deriving {
        if !matches!(
            cls.as_str(),
            "Eq" | "Ord" | "Show" | "Generic" | "Functor" | "Foldable" | "Traversable"
        ) {
            continue;
        }
        let is_hkt = matches!(cls.as_str(), "Functor" | "Foldable" | "Traversable");
        if is_hkt {
            if params.is_empty() || row_params.contains(&params[params.len() - 1].name) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02115"),
                    span_for(file, source, span),
                    format!("cannot derive `{cls}` on `{type_name}`: type must have kind `* -> *`"),
                ));
                continue;
            }
            let hkt_head = build_data_ret_ty(type_name, &params[..params.len() - 1], &row_params);
            if env
                .iter_instances(cls)
                .any(|e| instance_heads_overlap(&e.args, std::slice::from_ref(&hkt_head)))
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02112"),
                    span_for(file, source, span),
                    format!("duplicate derived instance `{cls} {type_name}`"),
                ));
            } else {
                env.instances
                    .entry(cls.clone())
                    .or_default()
                    .push(InstanceInfo {
                        constraints: Vec::new(),
                        class_name: cls.clone(),
                        args: vec![hkt_head],
                        span,
                        is_written: false,
                        methods: None,
                    });
            }
            continue;
        }
        let constraints: Vec<ClassConstraint> = if cls == "Generic" {
            Vec::new()
        } else {
            params
                .iter()
                .filter(|p| p.kind.is_none() && !row_params.contains(&p.name))
                .map(|p| ClassConstraint {
                    class_name: cls.clone(),
                    args: vec![Ty::Var(p.name.clone())],
                })
                .collect()
        };
        if env
            .iter_instances(cls)
            .any(|e| instance_heads_overlap(&e.args, std::slice::from_ref(&head)))
        {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02112"),
                span_for(file, source, span),
                format!("duplicate derived instance `{cls} {type_name}`"),
            ));
        } else {
            env.instances
                .entry(cls.clone())
                .or_default()
                .push(InstanceInfo {
                    constraints,
                    class_name: cls.clone(),
                    args: vec![head.clone()],
                    span,
                    is_written: false,
                    methods: None,
                });
        }
    }

    for clause in deriving_via {
        let via_ty = lower_type_expr(&clause.via.node, env);
        if !are_coercible(env, &head, &via_ty) {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02115"),
                span_for(file, source, clause.via.span),
                format!(
                    "cannot derive via `{via_ty}` on `{type_name}`: `{head}` and `{via_ty}` are not Coercible"
                ),
            ));
            continue;
        }
        for cls in &clause.classes {
            let mut tmp_bag = DiagnosticBag::new();
            let engine = TypeEngine::new(file, source, env, &mut tmp_bag);
            let via_goal = ClassConstraint {
                class_name: cls.clone(),
                args: vec![via_ty.clone()],
            };
            if !engine.entails_class(&via_goal, &[], 0) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02114"),
                    span_for(file, source, clause.via.span),
                    format!(
                        "cannot derive `{cls}` via `{via_ty}`: no instance for `{cls} {via_ty}`"
                    ),
                ));
                continue;
            }
            if env
                .iter_instances(cls)
                .any(|e| instance_heads_overlap(&e.args, std::slice::from_ref(&head)))
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02112"),
                    span_for(file, source, span),
                    format!("duplicate derived instance `{cls} {type_name}`"),
                ));
            } else {
                env.instances
                    .entry(cls.clone())
                    .or_default()
                    .push(InstanceInfo {
                        constraints: Vec::new(),
                        class_name: cls.clone(),
                        args: vec![head.clone()],
                        span,
                        is_written: true,
                        methods: None,
                    });
                env.derived_via
                    .insert((cls.clone(), type_name.to_owned()), via_ty.clone());
            }
        }
    }
}

/// Checks whether a GADT constructor return type and field invariants are compatible with a
/// scrutinized `TypeExpr` (used by `src/pattern.rs` to exclude unreachable constructors).
#[must_use]
pub fn is_gadt_ctor_reachable(
    type_name: &str,
    ctor_fields: &[TypeExpr],
    ctor_ret: &TypeExpr,
    scrutinee_ty: &TypeExpr,
    assumptions: &[Pred],
    nonneg_indices: &BTreeSet<usize>,
) -> bool {
    let dummy_env = TypeEnv::new(None);
    let mut c_ty = lower_type_expr(ctor_ret, &dummy_env);
    let mut f_tys: Vec<Ty> = ctor_fields
        .iter()
        .map(|f| lower_type_expr(f, &dummy_env))
        .collect();
    let s_ty = lower_type_expr(scrutinee_ty, &dummy_env);

    // Rename constructor free variables to avoid collision with scrutinee variables
    let mut c_vars = BTreeSet::new();
    collect_free_vars(&c_ty, &mut c_vars);
    for f in &f_tys {
        collect_free_vars(f, &mut c_vars);
    }
    let cmap: BTreeMap<String, Ty> = c_vars
        .into_iter()
        .map(|v| (v.clone(), Ty::Var(format!("__ctor_{v}"))))
        .collect();
    c_ty = subst_ty(&c_ty, &cmap);
    for f in &mut f_tys {
        *f = subst_ty(f, &cmap);
    }

    let mut combined_preds = assumptions.to_vec();
    let s_args = collect_ty_args(&s_ty);
    for &idx in nonneg_indices {
        if let Some(arg) = s_args.get(idx)
            && let Some(lin) = ty_to_lin_expr(arg)
        {
            combined_preds.push(Pred::ge(&lin, &LinExpr::constant(0)));
        }
    }
    let c_args = collect_ty_args(&c_ty);
    for &idx in nonneg_indices {
        if let Some(arg) = c_args.get(idx)
            && let Some(lin) = ty_to_lin_expr(arg)
        {
            combined_preds.push(Pred::ge(&lin, &LinExpr::constant(0)));
        }
    }
    for ft in &f_tys {
        if head_con_name(ft).as_deref() == Some(type_name) {
            let f_args = collect_ty_args(ft);
            for &idx in nonneg_indices {
                if let Some(arg) = f_args.get(idx)
                    && let Some(lin) = ty_to_lin_expr(arg)
                {
                    combined_preds.push(Pred::ge(&lin, &LinExpr::constant(0)));
                }
            }
        }
    }

    let mut eq_subst = BTreeMap::new();
    if !unify_gadt_reachability(&c_ty, &s_ty, &mut combined_preds, &mut eq_subst) {
        return false;
    }
    is_conjunction_of_preds_sat(&combined_preds)
}

/// Computes inductive non-negative index positions for a `data` declaration directly from AST.
#[must_use]
pub fn infer_data_nonneg_indices(
    type_name: &str,
    arity: usize,
    ctors: &[crate::syntax::Spanned<crate::syntax::DataCtor>],
) -> BTreeSet<usize> {
    let dummy_env = TypeEnv::new(None);
    let mut defs = Vec::with_capacity(ctors.len());
    for c in ctors {
        if let CtorKind::Gadt(ty) = &c.node.kind {
            let lowered = lower_type_expr(&ty.node, &dummy_env);
            let (ftys, ret) = split_fun_ty(&lowered);
            defs.push(CtorDef {
                type_name: type_name.to_owned(),
                type_module: None,
                quantified_vars: BTreeSet::new(),
                field_names: None,
                field_types: ftys,
                ret_type: ret,
            });
        }
    }
    infer_nonneg_indices(type_name, arity, &defs)
}

fn unify_gadt_reachability(
    c_ty: &Ty,
    s_ty: &Ty,
    preds: &mut Vec<Pred>,
    subst: &mut BTreeMap<String, Ty>,
) -> bool {
    let c = subst_ty(c_ty.strip_refined(), subst);
    let s = subst_ty(s_ty.strip_refined(), subst);
    if c == s {
        return true;
    }
    if is_index_ty(&c) && is_index_ty(&s) {
        if let (Some(lc), Some(ls)) = (ty_to_lin_expr(&c), ty_to_lin_expr(&s)) {
            preds.push(Pred::eq(&lc, &ls));
        }
        return true;
    }
    match (&c, &s) {
        (Ty::Var(v), other) | (other, Ty::Var(v)) => {
            if let (Some(lc), Some(ls)) =
                (ty_to_lin_expr(&Ty::Var(v.clone())), ty_to_lin_expr(other))
                && (is_index_ty(other) || matches!(other, Ty::Var(_)))
            {
                preds.push(Pred::eq(&lc, &ls));
                return true;
            }
            subst.insert(v.clone(), other.clone());
            true
        }
        (Ty::List(a), Ty::List(b)) | (Ty::Maybe(a), Ty::Maybe(b)) => {
            unify_gadt_reachability(a, b, preds, subst)
        }
        (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => xs
            .iter()
            .zip(ys.iter())
            .all(|(x, y)| unify_gadt_reachability(x, y, preds, subst)),
        (Ty::Con(a), Ty::Con(b)) => a == b,
        _ => {
            if let (Some((f1, a1)), Some((f2, a2))) = (decompose_app(&c), decompose_app(&s)) {
                unify_gadt_reachability(&f1, &f2, preds, subst)
                    && unify_gadt_reachability(&a1, &a2, preds, subst)
            } else {
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adr0138_counting_parse() -> (
        std::rc::Rc<std::cell::Cell<usize>>,
        impl FnMut(&str, &mut DiagnosticBag) -> Option<Module>,
    ) {
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let counter = std::rc::Rc::clone(&calls);
        let parse = move |src: &str, bag: &mut DiagnosticBag| {
            counter.set(counter.get() + 1);
            parse_module("<stdlib>", src, bag)
        };
        (calls, parse)
    }

    /// Parses each signature alone, spread over threads to keep the test short.
    fn adr0138_one_by_one(sigs: &[&str]) -> BTreeMap<String, TypeExpr> {
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
        let chunk = sigs.len().div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            let handles: Vec<_> = sigs
                .chunks(chunk)
                .map(|part| {
                    scope.spawn(move || {
                        let mut parse =
                            |src: &str, bag: &mut DiagnosticBag| parse_module("<stdlib>", src, bag);
                        part.iter()
                            .filter_map(|sig| {
                                parse_stdlib_signature_alone(sig, &mut parse)
                                    .map(|ty| ((*sig).to_owned(), ty))
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().expect("parse thread"))
                .collect()
        })
    }

    fn adr0138_all_signatures() -> Vec<&'static str> {
        crate::stdlib::all_exported_signatures()
            .iter()
            .map(|spec| spec.signature)
            .collect()
    }

    /// ADR 0138 I1, I3: 全シグネチャを一度で解析し、1 件ずつの結果と一致する
    #[test]
    fn adr0138_i1_i3_parses_all_signatures_at_once() {
        let sigs = adr0138_all_signatures();
        let (calls, mut parse) = adr0138_counting_parse();
        let joined = parse_stdlib_signatures(&sigs, &mut parse);
        assert_eq!(calls.get(), 1);
        let expected = adr0138_one_by_one(&sigs);
        assert!(!expected.is_empty());
        assert_eq!(joined, expected);

        let one = &sigs[..1];
        let (calls, mut parse) = adr0138_counting_parse();
        assert_eq!(
            parse_stdlib_signatures(one, &mut parse),
            adr0138_one_by_one(one)
        );
        assert_eq!(calls.get(), 1);
    }

    /// ADR 0138 I2: 解析できないシグネチャを含むと 1 件ずつの解析に戻る
    #[test]
    fn adr0138_i2_falls_back_when_a_signature_does_not_parse() {
        let sigs: Vec<&str> = adr0138_all_signatures()
            .into_iter()
            .take(20)
            .chain(["Int -> -> Int"])
            .collect();
        let (calls, mut parse) = adr0138_counting_parse();
        let cache = parse_stdlib_signatures(&sigs, &mut parse);
        assert!(calls.get() > 1);
        assert_eq!(cache, adr0138_one_by_one(&sigs));
        assert!(!cache.contains_key("Int -> -> Int"));
    }

    /// ADR 0138 I3: シグネチャが 0 件なら解析を呼ばない
    #[test]
    fn adr0138_i3_no_signatures_no_parse() {
        let (calls, mut parse) = adr0138_counting_parse();
        assert!(parse_stdlib_signatures(&[], &mut parse).is_empty());
        assert_eq!(calls.get(), 0);
    }

    fn elem(name: &str, arg: &str) -> Ty {
        Ty::App(
            Box::new(Ty::Con(name.to_owned())),
            Box::new(Ty::Var(arg.to_owned())),
        )
    }

    #[test]
    fn adr0069_i5_effect_label_base_keeps_type_variable() {
        let dep_labels = BTreeSet::from(["path".to_owned()]);
        let state_s = elem("State", "s");
        let file_path = elem("File", "path");
        assert_eq!(effect_label_base(&state_s, &dep_labels), None);
        assert_eq!(
            effect_label_base(&file_path, &dep_labels),
            Some(&Ty::Con("File".to_owned()))
        );
    }

    /// The programs of the rows I1 to I7 of the table of Emet ADR 0076.
    const ADR0076_ROWS: &[&str] = &[
        "pair :: (forall a. a -> a) -> (Int, Bool)\npair f = (f 1, f True)\n\nmain :: (Int, Bool)\nmain = pair id\n",
        "pair :: (forall a. a -> a) -> (Int, Bool)\npair f = (f 1, f True)\n\ninc :: Int -> Int\ninc x = x + 1\n\nmain :: (Int, Bool)\nmain = pair inc\n",
        "pair :: (forall a. a -> a) -> (Int, Bool)\npair f = (f 1, f True)\n\nmain :: (Int, Bool)\nmain = pair myId\n  where {\n    myId x = x\n  }\n",
        "effPoly :: (forall e. (Int -> <|e> Int) -> <|e> Int) -> Int\neffPoly g = 0\n\nfixed :: (Int -> <Console> Int) -> <Console> Int\nfixed h = h 1\n\nmain :: Int\nmain = effPoly fixed\n",
        "f :: Int -> (forall a. a -> a)\nf n = \\x -> x\n\ng :: (forall a. Int -> a -> a) -> Int\ng h = 0\n\nmain :: Int\nmain = g f\n",
        "data Ref s = Ref Int\n\nrun :: (forall s. Ref s -> a) -> a\nrun k = k (Ref 0)\n\nleak :: Ref s -> Ref s\nleak r = r\n\nmain :: Ref Int\nmain = run leak\n",
        "useEff :: (forall e. (Int -> <|e> Int) -> r) -> r\nuseEff k = k (\\x -> x)\n\nretFn :: (Int -> <|e> Int) -> (Int -> <|e> Int)\nretFn g = g\n\nmain :: Int -> Int\nmain = useEff retFn\n",
        "type Pair a = (a, a)\n\nsame :: Pair Int -> (Int, Int)\nsame x = x\n",
        "type Pair a = (a, a)\n\ndiff :: Pair Int -> (Int, Bool)\ndiff x = x\n",
        "mk :: (forall a. a -> f a) -> f Int\nmk g = g 1\n\ndup :: b -> (b, b)\ndup x = (x, x)\n\nmain :: (Int, Int)\nmain = mk dup\n",
        "mk2 :: Functor f => (forall a. a -> f a) -> f Int\nmk2 g = g 1\n\nmain :: Maybe Int\nmain = mk2 Just\n",
    ];

    #[test]
    fn adr0076_i2_metas_stay_monomorphic() {
        let mut solved = 0;
        for src in ADR0076_ROWS {
            let mut bag = DiagnosticBag::new();
            let Some(module) = parse_module("adr0076.emet", src, &mut bag) else {
                panic!("{src} parses: {:?}", bag.resolve());
            };
            META_SOLUTIONS.with(|m| m.borrow_mut().clear());
            let _ = check_module_with_artifacts("adr0076.emet", src, &module, &mut bag);
            let solutions = META_SOLUTIONS.with(|m| m.borrow().clone());
            solved += solutions.len();
            for ty in solutions {
                assert!(!ty_has_forall(&ty), "{src}: a solution has `forall`: {ty}");
            }
        }
        assert!(solved > 0, "inference variables are solved");
    }

    fn con(name: &str) -> Ty {
        Ty::Con(name.to_owned())
    }

    fn app(f: Ty, a: Ty) -> Ty {
        Ty::App(Box::new(f), Box::new(a))
    }

    /// `Task row Int`.
    fn task(row: EffRow) -> Ty {
        app(app(con("Task"), Ty::row(row)), Ty::Int)
    }

    fn closed(effects: Vec<Ty>) -> EffRow {
        EffRow {
            effects,
            tail: RowTail::Closed,
        }
    }

    fn state(t: Ty) -> Ty {
        app(con("State"), t)
    }

    /// Runs `f` with a type engine over the empty environment.
    fn with_engine<T>(f: impl FnOnce(&mut TypeEngine<'_>) -> T) -> T {
        let env = TypeEnv::new(None);
        let mut bag = DiagnosticBag::new();
        let mut engine = TypeEngine::new("adr0077.emet", "", &env, &mut bag);
        f(&mut engine)
    }

    /// Emet ADR 0078 I4: an inference variable of kind `*` is not solved to `Maybe`, of
    /// kind `* -> *`; one of a kind not known is, and its kind becomes `* -> *`.
    #[test]
    fn adr0078_i4_checks_meta_kinds() {
        with_engine(|e| {
            let none = BTreeMap::new();
            let star = e.fresh_meta_of(Kind::Star);
            let err = e.unify_exact(&star, &con("Maybe"), &[], &none);
            assert!(
                matches!(err, Err(TypeErrKind::KindMismatch(_))),
                "{:?}",
                err.err().map(|_| ())
            );
            assert!(matches!(e.resolve(&star), Ty::Meta { .. }));
            let any = e.fresh_meta();
            assert!(e.unify_exact(&any, &con("Maybe"), &[], &none).is_ok());
            let Ty::Meta { kind, .. } = any else {
                unreachable!("a new inference variable")
            };
            assert_eq!(
                e.kinds.resolve(&kind),
                Kind::Arrow(Box::new(Kind::Star), Box::new(Kind::Star))
            );
        });
    }

    #[test]
    fn adr0077_i6_row_arguments_ignore_order() {
        let ask_console = closed(vec![con("Ask"), con("Console")]);
        let console_ask = closed(vec![con("Console"), con("Ask")]);
        // The values are equal as structures.
        assert_eq!(Ty::row(ask_console.clone()), Ty::row(console_ask.clone()));
        assert_eq!(task(ask_console.clone()), task(console_ask.clone()));
        with_engine(|e| {
            let none = BTreeMap::new();
            // Rows that are the same up to the order unify, both exactly and as subtypes.
            let a = Ty::Row(ask_console.clone());
            let b = Ty::Row(console_ask.clone());
            assert!(e.unify_exact(&a, &b, &[], &none).is_ok());
            assert!(e.unify_sub(&a, &b, &[], &none).is_ok());
            // Other rows do not.
            let ask = Ty::row(closed(vec![con("Ask")]));
            assert!(e.unify_exact(&ask, &a, &[], &none).is_err());
            assert!(e.unify_sub(&ask, &a, &[], &none).is_err());
            assert!(
                e.unify_exact(
                    &task(closed(vec![con("Ask")])),
                    &task(ask_console),
                    &[],
                    &none
                )
                .is_err()
            );
        });
    }

    #[test]
    fn adr0077_i7_same_labels_pair_in_order() {
        // `<State ?a, Ask, State Int>` ~ `<Ask, State Bool, State Int>`, with the elements
        // of other labels in each order: `?a := Bool`.
        for left_ask_first in [false, true] {
            for right_ask_first in [false, true] {
                with_engine(|e| {
                    let none = BTreeMap::new();
                    let m = e.fresh_meta();
                    let left = if left_ask_first {
                        vec![con("Ask"), state(m.clone()), state(Ty::Int)]
                    } else {
                        vec![state(m.clone()), con("Ask"), state(Ty::Int)]
                    };
                    let right = if right_ask_first {
                        vec![con("Ask"), state(Ty::Bool), state(Ty::Int)]
                    } else {
                        vec![state(Ty::Bool), state(Ty::Int), con("Ask")]
                    };
                    let r = e.unify_exact(&task(closed(left)), &task(closed(right)), &[], &none);
                    assert!(r.is_ok(), "{r:?}");
                    assert_eq!(e.resolve(&m), Ty::Bool);
                });
            }
        }
    }

    #[test]
    fn adr0077_i12_occurs_check_crosses_rows() {
        // `?x := Task (<|?r>) Int`, then `?r := <State ?x>`.
        with_engine(|e| {
            let none = BTreeMap::new();
            let x = e.fresh_meta();
            let r = e.fresh_row_meta();
            assert!(e.unify_exact(&x, &task(r.clone()), &[], &none).is_ok());
            let res = e.unify_exact(&Ty::Row(r), &Ty::Row(closed(vec![state(x)])), &[], &none);
            assert!(res.is_err(), "a cycle through a row");
        });
        // The other order: `?r := <State ?x>`, then `?x := Task (<|?r>) Int`.
        with_engine(|e| {
            let none = BTreeMap::new();
            let x = e.fresh_meta();
            let r = e.fresh_row_meta();
            assert!(
                e.unify_exact(
                    &Ty::Row(r.clone()),
                    &Ty::Row(closed(vec![state(x.clone())])),
                    &[],
                    &none,
                )
                .is_ok()
            );
            assert!(e.unify_exact(&x, &task(r), &[], &none).is_err(), "a cycle");
        });
    }
}
