//! Inlay type hints for local binders (Emet ADR 0080).
//!
//! Which binders get a hint is decided by walking the syntax tree, because the
//! recorded local types do not tell top-level parameters from `where` parameters
//! and do not know whether a binding has a signature.

use std::collections::{BTreeMap, BTreeSet};

use crate::diagnostic::ByteRange;
use crate::syntax::{
    CaseBranch, Decl, EqBody, Expr, FunEq, GuardCond, Module, Pattern, Spanned, WhereItem,
};
use crate::typesys::{Ty, format_ty_for_hover};

/// Longest label, in Unicode scalar values, drawn without cutting.
const MAX_LABEL_CHARS: usize = 40;

/// A hint at a byte offset of the checked text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InlayHintSite {
    pub offset: usize,
    pub label: String,
    pub tooltip: Option<String>,
}

/// Returns the hints of `module`, ordered by offset.
pub(crate) fn inlay_hint_sites(
    module: &Module,
    text: &str,
    local_types: &BTreeMap<ByteRange, (String, Ty)>,
) -> Vec<InlayHintSite> {
    let mut binders = Vec::new();
    module
        .decls
        .iter()
        .for_each(|decl| decl_binders(&decl.node, text, &mut binders));
    let mut sites: Vec<InlayHintSite> = binders
        .into_iter()
        .filter_map(|(offset, key)| {
            local_types
                .get(&key)
                .map(|(_, ty)| site(offset, &format_ty_for_hover(ty)))
        })
        .collect();
    sites.sort_by_key(|s| s.offset);
    sites.dedup_by_key(|s| s.offset);
    sites
}

fn site(offset: usize, ty: &str) -> InlayHintSite {
    let full = format!(":: {ty}");
    if full.chars().count() > MAX_LABEL_CHARS {
        let cut: String = full.chars().take(MAX_LABEL_CHARS).collect();
        InlayHintSite {
            offset,
            label: format!("{cut}…"),
            tooltip: Some(full),
        }
    } else {
        InlayHintSite {
            offset,
            label: full,
            tooltip: None,
        }
    }
}

/// A binder that may get a hint: where the hint goes, and the key of its type.
type Binder = (usize, ByteRange);

fn decl_binders(decl: &Decl, text: &str, out: &mut Vec<Binder>) {
    match decl {
        Decl::FunEq(eq) => fun_eq_inner_binders(eq, text, out),
        Decl::Instance { methods, .. } => methods
            .iter()
            .for_each(|m| fun_eq_inner_binders(&m.node, text, out)),
        Decl::Class { defaults, .. } => defaults
            .iter()
            .for_each(|m| fun_eq_inner_binders(&m.node, text, out)),
        _ => {}
    }
}

/// Binders inside an equation, not counting the equation's own parameters.
fn fun_eq_inner_binders(eq: &FunEq, text: &str, out: &mut Vec<Binder>) {
    body_binders(&eq.body, out);
    let items: Vec<&Spanned<WhereItem>> = eq
        .where_clauses
        .iter()
        .flat_map(|wc| wc.node.iter())
        .collect();
    let signed: BTreeSet<&str> = items
        .iter()
        .filter_map(|item| match &item.node {
            WhereItem::Sig { name, .. } => Some(name.as_str()),
            WhereItem::Eq(_) => None,
        })
        .collect();
    let mut named: BTreeSet<&str> = BTreeSet::new();
    for item in items {
        let WhereItem::Eq(weq) = &item.node else {
            continue;
        };
        if !signed.contains(weq.name.as_str()) {
            if named.insert(weq.name.as_str())
                && let Some(end) = where_name_end(text, item.span, &weq.name)
            {
                out.push((end, item.span));
            }
            weq.params.iter().for_each(|p| pattern_binders(p, out));
        }
        fun_eq_inner_binders(weq, text, out);
    }
}

/// The end of the name that opens a `where` item, after an optional `lazy`.
fn where_name_end(text: &str, span: ByteRange, name: &str) -> Option<usize> {
    let item = text.get(span.start..span.end)?;
    let rest = item
        .strip_prefix("lazy")
        .filter(|r| r.starts_with(char::is_whitespace))
        .map_or(item, str::trim_start);
    rest.starts_with(name)
        .then(|| span.start + (item.len() - rest.len()) + name.len())
}

fn pattern_binders(pat: &Spanned<Pattern>, out: &mut Vec<Binder>) {
    match &pat.node {
        Pattern::Var(_) => out.push((pat.span.end, pat.span)),
        Pattern::Lazy(inner) => pattern_binders(inner, out),
        Pattern::Tuple(ps)
        | Pattern::List(ps)
        | Pattern::Con { args: ps, .. }
        | Pattern::Or(ps) => {
            ps.iter().for_each(|p| pattern_binders(p, out));
        }
        Pattern::Cons(h, t) => {
            pattern_binders(h, out);
            pattern_binders(t, out);
        }
        Pattern::Record { fields, .. } | Pattern::AnonRecord { fields, .. } => {
            fields.iter().for_each(|(_, p)| pattern_binders(p, out));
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

fn body_binders(body: &EqBody, out: &mut Vec<Binder>) {
    match body {
        EqBody::Simple(e) => expr_binders(e, out),
        EqBody::With {
            scrutinee,
            branches,
        } => {
            expr_binders(scrutinee, out);
            branches.iter().for_each(|b| {
                pattern_binders(&b.node.pat, out);
                body_binders(&b.node.body, out);
            });
        }
        EqBody::Guarded(branches) => branches.iter().for_each(|b| {
            if let GuardCond::Expr(c) = &b.node.cond.node {
                expr_binders(c, out);
            }
            expr_binders(&b.node.body, out);
        }),
    }
}

fn expr_binders(expr: &Spanned<Expr>, out: &mut Vec<Binder>) {
    match &expr.node {
        Expr::Case {
            scrutinee,
            branches,
        } => {
            expr_binders(scrutinee, out);
            branches.iter().for_each(|b| {
                let CaseBranch { pat, body } = &b.node;
                pattern_binders(pat, out);
                body_binders(body, out);
            });
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            expr_binders(body, out);
            return_clauses.iter().for_each(|c| {
                pattern_binders(&c.node.pat, out);
                expr_binders(&c.node.body, out);
            });
            op_clauses.iter().for_each(|c| {
                c.node.params.iter().for_each(|p| pattern_binders(p, out));
                expr_binders(&c.node.body, out);
            });
        }
        Expr::Tuple(es) | Expr::List(es) | Expr::Perform { args: es, .. } => {
            es.iter().for_each(|e| expr_binders(e, out));
        }
        Expr::Record { fields, .. } => fields.iter().for_each(|(_, e)| expr_binders(e, out)),
        Expr::FieldAccess { target: e, .. } | Expr::Neg(e) | Expr::Lazy(e) => expr_binders(e, out),
        Expr::App(f, a) => {
            expr_binders(f, out);
            expr_binders(a, out);
        }
        Expr::BinOp { lhs, rhs, .. } => {
            expr_binders(lhs, out);
            expr_binders(rhs, out);
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            expr_binders(cond, out);
            expr_binders(then_br, out);
            expr_binders(else_br, out);
        }
        Expr::Assume { cond, body } => {
            expr_binders(cond, out);
            expr_binders(body, out);
        }
        // The parameters of a lambda (Emet ADR 0080, Emet ADR 0079).
        Expr::Lambda { params, body } => {
            params.iter().for_each(|p| pattern_binders(p, out));
            expr_binders(body, out);
        }
        Expr::AnonRecord { fields } => {
            fields.iter().for_each(|(_, e)| expr_binders(e, out));
        }
        Expr::RecordUpdate { base, ops } => {
            expr_binders(base, out);
            ops.iter().for_each(|op| expr_binders(&op.value, out));
        }
        Expr::Var(_)
        | Expr::Qualified(_)
        | Expr::Con(_)
        | Expr::Unit
        | Expr::Nat(_)
        | Expr::Rat(_)
        | Expr::Char(_)
        | Expr::String(_)
        | Expr::Symbol(_)
        | Expr::Resume => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_name_end_skips_lazy_keyword() {
        let text = "lazy  big = 1";
        assert_eq!(
            where_name_end(text, ByteRange::new(0, text.len()), "big"),
            Some(9)
        );
        assert_eq!(
            where_name_end("lazyx = 1", ByteRange::new(0, 9), "lazyx"),
            Some(5)
        );
    }

    #[test]
    fn labels_longer_than_forty_characters_are_cut() {
        let ty = "あ".repeat(37);
        assert_eq!(site(0, &ty).tooltip, None);
        let long = site(0, &format!("{ty}い"));
        assert_eq!(long.label.chars().count(), 41);
        assert!(long.label.ends_with('…'));
        assert_eq!(long.tooltip, Some(format!(":: {ty}い")));
    }
}
