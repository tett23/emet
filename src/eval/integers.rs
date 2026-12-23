//! The integer functions of the standard library and the ranges of the fixed-width
//! integers in the evaluator (Emet ADR 0144).

use std::collections::BTreeSet;
use std::rc::Rc;

use crate::diagnostic::ByteRange;
use crate::fixed_int::{self, BitsValue, FixedError, FixedTy};
use crate::instances::Evidence;
use crate::numeric::BigInt;
use crate::syntax::{BinOp, Expr, Spanned};
use crate::typesys::{Ty, head_con_name};

use super::classes::ClassRuntime;
use super::{
    Env, EvalExpr, EvalExprRef, EvalQualifiedTarget, EvalRes, LowerCtx, Machine, RuntimeVal,
    expect_int, fields, list_cell_to_vec, lower_selected_expr, map_num_err, standard_canonical, to_numeric,
};

/// The type of the numbers of an operator or a method, when it has a range to check.
#[derive(Debug, Clone)]
pub(super) enum NumberTy {
    Fixed(FixedTy),
    /// A type variable of the enclosing function, whose type is in its evidence.
    Open(Rc<str>),
}

impl NumberTy {
    pub(super) fn new(ty: &Ty) -> Option<Self> {
        match ty.unlazy().strip_refined() {
            Ty::Var(name) | Ty::Skolem { name, .. } => Some(Self::Open(Rc::from(name.as_str()))),
            ty => fixed_ty(ty).map(Self::Fixed),
        }
    }

    /// The fixed-width type in the environment `env`.
    pub(super) fn resolve(&self, env: &Env, classes: &ClassRuntime) -> Option<FixedTy> {
        match self {
            Self::Fixed(ty) => Some(*ty),
            Self::Open(var) => classes.fixed_type(var, env.evidence()?),
        }
    }
}

fn fixed_ty(ty: &Ty) -> Option<FixedTy> {
    FixedTy::from_name(&head_con_name(ty)?)
}

/// The type of the result of the arithmetic operator at `span`.
pub(super) fn operator_ty(op: BinOp, span: ByteRange, ctx: &LowerCtx<'_>) -> Option<NumberTy> {
    if !matches!(
        op,
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow
    ) {
        return None;
    }
    NumberTy::new(&ctx.class_sites?.numbers.operands.get(&span)?.ty)
}

/// Lowers an expression whose value has a range to check, or whose numbers depend on the
/// types of a reference. `None` for another expression.
pub(super) fn lower_numbers(
    expr: &Spanned<Expr>,
    locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> Option<EvalExprRef> {
    let numbers = &ctx.class_sites?.numbers;
    if let Some(ty) = numbers.nat_to_fixed.get(&expr.span) {
        let value = lower_selected_expr(expr, locals, ctx);
        // The type checker compared a literal with the range.
        let is_literal = match &expr.node {
            Expr::Nat(_) => true,
            Expr::Neg(inner) => matches!(inner.node, Expr::Nat(_)),
            _ => false,
        };
        if is_literal {
            return Some(value);
        }
        return Some(EvalExprRef::new(EvalExpr::InRange {
            value,
            ty: NumberTy::Fixed(*ty),
        }));
    }
    match &expr.node {
        Expr::Neg(_) => Some(EvalExprRef::new(EvalExpr::InRange {
            ty: NumberTy::new(&numbers.operands.get(&expr.span)?.ty)?,
            value: lower_selected_expr(expr, locals, ctx),
        })),
        Expr::Var(name) if locals.contains(name) => {
            let evidence = numbers.local_calls.get(&expr.span)?;
            Some(EvalExprRef::new(EvalExpr::LocalEvidence {
                function: lower_selected_expr(expr, locals, ctx),
                types: Rc::new(ctx.classes.passed_types(evidence)),
            }))
        }
        Expr::Var(_) | Expr::Qualified(_) | Expr::FieldAccess { .. } => {
            let ty = NumberTy::new(&numbers.operands.get(&expr.span)?.ty)?;
            let canonical = standard_canonical(&expr.node, locals, ctx)?;
            if !has_range(&canonical) {
                return None;
            }
            let arity = crate::stdlib::lookup_by_canonical(&canonical)?.arity;
            Some(EvalExprRef::new(match ty {
                NumberTy::Fixed(ty) => EvalExpr::Qualified(EvalQualifiedTarget::Builtin {
                    canonical: Rc::from(typed_name(&canonical, ty)),
                    arity,
                }),
                ty @ NumberTy::Open(_) => EvalExpr::NumberMethod {
                    canonical,
                    arity,
                    ty,
                    fallback: lower_selected_expr(expr, locals, ctx),
                },
            }))
        }
        _ => None,
    }
}

/// The local function `val`, whose body sees the types `evidence`.
pub(super) fn with_local_evidence(val: RuntimeVal, evidence: Rc<Evidence>) -> RuntimeVal {
    match val {
        RuntimeVal::PartialFn {
            fn_def,
            defining: Some(env),
            args,
        } => RuntimeVal::PartialFn {
            fn_def,
            defining: Some(Env::with_evidence(evidence, env)),
            args,
        },
        val => val,
    }
}

pub(super) fn fixed_err(err: FixedError) -> Box<crate::diagnostic::Diagnostic> {
    match err {
        FixedError::Number(err) => map_num_err(err),
        err => Machine::err("E04109", err.to_string()),
    }
}

/// The value of an operator whose result has the type `ty`.
pub(super) fn arithmetic(
    op: BinOp,
    ty: FixedTy,
    lhs: &RuntimeVal,
    rhs: &RuntimeVal,
) -> EvalRes<RuntimeVal> {
    if op == BinOp::Div {
        return Err(Machine::err(
            "E02101",
            format!("operator `/` has no result of type `{ty}`; use `div` or `quot`"),
        ));
    }
    ty.arithmetic(op, &expect_int(lhs)?, &expect_int(rhs)?)
        .map(|n| value_of(ty, n))
        .map_err(fixed_err)
}

/// The value `n` of the type `ty`: a type without a sign has the values of `Nat`.
fn value_of(ty: FixedTy, n: BigInt) -> RuntimeVal {
    if ty.signed || n.is_neg() {
        RuntimeVal::Int(n)
    } else {
        RuntimeVal::Nat(n.abs())
    }
}

/// `val`, when each number in it fits in `ty`. A tuple is the result of `quotRem` or
/// `divMod`.
pub(super) fn in_range(ty: FixedTy, val: RuntimeVal) -> EvalRes<RuntimeVal> {
    if let RuntimeVal::Tuple(parts) = val {
        let parts: EvalRes<_> = parts.into_iter().map(|part| in_range(ty, part)).collect();
        return Ok(RuntimeVal::Tuple(parts?));
    }
    match to_numeric(&val).and_then(|n| n.widen_to_int()) {
        Some(n) if !ty.contains(&n) => Err(fixed_err(FixedError::Overflow(ty))),
        _ => Ok(val),
    }
}

/// Checks the fixed-width integers in a value that the host passed.
pub(super) fn check_host_value(ty: &Ty, val: &RuntimeVal) -> EvalRes<()> {
    match (ty.unlazy().strip_refined(), val) {
        (Ty::List(elem), RuntimeVal::List(cell)) => list_cell_to_vec(cell)
            .iter()
            .try_for_each(|val| check_host_value(elem, val)),
        (Ty::Maybe(inner), RuntimeVal::Data { fields, .. }) => fields
            .iter()
            .try_for_each(|val| check_host_value(inner, val)),
        (Ty::Tuple(types), RuntimeVal::Tuple(parts)) => types
            .iter()
            .zip(parts.iter())
            .try_for_each(|(ty, val)| check_host_value(ty, val)),
        (ty, val) => match fixed_ty(ty) {
            Some(ty) => in_range(ty, val.clone()).map(|_| ()),
            None => Ok(()),
        },
    }
}

/// Whether the result of the method `canonical` depends on the range of its type.
pub(super) fn has_range(canonical: &str) -> bool {
    matches!(
        canonical,
        "Num.abs"
            | "Num.negate"
            | "Num.subtract"
            | "Integral.quot"
            | "Integral.rem"
            | "Integral.div"
            | "Integral.mod"
            | "Integral.quotRem"
            | "Integral.divMod"
            | "Integral.gcd"
            | "Integral.lcm"
            | "Enum.succ"
            | "Enum.pred"
            | "Enum.toEnum"
            | "Bounded.minBound"
            | "Bounded.maxBound"
    )
}

/// The name of the builtin for the method `canonical` at the type `ty`.
pub(super) fn typed_name(canonical: &str, ty: FixedTy) -> String {
    format!("{canonical}::{ty}")
}

/// The method and the type that [`typed_name`] joined.
pub(super) fn split_typed_name(name: &str) -> Option<(&str, FixedTy)> {
    let (canonical, ty) = name.split_once("::")?;
    has_range(canonical).then_some(())?;
    Some((canonical, FixedTy::from_name(ty)?))
}

/// The value of a method that only needs its type, which has a range.
pub(super) fn from_type(
    canonical: &str,
    ty: FixedTy,
    args: &[RuntimeVal],
) -> Option<EvalRes<RuntimeVal>> {
    match (canonical, args) {
        ("Bounded.minBound", []) => Some(Ok(value_of(ty, ty.min()))),
        ("Bounded.maxBound", []) => Some(Ok(value_of(ty, ty.max()))),
        ("Enum.toEnum", [n]) => Some(expect_int(n).and_then(|n| in_range(ty, value_of(ty, n)))),
        _ => None,
    }
}

/// Applies the function `name` of `std::Int`, `std::Word`, or `std::Bits` that has a
/// fixed width.
pub(super) fn call(name: &str, args: &[RuntimeVal]) -> Option<EvalRes<RuntimeVal>> {
    if !(name.starts_with("Int.") || name.starts_with("Word.") || name.starts_with("Bits.")) {
        return None;
    }
    let args: Vec<BigInt> = args
        .iter()
        .map(|arg| expect_int(arg).ok())
        .collect::<Option<_>>()?;
    if let Some(result) = fixed_int::call_bits(name, &args) {
        return Some(match result {
            Ok(BitsValue::Int(n)) => Ok(RuntimeVal::Int(BigInt::from_i64(n))),
            Ok(BitsValue::Bool(b)) => Ok(RuntimeVal::Bool(b)),
            Err(err) => Err(fixed_err(err)),
        });
    }
    // A function whose result is a `Nat` gives the evaluator's value of `Nat`.
    let is_nat = name.starts_with("Word.") && !name.contains("64");
    let is_nat = is_nat || matches!(name, "Word.toWord64" | "Word.fromWord64");
    Some(match fixed_int::call(name, &args)? {
        Ok(n) if is_nat => Ok(RuntimeVal::Nat(n.abs())),
        Ok(n) => Ok(RuntimeVal::Int(n)),
        Err(err) => Err(fixed_err(err)),
    })
}

/// Applies an integer function of the class `Integral`.
pub(super) fn integral(name: &str, a: &RuntimeVal, b: &RuntimeVal) -> EvalRes<RuntimeVal> {
    let (a, b) = (expect_int(a)?, expect_int(b)?);
    let pair = |(q, r)| RuntimeVal::Tuple(fields![RuntimeVal::Int(q), RuntimeVal::Int(r)]);
    let truncating = || a.div_rem_trunc(&b).map_err(map_num_err);
    let euclidean = || fixed_int::div_mod(&a, &b).map_err(map_num_err);
    Ok(match name {
        "Integral.quot" => RuntimeVal::Int(truncating()?.0),
        "Integral.rem" => RuntimeVal::Int(truncating()?.1),
        "Integral.quotRem" => pair(truncating()?),
        "Integral.div" => RuntimeVal::Int(euclidean()?.0),
        "Integral.mod" => RuntimeVal::Int(euclidean()?.1),
        "Integral.divMod" => pair(euclidean()?),
        "Integral.gcd" => RuntimeVal::Int(BigInt::from_nat(a.magnitude().gcd(b.magnitude()))),
        "Integral.lcm" => {
            let gcd = a.magnitude().gcd(b.magnitude());
            if gcd.is_zero() {
                return Ok(RuntimeVal::Int(BigInt::zero()));
            }
            let (part, _) = a.magnitude().div_rem(&gcd).map_err(map_num_err)?;
            let lcm = part.checked_mul(b.magnitude()).map_err(map_num_err)?;
            RuntimeVal::Int(BigInt::from_nat(lcm))
        }
        _ => unreachable!("`{name}` is no integer function"),
    })
}
