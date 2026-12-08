//! Maranget usefulness-vector pattern exhaustiveness, unreachable branch,
//! and `otherwise`-terminated guard checking (ADR 0001 I4).

use std::collections::{BTreeMap, BTreeSet};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::numeric::BigRat;
use crate::syntax::{
    CaseBranch, Decl, EqBody, Expr, FunEq, GuardCond, Module, Pattern, Spanned, TypeExpr, WhereItem,
};

/// Constructor signature for a type in Maranget's algorithm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeDomain {
    Finite(Vec<(String, usize)>),
    Infinite,
}

/// Registry mapping type names and constructor names to their [`TypeDomain`]s.
#[derive(Debug, Clone, Default)]
pub struct PatternEnv {
    pub type_domains: BTreeMap<String, TypeDomain>,
    pub ctor_to_type: BTreeMap<String, String>,
    pub ctor_fields: BTreeMap<String, Vec<String>>,
}

impl PatternEnv {
    /// Builds a [`PatternEnv`] populated with built-in types and module `data` declarations.
    #[must_use]
    pub fn from_module(module: &Module) -> Self {
        let mut env = Self::default();
        env.register_type("Unit", vec![("()".to_owned(), 0)]);
        env.register_type(
            "Bool",
            vec![("False".to_owned(), 0), ("True".to_owned(), 0)],
        );
        env.register_type(
            "Maybe",
            vec![("Nothing".to_owned(), 0), ("Just".to_owned(), 1)],
        );
        env.register_type("List", vec![("[]".to_owned(), 0), (":".to_owned(), 2)]);
        for inf in ["Nat", "Int", "Rat", "Char", "String", "Symbol"] {
            env.type_domains
                .insert(inf.to_owned(), TypeDomain::Infinite);
        }

        for decl in &module.decls {
            if let Decl::Data { name, ctors, .. } = &decl.node {
                let mut ctor_specs = Vec::with_capacity(ctors.len());
                for c in ctors {
                    let arity = match &c.node.kind {
                        crate::syntax::CtorKind::Positional(args) => args.len(),
                        crate::syntax::CtorKind::Record(fields) => {
                            let fnames: Vec<String> =
                                fields.iter().map(|f| f.node.name.clone()).collect();
                            env.ctor_fields.insert(c.node.name.clone(), fnames);
                            fields.len()
                        }
                    };
                    ctor_specs.push((c.node.name.clone(), arity));
                }
                env.register_type(name, ctor_specs);
            }
        }
        env
    }

    fn register_type(&mut self, type_name: &str, ctors: Vec<(String, usize)>) {
        for (cname, _) in &ctors {
            self.ctor_to_type
                .insert(cname.clone(), type_name.to_owned());
        }
        self.type_domains
            .insert(type_name.to_owned(), TypeDomain::Finite(ctors));
    }

    fn domain_for_type(&self, ty_name: Option<&str>) -> TypeDomain {
        let Some(name) = ty_name else {
            return TypeDomain::Infinite;
        };
        if let Some(rest) = name.strip_prefix("__Tuple")
            && let Ok(k) = rest.parse::<usize>()
        {
            return TypeDomain::Finite(vec![(format!("__Tuple{k}"), k)]);
        }
        self.type_domains
            .get(name)
            .cloned()
            .unwrap_or(TypeDomain::Infinite)
    }

    fn domain_for_ctor(&self, ctor: &PatHead) -> TypeDomain {
        match ctor {
            PatHead::Lit(_) => TypeDomain::Infinite,
            PatHead::Tuple(k) => TypeDomain::Finite(vec![(format!("__Tuple{k}"), *k)]),
            PatHead::Ctor(name) => {
                if let Some(ty) = self.ctor_to_type.get(name) {
                    self.domain_for_type(Some(ty))
                } else {
                    TypeDomain::Infinite
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum PatHead {
    Ctor(String),
    Tuple(usize),
    Lit(String),
}

/// Normalized pattern for Maranget's algorithm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormPat {
    Wildcard,
    Ctor { head: PatHead, args: Vec<NormPat> },
}

impl NormPat {
    /// Lowers a syntax [`Pattern`] into [`NormPat`], normalizing lists and records.
    #[must_use]
    pub fn from_ast(pat: &Pattern, env: &PatternEnv) -> Self {
        match pat {
            Pattern::Wildcard | Pattern::Var(_) => Self::Wildcard,
            Pattern::Lazy(inner) => Self::from_ast(&inner.node, env),
            Pattern::Unit => Self::Ctor {
                head: PatHead::Ctor("()".to_owned()),
                args: Vec::new(),
            },
            Pattern::Bool(b) => Self::Ctor {
                head: PatHead::Ctor(if *b { "True" } else { "False" }.to_owned()),
                args: Vec::new(),
            },
            Pattern::Nat(n) => Self::Ctor {
                head: PatHead::Lit(format!("num:{}", BigRat::from_nat(n.clone()))),
                args: Vec::new(),
            },
            Pattern::NegNat(n) => {
                let r = BigRat::from_nat(n.clone()).negate();
                Self::Ctor {
                    head: PatHead::Lit(format!("num:{r}")),
                    args: Vec::new(),
                }
            }
            Pattern::Rat(r) => Self::Ctor {
                head: PatHead::Lit(format!("num:{r}")),
                args: Vec::new(),
            },
            Pattern::NegRat(r) => Self::Ctor {
                head: PatHead::Lit(format!("num:{}", r.negate())),
                args: Vec::new(),
            },
            Pattern::Char(c) => Self::Ctor {
                head: PatHead::Lit(format!("char:{c:?}")),
                args: Vec::new(),
            },
            Pattern::String(s) => Self::Ctor {
                head: PatHead::Lit(format!("str:{s:?}")),
                args: Vec::new(),
            },
            Pattern::Symbol(s) => Self::Ctor {
                head: PatHead::Lit(format!("sym:{s}")),
                args: Vec::new(),
            },
            Pattern::Tuple(elems) => Self::Ctor {
                head: PatHead::Tuple(elems.len()),
                args: elems.iter().map(|e| Self::from_ast(&e.node, env)).collect(),
            },
            Pattern::List(elems) => {
                let mut acc = Self::Ctor {
                    head: PatHead::Ctor("[]".to_owned()),
                    args: Vec::new(),
                };
                for elem in elems.iter().rev() {
                    acc = Self::Ctor {
                        head: PatHead::Ctor(":".to_owned()),
                        args: vec![Self::from_ast(&elem.node, env), acc],
                    };
                }
                acc
            }
            Pattern::Cons(h, t) => Self::Ctor {
                head: PatHead::Ctor(":".to_owned()),
                args: vec![Self::from_ast(&h.node, env), Self::from_ast(&t.node, env)],
            },
            Pattern::Con { name, args } => Self::Ctor {
                head: PatHead::Ctor(name.clone()),
                args: args.iter().map(|a| Self::from_ast(&a.node, env)).collect(),
            },
            Pattern::Record { name, fields } => {
                let declared = env.ctor_fields.get(name);
                let args = if let Some(order) = declared {
                    order
                        .iter()
                        .map(|fname| {
                            fields
                                .iter()
                                .find(|(n, _)| n == fname)
                                .map_or(Self::Wildcard, |(_, p)| Self::from_ast(&p.node, env))
                        })
                        .collect()
                } else {
                    fields
                        .iter()
                        .map(|(_, p)| Self::from_ast(&p.node, env))
                        .collect()
                };
                Self::Ctor {
                    head: PatHead::Ctor(name.clone()),
                    args,
                }
            }
        }
    }

    fn format_witness(&self) -> String {
        match self {
            Self::Wildcard => "_".to_owned(),
            Self::Ctor { head, args } => match head {
                PatHead::Tuple(_) => {
                    let inner: Vec<String> = args.iter().map(Self::format_witness).collect();
                    format!("({})", inner.join(", "))
                }
                PatHead::Ctor(name) if name == ":" && args.len() == 2 => {
                    format!(
                        "({} : {})",
                        args[0].format_witness(),
                        args[1].format_witness()
                    )
                }
                PatHead::Ctor(name) => {
                    if args.is_empty() {
                        name.clone()
                    } else {
                        let inner: Vec<String> = args.iter().map(Self::format_witness).collect();
                        format!("{name} {}", inner.join(" "))
                    }
                }
                PatHead::Lit(s) => s.clone(),
            },
        }
    }
}

fn specialize_matrix(matrix: &[Vec<NormPat>], head: &PatHead, arity: usize) -> Vec<Vec<NormPat>> {
    let mut out = Vec::new();
    for row in matrix {
        let Some(first) = row.first() else {
            continue;
        };
        match first {
            NormPat::Wildcard => {
                let mut new_row = vec![NormPat::Wildcard; arity];
                new_row.extend_from_slice(&row[1..]);
                out.push(new_row);
            }
            NormPat::Ctor {
                head: row_head,
                args,
            } if row_head == head => {
                let mut new_row = args.clone();
                if new_row.len() < arity {
                    new_row.resize(arity, NormPat::Wildcard);
                }
                new_row.extend_from_slice(&row[1..]);
                out.push(new_row);
            }
            _ => {}
        }
    }
    out
}

fn default_matrix(matrix: &[Vec<NormPat>]) -> Vec<Vec<NormPat>> {
    matrix
        .iter()
        .filter_map(|row| match row.first() {
            Some(NormPat::Wildcard) => Some(row[1..].to_vec()),
            _ => None,
        })
        .collect()
}

fn infer_column_domain(
    matrix: &[Vec<NormPat>],
    known_type: Option<&str>,
    env: &PatternEnv,
) -> TypeDomain {
    if let Some(ty) = known_type {
        let dom = env.domain_for_type(Some(ty));
        if matches!(dom, TypeDomain::Finite(_)) {
            return dom;
        }
    }
    for row in matrix {
        if let Some(NormPat::Ctor { head, .. }) = row.first() {
            return env.domain_for_ctor(head);
        }
    }
    TypeDomain::Infinite
}

fn head_from_ctor_name(cname: &str) -> PatHead {
    if let Some(rest) = cname.strip_prefix("__Tuple") {
        PatHead::Tuple(rest.parse::<usize>().unwrap_or(0))
    } else {
        PatHead::Ctor(cname.to_owned())
    }
}

/// Maranget usefulness predicate `U(P, q)`.
#[must_use]
pub fn is_useful(
    matrix: &[Vec<NormPat>],
    vector: &[NormPat],
    col_types: &[Option<String>],
    env: &PatternEnv,
) -> bool {
    if vector.is_empty() {
        return matrix.is_empty();
    }
    let q0 = &vector[0];
    let rest_q = &vector[1..];
    let rest_tys = if col_types.len() > 1 {
        &col_types[1..]
    } else {
        &[]
    };

    match q0 {
        NormPat::Ctor { head, args } => {
            let spec_m = specialize_matrix(matrix, head, args.len());
            let mut spec_v = args.clone();
            spec_v.extend_from_slice(rest_q);
            let mut spec_tys = vec![None; args.len()];
            spec_tys.extend_from_slice(rest_tys);
            is_useful(&spec_m, &spec_v, &spec_tys, env)
        }
        NormPat::Wildcard => {
            let known_ty = col_types.first().and_then(Option::as_deref);
            let domain = infer_column_domain(matrix, known_ty, env);
            let present_heads: BTreeSet<PatHead> = matrix
                .iter()
                .filter_map(|row| match row.first() {
                    Some(NormPat::Ctor { head, .. }) => Some(head.clone()),
                    _ => None,
                })
                .collect();

            if let TypeDomain::Finite(all_ctors) = &domain {
                let all_covered = !all_ctors.is_empty()
                    && all_ctors
                        .iter()
                        .all(|(cname, _)| present_heads.contains(&head_from_ctor_name(cname)));

                if all_covered {
                    return all_ctors.iter().any(|(cname, arity)| {
                        let head = head_from_ctor_name(cname);
                        let spec_m = specialize_matrix(matrix, &head, *arity);
                        let mut spec_v = vec![NormPat::Wildcard; *arity];
                        spec_v.extend_from_slice(rest_q);
                        let mut spec_tys = vec![None; *arity];
                        spec_tys.extend_from_slice(rest_tys);
                        is_useful(&spec_m, &spec_v, &spec_tys, env)
                    });
                }
            }

            let def_m = default_matrix(matrix);
            is_useful(&def_m, rest_q, rest_tys, env)
        }
    }
}

/// Computes a concrete missing pattern witness (Maranget `I(P, n)`), if non-exhaustive.
#[must_use]
pub fn find_missing_witness(
    matrix: &[Vec<NormPat>],
    arity: usize,
    col_types: &[Option<String>],
    env: &PatternEnv,
) -> Option<Vec<NormPat>> {
    if arity == 0 {
        return if matrix.is_empty() {
            Some(Vec::new())
        } else {
            None
        };
    }
    let known_ty = col_types.first().and_then(Option::as_deref);
    let domain = infer_column_domain(matrix, known_ty, env);
    let rest_tys = if col_types.len() > 1 {
        &col_types[1..]
    } else {
        &[]
    };

    let present_heads: BTreeSet<PatHead> = matrix
        .iter()
        .filter_map(|row| match row.first() {
            Some(NormPat::Ctor { head, .. }) => Some(head.clone()),
            _ => None,
        })
        .collect();

    if let TypeDomain::Finite(all_ctors) = &domain {
        let all_covered = !all_ctors.is_empty()
            && all_ctors
                .iter()
                .all(|(cname, _)| present_heads.contains(&head_from_ctor_name(cname)));

        if all_covered {
            for (cname, c_arity) in all_ctors {
                let head = head_from_ctor_name(cname);
                let spec_m = specialize_matrix(matrix, &head, *c_arity);
                let mut spec_tys = vec![None; *c_arity];
                spec_tys.extend_from_slice(rest_tys);
                if let Some(sub) =
                    find_missing_witness(&spec_m, c_arity + (arity - 1), &spec_tys, env)
                {
                    let (args, tail) = sub.split_at(*c_arity);
                    let mut out = vec![NormPat::Ctor {
                        head,
                        args: args.to_vec(),
                    }];
                    out.extend_from_slice(tail);
                    return Some(out);
                }
            }
            return None;
        }
    }

    let def_m = default_matrix(matrix);
    let tail = find_missing_witness(&def_m, arity - 1, rest_tys, env)?;
    let missing_head = if let TypeDomain::Finite(all_ctors) = &domain {
        all_ctors
            .iter()
            .find_map(|(cname, c_arity)| {
                let head = head_from_ctor_name(cname);
                (!present_heads.contains(&head)).then(|| NormPat::Ctor {
                    head,
                    args: vec![NormPat::Wildcard; *c_arity],
                })
            })
            .unwrap_or(NormPat::Wildcard)
    } else {
        NormPat::Wildcard
    };
    let mut out = vec![missing_head];
    out.extend(tail);
    Some(out)
}

fn span_for(file: &str, source: &str, range: ByteRange) -> Span {
    if source.is_empty() {
        Span::new(file, 1, 1, range)
    } else {
        Span::from_source(file, source, range.start, range.end)
    }
}

fn extract_param_types(sig: Option<&TypeExpr>, arity: usize) -> Vec<Option<String>> {
    let mut out = Vec::with_capacity(arity);
    let mut cur = sig;
    for _ in 0..arity {
        match cur {
            Some(TypeExpr::Fun { param, ret, .. }) => {
                out.push(head_type_name(&param.node));
                cur = Some(&ret.node);
            }
            _ => out.push(None),
        }
    }
    out
}

fn head_type_name(ty: &TypeExpr) -> Option<String> {
    match ty {
        TypeExpr::Lazy(inner) => head_type_name(&inner.node),
        TypeExpr::Unit => Some("Unit".to_owned()),
        TypeExpr::Con(name) => Some(name.clone()),
        TypeExpr::App(f, _) => head_type_name(&f.node),
        TypeExpr::Tuple(elems) => Some(format!("__Tuple{}", elems.len())),
        _ => None,
    }
}

/// Checks guard chains, pattern reachability, and exhaustiveness across a module.
pub fn check_module_patterns(file: &str, source: &str, module: &Module, bag: &mut DiagnosticBag) {
    check_all_patterns(file, source, module, bag);
}

/// Checks patterns and guards in a contiguous slice of equations for one function.
pub fn check_fun_equations(
    file: &str,
    source: &str,
    equations: &[(&FunEq, ByteRange)],
    sig: Option<&TypeExpr>,
    env: &PatternEnv,
    bag: &mut DiagnosticBag,
) {
    if equations.is_empty() {
        return;
    }
    let arity = equations[0].0.params.len();
    let col_types = extract_param_types(sig, arity);

    // Precompute whether each equation covers its pattern unconditionally.
    let mut is_unconditional = Vec::with_capacity(equations.len());
    for (eq, _) in equations {
        let uncond = check_body_guards(file, source, &eq.body, env, bag);
        is_unconditional.push(uncond);
        check_expr_cases(file, source, &eq.body, env, bag);
        for wc in &eq.where_clauses {
            for item in &wc.node {
                if let WhereItem::Eq(weq) = &item.node {
                    check_fun_equations(file, source, &[(weq, item.span)], None, env, bag);
                }
            }
        }
    }

    // Check missing `otherwise` when no subsequent unconditional equation exists.
    for (i, (eq, span)) in equations.iter().enumerate() {
        if !is_unconditional[i] {
            let has_later_unconditional = is_unconditional[i + 1..].iter().any(|&u| u);
            if !has_later_unconditional {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02107"),
                    span_for(file, source, *span),
                    format!(
                        "guard chain in `{}` does not end with `otherwise` and has no following unconditional equation",
                        eq.name
                    ),
                ));
            }
        }
    }

    // Reachability & exhaustiveness using Maranget matrix.
    let mut covered: Vec<Vec<NormPat>> = Vec::new();
    let mut skipped_all_wildcard_guard = false;
    for (i, (eq, span)) in equations.iter().enumerate() {
        if eq.params.len() != arity {
            continue;
        }
        let row: Vec<NormPat> = eq
            .params
            .iter()
            .map(|p| NormPat::from_ast(&p.node, env))
            .collect();
        if !is_useful(&covered, &row, &col_types, env) {
            bag.push(Diagnostic::warning(
                DiagnosticCode::from_static("E07100"),
                span_for(file, source, *span),
                format!("unreachable pattern branch in `{}`", eq.name),
            ));
        }
        if is_unconditional[i] {
            covered.push(row);
        } else if row.iter().all(|p| matches!(p, NormPat::Wildcard)) {
            skipped_all_wildcard_guard = true;
        }
    }

    if arity > 0
        && !skipped_all_wildcard_guard
        && let Some(witness) = find_missing_witness(&covered, arity, &col_types, env)
    {
        let witness_str: Vec<String> = witness.iter().map(NormPat::format_witness).collect();
        let last_span = equations.last().map_or(ByteRange::new(0, 0), |(_, s)| *s);
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E02103"),
            span_for(file, source, last_span),
            format!(
                "non-exhaustive patterns in `{}`: missing case `{}`",
                equations[0].0.name,
                witness_str.join(" ")
            ),
        ));
    }
}

fn check_body_guards(
    file: &str,
    source: &str,
    body: &EqBody,
    _env: &PatternEnv,
    bag: &mut DiagnosticBag,
) -> bool {
    match body {
        EqBody::Simple(_) => true,
        EqBody::Guarded(branches) => {
            let mut saw_otherwise = false;
            for b in branches {
                if saw_otherwise {
                    bag.push(Diagnostic::warning(
                        DiagnosticCode::from_static("E07100"),
                        span_for(file, source, b.span),
                        "unreachable guard branch after `otherwise`",
                    ));
                }
                if matches!(b.node.cond.node, GuardCond::Otherwise) {
                    saw_otherwise = true;
                }
            }
            saw_otherwise
        }
    }
}

fn check_expr_cases(
    file: &str,
    source: &str,
    body: &EqBody,
    env: &PatternEnv,
    bag: &mut DiagnosticBag,
) {
    match body {
        EqBody::Simple(e) => check_cases_in_expr(file, source, &e.node, e.span, env, bag),
        EqBody::Guarded(branches) => {
            for b in branches {
                if let GuardCond::Expr(cond_e) = &b.node.cond.node {
                    check_cases_in_expr(file, source, &cond_e.node, cond_e.span, env, bag);
                }
                check_cases_in_expr(file, source, &b.node.body.node, b.node.body.span, env, bag);
            }
        }
    }
}

fn check_cases_in_expr(
    file: &str,
    source: &str,
    expr: &Expr,
    expr_span: ByteRange,
    env: &PatternEnv,
    bag: &mut DiagnosticBag,
) {
    match expr {
        Expr::Neg(e) | Expr::Lazy(e) => {
            check_cases_in_expr(file, source, &e.node, e.span, env, bag);
        }
        Expr::FieldAccess { target, .. } => {
            check_cases_in_expr(file, source, &target.node, target.span, env, bag);
        }
        Expr::App(f, a) => {
            check_cases_in_expr(file, source, &f.node, f.span, env, bag);
            check_cases_in_expr(file, source, &a.node, a.span, env, bag);
        }
        Expr::BinOp { lhs, rhs, .. } => {
            check_cases_in_expr(file, source, &lhs.node, lhs.span, env, bag);
            check_cases_in_expr(file, source, &rhs.node, rhs.span, env, bag);
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            check_cases_in_expr(file, source, &cond.node, cond.span, env, bag);
            check_cases_in_expr(file, source, &then_br.node, then_br.span, env, bag);
            check_cases_in_expr(file, source, &else_br.node, else_br.span, env, bag);
        }
        Expr::Assume { cond, body } => {
            check_cases_in_expr(file, source, &cond.node, cond.span, env, bag);
            check_cases_in_expr(file, source, &body.node, body.span, env, bag);
        }
        Expr::Tuple(elems) | Expr::List(elems) => {
            for e in elems {
                check_cases_in_expr(file, source, &e.node, e.span, env, bag);
            }
        }
        Expr::Record { fields, .. } => {
            for (_, v) in fields {
                check_cases_in_expr(file, source, &v.node, v.span, env, bag);
            }
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            check_cases_in_expr(file, source, &scrutinee.node, scrutinee.span, env, bag);
            check_case_branches(file, source, expr_span, branches, env, bag);
        }
        _ => {}
    }
}

fn check_case_branches(
    file: &str,
    source: &str,
    case_span: ByteRange,
    branches: &[Spanned<CaseBranch>],
    env: &PatternEnv,
    bag: &mut DiagnosticBag,
) {
    let mut covered: Vec<Vec<NormPat>> = Vec::new();
    let mut is_uncond = Vec::with_capacity(branches.len());
    for b in branches {
        let uncond = check_body_guards(file, source, &b.node.body, env, bag);
        is_uncond.push(uncond);
        check_expr_cases(file, source, &b.node.body, env, bag);
    }

    for (i, b) in branches.iter().enumerate() {
        if !is_uncond[i] && !is_uncond[i + 1..].iter().any(|&u| u) {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02107"),
                span_for(file, source, b.span),
                "guarded `case` branch does not end with `otherwise`",
            ));
        }
        let row = vec![NormPat::from_ast(&b.node.pat.node, env)];
        if !is_useful(&covered, &row, &[None], env) {
            bag.push(Diagnostic::warning(
                DiagnosticCode::from_static("E07100"),
                span_for(file, source, b.span),
                "unreachable `case` branch",
            ));
        }
        if is_uncond[i] {
            covered.push(row);
        }
    }

    if let Some(witness) = find_missing_witness(&covered, 1, &[None], env) {
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E02103"),
            span_for(file, source, case_span),
            format!(
                "non-exhaustive `case` expression: missing pattern `{}`",
                witness[0].format_witness()
            ),
        ));
    }
}

/// Runs pattern and guard checks over all equations and `case` expressions in `module`.
pub fn check_all_patterns(file: &str, source: &str, module: &Module, bag: &mut DiagnosticBag) {
    let env = PatternEnv::from_module(module);
    let mut sigs: BTreeMap<&str, &TypeExpr> = BTreeMap::new();
    for decl in &module.decls {
        if let Decl::TypeSig { name, ty, .. } = &decl.node {
            sigs.insert(name.as_str(), &ty.node);
        }
    }

    let mut idx = 0usize;
    while idx < module.decls.len() {
        if let Decl::FunEq(first_eq) = &module.decls[idx].node {
            let fn_name = first_eq.name.as_str();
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
            let sig = sigs.get(fn_name).copied();
            check_fun_equations(file, source, &group, sig, &env, bag);
            idx = scan;
        } else {
            idx += 1;
        }
    }
}
