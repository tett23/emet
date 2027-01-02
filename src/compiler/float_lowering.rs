//! The numbers of `Float` and `Double` in `mcore-ir` (Emet ADR 0146).
//!
//! A number of both types is a 64-bit floating-point number of mimoid. A `Float` is one that
//! binary32 has, so the result of each operator is rounded to it. The functions of the
//! standard library that take more than a few instructions are written in Emet, in
//! `floating.emet`, and a program that uses them gets them as functions of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use super::exact_int;
use super::mcore::{
    CoreExpr, CoreFunc, CoreLit, CoreProgram, PrimOp, Purity, SHOW_DOUBLE, SHOW_FLOAT,
    lower_module_to_mcore_for_lowering, visit_core_expr_mut,
};
use super::mcore_ir::{FrontendExpr, FrontendPrimOp as P};
use crate::diagnostic::DiagnosticBag;
use crate::floating::{self, FloatOp, Rounding};
use crate::numeric::BigInt;
use crate::syntax::{FloatWidth, parse_module};
use crate::typesys::check_module_for_lowering;

type E = FrontendExpr;

const FILE: &str = "floating.emet";
const SOURCE: &str = include_str!("floating.emet");
/// The functions of [`SOURCE`] have this prefix in a program.
const PREFIX: &str = "__emet_float_";

/// The functions of [`SOURCE`] that stand for an instruction or a builtin.
const INSTRUCTIONS: [&str; 9] = [
    "toFloat",
    "magnitude",
    "squareRoot",
    "toMachine",
    "fromMachine",
    "bitLength",
    "shiftLeft",
    "shiftRight",
    "endless",
];

fn prim(op: P, args: Vec<E>) -> E {
    E::Prim { op, args }
}

/// The result `x` of an instruction as a number of the type `width`.
pub(super) fn rounded(width: FloatWidth, x: E) -> E {
    match width {
        FloatWidth::F32 => prim(P::FRound32, vec![x]),
        FloatWidth::F64 => x,
    }
}

/// The operator `op` on numbers of the type `width`. `None` for an operator that the types do
/// not have.
pub(super) fn operator(op: PrimOp, width: FloatWidth, args: Vec<E>) -> Option<E> {
    let (op, is_exact) = match op {
        PrimOp::Add => (P::FAdd, false),
        PrimOp::Sub => (P::FSub, false),
        PrimOp::Mul => (P::FMul, false),
        PrimOp::Div => (P::FDiv, false),
        PrimOp::Neg => (P::FNeg, true),
        PrimOp::Eq => (P::FEq, true),
        PrimOp::Ne => (P::FNe, true),
        PrimOp::Lt => (P::FLt, true),
        PrimOp::Le => (P::FLe, true),
        PrimOp::Gt => (P::FGt, true),
        PrimOp::Ge => (P::FGe, true),
        _ => return None,
    };
    let result = prim(op, args);
    Some(if is_exact {
        result
    } else {
        rounded(width, result)
    })
}

/// A call of `name` that is a few instructions or a constant. `None` for another function.
pub(super) fn call(b: &mut exact_int::Builder, name: &str, args: &[E]) -> Option<E> {
    if let Some((_, op)) = floating::function(name) {
        return match op {
            FloatOp::Nan => Some(E::FloatLit(f64::NAN)),
            FloatOp::Infinity => Some(E::FloatLit(f64::INFINITY)),
            _ => None,
        };
    }
    let name = name.strip_prefix(PREFIX)?;
    let x = args.first()?.clone();
    Some(match name {
        "toFloat" => rounded(FloatWidth::F32, x),
        "magnitude" => prim(P::FAbs, vec![x]),
        "squareRoot" => prim(P::FSqrt, vec![x]),
        "toMachine" => b.tag(prim(P::FloatToInt, vec![x])),
        "fromMachine" => {
            let n = b.machine_int(x);
            prim(P::IntToFloat, vec![n])
        }
        "bitLength" => exact_int::bit_length(x),
        "shiftLeft" => b.shift("__exact_shl", x, args.get(1)?.clone()),
        "shiftRight" => b.shift("__exact_shr", x, args.get(1)?.clone()),
        "endless" => exact_int::too_many_steps(),
        _ => return None,
    })
}

/// Whether the function `name` of the standard library, which [`link`] and [`call`] leave,
/// makes or takes a rational number.
pub(super) fn has_rational(name: &str) -> bool {
    floating::function(name).is_some()
}

/// The function of [`SOURCE`] for the function `name` of the standard library. `None` for
/// another name, and for a function that makes or takes a rational number.
fn definition(name: &str) -> Option<(FloatWidth, &'static str, usize)> {
    match name {
        SHOW_FLOAT => return Some((FloatWidth::F32, "show", 1)),
        SHOW_DOUBLE => return Some((FloatWidth::F64, "show", 1)),
        "Float.__read" => return Some((FloatWidth::F32, "read", 1)),
        "Double.__read" => return Some((FloatWidth::F64, "read", 1)),
        _ => {}
    }
    let (width, op) = floating::function(name)?;
    let method = name.split_once("::").map_or(name, |(method, _)| method);
    let source = match op {
        FloatOp::Nan | FloatOp::Infinity | FloatOp::ToRational => return None,
        FloatOp::Convert => match method {
            "Float.fromIntegral" | "Double.fromIntegral" | "Enum.toEnum" => "convert",
            "Float.double2Float" | "Double.float2Double" => "narrow",
            _ => return None,
        },
        FloatOp::IsNan => "isNaN",
        FloatOp::IsInfinite => "isInfinite",
        FloatOp::IsNegativeZero => "isNegativeZero",
        FloatOp::Sqrt => "sqrt",
        FloatOp::Decode => "decode",
        FloatOp::Encode => "encode",
        FloatOp::Abs => "abs",
        FloatOp::Negate => "negate",
        FloatOp::Signum => "signum",
        FloatOp::Subtract => "subtract",
        FloatOp::Recip => "recip",
        FloatOp::ToInteger(Rounding::Truncate) => "truncate",
        FloatOp::ToInteger(Rounding::Nearest) => "round",
        FloatOp::ToInteger(Rounding::Ceiling) => "ceiling",
        FloatOp::ToInteger(Rounding::Floor) => "floor",
        FloatOp::ProperFraction => "properFraction",
        FloatOp::Succ => "succ",
        FloatOp::Pred => "pred",
        FloatOp::EnumFromTo => "enumFromTo",
        FloatOp::EnumFromThenTo => "enumFromThenTo",
        FloatOp::Read => "read",
    };
    Some((width, source, op.arity()))
}

/// The function in a program that `name` becomes, with the numbers of one type.
fn typed_name(source: &str, width: FloatWidth) -> String {
    format!("{PREFIX}{source}::{width}")
}

/// The name of the function that makes the text of a number of the type `width`.
pub(super) fn show_name(width: FloatWidth) -> String {
    typed_name("show", width)
}

/// Whether `name` is a function of [`SOURCE`].
pub(super) fn is_library(name: &str) -> bool {
    name.starts_with(PREFIX)
}

/// [`SOURCE`] as functions with their names in a program.
fn library() -> Result<&'static CoreProgram, DiagnosticBag> {
    static LIBRARY: OnceLock<Result<CoreProgram, DiagnosticBag>> = OnceLock::new();
    LIBRARY
        .get_or_init(lower_library)
        .as_ref()
        .map_err(Clone::clone)
}

fn lower_library() -> Result<CoreProgram, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let Some(module) = parse_module(FILE, SOURCE, &mut bag) else {
        return Err(bag);
    };
    let sites = check_module_for_lowering(FILE, SOURCE, &module, &mut bag, None);
    if bag.has_errors(false) {
        return Err(bag);
    }
    let mut program = lower_module_to_mcore_for_lowering(&module, Some(sites))?.program;
    let own: BTreeSet<String> = program
        .funcs
        .iter()
        .map(|func| func.name.clone())
        .filter(|name| !name.contains('.'))
        .collect();
    for func in &mut program.funcs {
        if own.contains(&func.name) {
            func.name.insert_str(0, PREFIX);
        }
        func.is_pub = false;
        visit_core_expr_mut(&mut func.body, &mut |expr| {
            if let CoreExpr::App { func, .. } | CoreExpr::Closure { func, .. } = expr
                && own.contains(func.as_str())
            {
                func.insert_str(0, PREFIX);
            }
        });
    }
    let is_instruction = |name: &str| {
        name.strip_prefix(PREFIX)
            .is_some_and(|name| INSTRUCTIONS.contains(&name))
    };
    program.funcs.retain(|func| !is_instruction(&func.name));
    Ok(program)
}

/// The function that calls the function `source` of [`SOURCE`] for the type `width`.
fn typed_function(source: &str, width: FloatWidth, arity: usize) -> CoreFunc {
    let params: Vec<String> = (0..arity).map(|i| format!("a{i}")).collect();
    let precision = CoreLit::Int(BigInt::from_i64(match width {
        FloatWidth::F32 => 24,
        FloatWidth::F64 => 53,
    }));
    let args = std::iter::once(CoreExpr::Lit(precision))
        .chain(params.iter().cloned().map(CoreExpr::Var))
        .collect();
    CoreFunc {
        name: typed_name(source, width),
        is_pub: false,
        params,
        return_type: None,
        purity: Purity::PartialPure,
        body: CoreExpr::App {
            func: format!("{PREFIX}{source}"),
            args,
            is_tail: true,
        },
    }
}

/// `program` with the functions on floating-point numbers that it calls. `shown` is the type
/// of the number that an executable prints. `None` when it needs none.
pub(super) fn link(
    program: &CoreProgram,
    shown: Option<FloatWidth>,
) -> Result<Option<CoreProgram>, DiagnosticBag> {
    let defined: BTreeSet<&str> = program.funcs.iter().map(|f| f.name.as_str()).collect();
    let target = |name: &str| {
        let is_defined = defined.contains(name);
        definition(name).filter(|_| !is_defined)
    };
    let mut used = BTreeMap::new();
    let mut add = |(width, source, arity): (FloatWidth, &'static str, usize)| {
        used.insert(typed_name(source, width), (source, width, arity));
    };
    if let Some(width) = shown {
        add((width, "show", 1));
    }
    let mut funcs = program.funcs.clone();
    for func in &mut funcs {
        visit_core_expr_mut(&mut func.body, &mut |expr| {
            if let CoreExpr::App { func, .. } | CoreExpr::Closure { func, .. } = expr
                && let Some(found) = target(func)
            {
                *func = typed_name(found.1, found.0);
                add(found);
            }
        });
    }
    if used.is_empty() {
        return Ok(None);
    }
    let library = library()?;
    let by_name: BTreeMap<&str, &CoreFunc> = library
        .funcs
        .iter()
        .map(|func| (func.name.as_str(), func))
        .collect();
    let mut names: BTreeSet<String> = funcs.iter().map(|func| func.name.clone()).collect();
    let mut queue = Vec::new();
    for (source, width, arity) in used.into_values() {
        funcs.push(typed_function(source, width, arity));
        queue.push(format!("{PREFIX}{source}"));
    }
    while let Some(name) = queue.pop() {
        let Some(func) = by_name.get(name.as_str()) else {
            continue;
        };
        if !names.insert(name) {
            continue;
        }
        let mut func = (*func).clone();
        visit_core_expr_mut(&mut func.body, &mut |expr| {
            if let CoreExpr::App { func, .. } | CoreExpr::Closure { func, .. } = expr {
                queue.push(func.clone());
            }
        });
        funcs.push(func);
    }
    let mut ctors = program.ctors.clone();
    for (name, meta) in &library.ctors {
        ctors.entry(name.clone()).or_insert_with(|| meta.clone());
    }
    Ok(Some(CoreProgram {
        funcs,
        ctors,
        ..program.clone()
    }))
}
