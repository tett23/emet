//! The floating-point types `Float` and `Double` (Emet ADR 0146).
//!
//! A numeric literal has a floating-point type where the expected type is one, and next to an
//! operand of one. The type checker records these literals in
//! [`NumberSites::literals`](super::numbers::NumberSites).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode};
use crate::floating;
use crate::numeric::BigRat;
use crate::syntax::{BinOp, Expr, FloatWidth, Pattern, Spanned};

use super::{
    ClassConstraint, EffRow, Pred, ScopeEnv, Ty, TypeEngine, TypeEnv, span_for, subst_skolem,
    ty_has_forall, with_optional_help,
};

/// The builtin type `name`, unless the module has a type of this name.
pub(super) fn builtin_type(name: &str, env: Option<&TypeEnv>) -> Option<FloatWidth> {
    let is_declared = env
        .is_some_and(|env| env.has_type(name) || env.unqualified_type_canonical.contains_key(name));
    FloatWidth::from_name(name).filter(|_| !is_declared)
}

/// The floating-point type `ty`.
pub(super) fn width_of(ty: &Ty) -> Option<FloatWidth> {
    match ty.unlazy().strip_refined() {
        Ty::Floating(width) => Some(*width),
        _ => None,
    }
}

/// The floating-point type of a part of a value of the type `ty`. A function has no parts.
pub(super) fn part_of(ty: &Ty) -> Option<FloatWidth> {
    match ty.unlazy().strip_refined() {
        Ty::Floating(width) => Some(*width),
        Ty::List(a) | Ty::Maybe(a) => part_of(a),
        Ty::Tuple(parts) => parts.iter().find_map(part_of),
        Ty::App(f, a) => part_of(f).or_else(|| part_of(a)),
        Ty::RecordRow(row) => row.fields.values().find_map(part_of),
        _ => None,
    }
}

/// The type variables of one function for which its body has numeric literals, or for which it
/// refers to a function that has some.
#[derive(Debug, Default)]
pub struct LiteralVars(Mutex<BTreeSet<String>>);

impl LiteralVars {
    fn contains(&self, name: &str) -> bool {
        self.0.lock().is_ok_and(|names| names.contains(name))
    }

    /// Adds `name`, and returns whether it is new.
    fn insert(&self, name: &str) -> bool {
        self.0
            .lock()
            .is_ok_and(|mut names| names.insert(name.to_owned()))
    }
}

/// A type variable of a function.
#[derive(Debug, Clone)]
pub(super) struct LiteralVar {
    function: Arc<LiteralVars>,
    name: String,
}

impl LiteralVar {
    pub(super) fn new(function: &Arc<LiteralVars>, name: &str) -> Self {
        Self {
            function: Arc::clone(function),
            name: name.to_owned(),
        }
    }

    fn has_literal(&self) -> bool {
        self.function.contains(&self.name)
    }
}

/// The type that a reference gives a type variable of a function.
#[derive(Debug, Clone)]
pub(super) struct LiteralRef {
    span: ByteRange,
    var: LiteralVar,
    ty: ReferredTy,
}

#[derive(Debug, Clone)]
enum ReferredTy {
    /// A type variable of the function around the reference.
    Var(LiteralVar),
    /// A type that no literal has, as it is shown.
    Other(String),
}

/// Passes the type variables with literals to the functions that refer to them, and reports the
/// references that give one of them a type without literals.
pub(super) fn check_literal_refs(
    file: &str,
    source: &str,
    refs: Vec<LiteralRef>,
    bag: &mut DiagnosticBag,
) {
    loop {
        let mut has_new = false;
        for reference in &refs {
            if let ReferredTy::Var(caller) = &reference.ty
                && reference.var.has_literal()
            {
                has_new |= caller.function.insert(&caller.name);
            }
        }
        if !has_new {
            break;
        }
    }
    for LiteralRef { span, var, ty } in refs {
        let ReferredTy::Other(ty) = ty else {
            continue;
        };
        if var.has_literal() {
            let name = &var.name;
            let error = Diagnostic::error(
                DiagnosticCode::from_static("E02101"),
                span_for(file, source, span),
                format!(
                    "the function has a numeric literal of the type `{name}`, which is `{ty}` here"
                ),
            );
            bag.push(error.with_help(
                "a literal can be a `Nat`, an `Int`, a `Rat`, a `Float`, or a `Double`",
            ));
        }
    }
}

/// The type that the result of an application should have.
pub(super) struct ExpectedResult {
    /// The range of the function that the application starts with.
    head: ByteRange,
    arguments: usize,
    ty: Ty,
}

/// Where an expression is checked.
pub(super) struct Place<'p, 's> {
    pub(super) scope: &'p ScopeEnv<'s>,
    pub(super) assumptions: &'p [Pred],
    pub(super) local_eqs: &'p BTreeMap<usize, Ty>,
    pub(super) ambient: &'p EffRow,
}

/// The function that the application `expr` starts with, and the number of its arguments.
fn application(expr: &Expr) -> Option<(&Spanned<Expr>, usize)> {
    let Expr::App(function, _) = expr else {
        return None;
    };
    let (mut head, mut arguments) = (&**function, 1);
    while let Expr::App(function, _) = &head.node {
        head = function;
        arguments += 1;
    }
    Some((head, arguments))
}

impl TypeEngine<'_> {
    /// Checks `expr` where the type `expected` has a floating-point part, and gives the
    /// literals in it their types. `None` when `expr` has the type that it has elsewhere.
    pub(super) fn check_floating(
        &mut self,
        expr: &Expr,
        span: ByteRange,
        expected: &Ty,
        place: &Place<'_, '_>,
        refs: &mut BTreeSet<String>,
    ) -> Option<Ty> {
        if part_of(expected).is_none() && !self.has_literal_var(expected, expr) {
            return None;
        }
        let is_fraction = matches!(expr, Expr::Rat(_));
        let is_number =
            width_of(expected).is_some() || self.literal_var(expected, is_fraction).is_some();
        let mut check = |engine: &mut Self, expr: &Spanned<Expr>, ty: &Ty| {
            engine.check_expr(
                &expr.node,
                expr.span,
                ty,
                place.scope,
                place.assumptions,
                place.local_eqs,
                refs,
                place.ambient,
            )
        };
        match (expr, expected.unlazy().strip_refined()) {
            (Expr::Nat(_) | Expr::Rat(_), ty) if is_number => {
                self.literal_at(ty, is_fraction);
                self.numbers.literal(span, ty);
            }
            (Expr::Neg(inner), ty) if is_number => {
                check(self, inner, ty);
                self.note_operands(span, ty, None);
            }
            (
                Expr::BinOp {
                    op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div,
                    lhs,
                    rhs,
                },
                ty,
            ) if is_number => {
                check(self, lhs, ty);
                check(self, rhs, ty);
                self.note_operands(span, ty, Some(ty));
            }
            (Expr::List(elems), Ty::List(elem)) => {
                for expr in elems {
                    check(self, expr, elem);
                }
            }
            (Expr::Tuple(elems), Ty::Tuple(types)) if elems.len() == types.len() => {
                for (expr, ty) in elems.iter().zip(types) {
                    check(self, expr, ty);
                }
            }
            (
                Expr::BinOp {
                    op: op @ (BinOp::Cons | BinOp::Concat),
                    lhs,
                    rhs,
                },
                list @ Ty::List(elem),
            ) => {
                let left = if *op == BinOp::Cons { &**elem } else { list };
                let left = check(self, lhs, left);
                let right = check(self, rhs, list);
                let (assumptions, local_eqs) = (place.assumptions, place.local_eqs);
                self.check_binop(*op, &left, &right, span, assumptions, local_eqs);
            }
            (Expr::App(..), ty) => {
                let (head, arguments) = application(expr)?;
                self.expected_result = Some(ExpectedResult {
                    head: head.span,
                    arguments,
                    ty: ty.clone(),
                });
                return None;
            }
            _ => return None,
        }
        Some(expected.clone())
    }

    /// Whether a numeric literal can have the type `ty`, a type variable with an instance of
    /// `Num`, or of `Fractional` for a literal with a point or an exponent.
    fn literal_var(&self, ty: &Ty, is_fraction: bool) -> Option<&LiteralVar> {
        let Ty::Skolem { id, .. } = ty.unlazy().strip_refined() else {
            return None;
        };
        let var = self.literal_vars.get(id)?;
        let goal = ClassConstraint {
            class_name: if is_fraction { "Fractional" } else { "Num" }.to_owned(),
            args: vec![ty.unlazy().strip_refined().clone()],
        };
        self.entails_class(&goal, &self.assumed_classes, 0)
            .then_some(var)
    }

    /// Records that the function has a literal of the type `ty`. Returns whether the literal
    /// can have this type variable.
    pub(super) fn literal_at(&self, ty: &Ty, is_fraction: bool) -> bool {
        let var = self.literal_var(ty, is_fraction);
        if let Some(var) = var {
            var.function.insert(&var.name);
        }
        var.is_some()
    }

    /// Whether `expr` has numeric literals, and `ty` a type variable that they can have.
    fn has_literal_var(&self, ty: &Ty, expr: &Expr) -> bool {
        fn has_var(vars: &BTreeMap<usize, LiteralVar>, ty: &Ty) -> bool {
            match ty.unlazy().strip_refined() {
                Ty::Skolem { id, .. } => vars.contains_key(id),
                Ty::List(a) | Ty::Maybe(a) => has_var(vars, a),
                Ty::Tuple(parts) => parts.iter().any(|part| has_var(vars, part)),
                Ty::App(f, a) => has_var(vars, f) || has_var(vars, a),
                _ => false,
            }
        }
        !self.literal_vars.is_empty()
            && has_var(&self.literal_vars, ty)
            && floating::has_literal(expr)
    }

    /// Records the types of the references of this function to functions that may have literals.
    pub(super) fn note_literal_refs(&mut self) {
        let mut refs = Vec::new();
        for (span, var, ty) in std::mem::take(&mut self.pending_literals) {
            let ty = self.resolve(&ty);
            let ty = match ty.unlazy().strip_refined() {
                // A type that nothing decides is `Rat`.
                Ty::Nat | Ty::Int | Ty::Rat | Ty::Floating(_) | Ty::Meta { .. } => continue,
                Ty::Skolem { id, .. } if let Some(caller) = self.literal_vars.get(id) => {
                    ReferredTy::Var(caller.clone())
                }
                ty => ReferredTy::Other(ty.to_string()),
            };
            refs.push(LiteralRef { span, var, ty });
        }
        self.env.literal_refs.borrow_mut().extend(refs);
    }

    /// Compares the result of the function at `head`, which has the type `function`, with the
    /// expected type of its application, before its arguments are checked.
    pub(super) fn use_expected_result(
        &mut self,
        head: ByteRange,
        function: &Ty,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) {
        let Some(expected) = self.expected_result.take_if(|e| e.head == head) else {
            return;
        };
        let mut result = self.instantiate_forall(&subst_skolem(&self.resolve(function), local_eqs));
        for _ in 0..expected.arguments {
            // The type of a result may depend on a named argument.
            let Ty::Fun {
                param_name: None,
                ret,
                ..
            } = result.unlazy()
            else {
                return;
            };
            result = (**ret).clone();
        }
        if !ty_has_forall(&result) {
            // The check of the whole application reports a mismatch.
            let _ = self.unify_sub(&result, &expected.ty, assumptions, local_eqs);
        }
    }

    /// The types of the operands of `op`. A literal next to a floating-point number has the
    /// type of that number.
    pub(super) fn infer_operands(
        &mut self,
        op: BinOp,
        lhs: &Spanned<Expr>,
        rhs: &Spanned<Expr>,
        place: &Place<'_, '_>,
        refs: &mut BTreeSet<String>,
    ) -> (Ty, Ty) {
        let mut infer = |engine: &mut Self, expr: &Spanned<Expr>| {
            engine.infer_expr(
                &expr.node,
                expr.span,
                place.scope,
                place.assumptions,
                place.local_eqs,
                refs,
                place.ambient,
            )
        };
        let takes_numbers = !matches!(op, BinOp::And | BinOp::Or | BinOp::Concat | BinOp::Cons);
        let (left, right) = (
            floating::is_literal(&lhs.node),
            floating::is_literal(&rhs.node),
        );
        if !takes_numbers || left == right {
            return (infer(self, lhs), infer(self, rhs));
        }
        let (literal, other) = if left { (lhs, rhs) } else { (rhs, lhs) };
        let other = infer(self, other);
        let ty = subst_skolem(&self.resolve(&other), place.local_eqs);
        let is_fraction = floating::has_fraction(&literal.node);
        let literal = if width_of(&ty).is_some() || self.literal_var(&ty, is_fraction).is_some() {
            self.check_expr(
                &literal.node,
                literal.span,
                ty.unlazy().strip_refined(),
                place.scope,
                place.assumptions,
                place.local_eqs,
                refs,
                place.ambient,
            )
        } else {
            infer(self, literal)
        };
        if left {
            (literal, other)
        } else {
            (other, literal)
        }
    }

    /// The type of the result of the arithmetic operator `op`, when an operand is a
    /// floating-point number.
    pub(super) fn check_floating_arithmetic(
        &mut self,
        op: BinOp,
        lhs: &Ty,
        rhs: &Ty,
        span: ByteRange,
        assumptions: &[Pred],
        local_eqs: &BTreeMap<usize, Ty>,
    ) -> Option<Ty> {
        let (left, right) = (width_of(lhs), width_of(rhs));
        let width = left.or(right)?;
        let ty = Ty::Floating(width);
        for operand in [lhs, rhs] {
            if matches!(operand, Ty::Meta { .. })
                && let Err(err) = self.unify_sub(operand, &ty, assumptions, local_eqs)
            {
                self.emit_type_err(span, err);
            }
        }
        let (lhs, rhs) = (self.resolve(lhs), self.resolve(rhs));
        let (message, help) = if width_of(&lhs) != width_of(&rhs) {
            // The operand that is not of the type in the message.
            let other = if left == Some(width) { &rhs } else { &lhs };
            (
                format!(
                    "arithmetic `{op}` requires operands of one type, found `{lhs}` and `{rhs}`"
                ),
                conversion_help(&ty, other),
            )
        } else if matches!(op, BinOp::Mod | BinOp::Pow) {
            (format!("operator `{op}` has no result for `{ty}`"), None)
        } else {
            return Some(ty);
        };
        self.mismatch_spans.push(span);
        let error = Diagnostic::error(
            DiagnosticCode::from_static("E02101"),
            span_for(self.file, self.source, span),
            message,
        );
        self.bag.push(with_optional_help(error, help));
        Some(self.fresh_meta())
    }

    /// Checks that the numeric literal `pattern` can be rounded to the type `width`.
    pub(super) fn check_floating_pattern(
        &mut self,
        width: FloatWidth,
        pattern: &Pattern,
        span: ByteRange,
    ) -> bool {
        let number = match pattern {
            Pattern::Nat(n) | Pattern::NegNat(n) => BigRat::from_nat(n.clone()),
            Pattern::Rat(r) | Pattern::NegRat(r) => r.clone(),
            _ => return true,
        };
        let Err(err) = floating::pattern(width, &number) else {
            return true;
        };
        self.bag.push(Diagnostic::error(
            DiagnosticCode::from_static(err.code()),
            span_for(self.file, self.source, span),
            err.to_string(),
        ));
        false
    }

    /// Records the value of `Double.fromRational` or `Float.fromRational` at `span` when its
    /// argument is a literal, which is rounded once.
    pub(super) fn note_rounded_literal(
        &mut self,
        span: ByteRange,
        head: ByteRange,
        arg: &Spanned<Expr>,
    ) {
        let width = match self.numbers.standard_name(head) {
            Some("Double.fromRational") => FloatWidth::F64,
            Some("Float.fromRational") => FloatWidth::F32,
            _ => return,
        };
        if !floating::is_literal(&arg.node) {
            return;
        }
        match floating::literal(width, &arg.node) {
            Ok(_) => self.numbers.literal(span, &Ty::Floating(width)),
            Err(err) => self.bag.push(Diagnostic::error(
                DiagnosticCode::from_static(err.code()),
                span_for(self.file, self.source, arg.span),
                err.to_string(),
            )),
        }
    }
}

/// The help for a number of the type `found` where the floating-point type `expected` is
/// needed.
pub(super) fn conversion_help(expected: &Ty, found: &Ty) -> Option<String> {
    let width = width_of(expected)?;
    let function = match found.unlazy().strip_refined() {
        Ty::Nat | Ty::Int => "fromIntegral",
        Ty::Rat => "fromRational",
        Ty::Floating(FloatWidth::F32) if width == FloatWidth::F64 => "float2Double",
        Ty::Floating(FloatWidth::F64) if width == FloatWidth::F32 => "double2Float",
        _ => return None,
    };
    Some(format!(
        "convert the number with `{width}.{function}` from `std::{width}`"
    ))
}
