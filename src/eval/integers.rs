//! The integer functions of the standard library and the ranges of the fixed-width
//! integers in the evaluator (Emet ADR 0144).

use std::collections::BTreeSet;
use std::rc::Rc;

use crate::diagnostic::ByteRange;
use crate::fixed_int::{self, BitsValue, FixedError, FixedTy};
use crate::floating::{self, FloatArg, FloatError, FloatResult};
use crate::instances::Evidence;
use crate::numeric::{BigInt, WorkMeter};
use crate::syntax::{BinOp, Expr, FloatWidth, Spanned};
use crate::typesys::{Ty, head_con_name};

use super::classes::ClassRuntime;
use super::name::Name;
use super::{
    Env, EvalExpr, EvalExprRef, EvalQualifiedTarget, EvalRes, LowerCtx, Machine, RuntimeVal,
    expect_int, fields, list_cell_to_vec, lower_selected_expr, make_just, make_nothing,
    map_num_err, standard_canonical, to_numeric, vec_to_list_val,
};

/// The type of the numbers of an operator or a method, when it has a range to check.
#[derive(Debug, Clone)]
pub(super) enum NumberTy {
    Fixed(FixedTy),
    /// `Float` or `Double`, which have no range (Emet ADR 0146).
    Floating(FloatWidth),
    /// A type variable of the enclosing function, whose type is in its evidence.
    Open(Rc<str>),
}

impl NumberTy {
    pub(super) fn new(ty: &Ty) -> Option<Self> {
        match ty.unlazy().strip_refined() {
            Ty::Var(name) | Ty::Skolem { name, .. } => Some(Self::Open(Rc::from(name.as_str()))),
            Ty::Floating(width) => Some(Self::Floating(*width)),
            ty => fixed_ty(ty).map(Self::Fixed),
        }
    }

    /// The fixed-width type in the environment `env`.
    pub(super) fn resolve(&self, env: &Env, classes: &ClassRuntime) -> Option<FixedTy> {
        match self {
            Self::Fixed(ty) => Some(*ty),
            Self::Floating(_) => None,
            Self::Open(var) => FixedTy::from_name(&classes.type_name(var, env.evidence()?)?),
        }
    }

    /// The floating-point type in the environment `env`.
    pub(super) fn width(&self, env: &Env, classes: &ClassRuntime) -> Option<FloatWidth> {
        match self {
            Self::Floating(width) => Some(*width),
            Self::Fixed(_) => None,
            Self::Open(var) => FloatWidth::from_name(&classes.type_name(var, env.evidence()?)?),
        }
    }

    /// The name of the builtin for the method `canonical` at this type.
    pub(super) fn method(
        &self,
        canonical: &str,
        env: &Env,
        classes: &ClassRuntime,
    ) -> Option<String> {
        if let Some(ty) = self.resolve(env, classes) {
            return has_range(canonical).then(|| typed_name(canonical, ty));
        }
        floating::method_name(canonical, self.width(env, classes)?)
    }
}

fn fixed_ty(ty: &Ty) -> Option<FixedTy> {
    FixedTy::from_name(&head_con_name(ty)?)
}

/// Whether a value is converted to `Rat`: always, or when the type variable is `Rat`.
#[derive(Debug, Clone)]
pub(super) enum ToRat {
    Always,
    When(Rc<str>),
}

impl ToRat {
    pub(super) fn applies(&self, env: &Env, classes: &ClassRuntime) -> bool {
        match self {
            Self::Always => true,
            Self::When(var) => env
                .evidence()
                .and_then(|evidence| classes.type_name(var, evidence))
                .is_some_and(|name| name == "Rat"),
        }
    }
}

/// The base of the operator `**` at `span`, which is a `Rat` when its type is `Rat`, whatever
/// the form of its value is (Emet ADR 0186).
pub(super) fn power_base(value: EvalExprRef, span: ByteRange, ctx: &LowerCtx<'_>) -> EvalExprRef {
    let base = ctx
        .class_sites
        .and_then(|sites| sites.numbers.power_bases.get(&span));
    let when = match base {
        Some(Ty::Var(name) | Ty::Skolem { name, .. }) => ToRat::When(Rc::from(name.as_str())),
        Some(_) => ToRat::Always,
        None => return value,
    };
    EvalExprRef::new(EvalExpr::ToRat { value, when })
}

/// A number in the form of `Rat`.
pub(super) fn to_rat(val: RuntimeVal) -> RuntimeVal {
    to_numeric(&val).map_or(val, |n| RuntimeVal::Rat(n.widen_to_rat()))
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
    if let Some(Ty::Floating(width)) = numbers.literals.get(&expr.span) {
        let literal = floating::literal(*width, &expr.node).ok()?;
        return Some(EvalExprRef::new(EvalExpr::Floating(literal)));
    }
    if let Some(ty) = numbers.literals.get(&expr.span) {
        let round = |width| floating::literal(width, &expr.node).ok();
        return Some(EvalExprRef::new(EvalExpr::OpenLiteral {
            ty: NumberTy::new(ty)?,
            float: round(FloatWidth::F32)?,
            double: round(FloatWidth::F64)?,
            exact: lower_selected_expr(expr, locals, ctx),
        }));
    }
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
            let has_result = match &ty {
                NumberTy::Fixed(_) => has_range(&canonical),
                NumberTy::Floating(width) => floating::method_name(&canonical, *width).is_some(),
                NumberTy::Open(_) => {
                    has_range(&canonical)
                        || floating::method_name(&canonical, FloatWidth::F64).is_some()
                }
            };
            if !has_result {
                return None;
            }
            let arity = crate::stdlib::lookup_by_canonical(&canonical)?.arity;
            Some(EvalExprRef::new(match ty {
                NumberTy::Fixed(ty) => EvalExpr::Qualified(EvalQualifiedTarget::Builtin {
                    canonical: Name::from(typed_name(&canonical, ty)),
                    arity,
                }),
                ty => EvalExpr::NumberMethod {
                    canonical: Name::from(canonical),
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

/// Where the `::` before the type is in the name of a method at a type. This runs for every
/// builtin, and a search for a pattern first builds tables for it.
fn type_separator(name: &str) -> Option<usize> {
    name.as_bytes().windows(2).position(|pair| pair == b"::")
}

/// The method and the type that [`typed_name`] joined.
pub(super) fn split_typed_name(name: &str) -> Option<(&str, FixedTy)> {
    let at = type_separator(name)?;
    let (canonical, ty) = (&name[..at], &name[at + 2..]);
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

/// Applies the function `name` of `std::Float` or `std::Double`, or a method at one of these
/// types (Emet ADR 0146).
pub(super) fn call_floating(
    name: &str,
    args: &[RuntimeVal],
    meter: &mut impl WorkMeter,
) -> Option<EvalRes<RuntimeVal>> {
    let is_floating =
        name.starts_with("Float.") || name.starts_with("Double.") || type_separator(name).is_some();
    is_floating.then_some(())?;
    let (width, op) = floating::function(name)?;
    let args: Option<Vec<_>> = args
        .iter()
        .map(|arg| match arg {
            RuntimeVal::Floating(x) => Some(FloatArg::Floating(*x)),
            RuntimeVal::String(text) => Some(FloatArg::Text(text)),
            arg => to_numeric(arg).map(FloatArg::Exact),
        })
        .collect();
    let result = args.map_or(Ok(None), |args| op.apply(width, &args, meter));
    let result = match result {
        Ok(result) => result,
        Err(FloatError::Number(err)) => return Some(Err(map_num_err(err))),
        Err(FloatError::Endless) => return Some(Err(Machine::err("E04100", floating::ENDLESS))),
    };
    let int = |n: i64| RuntimeVal::Int(BigInt::from_i64(n));
    Some(match result {
        Some(FloatResult::Floating(x)) => Ok(RuntimeVal::Floating(x)),
        Some(FloatResult::Bool(b)) => Ok(RuntimeVal::Bool(b)),
        Some(FloatResult::Read(x)) => {
            Ok(x.map_or_else(make_nothing, |x| make_just(RuntimeVal::Floating(x))))
        }
        Some(FloatResult::Rat(r)) => Ok(RuntimeVal::Rat(r)),
        Some(FloatResult::Integer(n)) => Ok(RuntimeVal::Int(n)),
        Some(FloatResult::Split(n, x)) => Ok(RuntimeVal::Tuple(fields![
            RuntimeVal::Int(n),
            RuntimeVal::Floating(x)
        ])),
        Some(FloatResult::List(xs)) => Ok(vec_to_list_val(
            xs.into_iter().map(RuntimeVal::Floating).collect(),
        )),
        Some(FloatResult::Decoded(m, e)) => {
            Ok(RuntimeVal::Tuple(fields![RuntimeVal::Int(m), int(e)]))
        }
        None => Err(Machine::err(
            "E02101",
            format!("`{name}` requires a number"),
        )),
    })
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
    Some(match fixed_int::call(name, &args)? {
        Ok(n) if fixed_int::returns_nat(name) => Ok(RuntimeVal::Nat(n.abs())),
        Ok(n) => Ok(RuntimeVal::Int(n)),
        Err(err) => Err(fixed_err(err)),
    })
}

/// Applies an integer function of the class `Integral`.
pub(super) fn integral(
    name: &str,
    a: &RuntimeVal,
    b: &RuntimeVal,
    meter: &mut impl WorkMeter,
) -> EvalRes<RuntimeVal> {
    let (a, b) = (expect_int(a)?, expect_int(b)?);
    let pair = |(q, r)| RuntimeVal::Tuple(fields![RuntimeVal::Int(q), RuntimeVal::Int(r)]);
    let result = match name {
        "Integral.quot" => a.div_rem_trunc(&b, meter).map(|n| RuntimeVal::Int(n.0)),
        "Integral.rem" => a.div_rem_trunc(&b, meter).map(|n| RuntimeVal::Int(n.1)),
        "Integral.quotRem" => a.div_rem_trunc(&b, meter).map(pair),
        "Integral.div" => fixed_int::div_mod(&a, &b, meter).map(|n| RuntimeVal::Int(n.0)),
        "Integral.mod" => fixed_int::div_mod(&a, &b, meter).map(|n| RuntimeVal::Int(n.1)),
        "Integral.divMod" => fixed_int::div_mod(&a, &b, meter).map(pair),
        "Integral.gcd" => a.gcd(&b, meter).map(RuntimeVal::Int),
        "Integral.lcm" => a.lcm(&b, meter).map(RuntimeVal::Int),
        _ => unreachable!("`{name}` is no integer function"),
    };
    result.map_err(map_num_err)
}
