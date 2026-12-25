//! The one type of the parts of a value: the branches of a `case`, the guards and the
//! equations of a function, and the operands of `++`.
//!
//! Parts that have no common type are an error. The first one never decides silently.

use std::collections::BTreeMap;

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticCode};
use crate::syntax::{EqBody, FunEq, Pattern, Spanned};

use super::{Pred, Ty, TypeEngine, TypeErrKind, span_for};

/// What is known at a part of an expression.
#[derive(Clone, Copy)]
pub(super) struct Known<'a> {
    pub(super) assumptions: &'a [Pred],
    pub(super) local_eqs: &'a BTreeMap<usize, Ty>,
}

/// The type of the equations of a local function that were checked so far.
pub(super) struct Equations<'a> {
    pub(super) ty: Ty,
    /// The type of the result of each equation.
    results: Vec<(&'a FunEq, Ty)>,
}

/// The place of the result of `body`, for a diagnostic.
pub(super) fn body_span(body: &EqBody, whole: ByteRange) -> ByteRange {
    match body {
        EqBody::Simple(expr) => expr.span,
        EqBody::Guarded(_) | EqBody::With { .. } => whole,
    }
}

/// Whether `pat` compares a number. The type of such a pattern is only a lower bound.
fn has_number(pat: &Pattern) -> bool {
    let any = |pats: &[Spanned<Pattern>]| pats.iter().any(|p| has_number(&p.node));
    match pat {
        Pattern::Nat(_) | Pattern::NegNat(_) | Pattern::Rat(_) | Pattern::NegRat(_) => true,
        Pattern::Lazy(inner) => has_number(&inner.node),
        Pattern::Tuple(pats) | Pattern::List(pats) | Pattern::Or(pats) => any(pats),
        Pattern::Con { args, .. } => any(args),
        Pattern::Cons(head, tail) => has_number(&head.node) || has_number(&tail.node),
        Pattern::Record { fields, .. } | Pattern::AnonRecord { fields, .. } => {
            fields.iter().any(|(_, p)| has_number(&p.node))
        }
        Pattern::Wildcard
        | Pattern::Var(_)
        | Pattern::Unit
        | Pattern::Bool(_)
        | Pattern::Char(_)
        | Pattern::String(_)
        | Pattern::Symbol(_) => false,
    }
}

/// The parameters and the result of a function of `count` parameters.
fn parts(ty: &Ty, count: usize) -> Option<(Vec<Ty>, Ty)> {
    let mut params = Vec::with_capacity(count);
    let mut ty = ty.clone();
    for _ in 0..count {
        let Ty::Fun { param, ret, .. } = ty else {
            return None;
        };
        params.push(*param);
        ty = *ret;
    }
    Some((params, ty))
}

/// `ty` with `Rat` for the exact numbers in it.
fn widest(ty: &Ty) -> Ty {
    match ty {
        Ty::Nat | Ty::Int => Ty::Rat,
        Ty::List(a) => Ty::List(Box::new(widest(a))),
        Ty::Maybe(a) => Ty::Maybe(Box::new(widest(a))),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(widest).collect()),
        Ty::App(f, a) => Ty::App(f.clone(), Box::new(widest(a))),
        _ => ty.clone(),
    }
}

/// The function type `ty` with other parameters and another result.
fn with_parts(ty: &Ty, params: &[Ty], result: &Ty) -> Ty {
    match (ty, params) {
        (
            Ty::Fun {
                multiplicity,
                param_name,
                effect,
                ret,
                ..
            },
            [first, rest @ ..],
        ) => Ty::Fun {
            multiplicity: *multiplicity,
            param_name: param_name.clone(),
            param: Box::new(first.clone()),
            effect: effect.clone(),
            ret: Box::new(with_parts(ret, rest, result)),
        },
        _ => result.clone(),
    }
}

impl<'a> Equations<'a> {
    pub(super) fn new(eq: &'a FunEq, ty: Ty) -> Self {
        let result = parts(&ty, eq.params.len()).map_or_else(|| ty.clone(), |(_, ret)| ret);
        Self {
            ty,
            results: vec![(eq, result)],
        }
    }
}

impl TypeEngine<'_> {
    fn report_join(&mut self, span: ByteRange, message: String) {
        self.bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E02101"),
            span_for(self.file, self.source, span),
            message,
        ));
    }

    /// The one type of the `parts` so far, of type `prev`, and of the part at `span`, of type
    /// `ty`. `outside` is known around the parts and `inside` in this one.
    pub(super) fn join_part(
        &mut self,
        parts: &str,
        prev: Ty,
        ty: &Ty,
        span: ByteRange,
        outside: Known<'_>,
        inside: Known<'_>,
    ) -> Ty {
        if let Some(joined) = self.join_tys(&prev, ty, outside.assumptions, outside.local_eqs) {
            return joined;
        }
        // The pattern of a part can make the two types equal inside it.
        if self
            .unify_sub(ty, &prev, inside.assumptions, inside.local_eqs)
            .is_ok()
        {
            return prev;
        }
        let (prev_ty, ty) = (self.resolve(&prev), self.resolve(ty));
        self.report_join(
            span,
            format!("{parts} have incompatible types `{prev_ty}` and `{ty}`"),
        );
        prev
    }

    /// The type of the elements of `xs ++ ys`.
    pub(super) fn join_elements(
        &mut self,
        left: &Ty,
        right: &Ty,
        span: ByteRange,
        known: Known<'_>,
    ) -> Ty {
        if let Some(joined) = self.join_tys(left, right, known.assumptions, known.local_eqs) {
            return joined;
        }
        let (first, right) = (self.resolve(left), self.resolve(right));
        self.report_join(
            span,
            format!(
                "operator `++` requires lists of one element type, found `{}` and `{}`",
                Ty::List(Box::new(first)),
                Ty::List(Box::new(right))
            ),
        );
        left.clone()
    }

    /// The type of `xs ++ ys` when the type `open` of one operand is not known yet.
    pub(super) fn join_open_operand(
        &mut self,
        open: &Ty,
        other: &Ty,
        span: ByteRange,
        known: Known<'_>,
    ) -> Ty {
        if !matches!(other, Ty::String | Ty::List(_) | Ty::Meta { .. }) {
            self.report_join(
                span,
                format!("operator `++` requires `String` or `List` operands, found `{other}`"),
            );
            return self.fresh_meta();
        }
        if let Err(err) = self.unify_sub(open, other, known.assumptions, known.local_eqs) {
            self.emit_type_err(span, err);
        }
        other.clone()
    }

    /// Adds the equation `eq`, of type `ty`, to the equations of the same function.
    pub(super) fn join_equation<'e>(
        &mut self,
        equations: &mut Equations<'e>,
        eq: &'e FunEq,
        ty: &Ty,
        span: ByteRange,
        inside: Known<'_>,
    ) {
        let count = eq.params.len();
        let prev = self.resolve(&equations.ty);
        let ty = self.resolve(ty);
        let (Some((prev_params, prev_ret)), Some((params, ret))) =
            (parts(&prev, count), parts(&ty, count))
        else {
            self.emit_type_err(span, TypeErrKind::mismatch(ty, prev));
            return;
        };
        let mut joined = Vec::with_capacity(count);
        for ((prev, param), pat) in prev_params.iter().zip(&params).zip(&eq.params) {
            joined.push(self.join_parameter(prev, param, pat, inside));
        }
        let none = BTreeMap::new();
        let outside = Known {
            assumptions: &[],
            local_eqs: &none,
        };
        let result = self.join_part(
            "equations",
            prev_ret,
            &ret,
            body_span(&eq.body, span),
            outside,
            inside,
        );
        // Only the effects can differ now.
        let whole = with_parts(&prev, &joined, &result);
        let this = with_parts(&ty, &joined, &result);
        if let Err(err) = self.unify_sub(&this, &whole, inside.assumptions, inside.local_eqs) {
            self.emit_type_err(span, err);
        }
        equations.ty = self.resolve(&whole);
        equations.results.push((eq, ret));
    }

    /// The type of a parameter that both the equations before, `prev`, and this one accept.
    fn join_parameter(
        &mut self,
        prev: &Ty,
        param: &Ty,
        pat: &Spanned<Pattern>,
        inside: Known<'_>,
    ) -> Ty {
        let Known {
            assumptions,
            local_eqs,
        } = inside;
        let first = self.unify_sub(prev, param, assumptions, local_eqs);
        let Err(err) = first else {
            return prev.clone();
        };
        if has_number(&pat.node) {
            // `0` matches a value of every number type.
            let (result, _) =
                self.with_nat(|engine| engine.unify_sub(param, prev, assumptions, local_eqs));
            if result.is_ok() {
                return prev.clone();
            }
        } else if self.unify_sub(param, prev, assumptions, local_eqs).is_ok() {
            return param.clone();
        }
        self.emit_type_err(pat.span, err);
        prev.clone()
    }

    /// Converts the results of the equations to the type of the function.
    pub(super) fn convert_equations(&mut self, equations: &Equations<'_>) {
        for (eq, ret) in &equations.results {
            if let Some((_, expected)) = parts(&self.resolve(&equations.ty), eq.params.len()) {
                self.convert_body(&eq.body, ret, &expected);
            }
        }
    }

    /// Checks that a local function of type `ty` has the type `used`, which the uses before
    /// its definition gave it, and converts its results.
    pub(super) fn check_earlier_uses(
        &mut self,
        equations: &Equations<'_>,
        used: &Ty,
        span: ByteRange,
    ) {
        // A use before the definition does not see the effects of a binding.
        let ty = match &equations.ty {
            Ty::Eff(_, value) if !matches!(self.resolve(used), Ty::Eff(..)) => value,
            ty => ty,
        };
        let none = BTreeMap::new();
        let (result, converted) = self.with_nat(|engine| engine.unify_sub(ty, used, &[], &none));
        if let Err(err) = result {
            if !self.differs_in_number_arguments(equations, ty, used) {
                self.emit_type_err(span, err);
            }
            return;
        }
        if converted {
            for (eq, ret) in &equations.results {
                if let Some((_, expected)) = parts(&self.resolve(used), eq.params.len()) {
                    self.convert_body(&eq.body, ret, &expected);
                }
            }
        }
    }

    /// Whether only the sizes of the numbers in the parameters of `ty` and `used` differ. In
    /// `go n = n == 0 ? 0 : go (n - 1)`, the literal makes `n` a `Nat` and the call passes
    /// an `Int`. This is accepted, because a literal has no type of its use yet.
    fn differs_in_number_arguments(
        &mut self,
        equations: &Equations<'_>,
        ty: &Ty,
        used: &Ty,
    ) -> bool {
        let count = equations.results[0].0.params.len();
        let (ty, used) = (self.resolve(ty), self.resolve(used));
        let widened = |ty: &Ty| {
            let (params, ret) = parts(ty, count)?;
            let params: Vec<Ty> = params.iter().map(widest).collect();
            Some(with_parts(ty, &params, &ret))
        };
        let (Some(ty), Some(used)) = (widened(&ty), widened(&used)) else {
            return false;
        };
        self.unify_sub(&ty, &used, &[], &BTreeMap::new()).is_ok()
    }
}
