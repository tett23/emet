//! Algebraic effect metadata, protected host effect definitions,
//! and handler classification (`TailResumptive`, `Abortive`, `GeneralCont`)
//! for ADR 0004.

use crate::syntax::{EqBody, Expr, GuardCond};

/// Built-in host effects that cannot be spoofed or redeclared by user code
/// (ADR 0004 §5, ADR 0008).
pub const PROTECTED_HOST_EFFECTS: &[&str] = &["File", "Net", "Console", "Clock", "Process"];

/// Returns `true` if `name` is a protected runtime built-in host effect.
#[must_use]
pub fn is_protected_host_effect(name: &str) -> bool {
    PROTECTED_HOST_EFFECTS.contains(&name)
}

/// Built-in host operation signature specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinHostOp {
    pub effect: &'static str,
    pub op: &'static str,
    pub args: &'static [&'static str],
    pub ret: &'static str,
}

/// Built-in operations for protected host effects (`File`, `Net`, `Console`, `Clock`, `Process`).
pub const BUILTIN_HOST_OPS: &[BuiltinHostOp] = &[
    BuiltinHostOp {
        effect: "File",
        op: "read",
        args: &["String"],
        ret: "String",
    },
    BuiltinHostOp {
        effect: "File",
        op: "write",
        args: &["String", "String"],
        ret: "Unit",
    },
    BuiltinHostOp {
        effect: "Net",
        op: "fetch",
        args: &["String"],
        ret: "String",
    },
    BuiltinHostOp {
        effect: "Console",
        op: "print",
        args: &["String"],
        ret: "Unit",
    },
    BuiltinHostOp {
        effect: "Console",
        op: "readLine",
        args: &["Unit"],
        ret: "String",
    },
    BuiltinHostOp {
        effect: "Clock",
        op: "now",
        args: &["Unit"],
        ret: "Int",
    },
    BuiltinHostOp {
        effect: "Process",
        op: "run",
        args: &["String", "ListString"],
        ret: "Int",
    },
];

/// Classification of an algebraic effect handler operation clause based on
/// how `resume` is used (ADR 0004 A1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandlerKind {
    /// Calls `resume <expr>` once in strict tail position (no continuation capture needed).
    TailResumptive,
    /// Never calls `resume` (early exit / abortive).
    Abortive,
    /// Non-tail, multi-shot, or first-class `resume` (requires delimited continuation).
    GeneralCont,
}

/// Classifies an operation clause body into [`HandlerKind`].
#[must_use]
pub fn classify_handler_clause(body: &Expr) -> HandlerKind {
    if !expr_mentions_resume(body) {
        HandlerKind::Abortive
    } else if is_tail_resumptive_expr(body) {
        HandlerKind::TailResumptive
    } else {
        HandlerKind::GeneralCont
    }
}

/// Returns `true` if `expr` references `resume` anywhere.
#[must_use]
pub fn expr_mentions_resume(expr: &Expr) -> bool {
    match expr {
        Expr::Resume => true,
        Expr::Unit
        | Expr::Var(_)
        | Expr::Qualified(_)
        | Expr::Con(_)
        | Expr::Nat(_)
        | Expr::Rat(_)
        | Expr::Char(_)
        | Expr::String(_)
        | Expr::Symbol(_) => false,
        Expr::Neg(inner) | Expr::Lazy(inner) | Expr::FieldAccess { target: inner, .. } => {
            expr_mentions_resume(&inner.node)
        }
        Expr::App(f, a) => expr_mentions_resume(&f.node) || expr_mentions_resume(&a.node),
        Expr::BinOp { lhs, rhs, .. }
        | Expr::Assume {
            cond: lhs,
            body: rhs,
        } => expr_mentions_resume(&lhs.node) || expr_mentions_resume(&rhs.node),
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            expr_mentions_resume(&cond.node)
                || expr_mentions_resume(&then_br.node)
                || expr_mentions_resume(&else_br.node)
        }
        Expr::Tuple(xs) | Expr::List(xs) => xs.iter().any(|e| expr_mentions_resume(&e.node)),
        Expr::Record { fields, .. } => fields.iter().any(|(_, e)| expr_mentions_resume(&e.node)),
        Expr::Case {
            scrutinee,
            branches,
        } => {
            expr_mentions_resume(&scrutinee.node)
                || branches
                    .iter()
                    .any(|b| eq_body_mentions_resume(&b.node.body))
        }
        Expr::Perform { args, .. } => args.iter().any(|a| expr_mentions_resume(&a.node)),
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            expr_mentions_resume(&body.node)
                || return_clauses
                    .iter()
                    .any(|r| expr_mentions_resume(&r.node.body.node))
                || op_clauses
                    .iter()
                    .any(|o| expr_mentions_resume(&o.node.body.node))
        }
    }
}

fn eq_body_mentions_resume(body: &EqBody) -> bool {
    match body {
        EqBody::Simple(e) => expr_mentions_resume(&e.node),
        EqBody::Guarded(gs) => gs.iter().any(|g| {
            let cond_has = match &g.node.cond.node {
                GuardCond::Otherwise => false,
                GuardCond::Expr(ce) => expr_mentions_resume(&ce.node),
            };
            cond_has || expr_mentions_resume(&g.node.body.node)
        }),
    }
}

fn is_tail_resumptive_expr(expr: &Expr) -> bool {
    match expr {
        Expr::App(f, arg) => matches!(&f.node, Expr::Resume) && !expr_mentions_resume(&arg.node),
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            !expr_mentions_resume(&cond.node)
                && is_tail_resumptive_or_abortive(&then_br.node)
                && is_tail_resumptive_or_abortive(&else_br.node)
                && (expr_mentions_resume(&then_br.node) || expr_mentions_resume(&else_br.node))
        }
        Expr::Assume { cond, body } => {
            !expr_mentions_resume(&cond.node) && is_tail_resumptive_expr(&body.node)
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            !expr_mentions_resume(&scrutinee.node)
                && branches
                    .iter()
                    .all(|b| eq_body_is_tail_resumptive_or_abortive(&b.node.body))
                && branches
                    .iter()
                    .any(|b| eq_body_mentions_resume(&b.node.body))
        }
        _ => false,
    }
}

fn is_tail_resumptive_or_abortive(expr: &Expr) -> bool {
    !expr_mentions_resume(expr) || is_tail_resumptive_expr(expr)
}

fn eq_body_is_tail_resumptive_or_abortive(body: &EqBody) -> bool {
    match body {
        EqBody::Simple(e) => is_tail_resumptive_or_abortive(&e.node),
        EqBody::Guarded(gs) => gs.iter().all(|g| {
            let cond_ok = match &g.node.cond.node {
                GuardCond::Otherwise => true,
                GuardCond::Expr(ce) => !expr_mentions_resume(&ce.node),
            };
            cond_ok && is_tail_resumptive_or_abortive(&g.node.body.node)
        }),
    }
}
