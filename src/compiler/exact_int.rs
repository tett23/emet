//! The integers of Emet in `mcore-ir` (Emet ADR 0144).
//!
//! An `Int` or a `Nat` is an exact integer of mimoid: an immediate when it fits in 63 bits,
//! and a heap value otherwise. An operation takes a fast path on immediates and calls a
//! helper function for the others. A fixed-width integer is a 64-bit integer whose value is
//! in the range of its type; `Word` and `Word64` keep their 64 bits.

use std::collections::BTreeSet;

use super::mcore::{PrimOp, Purity, SHOW_INTEGER, split_typed_name, to_fixed_target};
use super::mcore_ir::{
    FrontendAlt, FrontendExpr, FrontendFunc, FrontendInlineHint, FrontendPrimOp as P,
    FrontendValType,
};
use crate::fixed_int::{self, FixedOp, FixedTy};
use crate::numeric::BigInt;
use crate::syntax::BinOp;
use crate::typesys::Ty;
use crate::typesys::numbers::{NatSide, Signature, fixed_ty, standard_types};

type E = FrontendExpr;

const NUMERIC_OVERFLOW: &str = "__numeric_overflow";
const DIVISION_BY_ZERO: &str = "__division_by_zero";
pub(super) const OUT_OF_RANGE: &str = "__integer_out_of_range";
const FIXED_OVERFLOW: &str = "__fixed_width_overflow";
/// The builtins that stop the program.
pub(super) const STOPS: [&str; 4] = [
    NUMERIC_OVERFLOW,
    DIVISION_BY_ZERO,
    OUT_OF_RANGE,
    FIXED_OVERFLOW,
];

const PREFIX: &str = "__emet_int_";
const PAIR: &str = "__Tuple2";

/// `10^18`: a chunk of the digits of `show`.
const CHUNK: i64 = 1_000_000_000_000_000_000;

fn var(name: &str) -> E {
    E::Var(name.to_owned())
}

fn int(n: i64) -> E {
    E::IntLit(n)
}

fn prim(op: P, args: Vec<E>) -> E {
    E::Prim { op, args }
}

fn p1(op: P, a: E) -> E {
    prim(op, vec![a])
}

fn p2(op: P, a: E, b: E) -> E {
    prim(op, vec![a, b])
}

fn if_(cond: E, then_br: E, else_br: E) -> E {
    E::If {
        cond: Box::new(cond),
        then_br: Box::new(then_br),
        else_br: Box::new(else_br),
    }
}

fn and(a: E, b: E) -> E {
    match (&a, &b) {
        (E::BoolLit(true), _) => b,
        (_, E::BoolLit(true)) => a,
        _ => if_(a, b, E::BoolLit(false)),
    }
}

fn let_(name: &str, value: E, body: E) -> E {
    E::Let {
        name: name.to_owned(),
        value: Box::new(value),
        body: Box::new(body),
        purity: Some(Purity::PartialPure),
    }
}

fn app(func: &str, args: Vec<E>) -> E {
    E::App {
        func: func.to_owned(),
        args,
        is_tail: false,
    }
}

/// Calls the helper function `name`.
fn helper(name: &str, args: Vec<E>) -> E {
    app(&format!("{PREFIX}{name}"), args)
}

fn stop(builtin: &str) -> E {
    E::BuiltinCall {
        name: builtin.to_owned(),
        args: Vec::new(),
    }
}

fn pair(a: E, b: E) -> E {
    E::MakeCon {
        tag: 0,
        ctor_name: PAIR.to_owned(),
        fields: vec![a, b],
    }
}

fn case_pair(scrutinee: E, first: &str, second: &str, body: E) -> E {
    E::Case {
        scrutinee: Box::new(scrutinee),
        alts: vec![FrontendAlt {
            tag: 0,
            ctor_name: PAIR.to_owned(),
            bindings: vec![first.to_owned(), second.to_owned()],
            body,
        }],
        default: None,
    }
}

/// The exact integer `n`.
pub(super) fn lit(n: &BigInt) -> E {
    let (neg, words) = n.to_sign_and_u64_words();
    E::BigIntLit { neg, words }
}

fn small(n: i64) -> E {
    lit(&BigInt::from_i64(n))
}

/// `2^exponent`, or its negation, for an exponent up to 64.
fn power_of_two(neg: bool, exponent: u32) -> E {
    let words = match 1_u64.checked_shl(exponent) {
        Some(word) => vec![word],
        None => vec![0, 1],
    };
    E::BigIntLit { neg, words }
}

/// The value of a literal that is an immediate.
fn small_literal(x: &E) -> Option<i64> {
    let E::BigIntLit { neg, words } = x else {
        return None;
    };
    let [word] = words.as_slice() else {
        return None;
    };
    let n = i64::try_from(*word).ok().filter(|n| *n < 1 << 62)?;
    Some(if *neg { -n } else { n })
}

/// `x` as an operand on which the code generator calculates exactly.
fn exact(x: E) -> E {
    p2(P::Add, x, small(0))
}

/// The exact `op` on exact integers of any size.
fn ex(op: P, x: E, y: E) -> E {
    p2(op, exact(x), y)
}

fn is_small(x: &str) -> E {
    p1(P::ExactIsSmall, var(x))
}

/// The 64-bit integer of an immediate.
fn raw(x: E) -> E {
    p1(P::ExactSmallVal, x)
}

/// The immediate of a 64-bit integer that fits in 63 bits.
fn immediate(n: E) -> E {
    p1(P::ExactFromSmall, n)
}

/// Whether the 64-bit integer `n` fits in 63 bits.
fn fits(n: &str) -> E {
    p2(
        P::Eq,
        p2(P::AShr, p2(P::Shl, var(n), int(1)), int(1)),
        var(n),
    )
}

/// An exact integer that is used more than once.
struct Number {
    value: E,
    /// The 64-bit integer, when the number is an immediate.
    raw: E,
    /// Whether it is an immediate. `None` for a literal that is.
    is_small: Option<E>,
}

/// Builds expressions. A value that is used more than once gets a name.
#[derive(Default)]
pub(super) struct Builder {
    next: usize,
}

impl Builder {
    fn bind(&mut self, value: E, body: impl FnOnce(&mut Self, &str) -> E) -> E {
        if let E::Var(name) = &value {
            let name = name.clone();
            return body(self, &name);
        }
        let name = format!("_n{}", self.next);
        self.next += 1;
        let body = body(self, &name);
        let_(&name, value, body)
    }

    /// The exact integer of a 64-bit integer.
    pub(super) fn tag(&mut self, n: E) -> E {
        self.bind(n, |_, n| {
            if_(fits(n), immediate(var(n)), helper("tag", vec![var(n)]))
        })
    }

    /// The exact integer `x` as a 64-bit integer, and the nearest end of the range of 64 bits
    /// when it does not fit.
    pub(super) fn clamp(&mut self, x: E) -> E {
        self.bind(x, |_, x| {
            if_(is_small(x), raw(var(x)), helper("clamp", vec![var(x)]))
        })
    }

    /// The exact integer `x` as a 64-bit integer. Stops when it does not fit.
    fn machine_int(&mut self, x: E) -> E {
        self.bind(x, |_, x| {
            if_(is_small(x), raw(var(x)), helper("to_i64", vec![var(x)]))
        })
    }

    /// Calculates `fast` on two immediates and `slow` on other exact integers. A literal
    /// needs no test and no name.
    fn numbers(
        &mut self,
        x: E,
        y: E,
        body: impl FnOnce(&mut Self, &Number, &Number) -> (E, E),
    ) -> E {
        self.number(x, |b, x| {
            b.number(y, |b, y| {
                let (fast, slow) = body(b, x, y);
                match (x.is_small.clone(), y.is_small.clone()) {
                    (Some(x), Some(y)) => if_(p2(P::BitAnd, x, y), fast, slow),
                    (Some(test), None) | (None, Some(test)) => if_(test, fast, slow),
                    (None, None) => fast,
                }
            })
        })
    }

    fn number(&mut self, x: E, body: impl FnOnce(&mut Self, &Number) -> E) -> E {
        if let Some(n) = small_literal(&x) {
            let number = Number {
                value: x,
                raw: int(n),
                is_small: None,
            };
            return body(self, &number);
        }
        self.bind(x, |b, x| {
            let number = Number {
                value: var(x),
                raw: raw(var(x)),
                is_small: Some(is_small(x)),
            };
            body(b, &number)
        })
    }

    fn add_sub(&mut self, op: P, x: E, y: E) -> E {
        self.numbers(x, y, |b, x, y| {
            let slow = ex(op, x.value.clone(), y.value.clone());
            let fast = b.bind(p2(op, x.raw.clone(), y.raw.clone()), |_, sum| {
                if_(fits(sum), immediate(var(sum)), slow.clone())
            });
            (fast, slow)
        })
    }

    fn mul(&mut self, x: E, y: E) -> E {
        self.numbers(x, y, |b, x, y| {
            // The product of two factors in `-2^31 .. 2^31` fits in 64 bits.
            let in_range = |n: &Number| match n.raw {
                E::IntLit(n) => E::BoolLit((-(1 << 31)..1 << 31).contains(&n)),
                _ => p2(
                    P::ULt,
                    p2(P::Add, n.raw.clone(), int(1 << 31)),
                    int(1 << 32),
                ),
            };
            let slow = ex(P::Mul, x.value.clone(), y.value.clone());
            let fast = b.bind(p2(P::Mul, x.raw.clone(), y.raw.clone()), |_, product| {
                if_(fits(product), immediate(var(product)), slow.clone())
            });
            (if_(and(in_range(x), in_range(y)), fast, slow.clone()), slow)
        })
    }

    fn compare(&mut self, op: P, x: E, y: E) -> E {
        self.numbers(x, y, |_, x, y| {
            (
                p2(op, x.raw.clone(), y.raw.clone()),
                ex(op, x.value.clone(), y.value.clone()),
            )
        })
    }

    /// `op` on `Int` and `Nat`.
    pub(super) fn exact_op(&mut self, op: PrimOp, mut args: Vec<E>) -> E {
        if op == PrimOp::Neg {
            let x = args.remove(0);
            return self.add_sub(P::Sub, small(0), x);
        }
        let y = args.remove(1);
        let x = args.remove(0);
        match op {
            PrimOp::Add => self.add_sub(P::Add, x, y),
            PrimOp::Sub => self.add_sub(P::Sub, x, y),
            PrimOp::Mul => self.mul(x, y),
            PrimOp::Mod => self.divide("rem", x, y),
            PrimOp::Pow => helper("pow", vec![x, y]),
            _ => self.compare(comparison(op), x, y),
        }
    }

    /// `div`, `mod`, `quot` and `rem` of exact integers.
    pub(super) fn divide(&mut self, name: &str, x: E, y: E) -> E {
        let op = if matches!(name, "div" | "quot") {
            P::UDiv
        } else {
            P::UMod
        };
        self.numbers(x, y, |_, x, y| {
            let slow = helper(name, vec![x.value.clone(), y.value.clone()]);
            // The quotient of two positive immediates is an immediate.
            let at_least = |n: &Number, min: i64| match n.raw {
                E::IntLit(n) => E::BoolLit(n >= min),
                _ => p2(P::Ge, n.raw.clone(), int(min)),
            };
            let fast = immediate(p2(op, x.raw.clone(), y.raw.clone()));
            let positive = and(at_least(x, 0), at_least(y, 1));
            (if_(positive, fast, slow.clone()), slow)
        })
    }

    /// The exact integer of the fixed-width integer `x`.
    fn exact_of_fixed(&mut self, ty: FixedTy, x: E) -> E {
        if ty.bits < 64 {
            return immediate(x);
        }
        if ty.signed {
            return self.tag(x);
        }
        self.bind(x, |_, x| {
            if_(
                p2(P::ULt, var(x), int(1 << 62)),
                immediate(var(x)),
                helper("from_u64", vec![var(x)]),
            )
        })
    }

    /// The exact integer `x` as a fixed-width integer. Stops when it is out of the range.
    fn fixed_of_exact(&mut self, ty: FixedTy, x: E) -> E {
        self.bind(x, |b, x| {
            if ty.bits == 64 {
                let in_range = if ty.signed {
                    is_small(x)
                } else {
                    and(is_small(x), p2(P::Ge, raw(var(x)), int(0)))
                };
                let name = if ty.signed { "to_s64" } else { "to_u64" };
                return if_(in_range, raw(var(x)), helper(name, vec![var(x)]));
            }
            if_(
                is_small(x),
                b.in_range(ty, raw(var(x))),
                stop(FIXED_OVERFLOW),
            )
        })
    }

    /// The 64-bit integer `n` in the range of the narrow type `ty`. Stops otherwise.
    fn in_range(&mut self, ty: FixedTy, n: E) -> E {
        let (min, max) = narrow_range(ty);
        self.bind(n, |_, n| {
            if_(
                p2(P::ULe, p2(P::Sub, var(n), int(min)), int(max - min)),
                var(n),
                stop(FIXED_OVERFLOW),
            )
        })
    }

    /// The last bits of the 64-bit integer `n`, as a value of `ty`.
    fn wrap(ty: FixedTy, n: E) -> E {
        let unused = i64::from(64 - ty.bits);
        if unused == 0 {
            return n;
        }
        let back = if ty.signed { P::AShr } else { P::LShr };
        p2(back, p2(P::Shl, n, int(unused)), int(unused))
    }

    /// The last bits of the exact integer `x`, as a value of `ty`.
    pub(super) fn wrap_exact(&mut self, ty: FixedTy, x: E) -> E {
        self.bind(x, |_, x| {
            let low = if_(is_small(x), raw(var(x)), helper("low64", vec![var(x)]));
            Self::wrap(ty, low)
        })
    }

    /// `op` on 64-bit integers, wrapped to `ty`.
    pub(super) fn wrapping(ty: FixedTy, op: PrimOp, x: E, y: E) -> E {
        let op = match op {
            PrimOp::Add => P::Add,
            PrimOp::Sub => P::Sub,
            _ => P::Mul,
        };
        Self::wrap(ty, p2(op, x, y))
    }

    /// `op` on fixed-width integers. The operand on the side `nat` is a `Nat`.
    pub(super) fn fixed_op(
        &mut self,
        op: PrimOp,
        ty: FixedTy,
        nat: NatSide,
        mut args: Vec<E>,
    ) -> E {
        let compares = matches!(
            op,
            PrimOp::Eq | PrimOp::Ne | PrimOp::Lt | PrimOp::Le | PrimOp::Gt | PrimOp::Ge
        );
        if op == PrimOp::Neg {
            let x = args.remove(0);
            if ty.bits < 64 {
                return self.in_range(ty, p2(P::Sub, int(0), x));
            }
            let x = self.exact_of_fixed(ty, x);
            let result = self.exact_op(op, vec![x]);
            return self.fixed_of_exact(ty, result);
        }
        let y = args.remove(1);
        let x = args.remove(0);
        if nat == NatSide::None && compares {
            return p2(fixed_comparison(op, ty), x, y);
        }
        let is_word32_product = op == PrimOp::Mul && ty.bits == 32 && !ty.signed;
        if nat == NatSide::None && ty.bits < 64 && !is_word32_product {
            let raw_op = match op {
                PrimOp::Add => Some(P::Add),
                PrimOp::Sub => Some(P::Sub),
                PrimOp::Mul => Some(P::Mul),
                _ => None,
            };
            if let Some(raw_op) = raw_op {
                return self.in_range(ty, p2(raw_op, x, y));
            }
        }
        let x = if nat == NatSide::Left {
            x
        } else {
            self.exact_of_fixed(ty, x)
        };
        let y = if nat == NatSide::Right {
            y
        } else {
            self.exact_of_fixed(ty, y)
        };
        if compares {
            return self.exact_op(op, vec![x, y]);
        }
        let result = if op == PrimOp::Pow {
            helper("fixed_pow", vec![x, y])
        } else {
            self.exact_op(op, vec![x, y])
        };
        self.fixed_of_exact(ty, result)
    }

    /// `div`, `mod`, `quot` and `rem` of fixed-width integers.
    pub(super) fn divide_fixed(&mut self, name: &str, ty: FixedTy, x: E, y: E) -> E {
        let x = self.exact_of_fixed(ty, x);
        let y = self.exact_of_fixed(ty, y);
        let result = self.divide(name, x, y);
        self.fixed_of_exact(ty, result)
    }

    /// A function of `std::Bits` that the native code calculates.
    pub(super) fn bits(&mut self, name: &str, mut args: Vec<E>) -> Option<E> {
        let bitwise = match name {
            "Bits.bitAnd" => Some(P::BitAnd),
            "Bits.bitOr" => Some(P::BitOr),
            "Bits.bitXor" => Some(P::BitXor),
            _ => None,
        };
        let shift = match name {
            "Bits.shiftL" => "shift_l",
            "Bits.shiftR" => "shift_r",
            "Bits.unsignedShiftR" => "unsigned_shift_r",
            "Bits.wrappingShiftL" => "wrapping_shift_l",
            _ if bitwise.is_some() => "",
            _ => return None,
        };
        let y = args.remove(1);
        let x = self.bits_arg(args.remove(0));
        let result = match bitwise {
            Some(op) => {
                let y = self.bits_arg(y);
                p2(op, x, y)
            }
            None => {
                // An amount beyond 64 bits acts as the nearest one.
                let amount = self.clamp(y);
                helper(shift, vec![x, amount])
            }
        };
        Some(self.tag(result))
    }

    fn bits_arg(&mut self, x: E) -> E {
        self.fixed_of_exact(FixedTy::INT64, x)
    }
}

fn comparison(op: PrimOp) -> P {
    match op {
        PrimOp::Eq => P::Eq,
        PrimOp::Ne => P::Ne,
        PrimOp::Lt => P::Lt,
        PrimOp::Le => P::Le,
        PrimOp::Gt => P::Gt,
        _ => P::Ge,
    }
}

fn fixed_comparison(op: PrimOp, ty: FixedTy) -> P {
    if ty.signed || ty.bits < 64 {
        return comparison(op);
    }
    match op {
        PrimOp::Lt => P::ULt,
        PrimOp::Le => P::ULe,
        PrimOp::Gt => P::UGt,
        PrimOp::Ge => P::UGe,
        _ => comparison(op),
    }
}

/// The range of a type with fewer than 64 bits.
fn narrow_range(ty: FixedTy) -> (i64, i64) {
    if ty.signed {
        let half = 1 << (ty.bits - 1);
        (-half, half - 1)
    } else {
        (0, (1 << ty.bits) - 1)
    }
}

/// The literal `n` of the fixed-width type `ty`.
pub(super) fn fixed_lit(ty: FixedTy, n: &BigInt) -> E {
    // The type checker compared the literal with the range.
    let wrapped = if ty.signed {
        n.clone()
    } else {
        FixedTy::INT64.wrap(n)
    };
    int(crate::fixed_int::to_i64(&wrapped).unwrap_or_default())
}

/// What a builtin does with an `Int` or a `Nat` that it receives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Limit {
    /// Uses the nearest 64-bit integer.
    Clamp,
    /// Stops when the number does not fit in 64 bits.
    Stop,
}

/// Whether the builtin `name` makes a sequence of the length that it receives, or passes
/// the number to Haskell.
fn limit(name: &str) -> Limit {
    match name {
        "Text.justifyLeft" | "Text.justifyRight" | "Text.center" | "ST.newSTArray"
        | "Mut.newMutArray" | "Haskell.fromInt" => Limit::Stop,
        _ => Limit::Clamp,
    }
}

fn is_number(ty: &Ty) -> bool {
    matches!(ty.unlazy().strip_refined(), Ty::Int | Ty::Nat)
}

/// Whether a value of the type `ty` has an `Int` or a `Nat` in it.
fn has_number(ty: &Ty) -> bool {
    match ty.unlazy().strip_refined() {
        Ty::List(a) | Ty::Maybe(a) => has_number(a),
        Ty::Tuple(parts) => parts.iter().any(has_number),
        Ty::Fun { param, ret, .. } => has_number(param) || has_number(ret),
        _ => is_number(ty),
    }
}

/// A call of a builtin that Emet calculates or converts.
pub(super) fn builtin_call(
    b: &mut Builder,
    name: &str,
    args: Vec<E>,
    call: impl FnOnce(Vec<E>) -> E,
) -> Option<E> {
    if let Some(result) = b.calculate(name, &args) {
        return Some(result);
    }
    if matches!(name, "Haskell.fromInteger" | "Haskell.toInteger") {
        // An `Integer` of mimoid is the same exact integer.
        return None;
    }
    if name.ends_with(".__compare") {
        // The method `compare` of a packed type: `-1`, `0` or `1`.
        return Some(immediate(call(args)));
    }
    let (params, result) = standard_types(name)?;
    if params.len() != args.len() || !(params.iter().any(has_number) || has_number(&result)) {
        return None;
    }
    let args = args
        .into_iter()
        .zip(&params)
        .map(|(arg, ty)| b.builtin_arg(ty, limit(name), arg))
        .collect();
    let value = call(args);
    Some(b.builtin_result(&result, value))
}

/// The function that calls the builtin `name` with the conversions, for a reference to the
/// builtin as a value. `None` when the builtin needs no conversion.
pub(super) fn builtin_function(
    name: &str,
    arity: usize,
    call: impl FnOnce(Vec<E>) -> E,
) -> Option<FrontendFunc> {
    let params: Vec<String> = (0..arity).map(|i| format!("a{i}")).collect();
    let args = params.iter().map(|param| var(param)).collect();
    let body = builtin_call(&mut Builder::default(), name, args, call)?;
    let types = vec![FrontendValType::Unknown; arity];
    let result = match standard_types(name) {
        Some((_, result)) if is_number(&result) => FrontendValType::SmallInt,
        _ => FrontendValType::Unknown,
    };
    Some(function(
        &builtin_function_name(name),
        params,
        types,
        result,
        body,
    ))
}

/// The name of [`builtin_function`].
pub(super) fn builtin_function_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("__emet_call_{name}")
}

/// Calls the operation of a host with 64-bit integers, for the types that its declaration
/// gives. A number that does not fit stops before the call.
pub(super) fn host_call(
    b: &mut Builder,
    params: &[String],
    result: &str,
    args: Vec<E>,
    call: impl FnOnce(Vec<E>) -> E,
) -> E {
    let args = args
        .into_iter()
        .enumerate()
        .map(|(i, arg)| match params.get(i).map(|ty| ty.trim()) {
            Some("Int" | "Nat") => b.machine_int(arg),
            _ => arg,
        })
        .collect();
    let value = call(args);
    match result.trim() {
        "Int" | "Nat" => b.tag(value),
        ty => match FixedTy::from_name(ty) {
            Some(ty) if ty.bits < 64 => b.in_range(ty, value),
            _ => value,
        },
    }
}

/// The function with the public name `name` that calls the function `inner` of Emet. Its
/// integers have 64 bits. The integer that an executable prints becomes text with the end
/// `printed_end`, since an exact integer can be larger.
pub(super) fn exported_function(
    name: &str,
    inner: &str,
    signature: &Signature,
    printed_end: Option<&str>,
) -> FrontendFunc {
    let mut b = Builder::default();
    let params: Vec<String> = (0..signature.params.len())
        .map(|i| format!("a{i}"))
        .collect();
    let raw_type = |ty: &Ty| {
        if is_number(ty) || fixed_ty(ty).is_some() {
            FrontendValType::Scalar
        } else {
            FrontendValType::Unknown
        }
    };
    let types = signature.params.iter().map(raw_type).collect();
    let args = params
        .iter()
        .zip(&signature.params)
        .map(|(param, ty)| match fixed_ty(ty) {
            Some(ty) if ty.bits < 64 => b.in_range(ty, var(param)),
            _ if is_number(ty) => b.tag(var(param)),
            _ => var(param),
        })
        .collect();
    let value = app(inner, args);
    let result = &signature.result;
    let number = fixed_ty(result);
    let (body, ret_type) = match printed_end {
        Some(end) if number.is_some() || is_number(result) => {
            let value = match number {
                Some(ty) => b.exact_of_fixed(ty, value),
                None => value,
            };
            let mut text = b.show(value);
            if !end.is_empty() {
                text = p2(P::Append, text, E::StrLit(end.to_owned()));
            }
            (text, FrontendValType::HeapPtr)
        }
        _ if is_number(result) => (b.machine_int(value), FrontendValType::Scalar),
        _ => (value, raw_type(result)),
    };
    let mut func = function(name, params, types, ret_type, body);
    func.is_pub = true;
    func
}

/// The number of parameters of a builtin that [`builtin_call`] accepts.
pub(super) fn builtin_arity(name: &str) -> Option<usize> {
    if to_fixed_target(name).is_some() || name == SHOW_INTEGER {
        return Some(1);
    }
    if split_typed_name(name).is_some() {
        return Some(2);
    }
    crate::stdlib::lookup_by_canonical(name).map(|function| function.arity)
}

impl Builder {
    /// The value of a call of a function on integers. `None` for another function.
    fn calculate(&mut self, name: &str, args: &[E]) -> Option<E> {
        if let (SHOW_INTEGER | "String.fromInt" | "String.fromNat", [x]) = (name, args) {
            return Some(self.show(x.clone()));
        }
        if let ([x], Some(ty)) = (args, to_fixed_target(name)) {
            return Some(self.fixed_of_exact(ty, x.clone()));
        }
        if let ([x, y], Some((method, ty))) = (args, split_typed_name(name)) {
            let op = method.strip_prefix("Integral.")?;
            return Some(match ty {
                Some(ty) => self.divide_fixed(op, ty, x.clone(), y.clone()),
                None => self.divide(op, x.clone(), y.clone()),
            });
        }
        if let Some((ty, op)) = fixed_int::function(name)
            && op.arity() == args.len()
        {
            return self.fixed_function(name, ty, op, args);
        }
        if args.len() == 2 {
            return self.bits(name, args.to_vec());
        }
        None
    }

    pub(super) fn show(&mut self, x: E) -> E {
        self.bind(x, |_, x| {
            if_(
                is_small(x),
                p1(P::IntToStr, raw(var(x))),
                helper("show", vec![var(x)]),
            )
        })
    }

    fn fixed_function(&mut self, name: &str, ty: FixedTy, op: FixedOp, args: &[E]) -> Option<E> {
        let (params, result) = standard_types(name)?;
        if let (FixedOp::WrapTo, [x]) = (op, args) {
            let value = self.wrap_exact(ty, x.clone());
            return Some(self.fixed_result(ty, &result, value));
        }
        if let (FixedOp::Convert, [x], [param]) = (op, args, params.as_slice()) {
            let value = if is_number(param) {
                self.fixed_of_exact(ty, x.clone())
            } else {
                x.clone()
            };
            return Some(self.fixed_result(ty, &result, value));
        }
        let mut args: Vec<E> = args
            .iter()
            .zip(&params)
            .map(|(arg, param)| {
                if is_number(param) {
                    self.fixed_of_exact(ty, arg.clone())
                } else {
                    arg.clone()
                }
            })
            .collect();
        let value = match op {
            FixedOp::Min => fixed_lit(ty, &ty.min()),
            FixedOp::Max => fixed_lit(ty, &ty.max()),
            FixedOp::Checked(op) => self.fixed_op(prim_op(op), ty, NatSide::None, args),
            FixedOp::Wrapping(op) => {
                let y = args.pop()?;
                Self::wrapping(ty, prim_op(op), args.pop()?, y)
            }
            FixedOp::Convert | FixedOp::WrapTo => return None,
        };
        Some(self.fixed_result(ty, &result, value))
    }

    /// The fixed-width integer `value` as a value of the type `result`.
    fn fixed_result(&mut self, ty: FixedTy, result: &Ty, value: E) -> E {
        if is_number(result) {
            self.exact_of_fixed(ty, value)
        } else {
            value
        }
    }

    /// The value `x` of the type `ty` of Emet, with 64-bit integers in the place of exact
    /// ones.
    fn builtin_arg(&mut self, ty: &Ty, limit: Limit, x: E) -> E {
        match ty.unlazy().strip_refined() {
            ty if is_number(ty) => match limit {
                Limit::Clamp => self.clamp(x),
                Limit::Stop => self.machine_int(x),
            },
            Ty::List(a) if is_number(a) => helper("list_clamp", vec![x, nil()]),
            ty @ Ty::Fun { .. } if has_number(ty) => E::Closure {
                func: format!("{PREFIX}{CALLBACK}{}", callback_name(ty)),
                captures: vec![x],
            },
            _ => x,
        }
    }

    /// The value `x` of the type `ty` with 64-bit integers, with exact ones in their place.
    fn builtin_result(&mut self, ty: &Ty, x: E) -> E {
        match ty.unlazy().strip_refined() {
            ty if is_number(ty) => self.tag(x),
            Ty::List(a) if is_number(a) => helper("list_tag", vec![x, nil()]),
            Ty::Maybe(a) if has_number(a) => {
                let field = self.fresh();
                let value = self.builtin_result(a, var(&field));
                E::Case {
                    scrutinee: Box::new(x),
                    alts: vec![
                        alt(0, "Nothing", &[], con(0, "Nothing", Vec::new())),
                        alt(1, "Just", &[&field], con(1, "Just", vec![value])),
                    ],
                    default: None,
                }
            }
            Ty::Tuple(parts) if parts.len() == 2 && parts.iter().any(has_number) => {
                let (first, second) = (self.fresh(), self.fresh());
                let values = pair(
                    self.builtin_result(&parts[0], var(&first)),
                    self.builtin_result(&parts[1], var(&second)),
                );
                case_pair(x, &first, &second, values)
            }
            _ => x,
        }
    }

    fn fresh(&mut self) -> String {
        self.next += 1;
        format!("_n{}", self.next - 1)
    }
}

/// The start of the names of the functions that call a function of Emet with 64-bit
/// integers. The rest has `n` for each parameter that is a number and `v` for another one,
/// and the same for the result after `_`.
const CALLBACK: &str = "callback_";

fn callback_name(ty: &Ty) -> String {
    let letter = |ty: &Ty| if is_number(ty) { 'n' } else { 'v' };
    let mut name = String::new();
    let mut ty = ty;
    while let Ty::Fun { param, ret, .. } = ty.unlazy().strip_refined() {
        name.push(letter(param));
        ty = ret;
    }
    name.push('_');
    name.push(letter(ty));
    name
}

fn callback(name: &str) -> Option<FrontendFunc> {
    let (params, result) = name
        .strip_prefix(PREFIX)?
        .strip_prefix(CALLBACK)?
        .split_once('_')?;
    let mut b = Builder::default();
    let names: Vec<String> = (0..params.len()).map(|i| format!("a{i}")).collect();
    let args = names
        .iter()
        .zip(params.chars())
        .map(|(arg, letter)| match letter {
            'n' => b.tag(var(arg)),
            _ => var(arg),
        })
        .collect();
    let is_tail = result != "n";
    let value = E::CallClosure {
        closure: Box::new(var("f")),
        args,
        is_tail,
    };
    let body = if is_tail { value } else { b.clamp(value) };
    let params: Vec<String> = std::iter::once("f".to_owned()).chain(names).collect();
    let types = vec![FrontendValType::Unknown; params.len()];
    Some(function(
        name,
        params,
        types,
        FrontendValType::Unknown,
        body,
    ))
}

fn prim_op(op: BinOp) -> PrimOp {
    match op {
        BinOp::Add => PrimOp::Add,
        BinOp::Sub => PrimOp::Sub,
        _ => PrimOp::Mul,
    }
}

fn con(tag: u32, name: &str, fields: Vec<E>) -> E {
    E::MakeCon {
        tag,
        ctor_name: name.to_owned(),
        fields,
    }
}

fn nil() -> E {
    con(0, "Nil", Vec::new())
}

fn alt(tag: u32, name: &str, bindings: &[&str], body: E) -> FrontendAlt {
    FrontendAlt {
        tag,
        ctor_name: name.to_owned(),
        bindings: bindings.iter().map(|&name| name.to_owned()).collect(),
        body,
    }
}

fn case_list(scrutinee: E, on_nil: E, on_cons: E) -> E {
    E::Case {
        scrutinee: Box::new(scrutinee),
        alts: vec![
            alt(0, "Nil", &[], on_nil),
            alt(1, "Cons", &["head", "tail"], on_cons),
        ],
        default: None,
    }
}

/// The function that converts the list `xs` before the reversed list `done`.
fn list_conversion(name: &str, head: E) -> E {
    let next = con(1, "Cons", vec![head, var("done")]);
    let rest = tail_call(name, vec![var("tail"), next]);
    let reversed = tail_call("list_reverse", vec![var("done"), nil()]);
    case_list(var("xs"), reversed, rest)
}

fn tail_call(name: &str, args: Vec<E>) -> E {
    E::App {
        func: format!("{PREFIX}{name}"),
        args,
        is_tail: true,
    }
}

/// The helper functions that `funcs` call, and those that these call.
pub(super) fn helpers(funcs: &[FrontendFunc]) -> Vec<FrontendFunc> {
    let mut found = BTreeSet::new();
    for func in funcs {
        collect_helpers(&func.body, &mut found);
    }
    let mut queue: Vec<String> = found.iter().cloned().collect();
    let mut out = Vec::new();
    while let Some(name) = queue.pop() {
        let Some(func) = build(&name) else {
            continue;
        };
        let mut called = BTreeSet::new();
        collect_helpers(&func.body, &mut called);
        for name in called {
            if found.insert(name.clone()) {
                queue.push(name);
            }
        }
        out.push(func);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn collect_helpers(expr: &E, out: &mut BTreeSet<String>) {
    super::mcore_ir::visit_frontend_expr(expr, &mut |expr| {
        if let E::App { func, .. } | E::Closure { func, .. } = expr
            && func.starts_with(PREFIX)
        {
            out.insert(func.clone());
        }
    });
}

/// What a helper returns.
fn returned(name: &str) -> FrontendValType {
    match name {
        "clamp" | "to_i64" | "to_s64" | "to_u64" | "low64" | "last_bit" | "shift_l" | "shift_r"
        | "unsigned_shift_r" | "wrapping_shift_l" => FrontendValType::Scalar,
        "show" | "show_go" | "divmod" => FrontendValType::HeapPtr,
        "list_clamp" | "list_tag" | "list_reverse" => FrontendValType::Unknown,
        _ => FrontendValType::SmallInt,
    }
}

fn build(name: &str) -> Option<FrontendFunc> {
    if let Some(func) = callback(name) {
        return Some(func);
    }
    let short = name.strip_prefix(PREFIX)?;
    let (params, body) = body(short, &mut Builder::default())?;
    let number = match short {
        "tag" | "from_u64" | "shift_l" | "shift_r" | "unsigned_shift_r" | "wrapping_shift_l" => {
            FrontendValType::Scalar
        }
        _ => FrontendValType::SmallInt,
    };
    let types = params
        .iter()
        .map(|param| match *param {
            "k" => FrontendValType::Scalar,
            "text" => FrontendValType::HeapPtr,
            "xs" | "done" => FrontendValType::Unknown,
            _ => number,
        })
        .collect();
    let params = params.iter().map(|param| (*param).to_owned()).collect();
    Some(function(name, params, types, returned(short), body))
}

fn function(
    name: &str,
    params: Vec<String>,
    param_types: Vec<FrontendValType>,
    ret_type: FrontendValType,
    body: E,
) -> FrontendFunc {
    FrontendFunc {
        name: name.to_owned(),
        is_pub: false,
        params,
        param_types,
        ret_type,
        constraints: Vec::new(),
        erased_params: BTreeSet::new(),
        unique_params: BTreeSet::new(),
        assumes: Vec::new(),
        inline_hint: FrontendInlineHint::Never,
        body,
    }
}

/// `if cond then stop else body`.
fn guard(cond: E, builtin: &str, body: E) -> E {
    if_(cond, stop(builtin), body)
}

/// The exact integer `x` in the signed 64-bit range, as a 64-bit integer.
fn low_bits(x: &str) -> E {
    // `x - 2^62` and `x + 2^62` are immediates for a heap value in the signed range.
    let p62 = || power_of_two(false, 62);
    if_(
        is_small(x),
        raw(var(x)),
        if_(
            ex(P::Lt, var(x), small(0)),
            p2(P::Sub, raw(ex(P::Add, var(x), p62())), int(1 << 62)),
            p2(P::Add, raw(ex(P::Sub, var(x), p62())), int(1 << 62)),
        ),
    )
}

fn negate_if(b: &mut Builder, cond: E, x: &str) -> E {
    let negated = b.exact_op(PrimOp::Neg, vec![var(x)]);
    if_(cond, negated, var(x))
}

fn is_negative(x: &str) -> E {
    ex(P::Lt, var(x), small(0))
}

#[allow(clippy::too_many_lines)] // One arm for each helper.
fn body(name: &str, b: &mut Builder) -> Option<(Vec<&'static str>, E)> {
    let p63 = || power_of_two(false, 63);
    let minus_p63 = || power_of_two(true, 63);
    let p64 = || power_of_two(false, 64);
    Some(match name {
        "tag" => {
            let half = immediate(p2(P::AShr, var("n"), int(1)));
            let low = immediate(p2(P::BitAnd, var("n"), int(1)));
            let doubled = ex(P::Mul, half, small(2));
            (vec!["n"], ex(P::Add, doubled, low))
        }
        "from_u64" => {
            let half = immediate(p2(P::LShr, var("n"), int(2)));
            let low = immediate(p2(P::BitAnd, var("n"), int(3)));
            let scaled = ex(P::Mul, half, small(4));
            (vec!["n"], ex(P::Add, scaled, low))
        }
        "clamp" => {
            let inside = low_bits("x");
            let below = if_(ex(P::Lt, var("x"), minus_p63()), int(i64::MIN), inside);
            (
                vec!["x"],
                if_(ex(P::Ge, var("x"), p63()), int(i64::MAX), below),
            )
        }
        "to_i64" | "to_s64" => {
            let builtin = if name == "to_i64" {
                OUT_OF_RANGE
            } else {
                FIXED_OVERFLOW
            };
            let inside = low_bits("x");
            let above = guard(ex(P::Ge, var("x"), p63()), builtin, inside);
            (
                vec!["x"],
                guard(ex(P::Lt, var("x"), minus_p63()), builtin, above),
            )
        }
        "to_u64" => {
            let high = b.bind(ex(P::Sub, var("x"), p64()), |_, x| low_bits(x));
            let inside = if_(ex(P::Lt, var("x"), p63()), low_bits("x"), high);
            let above = guard(ex(P::Ge, var("x"), p64()), FIXED_OVERFLOW, inside);
            (vec!["x"], guard(is_negative("x"), FIXED_OVERFLOW, above))
        }
        "low64" => {
            // The remainder of `mod` is in `0 .. 2^64`.
            let low = helper("mod", vec![var("x"), p64()]);
            (
                vec!["x"],
                b.bind(low, |_, r| helper("to_u64", vec![var(r)])),
            )
        }
        // The quotient and the remainder of `x >= 0` by `y > 0`. The divisor is doubled
        // only when the double is not above `x`, so no value exceeds `x`.
        "divmod" => {
            let less = ex(P::Lt, var("x"), var("y"));
            let once = ex(P::Lt, ex(P::Sub, var("x"), var("y")), var("y"));
            let double = ex(P::Add, var("y"), var("y"));
            let odd = pair(
                ex(P::Add, ex(P::Add, var("q"), var("q")), small(1)),
                ex(P::Sub, var("r"), var("y")),
            );
            let even = pair(ex(P::Add, var("q"), var("q")), var("r"));
            let many = case_pair(
                helper("divmod", vec![var("x"), double]),
                "q",
                "r",
                if_(ex(P::Ge, var("r"), var("y")), odd, even),
            );
            let one = pair(small(1), ex(P::Sub, var("x"), var("y")));
            (
                vec!["x", "y"],
                if_(less, pair(small(0), var("x")), if_(once, one, many)),
            )
        }
        "quot" | "rem" | "div" | "mod" => {
            let ax = negate_if(b, is_negative("x"), "x");
            let magnitudes = b.bind(ax, |b, ax| {
                let ay = negate_if(b, is_negative("y"), "y");
                b.bind(ay, |b, ay| {
                    let result = match name {
                        "quot" => {
                            let signs = p2(P::Ne, is_negative("x"), is_negative("y"));
                            negate_if(b, signs, "q")
                        }
                        "rem" => negate_if(b, is_negative("x"), "r"),
                        "mod" => if_(
                            and(is_negative("x"), ex(P::Ne, var("r"), small(0))),
                            ex(P::Sub, var(ay), var("r")),
                            var("r"),
                        ),
                        _ => {
                            // The remainder of `div` is never negative.
                            let next = ex(P::Add, var("q"), small(1));
                            let up = and(is_negative("x"), ex(P::Ne, var("r"), small(0)));
                            b.bind(if_(up, next, var("q")), |b, q| {
                                let signs = p2(P::Ne, is_negative("x"), is_negative("y"));
                                negate_if(b, signs, q)
                            })
                        }
                    };
                    case_pair(helper("divmod", vec![var(ax), var(ay)]), "q", "r", result)
                })
            });
            (
                vec!["x", "y"],
                guard(ex(P::Eq, var("y"), small(0)), DIVISION_BY_ZERO, magnitudes),
            )
        }
        "pow" => {
            let is_odd = p2(P::Eq, helper("last_bit", vec![var("y")]), int(1));
            let minus_one = if_(is_odd, small(-1), small(1));
            let huge = guard(ex(P::Ge, var("y"), p63()), NUMERIC_OVERFLOW, {
                let k = b.clamp(var("y"));
                helper("pow_go", vec![var("x"), k, small(1)])
            });
            let other = if_(ex(P::Eq, var("x"), small(-1)), minus_one, huge);
            let is_unit = p2(
                P::BitOr,
                ex(P::Eq, var("x"), small(0)),
                ex(P::Eq, var("x"), small(1)),
            );
            let nonzero = if_(is_unit, var("x"), other);
            let body = if_(ex(P::Eq, var("y"), small(0)), small(1), nonzero);
            (
                vec!["x", "y"],
                guard(is_negative("y"), NUMERIC_OVERFLOW, body),
            )
        }
        // `x` and `y` of a fixed-width power. With a base other than `-1`, `0` and `1`, an
        // exponent above 64 leaves every range.
        "fixed_pow" => {
            let unit = p2(P::ULe, p2(P::Add, b.clamp(var("x")), int(1)), int(2));
            let above = and(
                ex(P::Gt, var("y"), small(64)),
                if_(unit, E::BoolLit(false), E::BoolLit(true)),
            );
            (
                vec!["x", "y"],
                guard(
                    above,
                    FIXED_OVERFLOW,
                    helper("pow", vec![var("x"), var("y")]),
                ),
            )
        }
        "last_bit" => {
            let r = helper("rem", vec![var("x"), small(2)]);
            (
                vec!["x"],
                if_(is_small("x"), p2(P::BitAnd, raw(var("x")), int(1)), raw(r)),
            )
        }
        "pow_go" => {
            let is_odd = p2(P::Eq, p2(P::BitAnd, var("k"), int(1)), int(1));
            let product = if_(is_odd, ex(P::Mul, var("acc"), var("x")), var("acc"));
            let rest = let_(
                "half",
                p2(P::AShr, var("k"), int(1)),
                if_(
                    p2(P::Eq, var("half"), int(0)),
                    var("total"),
                    helper(
                        "pow_go",
                        vec![ex(P::Mul, var("x"), var("x")), var("half"), var("total")],
                    ),
                ),
            );
            (vec!["x", "k", "acc"], let_("total", product, rest))
        }
        "show" => {
            let digits = helper(
                "show_go",
                vec![ex(P::Sub, small(0), var("x")), E::StrLit(String::new())],
            );
            let negative = p2(P::Append, E::StrLit("-".to_owned()), digits);
            let positive = helper("show_go", vec![var("x"), E::StrLit(String::new())]);
            (
                vec!["x"],
                if_(
                    is_small("x"),
                    p1(P::IntToStr, raw(var("x"))),
                    if_(is_negative("x"), negative, positive),
                ),
            )
        }
        // The digits of `x >= 0`, before `text`.
        "show_go" => {
            let first = p2(P::Append, p1(P::IntToStr, raw(var("x"))), var("text"));
            // `10^18` more gives a leading `1` and all 18 digits.
            let padded = p1(P::IntToStr, p2(P::Add, raw(var("r")), int(CHUNK)));
            let digits = prim(P::StrSlice, vec![padded, int(1), int(18)]);
            let rest = helper(
                "show_go",
                vec![var("q"), p2(P::Append, digits, var("text"))],
            );
            let split = helper("divmod", vec![var("x"), small(CHUNK)]);
            (
                vec!["x", "text"],
                if_(
                    ex(P::Lt, var("x"), small(CHUNK)),
                    first,
                    case_pair(split, "q", "r", rest),
                ),
            )
        }
        "list_tag" => {
            let head = b.tag(var("head"));
            (vec!["xs", "done"], list_conversion(name, head))
        }
        "list_clamp" => {
            let head = b.clamp(var("head"));
            (vec!["xs", "done"], list_conversion(name, head))
        }
        "list_reverse" => {
            let next = con(1, "Cons", vec![var("head"), var("done")]);
            let rest = tail_call(name, vec![var("tail"), next]);
            (vec!["xs", "done"], case_list(var("xs"), var("done"), rest))
        }
        "shift_l" => {
            let shifted = let_(
                "shifted",
                p2(P::Shl, var("n"), var("k")),
                guard(
                    p2(P::Ne, p2(P::AShr, var("shifted"), var("k")), var("n")),
                    FIXED_OVERFLOW,
                    var("shifted"),
                ),
            );
            let inside = guard(p2(P::Ge, var("k"), int(64)), FIXED_OVERFLOW, shifted);
            let nonzero = if_(p2(P::Eq, var("n"), int(0)), int(0), inside);
            (vec!["n", "k"], negative_amount(nonzero))
        }
        "shift_r" => {
            let sign = p2(P::AShr, var("n"), int(63));
            (vec!["n", "k"], negative_amount(shift(P::AShr, sign)))
        }
        "unsigned_shift_r" => (vec!["n", "k"], negative_amount(shift(P::LShr, int(0)))),
        "wrapping_shift_l" => (vec!["n", "k"], negative_amount(shift(P::Shl, int(0)))),
        _ => return None,
    })
}

fn negative_amount(body: E) -> E {
    guard(p2(P::Lt, var("k"), int(0)), FIXED_OVERFLOW, body)
}

/// `op` on `n` and `k`, or `beyond` for an amount of at least 64.
fn shift(op: P, beyond: E) -> E {
    if_(
        p2(P::Ge, var("k"), int(64)),
        beyond,
        p2(op, var("n"), var("k")),
    )
}
