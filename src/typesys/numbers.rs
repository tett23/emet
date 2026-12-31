//! The types of the numbers of a program (Emet ADR 0144).
//!
//! The type checker records the type of each number operator, so that lowering chooses
//! exact or fixed-width arithmetic, and each place where a `Nat` becomes a fixed-width
//! integer, so that the value is checked against the range.

use std::collections::{BTreeMap, BTreeSet};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticCode};
use crate::fixed_int::{self, FixedError, FixedTy};
use crate::numeric::{BigInt, NumericError, Unmetered, join_numeric_tier};
use crate::syntax::{
    BinOp, EqBody, Expr, FloatWidth, FunEq, GuardCond, Pattern, Spanned, WhereItem,
};

use super::{
    NumericTier, Pred, ResolvedClassSites, Scheme, Ty, TypeEngine, TypeErrKind,
    extract_field_chain_ty, replace_metas_with_vars_and_rows, span_for,
    split_ty_fun_params_with_eff, stdlib_scheme_aliases, subst_skolem, subst_ty,
    with_declared_names, with_optional_help,
};

/// The operand of a fixed-width operator that is a `Nat` and is not converted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NatSide {
    None,
    Left,
    Right,
}

/// The type of the numbers of an operator, a pattern, or a method of a number class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Operand {
    pub(crate) ty: Ty,
    pub(crate) nat: NatSide,
}

/// The types and the conversions of the numbers of one module.
#[derive(Debug, Clone, Default)]
pub(crate) struct NumberSites {
    /// The operators, the literal patterns, and the references to methods of number
    /// classes. A variable of a local function has the name
    /// `function.local.variable`.
    pub(crate) operands: BTreeMap<ByteRange, Operand>,
    /// The types of the bases of the operators `**` that are `Rat` or a type variable (Emet
    /// ADR 0186).
    pub(crate) power_bases: BTreeMap<ByteRange, Ty>,
    /// The types of the values that references with `Semigroup` or `Monoid` join (Emet ADR
    /// 0152).
    pub(crate) joined: BTreeMap<ByteRange, Ty>,
    /// The types of the numbers that references to `realToFrac` convert. `operands` has the
    /// types of the results.
    pub(crate) converted: BTreeMap<ByteRange, Ty>,
    /// The expressions of the type `Nat` in the place of a fixed-width integer.
    pub(crate) nat_to_fixed: BTreeMap<ByteRange, FixedTy>,
    /// The literals of a floating-point type, which [`crate::floating::literal`] reads
    /// (Emet ADR 0146).
    pub(crate) literals: BTreeMap<ByteRange, Ty>,
    /// References to local functions whose numbers depend on the types of the reference.
    pub(crate) local_calls: BTreeMap<ByteRange, BTreeMap<String, Ty>>,
    /// The references to functions with type variables, before [`settle`] keeps those of
    /// the functions whose numbers depend on them.
    references: BTreeMap<ByteRange, Reference>,
    /// The types of the parameters of the functions that receive fixed-width integers.
    pub(crate) fixed_params: BTreeMap<String, Vec<Ty>>,
    /// The types of the parameters and of the result of the functions with an integer or a
    /// floating-point number among them.
    pub(crate) signatures: BTreeMap<String, Signature>,
    /// The type variables that the operators of a function depend on, by its name.
    open: OpenVars,
}

/// Type variables, by the function that has them.
type OpenVars = BTreeMap<String, BTreeSet<String>>;

/// The types of the parameters and of the result of a function, and the names of the effects
/// of a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Signature {
    pub(crate) params: Vec<Ty>,
    pub(crate) effects: Vec<String>,
    pub(crate) result: Ty,
}

/// The name of an effect in a row, without its arguments.
fn effect_name(ty: &Ty) -> Option<&str> {
    match ty {
        Ty::Con(name) => Some(name),
        Ty::App(head, _) => effect_name(head),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct Reference {
    target: String,
    is_local: bool,
    types: BTreeMap<String, Ty>,
    /// The type variables in each of `types`, by the function that has them.
    callers: BTreeMap<String, OpenVars>,
}

impl Reference {
    /// The entries of `callers` for the variables `needed` of the target. The name of a
    /// method is no unique function, and the variables of an instance are not those of the
    /// class, so an unknown variable stands for all.
    fn needed_callers<'a>(
        &'a self,
        needed: &'a BTreeSet<String>,
    ) -> impl Iterator<Item = &'a OpenVars> {
        let all = needed.iter().any(|var| !self.types.contains_key(var));
        self.callers
            .iter()
            .filter(move |(var, _)| all || needed.contains(*var))
            .map(|(_, vars)| vars)
    }
}

impl NumberSites {
    pub(crate) fn is_empty(&self) -> bool {
        self.operands.is_empty()
            && self.joined.is_empty()
            && self.converted.is_empty()
            && self.nat_to_fixed.is_empty()
            && self.literals.is_empty()
            && self.references.is_empty()
            && self.fixed_params.is_empty()
            && self.signatures.is_empty()
    }

    /// The type of the values that the operator or the reference at `span` compares or joins.
    pub(crate) fn compared_type(&self, span: ByteRange) -> Option<&Ty> {
        let operand = self.operands.get(&span).map(|operand| &operand.ty);
        operand.or_else(|| self.joined.get(&span))
    }

    /// Whether the reference at `span` joins values by an instance of `Semigroup`.
    pub(crate) fn is_joined(&self, span: ByteRange) -> bool {
        self.joined.contains_key(&span)
    }

    /// Whether the operators of the function `name` depend on its type variables. Known
    /// after [`settle`].
    pub(crate) fn is_open(&self, name: &str) -> bool {
        self.open.contains_key(name)
    }

    /// Whether the operators of the function `name` depend on the variable `var` of one of
    /// its callers' references.
    pub(crate) fn depends_on(&self, name: &str, var: &str) -> bool {
        self.open.get(name).is_some_and(|vars| vars.contains(var))
    }

    /// Whether the operators of a local function depend on its variable `var`.
    pub(crate) fn local_depends_on(&self, var: &str) -> bool {
        var.rsplit_once('.')
            .is_some_and(|(function, _)| self.depends_on(function, var))
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.operands.extend(other.operands);
        self.power_bases.extend(other.power_bases);
        self.joined.extend(other.joined);
        self.converted.extend(other.converted);
        self.nat_to_fixed.extend(other.nat_to_fixed);
        self.literals.extend(other.literals);
        self.local_calls.extend(other.local_calls);
        self.references.extend(other.references);
        self.fixed_params.extend(other.fixed_params);
        self.signatures.extend(other.signatures);
        add_vars(&mut self.open, &other.open);
    }
}

/// Passes the types of a reference to each function whose numbers depend on them. Functions
/// are found by name in all modules, so another function of the same name also receives
/// its types, which it does not use.
pub(crate) fn settle<'a>(modules: impl Iterator<Item = &'a mut ResolvedClassSites>) {
    let mut modules: Vec<_> = modules.collect();
    let mut needed = OpenVars::new();
    // The references, by the function that they name.
    let mut references: BTreeMap<&str, Vec<&Reference>> = BTreeMap::new();
    for sites in &modules {
        add_vars(&mut needed, &sites.numbers.open);
        for reference in sites.numbers.references.values() {
            references
                .entry(&reference.target)
                .or_default()
                .push(reference);
        }
    }
    let mut queue: Vec<String> = needed.keys().cloned().collect();
    while let Some(target) = queue.pop() {
        let Some(vars) = needed.get(&target).cloned() else {
            continue;
        };
        for reference in references.get(target.as_str()).into_iter().flatten() {
            for callers in reference.needed_callers(&vars) {
                queue.extend(add_vars(&mut needed, callers));
            }
        }
    }
    for sites in &mut modules {
        for (span, reference) in std::mem::take(&mut sites.numbers.references) {
            if !needed.contains_key(&reference.target) {
                continue;
            }
            if reference.is_local {
                sites.numbers.local_calls.insert(span, reference.types);
            } else {
                sites.calls.insert(span, reference.types);
            }
        }
        sites.numbers.open.clone_from(&needed);
    }
}

/// Adds `vars` to `out`, and returns the functions with a new variable.
fn add_vars(out: &mut OpenVars, vars: &OpenVars) -> Vec<String> {
    let mut changed = Vec::new();
    for (function, vars) in vars {
        let known = out.entry(function.clone()).or_default();
        let before = known.len();
        known.extend(vars.iter().cloned());
        if known.len() > before {
            changed.push(function.clone());
        }
    }
    changed
}

/// What one function group records before its types are known.
#[derive(Default)]
pub(super) struct PendingNumbers {
    /// The operands of the operators, and the scrutinee of the literal patterns.
    operands: Vec<(ByteRange, Ty, Option<Ty>)>,
    /// The operators `**` among them.
    powers: BTreeSet<ByteRange>,
    /// The types of the references to names with type variables.
    references: BTreeMap<ByteRange, BTreeMap<String, Ty>>,
    /// The references to the standard library.
    standard: BTreeMap<ByteRange, &'static str>,
    /// The type variables of the local functions: skolems, and inference variables that
    /// were generalized.
    local_skolems: BTreeMap<usize, Ty>,
    local_metas: BTreeMap<usize, Ty>,
    local_functions: BTreeSet<String>,
    /// The variables that the last call of `generalize` made.
    generalized: Vec<(usize, String)>,
    /// Whether `unify_sub` accepts a `Nat` as a fixed-width integer, and whether it did.
    allow_nat: bool,
    used_nat: bool,
    sites: NumberSites,
}

impl PendingNumbers {
    pub(super) fn reference(&mut self, span: ByteRange, types: &BTreeMap<String, Ty>) {
        if !types.is_empty() {
            self.references.insert(span, types.clone());
        }
    }

    /// The type of the first operand of the operator at `span`, checked last.
    pub(super) fn operand_type(&self, span: ByteRange) -> Option<&Ty> {
        let (_, ty, _) = self.operands.iter().rev().find(|(at, ..)| *at == span)?;
        Some(ty)
    }

    pub(super) fn standard(&mut self, span: ByteRange, canonical: &'static str) {
        if canonical.starts_with("Bounded.")
            || canonical.contains(|c: char| c.is_ascii_digit())
            || matches!(canonical, "Double.fromRational" | "Float.fromRational")
        {
            self.standard.insert(span, canonical);
        }
    }

    /// The name that [`Self::standard`] recorded.
    pub(super) fn standard_name(&self, span: ByteRange) -> Option<&'static str> {
        self.standard.get(&span).copied()
    }

    /// Records the literal at `span` of the floating-point type `ty`.
    pub(super) fn literal(&mut self, span: ByteRange, ty: &Ty) {
        self.sites.literals.insert(span, ty.clone());
    }

    pub(super) fn generalized(&mut self, vars: &BTreeMap<usize, Ty>) {
        self.generalized = vars
            .iter()
            .filter_map(|(id, var)| match var {
                Ty::Var(name) => Some((*id, name.clone())),
                _ => None,
            })
            .collect();
    }

    /// Whether `unify_sub` may use a `Nat` as the fixed-width integer `name`.
    pub(super) fn accepts_nat_as(&mut self, name: &str) -> bool {
        let accepted = self.allow_nat && FixedTy::from_name(name).is_some();
        self.used_nat |= accepted;
        accepted
    }
}

/// The fixed-width type `ty`.
pub(crate) fn fixed_ty(ty: &Ty) -> Option<FixedTy> {
    match ty.strip_refined() {
        Ty::Con(name) => FixedTy::from_name(name),
        _ => None,
    }
}

/// The width of the floating-point type `ty`.
pub(crate) fn floating_ty(ty: &Ty) -> Option<FloatWidth> {
    match ty.unlazy().strip_refined() {
        Ty::Floating(width) => Some(*width),
        _ => None,
    }
}

/// Whether `ty` is a type variable.
fn ty_is_open(ty: &Ty) -> bool {
    matches!(ty.unlazy().strip_refined(), Ty::Var(_) | Ty::Skolem { .. })
}

/// Whether a value of the type `ty` has a fixed-width integer in it.
fn has_fixed(ty: &Ty) -> bool {
    match ty.unlazy().strip_refined() {
        Ty::List(a) | Ty::Maybe(a) => has_fixed(a),
        Ty::Tuple(parts) => parts.iter().any(has_fixed),
        ty => fixed_ty(ty).is_some(),
    }
}

/// The type of the result of the host function with `signature`, when it has a
/// fixed-width integer in it.
pub(crate) fn fixed_host_result(signature: &str, arity: usize) -> Option<Ty> {
    let scheme = stdlib_scheme_aliases(signature, &BTreeMap::new());
    let (_, _, result) = split_ty_fun_params_with_eff(&scheme.ty, arity);
    has_fixed(&result).then_some(result)
}

/// The types of the parameters and the result of the function `canonical` of the standard
/// library.
pub(crate) fn standard_types(canonical: &str) -> Option<(Vec<Ty>, Ty)> {
    let function = crate::stdlib::lookup_by_canonical(canonical)?;
    let scheme = stdlib_scheme_aliases(function.signature, &BTreeMap::new());
    let (params, _, result) = split_ty_fun_params_with_eff(&scheme.ty, function.arity);
    Some((params, result))
}

/// The type variables in `ty`, a type in the function `owner`.
fn open_vars(ty: &Ty, owner: &str) -> OpenVars {
    let mut vars = BTreeSet::new();
    collect_open_vars(ty, &mut vars);
    let mut out = OpenVars::new();
    for var in vars {
        let function = var
            .rsplit_once('.')
            .map_or(owner, |(function, _)| function)
            .to_owned();
        out.entry(function).or_default().insert(var);
    }
    out
}

fn collect_open_vars(ty: &Ty, out: &mut BTreeSet<String>) {
    match ty {
        Ty::Skolem { name, .. } | Ty::Var(name) => {
            out.insert(name.clone());
        }
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => {
            collect_open_vars(a, out);
        }
        Ty::Tuple(xs) => xs.iter().for_each(|x| collect_open_vars(x, out)),
        Ty::App(f, a) => {
            collect_open_vars(f, out);
            collect_open_vars(a, out);
        }
        Ty::Fun { param, ret, .. } => {
            collect_open_vars(param, out);
            collect_open_vars(ret, out);
        }
        _ => {}
    }
}

/// How a value of one type becomes a value of another type.
enum Conversion {
    None,
    /// A `Nat` becomes this fixed-width integer.
    Number(FixedTy),
    /// A `Nat` inside the value becomes a fixed-width integer.
    Inside,
}

fn conversion(actual: &Ty, expected: &Ty) -> Conversion {
    fn any<'a>(pairs: impl IntoIterator<Item = (&'a Ty, &'a Ty)>) -> Conversion {
        let differs = pairs
            .into_iter()
            .any(|(a, e)| !matches!(conversion(a, e), Conversion::None));
        if differs {
            Conversion::Inside
        } else {
            Conversion::None
        }
    }
    let (actual, expected) = (
        actual.unlazy().strip_refined(),
        expected.unlazy().strip_refined(),
    );
    match (actual, expected) {
        (Ty::Nat, _) => fixed_ty(expected).map_or(Conversion::None, Conversion::Number),
        (_, Ty::Nat) if fixed_ty(actual).is_some() => Conversion::Inside,
        (Ty::List(a), Ty::List(e)) | (Ty::Maybe(a), Ty::Maybe(e)) => any([(&**a, &**e)]),
        (Ty::Tuple(xs), Ty::Tuple(ys)) => any(xs.iter().zip(ys)),
        (Ty::App(f, a), Ty::App(g, e)) => any([(&**f, &**g), (&**a, &**e)]),
        (Ty::App(f, second), Ty::Tuple(ys)) if ys.len() == 2 => match &**f {
            Ty::App(_, first) => any([(&**first, &ys[0]), (&**second, &ys[1])]),
            _ => Conversion::None,
        },
        (Ty::Tuple(xs), Ty::App(f, second)) if xs.len() == 2 => match &**f {
            Ty::App(_, first) => any([(&xs[0], &**first), (&xs[1], &**second)]),
            _ => Conversion::None,
        },
        (
            Ty::Fun {
                param: p1, ret: r1, ..
            },
            Ty::Fun {
                param: p2, ret: r2, ..
            },
        ) => any([(&**p1, &**p2), (&**r1, &**r2)]),
        (Ty::RecordRow(r1), Ty::RecordRow(r2)) => any(r1
            .fields
            .iter()
            .filter_map(|(name, a)| Some((a, r2.fields.get(name)?)))),
        (Ty::Forall { body: a, .. }, Ty::Forall { body: e, .. }) => any([(&**a, &**e)]),
        _ => Conversion::None,
    }
}

/// Finds the types of the variables of `pattern` in `ty`, which is an instance of it.
fn match_vars(pattern: &Ty, ty: &Ty, out: &mut BTreeMap<String, Ty>) {
    match (pattern, ty.strip_refined()) {
        (Ty::Var(name), ty) => {
            out.insert(name.clone(), ty.clone());
        }
        (Ty::List(p), Ty::List(t)) | (Ty::Maybe(p), Ty::Maybe(t)) => match_vars(p, t, out),
        (Ty::Tuple(ps), Ty::Tuple(ts)) => {
            for (p, t) in ps.iter().zip(ts) {
                match_vars(p, t, out);
            }
        }
        (Ty::App(pf, pa), Ty::App(tf, ta)) => {
            match_vars(pf, tf, out);
            match_vars(pa, ta, out);
        }
        _ => {}
    }
}

impl TypeEngine<'_> {
    /// Records the operands of an operator on numbers.
    pub(super) fn note_operands(&mut self, span: ByteRange, lhs: &Ty, rhs: Option<&Ty>) {
        self.numbers
            .operands
            .push((span, lhs.clone(), rhs.cloned()));
    }

    /// Records that the operator at `span` is `**`, so that the type of its base is kept.
    pub(super) fn note_power(&mut self, span: ByteRange) {
        self.numbers.powers.insert(span);
    }

    /// Records the types of the references to methods of the number classes, of `Eq`, and of
    /// `Ord`.
    pub(super) fn note_number_classes(&mut self) {
        // `realToFrac` has a type for each of its two classes, and its result decides.
        let results: BTreeSet<ByteRange> = self
            .pending_classes
            .iter()
            .filter(|obligation| obligation.constraint.class_name == "Fractional")
            .map(|obligation| obligation.span)
            .collect();
        for obligation in &self.pending_classes {
            let class = &obligation.constraint;
            if class.class_name == "Real" && results.contains(&obligation.span) {
                if let [ty] = class.args.as_slice() {
                    self.numbers
                        .sites
                        .converted
                        .insert(obligation.span, ty.clone());
                }
                continue;
            }
            if let (
                "Num" | "Real" | "Fractional" | "RealFrac" | "Integral" | "Enum" | "Bounded"
                | "Read" | "Eq" | "Ord",
                [ty],
            ) = (class.class_name.as_str(), class.args.as_slice())
            {
                self.numbers
                    .operands
                    .push((obligation.span, ty.clone(), None));
            }
            if let ("Semigroup" | "Monoid", [ty]) =
                (class.class_name.as_str(), class.args.as_slice())
            {
                self.numbers
                    .sites
                    .joined
                    .insert(obligation.span, ty.clone());
            }
        }
    }

    /// Records the reference `name` to the standard library.
    pub(super) fn note_standard_name(&mut self, span: ByteRange, name: &str, scheme: &Scheme) {
        let env = self.env;
        let sigs = [&env.builtin_sigs, &env.base.builtin_sigs];
        if !sigs
            .iter()
            .any(|sigs| sigs.get(name).is_some_and(|sig| std::ptr::eq(sig, scheme)))
        {
            return;
        }
        self.standard_refs.insert(span, name.to_owned());
        let canonical = match name {
            "minBound" => Some("Bounded.minBound"),
            "maxBound" => Some("Bounded.maxBound"),
            _ => env.standard_names.get(name).copied(),
        };
        if let Some(canonical) = canonical {
            self.numbers.standard(span, canonical);
        }
    }

    /// Records the reference `root.path` to the standard library.
    pub(super) fn note_standard_path(&mut self, span: ByteRange, root: &str, path: &[&str]) {
        let segments: Vec<String> = std::iter::once(root)
            .chain(path.iter().copied())
            .map(str::to_owned)
            .collect();
        if let Some(spec) = crate::stdlib::lookup_qualified_segs(&segments) {
            self.numbers.standard(span, spec.canonical);
            self.standard_refs.insert(span, spec.name.to_owned());
        }
    }

    /// Reports `/` on fixed-width integers, whose result is a rational number.
    pub(super) fn reject_fixed_division(&mut self, span: ByteRange, lhs: &Ty, rhs: &Ty) -> bool {
        let (left, right) = (fixed_ty(lhs), fixed_ty(rhs));
        let fits = |ty: &Ty, other: Option<FixedTy>| other.is_some() && matches!(ty, Ty::Nat);
        if !(left.is_some() && left == right || fits(lhs, right) || fits(rhs, left)) {
            return false;
        }
        self.bag.push(
            Diagnostic::error(
                DiagnosticCode::from_static("E02101"),
                span_for(self.file, self.source, span),
                format!("operator `/` has no fixed-width result, found `{lhs}` and `{rhs}`"),
            )
            .with_help("use `div` or `quot` for the quotient of integers"),
        );
        true
    }

    /// Gives the type variables of the local function `name` in `function` their names.
    pub(super) fn note_local_function(
        &mut self,
        function: &str,
        name: &str,
        rigid: Option<&BTreeMap<String, Ty>>,
    ) {
        let numbers = &mut self.numbers;
        numbers.local_functions.insert(name.to_owned());
        let var = |v: &str| Ty::Var(format!("{function}.{name}.{v}"));
        for (v, skolem) in rigid.into_iter().flatten() {
            if let Ty::Skolem { id, .. } = skolem {
                numbers.local_skolems.insert(*id, var(v));
            }
        }
        let generalized = std::mem::take(&mut numbers.generalized);
        if generalized.is_empty() {
            return;
        }
        for (id, v) in generalized {
            numbers.local_metas.insert(id, var(&v));
        }
        // An inference variable with arithmetic is `Rat` when nothing decides it, so name
        // the variables before that.
        let mut operands = std::mem::take(&mut self.numbers.operands);
        for (_, lhs, rhs) in &mut operands {
            *lhs = self.named(lhs);
            *rhs = rhs.as_ref().map(|rhs| self.named(rhs));
        }
        self.numbers.operands = operands;
        let mut references = std::mem::take(&mut self.numbers.references);
        for ty in references.values_mut().flat_map(BTreeMap::values_mut) {
            *ty = self.named(ty);
        }
        self.numbers.references = references;
    }

    /// Checks `actual <= expected` for the value `expr`, and records the conversion of a
    /// `Nat` in it to a fixed-width integer.
    pub(super) fn unify_value(
        &mut self,
        expr: &Expr,
        span: ByteRange,
        actual: &Ty,
        expected: &Ty,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Result<(), TypeErrKind> {
        let (result, used) =
            self.with_nat(|engine| engine.unify_sub(actual, expected, assumptions, local_eqs));
        if result.is_ok() && used {
            self.convert(expr, span, actual, expected);
        }
        result
    }

    /// Runs `check` where a `Nat` is accepted as a fixed-width integer. Also returns
    /// whether it was.
    pub(super) fn with_nat<T>(&mut self, check: impl FnOnce(&mut Self) -> T) -> (T, bool) {
        let saved = (self.numbers.allow_nat, self.numbers.used_nat);
        self.numbers.allow_nat = true;
        self.numbers.used_nat = false;
        let result = check(self);
        let used = self.numbers.used_nat;
        self.numbers.allow_nat = saved.0;
        self.numbers.used_nat = saved.1 || (saved.0 && used);
        (result, used)
    }

    /// Records the conversions that make the value `expr` of the type `actual` a value of
    /// the type `expected`.
    pub(super) fn convert(&mut self, expr: &Expr, span: ByteRange, actual: &Ty, expected: &Ty) {
        let (actual, expected) = (self.resolve(actual), self.resolve(expected));
        let (actual, expected) = (
            actual.unlazy().strip_refined(),
            expected.unlazy().strip_refined(),
        );
        match conversion(actual, expected) {
            Conversion::None => {}
            Conversion::Number(ty) => {
                self.numbers.sites.nat_to_fixed.insert(span, ty);
            }
            Conversion::Inside => {
                if self.convert_parts(expr, actual, expected).is_none() {
                    self.reject_conversion(span, actual, expected);
                }
            }
        }
    }

    fn convert_at(&mut self, expr: &Spanned<Expr>, actual: &Ty, expected: &Ty) {
        self.convert(&expr.node, expr.span, actual, expected);
    }

    /// Converts the parts that the expression `expr` writes. `None` when the numbers are in
    /// a value that it does not write.
    fn convert_parts(&mut self, expr: &Expr, actual: &Ty, expected: &Ty) -> Option<()> {
        match (expr, actual, expected) {
            (Expr::List(elems), Ty::List(a), Ty::List(e)) => {
                for elem in elems {
                    self.convert_at(elem, a, e);
                }
            }
            (Expr::Tuple(elems), Ty::Tuple(xs), Ty::Tuple(ys)) => {
                for ((elem, a), e) in elems.iter().zip(xs).zip(ys) {
                    self.convert_at(elem, a, e);
                }
            }
            (
                Expr::BinOp {
                    op: BinOp::Cons,
                    lhs,
                    rhs,
                },
                Ty::List(a),
                Ty::List(e),
            ) => {
                self.convert_at(lhs, a, e);
                self.convert_at(rhs, actual, expected);
            }
            (
                Expr::BinOp {
                    op: BinOp::Concat,
                    lhs,
                    rhs,
                },
                Ty::List(_),
                Ty::List(_),
            ) => {
                self.convert_at(lhs, actual, expected);
                self.convert_at(rhs, actual, expected);
            }
            (
                Expr::Ternary {
                    then_br, else_br, ..
                },
                ..,
            ) => {
                self.convert_at(then_br, actual, expected);
                self.convert_at(else_br, actual, expected);
            }
            (Expr::Case { branches, .. }, ..) => {
                for branch in branches {
                    self.convert_body(&branch.node.body, actual, expected);
                }
            }
            (Expr::Assume { body, .. } | Expr::Lazy(body), ..) => {
                self.convert_at(body, actual, expected);
            }
            (Expr::AnonRecord { fields }, Ty::App(_, a), Ty::App(_, e)) => {
                let (Ty::RecordRow(a), Ty::RecordRow(e)) = (&**a, &**e) else {
                    return None;
                };
                for (name, value) in fields {
                    self.convert_at(value, a.fields.get(name)?, e.fields.get(name)?);
                }
            }
            (Expr::Record { name, fields }, ..) => {
                let ctor = self.env.get_ctor(name)?.clone();
                let names = ctor.field_names.as_ref()?;
                let (from, to) = constructor_types(&ctor.ret_type, actual, expected);
                for (field, value) in fields {
                    let ty = &ctor.field_types[names.iter().position(|n| n == field)?];
                    self.convert_at(value, &subst_ty(ty, &from), &subst_ty(ty, &to));
                }
            }
            (Expr::App(..), ..) => {
                let mut args = Vec::new();
                let mut head = expr;
                while let Expr::App(function, arg) = head {
                    args.push(&**arg);
                    head = &function.node;
                }
                let name = match head {
                    Expr::Con(name) => name,
                    Expr::Qualified(segments) => segments.last()?,
                    _ => return None,
                };
                let ctor = self.env.get_ctor(name)?.clone();
                if ctor.field_types.len() != args.len() {
                    return None;
                }
                let (from, to) = constructor_types(&ctor.ret_type, actual, expected);
                for (arg, ty) in args.into_iter().rev().zip(&ctor.field_types) {
                    self.convert_at(arg, &subst_ty(ty, &from), &subst_ty(ty, &to));
                }
            }
            _ => return None,
        }
        Some(())
    }

    /// [`Self::convert`] for the value of an equation or a branch.
    pub(super) fn convert_body(&mut self, body: &EqBody, actual: &Ty, expected: &Ty) {
        match body {
            EqBody::Simple(expr) => self.convert_at(expr, actual, expected),
            EqBody::Guarded(branches) => {
                for branch in branches {
                    self.convert_at(&branch.node.body, actual, expected);
                }
            }
            EqBody::With { branches, .. } => {
                for branch in branches {
                    self.convert_body(&branch.node.body, actual, expected);
                }
            }
        }
    }

    fn reject_conversion(&mut self, span: ByteRange, actual: &Ty, expected: &Ty) {
        let help = match (actual, expected) {
            (Ty::List(a), Ty::List(e)) if matches!(**a, Ty::Nat) => {
                let function = match fixed_ty(e) {
                    Some(ty) if ty.signed => format!("Int.toInt{}", ty.bits),
                    _ => format!("toElement` with `toElement :: Nat -> {e}`, `toElement n = n"),
                };
                format!("convert each element, as in `List.map {function} xs`")
            }
            _ => "convert each number in the value".to_owned(),
        };
        self.bag.push(
            Diagnostic::error(
                DiagnosticCode::from_static("E02101"),
                span_for(self.file, self.source, span),
                format!("a value of type `{actual}` is not a value of type `{expected}`"),
            )
            .with_help(help),
        );
    }

    /// The type `ty` with the names of the variables of the local functions.
    fn named(&self, ty: &Ty) -> Ty {
        let ty = subst_skolem(&self.resolve(ty), &self.numbers.local_skolems);
        replace_metas_with_vars_and_rows(&ty, &self.numbers.local_metas, &BTreeMap::new())
    }

    fn operand(&self, lhs: &Ty, rhs: Option<&Ty>) -> Operand {
        let lhs = self.named(lhs).unlazy().strip_refined().clone();
        let one = |ty, nat| Operand { ty, nat };
        let Some(rhs) = rhs else {
            return one(lhs, NatSide::None);
        };
        let rhs = self.named(rhs).unlazy().strip_refined().clone();
        match (&lhs, &rhs) {
            (Ty::Nat, _) if fixed_ty(&rhs).is_some() || ty_is_open(&rhs) => one(rhs, NatSide::Left),
            (_, Ty::Nat) if fixed_ty(&lhs).is_some() || ty_is_open(&lhs) => {
                one(lhs, NatSide::Right)
            }
            (Ty::Meta { .. }, _) => one(rhs, NatSide::None),
            _ => {
                let tiers = lhs.numeric_tier().zip(rhs.numeric_tier());
                let ty = match tiers.map(|(l, r)| join_numeric_tier(l, r)) {
                    Some(NumericTier::Nat) => Ty::Nat,
                    Some(NumericTier::Int) => Ty::Int,
                    Some(NumericTier::Rat) => Ty::Rat,
                    None => lhs,
                };
                one(ty, NatSide::None)
            }
        }
    }

    /// The types of the numbers of the function `function`, after inference. Also reports
    /// the constants that are outside the range of their type (`E02128`).
    pub(super) fn finish_numbers(
        &mut self,
        function: &str,
        ty: &Ty,
        equations: &[(&FunEq, ByteRange)],
    ) -> NumberSites {
        let arity = equations.first().map_or(0, |(eq, _)| eq.params.len());
        let (params, row, result) = split_ty_fun_params_with_eff(&self.resolve(ty), arity);
        let is_number = |ty: &Ty| {
            matches!(ty.unlazy().strip_refined(), Ty::Int | Ty::Nat)
                || fixed_ty(ty).is_some()
                || floating_ty(ty).is_some()
        };
        if params.iter().chain([&result]).any(is_number) {
            let signature = Signature {
                params: params.clone(),
                effects: (row.effects.iter().filter_map(effect_name))
                    .map(str::to_owned)
                    .collect(),
                result,
            };
            self.numbers
                .sites
                .signatures
                .insert(function.to_owned(), signature);
        }
        if params.iter().any(has_fixed) {
            self.numbers
                .sites
                .fixed_params
                .insert(function.to_owned(), params);
        }
        for (span, lhs, rhs) in std::mem::take(&mut self.numbers.operands) {
            // An operator on a type of `Eq` or `Ord` also has a record of its class, which
            // does not tell on which side a `Nat` is.
            if rhs.is_none() && self.numbers.sites.operands.contains_key(&span) {
                continue;
            }
            if self.numbers.powers.contains(&span) {
                let base = self.named(&lhs).unlazy().strip_refined().clone();
                if base == Ty::Rat || ty_is_open(&base) {
                    self.numbers.sites.power_bases.insert(span, base);
                } else {
                    self.numbers.sites.power_bases.remove(&span);
                }
            }
            let mut operand = self.operand(&lhs, rhs.as_ref());
            operand.ty = with_declared_names(&operand.ty, &self.env.type_modules);
            let vars = open_vars(&operand.ty, function);
            add_vars(&mut self.numbers.sites.open, &vars);
            self.numbers.sites.operands.insert(span, operand);
        }
        let mut literals = std::mem::take(&mut self.numbers.sites.literals);
        for ty in literals.values_mut() {
            *ty = self.named(ty);
            add_vars(&mut self.numbers.sites.open, &open_vars(ty, function));
        }
        self.numbers.sites.literals = literals;
        let mut converted = std::mem::take(&mut self.numbers.sites.converted);
        for ty in converted.values_mut() {
            *ty = self.named(ty);
            add_vars(&mut self.numbers.sites.open, &open_vars(ty, function));
        }
        self.numbers.sites.converted = converted;
        let mut joined = std::mem::take(&mut self.numbers.sites.joined);
        for ty in joined.values_mut() {
            *ty = with_declared_names(&self.named(ty), &self.env.type_modules);
            // The type can be a `Sum` of a fixed-width integer, whose range `append` checks.
            add_vars(&mut self.numbers.sites.open, &open_vars(ty, function));
        }
        self.numbers.sites.joined = joined;
        let mut constants = Constants {
            engine: self,
            function,
            references: Vec::new(),
        };
        for (eq, _) in equations {
            constants.equation(eq);
        }
        let references = constants.references;
        for (span, target, is_local) in references {
            let Some(types) = self.numbers.references.remove(&span) else {
                continue;
            };
            let prefix = if is_local {
                format!("{target}.")
            } else {
                String::new()
            };
            let types: BTreeMap<String, Ty> = types
                .iter()
                .map(|(var, ty)| {
                    let ty = with_declared_names(&self.named(ty), &self.env.type_modules);
                    (format!("{prefix}{var}"), ty)
                })
                .collect();
            let callers = types
                .iter()
                .map(|(var, ty)| (var.clone(), open_vars(ty, function)))
                .collect();
            self.numbers.sites.references.insert(
                span,
                Reference {
                    target,
                    is_local,
                    types,
                    callers,
                },
            );
        }
        std::mem::take(&mut self.numbers.sites)
    }
}

/// The types of the variables of a constructor in two instances of its result type.
fn constructor_types(
    result: &Ty,
    actual: &Ty,
    expected: &Ty,
) -> (BTreeMap<String, Ty>, BTreeMap<String, Ty>) {
    let (mut from, mut to) = (BTreeMap::new(), BTreeMap::new());
    match_vars(result, actual, &mut from);
    match_vars(result, expected, &mut to);
    (from, to)
}

/// Visits the expressions of a function, finds the constants among them, and collects the
/// references to functions.
struct Constants<'e, 'a> {
    engine: &'e mut TypeEngine<'a>,
    function: &'e str,
    /// The range of a reference, the name of its function, and whether it is local.
    references: Vec<(ByteRange, String, bool)>,
}

impl Constants<'_, '_> {
    fn equation(&mut self, eq: &FunEq) {
        for param in &eq.params {
            self.pattern(param);
        }
        for clause in &eq.where_clauses {
            for item in &clause.node {
                if let WhereItem::Eq(eq) = &item.node {
                    self.equation(eq);
                }
            }
        }
        self.body(&eq.body);
    }

    fn body(&mut self, body: &EqBody) {
        match body {
            EqBody::Simple(expr) => {
                self.value(expr);
            }
            EqBody::Guarded(branches) => {
                for branch in branches {
                    if let GuardCond::Expr(cond) = &branch.node.cond.node {
                        self.value(cond);
                    }
                    self.value(&branch.node.body);
                }
            }
            EqBody::With {
                scrutinee,
                branches,
            } => {
                self.value(scrutinee);
                for branch in branches {
                    self.pattern(&branch.node.pat);
                    self.body(&branch.node.body);
                }
            }
        }
    }

    fn pattern(&mut self, pattern: &Spanned<Pattern>) {
        let literal = match &pattern.node {
            Pattern::Nat(n) => BigInt::from_nat(n.clone()),
            Pattern::NegNat(n) => BigInt::from_nat(n.clone()).negate(),
            Pattern::Lazy(inner) => return self.pattern(inner),
            Pattern::Tuple(parts)
            | Pattern::List(parts)
            | Pattern::Or(parts)
            | Pattern::Con { args: parts, .. } => {
                return parts.iter().for_each(|part| self.pattern(part));
            }
            Pattern::Cons(head, tail) => {
                self.pattern(head);
                return self.pattern(tail);
            }
            Pattern::Record { fields, .. } | Pattern::AnonRecord { fields, .. } => {
                return fields.iter().for_each(|(_, part)| self.pattern(part));
            }
            _ => return,
        };
        if let Some(ty) = self.operand_ty(pattern.span)
            && !ty.contains(&literal)
        {
            self.report(pattern.span, &literal, ty);
        }
    }

    fn operand_ty(&self, span: ByteRange) -> Option<FixedTy> {
        fixed_ty(&self.engine.numbers.sites.operands.get(&span)?.ty)
    }

    fn report(&mut self, span: ByteRange, value: &BigInt, ty: FixedTy) {
        let value = value.to_string();
        let value = if value.len() > 80 {
            format!(
                "the number of {} digits",
                value.trim_start_matches('-').len()
            )
        } else {
            format!("`{value}`")
        };
        let engine = &mut *self.engine;
        engine.bag.push(with_optional_help(
            Diagnostic::error(
                DiagnosticCode::from_static("E02128"),
                span_for(engine.file, engine.source, span),
                format!("{value} does not fit in `{ty}`"),
            ),
            Some(format!("`{ty}` holds {} to {}", ty.min(), ty.max())),
        ));
    }

    /// The value of `expr` when it is a constant. `None` after a report too.
    fn value(&mut self, expr: &Spanned<Expr>) -> Option<BigInt> {
        let value = self.constant(expr)?;
        let Some(ty) = self
            .engine
            .numbers
            .sites
            .nat_to_fixed
            .get(&expr.span)
            .copied()
        else {
            return Some(value);
        };
        self.checked(expr.span, value, ty)
    }

    fn checked(&mut self, span: ByteRange, value: BigInt, ty: FixedTy) -> Option<BigInt> {
        if ty.contains(&value) {
            return Some(value);
        }
        self.report(span, &value, ty);
        None
    }

    fn constant(&mut self, expr: &Spanned<Expr>) -> Option<BigInt> {
        match &expr.node {
            Expr::Nat(n) => return Some(BigInt::from_nat(n.clone())),
            Expr::Var(_) | Expr::Qualified(_) | Expr::FieldAccess { .. } => {
                return self.name(expr);
            }
            Expr::Neg(inner) => {
                let value = self.value(inner)?.negate();
                return match self.operand_ty(expr.span) {
                    Some(ty) => self.checked(expr.span, value, ty),
                    None => Some(value),
                };
            }
            Expr::BinOp { op, lhs, rhs } => {
                let (lhs, rhs) = (self.value(lhs), self.value(rhs));
                let (lhs, rhs) = (lhs?, rhs?);
                return self.operator(*op, expr.span, &lhs, &rhs);
            }
            Expr::App(..) => {
                let mut args = Vec::new();
                let mut head = expr;
                while let Expr::App(function, arg) = &head.node {
                    args.push(&**arg);
                    head = function;
                }
                self.value(head);
                let args: Vec<_> = args.into_iter().rev().map(|arg| self.value(arg)).collect();
                let name = *self.engine.numbers.standard.get(&head.span)?;
                let args: Option<Vec<_>> = args.into_iter().collect();
                return match fixed_int::call(name, &args?)? {
                    Ok(value) => Some(value),
                    Err(FixedError::Overflow(ty)) => {
                        self.report_call(expr.span, ty);
                        None
                    }
                    Err(_) => None,
                };
            }
            Expr::Tuple(parts) | Expr::List(parts) => {
                for part in parts {
                    self.value(part);
                }
            }
            Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
                for (_, field) in fields {
                    self.value(field);
                }
            }
            Expr::RecordUpdate { base, ops } => {
                self.value(base);
                for op in ops {
                    self.value(&op.value);
                }
            }
            Expr::Lazy(inner) => {
                self.value(inner);
            }
            Expr::Ternary {
                cond,
                then_br,
                else_br,
            } => {
                for part in [cond, then_br, else_br] {
                    self.value(part);
                }
            }
            Expr::Case {
                scrutinee,
                branches,
            } => {
                self.value(scrutinee);
                for branch in branches {
                    self.pattern(&branch.node.pat);
                    self.body(&branch.node.body);
                }
            }
            Expr::Assume { cond, body } => {
                self.value(cond);
                self.value(body);
            }
            Expr::Perform { args, .. } => {
                for arg in args {
                    self.value(arg);
                }
            }
            Expr::Handle {
                body,
                return_clauses,
                op_clauses,
            } => {
                self.value(body);
                for clause in return_clauses {
                    self.pattern(&clause.node.pat);
                    self.value(&clause.node.body);
                }
                for clause in op_clauses {
                    for param in &clause.node.params {
                        self.pattern(param);
                    }
                    self.value(&clause.node.body);
                }
            }
            Expr::Lambda { params, body } => {
                for param in params {
                    self.pattern(param);
                }
                self.value(body);
            }
            Expr::Unit
            | Expr::Con(_)
            | Expr::Rat(_)
            | Expr::Char(_)
            | Expr::String(_)
            | Expr::Symbol(_)
            | Expr::Resume => {}
        }
        None
    }

    /// The value of a bound of a type, or `None` for another name, which is noted.
    fn name(&mut self, expr: &Spanned<Expr>) -> Option<BigInt> {
        let span = expr.span;
        if let Some(canonical) = self.engine.numbers.standard.get(&span).copied() {
            let bound = |f: fn(FixedTy) -> BigInt| Some(f(self.operand_ty(span)?));
            return match canonical {
                "Bounded.minBound" => bound(FixedTy::min),
                "Bounded.maxBound" => bound(FixedTy::max),
                _ => fixed_int::call(canonical, &[])?.ok(),
            };
        }
        let is_reference = self.engine.numbers.references.contains_key(&span);
        let name = match &expr.node {
            Expr::Var(name) => name.as_str(),
            Expr::Qualified(segments) => segments.last()?,
            Expr::FieldAccess { target, field } => {
                let is_module = extract_field_chain_ty(&target.node, field).is_some();
                if !(is_module && is_reference) {
                    self.value(target);
                    return None;
                }
                field
            }
            _ => return None,
        };
        if is_reference {
            let is_local = matches!(expr.node, Expr::Var(_))
                && self.engine.numbers.local_functions.contains(name);
            let target = if is_local {
                format!("{}.{name}", self.function)
            } else {
                name.to_owned()
            };
            self.references.push((span, target, is_local));
        }
        None
    }

    fn operator(
        &mut self,
        op: BinOp,
        span: ByteRange,
        lhs: &BigInt,
        rhs: &BigInt,
    ) -> Option<BigInt> {
        let result = match self.operand_ty(span) {
            Some(ty) => ty.arithmetic(op, lhs, rhs),
            None => exact(op, lhs, rhs)?.map_err(FixedError::Number),
        };
        match result {
            Ok(value) => Some(value),
            Err(FixedError::Overflow(ty)) => {
                self.report_call(span, ty);
                None
            }
            Err(_) => None,
        }
    }

    /// Reports the result of an operation that has no value in the range of `ty`.
    fn report_call(&mut self, span: ByteRange, ty: FixedTy) {
        let engine = &mut *self.engine;
        engine.bag.push(
            Diagnostic::error(
                DiagnosticCode::from_static("E02128"),
                span_for(engine.file, engine.source, span),
                format!("the result does not fit in `{ty}`"),
            )
            .with_help(format!("`{ty}` holds {} to {}", ty.min(), ty.max())),
        );
    }
}

/// The result of an operator on `Int` and `Nat`. `None` for an operator whose result is no
/// integer, and when an operand or the result has more than 4096 bits, which the program
/// calculates when it runs.
fn exact(op: BinOp, lhs: &BigInt, rhs: &BigInt) -> Option<Result<BigInt, NumericError>> {
    const MAX_BITS: u64 = 4096;
    let (lhs_bits, rhs_bits) = (lhs.magnitude().bit_len(), rhs.magnitude().bit_len());
    if lhs_bits.max(rhs_bits) > MAX_BITS {
        return None;
    }
    let meter = &mut Unmetered;
    let result = match op {
        BinOp::Add => lhs.checked_add(rhs, meter),
        BinOp::Sub => lhs.checked_sub(rhs, meter),
        BinOp::Mul => lhs.checked_mul(rhs, meter),
        BinOp::Mod => lhs.div_rem_trunc(rhs, meter).map(|(_, rem)| rem),
        BinOp::Pow => {
            // The fewest bits of the power.
            let bits = rhs.magnitude().to_u64().and_then(|n| {
                let bits = lhs_bits.checked_sub(1)?.checked_mul(n);
                Some(bits.unwrap_or(u64::MAX))
            });
            if !rhs.is_neg() && lhs_bits > 1 && bits.is_none_or(|bits| bits >= MAX_BITS) {
                return None;
            }
            lhs.checked_pow(rhs, meter)
        }
        _ => return None,
    };
    let is_small = |n: &BigInt| n.magnitude().bit_len() <= MAX_BITS;
    if result.as_ref().is_ok_and(|n| !is_small(n)) {
        return None;
    }
    Some(result)
}
