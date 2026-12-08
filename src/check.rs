//! Static checker for Emet core syntax, `where` scoping, signatures,
//! Golem exclusions, record fields, `Nat <: Int <: Rat` types, and patterns.

use std::collections::{BTreeMap, BTreeSet};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::numeric::{CoreType, NumericTier, is_subtype, join_numeric_tier};
use crate::pattern::check_all_patterns;
use crate::syntax::{
    BinOp, CtorKind, Decl, EqBody, Expr, FunEq, GuardCond, Module, Pattern, TypeExpr, WhereItem,
};

#[derive(Debug, Clone)]
struct CtorInfo {
    type_name: String,
    type_params: Vec<String>,
    field_names: Option<Vec<String>>,
    field_types: Vec<CoreType>,
}

#[derive(Debug, Clone)]
struct CheckEnv {
    type_aliases: BTreeMap<String, (Vec<String>, CoreType)>,
    ctors: BTreeMap<String, CtorInfo>,
    top_sigs: BTreeMap<String, CoreType>,
}

fn span_for(file: &str, source: &str, range: ByteRange) -> Span {
    if source.is_empty() {
        Span::new(file, 1, 1, range)
    } else {
        Span::from_source(file, source, range.start, range.end)
    }
}

fn is_golem_ir_path(segs: &[String]) -> bool {
    let Some(first) = segs.first() else {
        return false;
    };
    matches!(first.as_str(), "Inline" | "Block")
        || (first == "Layout" && segs.get(1).is_some_and(|s| s == "Drawing"))
}

fn is_golem_ir_name(name: &str) -> bool {
    name == "Host"
}

fn check_type_expr_golem(
    file: &str,
    source: &str,
    ty: &TypeExpr,
    span: ByteRange,
    bag: &mut DiagnosticBag,
) {
    match ty {
        TypeExpr::QualifiedCon(segs) if is_golem_ir_path(segs) => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01013"),
                span_for(file, source, span),
                format!(
                    "Golem-specific IR type `{}` is excluded from Emet core",
                    segs.join(".")
                ),
            ));
        }
        TypeExpr::Con(name) if is_golem_ir_name(name) => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01013"),
                span_for(file, source, span),
                format!("Golem-specific IR type `{name}` is excluded from Emet core"),
            ));
        }
        TypeExpr::App(a, b) => {
            check_type_expr_golem(file, source, &a.node, a.span, bag);
            check_type_expr_golem(file, source, &b.node, b.span, bag);
        }
        TypeExpr::Tuple(elems) => {
            for e in elems {
                check_type_expr_golem(file, source, &e.node, e.span, bag);
            }
        }
        TypeExpr::Fun { param, ret, .. } => {
            check_type_expr_golem(file, source, &param.node, param.span, bag);
            check_type_expr_golem(file, source, &ret.node, ret.span, bag);
        }
        TypeExpr::Lazy(inner) => {
            check_type_expr_golem(file, source, &inner.node, inner.span, bag);
        }
        _ => {}
    }
}

fn resolve_type_expr(
    ty: &TypeExpr,
    aliases: &BTreeMap<String, (Vec<String>, CoreType)>,
) -> CoreType {
    match ty {
        TypeExpr::Unit => CoreType::Unit,
        TypeExpr::Var(v) => CoreType::Var(v.clone()),
        TypeExpr::Lazy(inner) => CoreType::Lazy(Box::new(resolve_type_expr(&inner.node, aliases))),
        TypeExpr::Tuple(elems) => CoreType::Tuple(
            elems
                .iter()
                .map(|e| resolve_type_expr(&e.node, aliases))
                .collect(),
        ),
        TypeExpr::Fun { param, ret, .. } => CoreType::Fun(
            Box::new(resolve_type_expr(&param.node, aliases)),
            Box::new(resolve_type_expr(&ret.node, aliases)),
        ),
        TypeExpr::Con(name) => match name.as_str() {
            "Nat" => CoreType::Nat,
            "Int" => CoreType::Int,
            "Rat" => CoreType::Rat,
            "Bool" => CoreType::Bool,
            "Unit" => CoreType::Unit,
            "Char" => CoreType::Char,
            "String" => CoreType::String,
            "Symbol" => CoreType::Symbol,
            _ => {
                if let Some((params, target)) = aliases.get(name)
                    && params.is_empty()
                {
                    return target.clone();
                }
                CoreType::Named(name.clone(), Vec::new())
            }
        },
        TypeExpr::QualifiedCon(segs) => CoreType::Named(segs.join("."), Vec::new()),
        TypeExpr::App(f, a) => {
            let mut args = vec![resolve_type_expr(&a.node, aliases)];
            let mut head = &f.node;
            while let TypeExpr::App(inner_f, inner_a) = head {
                args.push(resolve_type_expr(&inner_a.node, aliases));
                head = &inner_f.node;
            }
            args.reverse();
            match head {
                TypeExpr::Con(name) if name == "List" && args.len() == 1 => {
                    CoreType::List(Box::new(args.remove(0)))
                }
                TypeExpr::Con(name) if name == "Maybe" && args.len() == 1 => {
                    CoreType::Maybe(Box::new(args.remove(0)))
                }
                TypeExpr::Con(name) => {
                    if let Some((params, target)) = aliases.get(name)
                        && params.len() == args.len()
                    {
                        return substitute_type_params(target, params, &args);
                    }
                    CoreType::Named(name.clone(), args)
                }
                other => CoreType::Named(format!("{other:?}"), args),
            }
        }
    }
}

fn substitute_type_params(ty: &CoreType, params: &[String], args: &[CoreType]) -> CoreType {
    match ty {
        CoreType::Var(v) => params
            .iter()
            .position(|p| p == v)
            .map_or_else(|| ty.clone(), |idx| args[idx].clone()),
        CoreType::List(a) => CoreType::List(Box::new(substitute_type_params(a, params, args))),
        CoreType::Maybe(a) => CoreType::Maybe(Box::new(substitute_type_params(a, params, args))),
        CoreType::Tuple(xs) => CoreType::Tuple(
            xs.iter()
                .map(|x| substitute_type_params(x, params, args))
                .collect(),
        ),
        CoreType::Fun(p, r) => CoreType::Fun(
            Box::new(substitute_type_params(p, params, args)),
            Box::new(substitute_type_params(r, params, args)),
        ),
        CoreType::Lazy(inner) => {
            CoreType::Lazy(Box::new(substitute_type_params(inner, params, args)))
        }
        CoreType::Named(n, a) => CoreType::Named(
            n.clone(),
            a.iter()
                .map(|x| substitute_type_params(x, params, args))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn fun_arity(ty: &CoreType) -> usize {
    match ty.unlazy() {
        CoreType::Fun(_, r) => 1 + fun_arity(r),
        _ => 0,
    }
}

fn split_fun_params(ty: &CoreType, count: usize) -> (Vec<CoreType>, CoreType) {
    let mut params = Vec::with_capacity(count);
    let mut cur = ty.unlazy().clone();
    for _ in 0..count {
        if let CoreType::Fun(p, r) = cur {
            params.push(*p);
            cur = *r;
        } else {
            break;
        }
    }
    (params, cur)
}

/// Runs all ADR 0001 static checks on a parsed [`Module`].
pub fn check_module(file: &str, source: &str, module: &Module, bag: &mut DiagnosticBag) {
    let mut env = CheckEnv {
        type_aliases: BTreeMap::new(),
        ctors: BTreeMap::new(),
        top_sigs: BTreeMap::new(),
    };

    // Built-in constructors
    env.ctors.insert(
        "True".to_owned(),
        CtorInfo {
            type_name: "Bool".to_owned(),
            type_params: Vec::new(),
            field_names: None,
            field_types: Vec::new(),
        },
    );
    env.ctors.insert(
        "False".to_owned(),
        CtorInfo {
            type_name: "Bool".to_owned(),
            type_params: Vec::new(),
            field_names: None,
            field_types: Vec::new(),
        },
    );
    env.ctors.insert(
        "Nothing".to_owned(),
        CtorInfo {
            type_name: "Maybe".to_owned(),
            type_params: vec!["a".to_owned()],
            field_names: None,
            field_types: Vec::new(),
        },
    );
    env.ctors.insert(
        "Just".to_owned(),
        CtorInfo {
            type_name: "Maybe".to_owned(),
            type_params: vec!["a".to_owned()],
            field_names: None,
            field_types: vec![CoreType::Var("a".to_owned())],
        },
    );

    // 1. Collect type aliases, data constructors, and top-level signatures.
    let mut seen_types = BTreeSet::new();
    for decl in &module.decls {
        match &decl.node {
            Decl::TypeAlias {
                name, params, ty, ..
            } => {
                check_type_expr_golem(file, source, &ty.node, ty.span, bag);
                if !seen_types.insert(name.clone()) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02104"),
                        span_for(file, source, decl.span),
                        format!("duplicate type definition `{name}`"),
                    ));
                }
                let resolved = resolve_type_expr(&ty.node, &env.type_aliases);
                env.type_aliases
                    .insert(name.clone(), (params.clone(), resolved));
            }
            Decl::Data {
                name,
                params,
                ctors,
                ..
            } => {
                if !seen_types.insert(name.clone()) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02104"),
                        span_for(file, source, decl.span),
                        format!("duplicate type definition `{name}`"),
                    ));
                }
                for c in ctors {
                    let (field_names, field_types) = match &c.node.kind {
                        CtorKind::Positional(tys) => {
                            for t in tys {
                                check_type_expr_golem(file, source, &t.node, t.span, bag);
                            }
                            (
                                None,
                                tys.iter()
                                    .map(|t| resolve_type_expr(&t.node, &env.type_aliases))
                                    .collect(),
                            )
                        }
                        CtorKind::Record(fields) => {
                            let mut seen_fields = BTreeSet::new();
                            let mut fnames = Vec::with_capacity(fields.len());
                            let mut ftys = Vec::with_capacity(fields.len());
                            for f in fields {
                                check_type_expr_golem(
                                    file,
                                    source,
                                    &f.node.ty.node,
                                    f.node.ty.span,
                                    bag,
                                );
                                if !seen_fields.insert(f.node.name.clone()) {
                                    bag.push(Diagnostic::error(
                                        DiagnosticCode::from_static("E02104"),
                                        span_for(file, source, f.span),
                                        format!(
                                            "duplicate field `{}` in record `{}`",
                                            f.node.name, c.node.name
                                        ),
                                    ));
                                }
                                fnames.push(f.node.name.clone());
                                ftys.push(resolve_type_expr(&f.node.ty.node, &env.type_aliases));
                            }
                            (Some(fnames), ftys)
                        }
                    };
                    if env.ctors.contains_key(&c.node.name) {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02104"),
                            span_for(file, source, c.span),
                            format!("duplicate constructor `{}`", c.node.name),
                        ));
                    } else {
                        env.ctors.insert(
                            c.node.name.clone(),
                            CtorInfo {
                                type_name: name.clone(),
                                type_params: params.clone(),
                                field_names,
                                field_types,
                            },
                        );
                    }
                }
            }
            Decl::TypeSig { name, ty, .. } => {
                check_type_expr_golem(file, source, &ty.node, ty.span, bag);
                if env.top_sigs.contains_key(name) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02104"),
                        span_for(file, source, decl.span),
                        format!("duplicate type signature for `{name}`"),
                    ));
                } else {
                    env.top_sigs
                        .insert(name.clone(), resolve_type_expr(&ty.node, &env.type_aliases));
                }
            }
            _ => {}
        }
    }

    // 2. Check equation contiguity, missing top-level signatures, arity, and `where` placement.
    let mut finished_fns: BTreeSet<String> = BTreeSet::new();
    let mut active_fn: Option<String> = None;
    let mut idx = 0usize;
    while idx < module.decls.len() {
        let decl = &module.decls[idx];
        match &decl.node {
            Decl::FunEq(first_eq) => {
                let fn_name = first_eq.name.clone();
                if finished_fns.contains(&fn_name) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02106"),
                        span_for(file, source, decl.span),
                        format!("equations for `{fn_name}` must be contiguous"),
                    ));
                }
                if let Some(prev) = active_fn.replace(fn_name.clone())
                    && prev != fn_name
                {
                    finished_fns.insert(prev);
                }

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
                finished_fns.insert(fn_name.clone());
                active_fn = None;

                let sig = env.top_sigs.get(&fn_name).cloned();
                if sig.is_none() {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E01005"),
                        span_for(file, source, group[0].1),
                        format!("missing top-level type signature for `{fn_name}`"),
                    ));
                }

                let first_arity = group[0].0.params.len();
                if let Some(ref sig_ty) = sig {
                    let max_arity = fun_arity(sig_ty);
                    if first_arity > max_arity {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02105"),
                            span_for(file, source, group[0].1),
                            format!(
                                "equation for `{fn_name}` binds {first_arity} arguments, exceeding signature arity {max_arity}"
                            ),
                        ));
                    }
                }

                for (i, (eq, span)) in group.iter().enumerate() {
                    if eq.params.len() != first_arity {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02105"),
                            span_for(file, source, *span),
                            format!(
                                "equation for `{fn_name}` has {} arguments, expected {first_arity}",
                                eq.params.len()
                            ),
                        ));
                    }
                    if i + 1 < group.len() && !eq.where_clauses.is_empty() {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E01008"),
                            span_for(file, source, eq.where_clauses[0].span),
                            "`where` clause is only allowed at the end of the final equation",
                        ));
                    }
                }

                check_group_where_and_types(file, source, &group, sig.as_ref(), &env, bag);
                idx = scan;
            }
            _ => {
                if let Some(prev) = active_fn.take() {
                    finished_fns.insert(prev);
                }
                idx += 1;
            }
        }
    }

    // 3. Pattern exhaustiveness & guard `otherwise` checks.
    check_all_patterns(file, source, module, bag);
}

fn check_group_where_and_types(
    file: &str,
    source: &str,
    group: &[(&FunEq, ByteRange)],
    sig: Option<&CoreType>,
    env: &CheckEnv,
    bag: &mut DiagnosticBag,
) {
    // Collect `where` items from all equations (primarily last equation).
    let mut where_sigs: BTreeMap<String, CoreType> = BTreeMap::new();
    let mut where_zero_arg_spans: BTreeMap<String, ByteRange> = BTreeMap::new();
    let mut where_scope: BTreeMap<String, CoreType> = env.top_sigs.clone();
    let mut where_eqs: Vec<(&FunEq, ByteRange)> = Vec::new();

    for (eq, _) in group {
        for wc in &eq.where_clauses {
            for item in &wc.node {
                match &item.node {
                    WhereItem::Sig { name, ty, .. } => {
                        check_type_expr_golem(file, source, &ty.node, ty.span, bag);
                        let resolved = resolve_type_expr(&ty.node, &env.type_aliases);
                        where_sigs.insert(name.clone(), resolved.clone());
                        where_scope.insert(name.clone(), resolved);
                    }
                    WhereItem::Eq(weq) => {
                        if weq.params.is_empty() {
                            where_zero_arg_spans
                                .entry(weq.name.clone())
                                .or_insert(item.span);
                        }
                        where_eqs.push((weq, item.span));
                    }
                }
            }
        }
    }

    // Bind placeholder types for `where` bindings without local sigs before checking bodies.
    for (weq, _) in &where_eqs {
        where_scope
            .entry(weq.name.clone())
            .or_insert_with(|| CoreType::Var(format!("__where_{}", weq.name)));
    }

    // Check `where` binding bodies in `where_scope` ONLY (equation params are invisible!).
    let mut where_refs_in_where: BTreeSet<String> = BTreeSet::new();
    for (weq, span) in &where_eqs {
        let mut local_scope = where_scope.clone();
        let expected_ret = where_sigs.get(&weq.name).cloned();
        let (param_tys, ret_ty) = match &expected_ret {
            Some(t) => {
                let (ps, r) = split_fun_params(t, weq.params.len());
                (ps, Some(r))
            }
            None => (Vec::new(), None),
        };
        for (idx, pat) in weq.params.iter().enumerate() {
            let pty = param_tys.get(idx).cloned();
            bind_pattern(
                &pat.node,
                pat.span,
                pty.as_ref(),
                env,
                &mut local_scope,
                file,
                source,
                bag,
            );
        }
        let mut refs = BTreeSet::new();
        let inferred = check_eq_body(
            file,
            source,
            &weq.body,
            *span,
            env,
            &local_scope,
            &mut refs,
            bag,
        );
        where_refs_in_where.extend(refs);
        if let (Some(inf), Some(exp)) = (&inferred, &ret_ty)
            && !types_compatible(inf, exp)
        {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02101"),
                span_for(file, source, *span),
                format!(
                    "type mismatch in `where` binding `{}`: expected `{exp}`, found `{inf}`",
                    weq.name
                ),
            ));
        } else if !where_sigs.contains_key(&weq.name)
            && let Some(inf) = inferred
            && weq.params.is_empty()
        {
            where_scope.insert(weq.name.clone(), inf);
        }
    }

    // Check each equation body with parameter bindings + `where_scope`.
    let mut referenced_vars: BTreeSet<String> = where_refs_in_where;
    for (eq, span) in group {
        let mut eq_scope = where_scope.clone();
        let (param_tys, ret_ty) = match sig {
            Some(s) => {
                let (ps, r) = split_fun_params(s, eq.params.len());
                (ps, Some(r))
            }
            None => (Vec::new(), None),
        };
        for (idx, pat) in eq.params.iter().enumerate() {
            let pty = param_tys.get(idx).cloned();
            bind_pattern(
                &pat.node,
                pat.span,
                pty.as_ref(),
                env,
                &mut eq_scope,
                file,
                source,
                bag,
            );
        }
        let inferred = check_eq_body(
            file,
            source,
            &eq.body,
            *span,
            env,
            &eq_scope,
            &mut referenced_vars,
            bag,
        );
        if let (Some(inf), Some(exp)) = (inferred, ret_ty)
            && !types_compatible(&inf, &exp)
        {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02101"),
                span_for(file, source, *span),
                format!(
                    "type mismatch in `{}`: expected `{exp}`, found `{inf}`",
                    eq.name
                ),
            ));
        }
    }

    // Notice for unused 0-arg `where` bindings (E02109).
    for (wname, wspan) in where_zero_arg_spans {
        if !referenced_vars.contains(&wname) {
            bag.push(Diagnostic::notice(
                DiagnosticCode::from_static("E02109"),
                span_for(file, source, wspan),
                format!("unused `where` binding `{wname}`"),
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn bind_pattern(
    pat: &Pattern,
    span: ByteRange,
    expected: Option<&CoreType>,
    env: &CheckEnv,
    scope: &mut BTreeMap<String, CoreType>,
    file: &str,
    source: &str,
    bag: &mut DiagnosticBag,
) {
    match pat {
        Pattern::Wildcard => {}
        Pattern::Var(name) => {
            let ty = expected
                .map(|t| t.unlazy().clone())
                .unwrap_or_else(|| CoreType::Var(format!("__pat_{name}")));
            scope.insert(name.clone(), ty);
        }
        Pattern::Lazy(inner) => {
            bind_pattern(
                &inner.node,
                inner.span,
                expected,
                env,
                scope,
                file,
                source,
                bag,
            );
        }
        Pattern::Unit => {
            if let Some(exp) = expected
                && !types_compatible(&CoreType::Unit, exp)
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02101"),
                    span_for(file, source, span),
                    format!("pattern `()` does not match expected type `{exp}`"),
                ));
            }
        }
        Pattern::Bool(_) => {
            if let Some(exp) = expected
                && !types_compatible(&CoreType::Bool, exp)
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02101"),
                    span_for(file, source, span),
                    format!("boolean pattern does not match expected type `{exp}`"),
                ));
            }
        }
        Pattern::Tuple(elems) => {
            let sub_tys: Vec<Option<CoreType>> = match expected.map(CoreType::unlazy) {
                Some(CoreType::Tuple(ts)) if ts.len() == elems.len() => {
                    ts.iter().cloned().map(Some).collect()
                }
                Some(CoreType::Tuple(ts)) => {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        span_for(file, source, span),
                        format!(
                            "tuple pattern has {} elements, expected {}",
                            elems.len(),
                            ts.len()
                        ),
                    ));
                    vec![None; elems.len()]
                }
                _ => vec![None; elems.len()],
            };
            for (el, ty) in elems.iter().zip(sub_tys.iter()) {
                bind_pattern(
                    &el.node,
                    el.span,
                    ty.as_ref(),
                    env,
                    scope,
                    file,
                    source,
                    bag,
                );
            }
        }
        Pattern::List(elems) => {
            let elem_ty = match expected.map(CoreType::unlazy) {
                Some(CoreType::List(t)) => Some((**t).clone()),
                _ => None,
            };
            for el in elems {
                bind_pattern(
                    &el.node,
                    el.span,
                    elem_ty.as_ref(),
                    env,
                    scope,
                    file,
                    source,
                    bag,
                );
            }
        }
        Pattern::Cons(h, t) => {
            let elem_ty = match expected.map(CoreType::unlazy) {
                Some(CoreType::List(inner)) => Some((**inner).clone()),
                _ => None,
            };
            bind_pattern(
                &h.node,
                h.span,
                elem_ty.as_ref(),
                env,
                scope,
                file,
                source,
                bag,
            );
            let list_ty = elem_ty.map(|e| CoreType::List(Box::new(e)));
            bind_pattern(
                &t.node,
                t.span,
                list_ty.as_ref(),
                env,
                scope,
                file,
                source,
                bag,
            );
        }
        Pattern::Con { name, args } => {
            if let Some(info) = env.ctors.get(name) {
                for (idx, a) in args.iter().enumerate() {
                    let fty = info.field_types.get(idx);
                    bind_pattern(&a.node, a.span, fty, env, scope, file, source, bag);
                }
            } else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02102"),
                    span_for(file, source, span),
                    format!("unbound constructor `{name}` in pattern"),
                ));
            }
        }
        Pattern::Record { name, fields } => {
            let Some(info) = env.ctors.get(name) else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02102"),
                    span_for(file, source, span),
                    format!("unbound record constructor `{name}` in pattern"),
                ));
                return;
            };
            let Some(declared_fields) = &info.field_names else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02108"),
                    span_for(file, source, span),
                    format!("constructor `{name}` is not a record"),
                ));
                return;
            };
            let mut seen = BTreeSet::new();
            for (fname, fpat) in fields {
                if !seen.insert(fname.clone()) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02108"),
                        span_for(file, source, fpat.span),
                        format!("duplicate field `{fname}` in record pattern `{name}`"),
                    ));
                }
                if let Some(pos) = declared_fields.iter().position(|d| d == fname) {
                    let fty = info.field_types.get(pos);
                    bind_pattern(&fpat.node, fpat.span, fty, env, scope, file, source, bag);
                } else {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02108"),
                        span_for(file, source, fpat.span),
                        format!("unknown field `{fname}` on record `{name}`"),
                    ));
                }
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn check_eq_body(
    file: &str,
    source: &str,
    body: &EqBody,
    _span: ByteRange,
    env: &CheckEnv,
    scope: &BTreeMap<String, CoreType>,
    refs: &mut BTreeSet<String>,
    bag: &mut DiagnosticBag,
) -> Option<CoreType> {
    match body {
        EqBody::Simple(e) => check_expr(file, source, &e.node, e.span, env, scope, refs, bag),
        EqBody::Guarded(branches) => {
            let mut joined: Option<CoreType> = None;
            for b in branches {
                if let GuardCond::Expr(cond_e) = &b.node.cond.node
                    && let Some(ct) = check_expr(
                        file,
                        source,
                        &cond_e.node,
                        cond_e.span,
                        env,
                        scope,
                        refs,
                        bag,
                    )
                    && !types_compatible(&ct, &CoreType::Bool)
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        span_for(file, source, cond_e.span),
                        format!("guard condition must have type `Bool`, found `{ct}`"),
                    ));
                }
                if let Some(bt) = check_expr(
                    file,
                    source,
                    &b.node.body.node,
                    b.node.body.span,
                    env,
                    scope,
                    refs,
                    bag,
                ) {
                    joined = Some(match joined {
                        None => bt,
                        Some(prev) => join_types(&prev, &bt).unwrap_or(prev),
                    });
                }
            }
            joined
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_expr(
    file: &str,
    source: &str,
    expr: &Expr,
    span: ByteRange,
    env: &CheckEnv,
    scope: &BTreeMap<String, CoreType>,
    refs: &mut BTreeSet<String>,
    bag: &mut DiagnosticBag,
) -> Option<CoreType> {
    match expr {
        Expr::Unit => Some(CoreType::Unit),
        Expr::Nat(_) => Some(CoreType::Nat),
        Expr::Rat(_) => Some(CoreType::Rat),
        Expr::Char(_) => Some(CoreType::Char),
        Expr::String(_) => Some(CoreType::String),
        Expr::Symbol(_) => Some(CoreType::Symbol),
        Expr::Var(name) => {
            refs.insert(name.clone());
            if let Some(ty) = scope.get(name) {
                Some(ty.clone())
            } else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02102"),
                    span_for(file, source, span),
                    format!("unbound identifier `{name}`"),
                ));
                None
            }
        }
        Expr::Qualified(segs) => {
            if is_golem_ir_path(segs) || segs.first().is_some_and(|s| is_golem_ir_name(s)) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01013"),
                    span_for(file, source, span),
                    format!(
                        "Golem-specific IR symbol `{}` is excluded from Emet core",
                        segs.join(".")
                    ),
                ));
                None
            } else {
                Some(CoreType::Var("__qualified".to_owned()))
            }
        }
        Expr::Con(name) => {
            if is_golem_ir_name(name) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01013"),
                    span_for(file, source, span),
                    format!("Golem-specific IR `{name}` is excluded from Emet core"),
                ));
                return None;
            }
            if let Some(info) = env.ctors.get(name) {
                Some(ctor_signature(info))
            } else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02102"),
                    span_for(file, source, span),
                    format!("unbound constructor `{name}`"),
                ));
                None
            }
        }
        Expr::Tuple(elems) => {
            let mut ts = Vec::with_capacity(elems.len());
            for e in elems {
                ts.push(check_expr(
                    file, source, &e.node, e.span, env, scope, refs, bag,
                )?);
            }
            Some(CoreType::Tuple(ts))
        }
        Expr::List(elems) => {
            let mut acc: Option<CoreType> = None;
            for e in elems {
                if let Some(et) = check_expr(file, source, &e.node, e.span, env, scope, refs, bag) {
                    acc = Some(match acc {
                        None => et,
                        Some(prev) => match join_types(&prev, &et) {
                            Some(j) => j,
                            None => {
                                bag.push(Diagnostic::error(
                                    DiagnosticCode::from_static("E02101"),
                                    span_for(file, source, e.span),
                                    format!("list element type `{et}` mismatches `{prev}`"),
                                ));
                                prev
                            }
                        },
                    });
                }
            }
            Some(CoreType::List(Box::new(
                acc.unwrap_or_else(|| CoreType::Var("a".to_owned())),
            )))
        }
        Expr::Record { name, fields } => {
            let Some(info) = env.ctors.get(name) else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02102"),
                    span_for(file, source, span),
                    format!("unbound record constructor `{name}`"),
                ));
                return None;
            };
            let Some(declared) = &info.field_names else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02108"),
                    span_for(file, source, span),
                    format!("constructor `{name}` is not a record"),
                ));
                return None;
            };
            let mut seen = BTreeSet::new();
            for (fname, fexpr) in fields {
                if !seen.insert(fname.clone()) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02108"),
                        span_for(file, source, fexpr.span),
                        format!("duplicate field `{fname}` in record `{name}`"),
                    ));
                }
                let val_ty =
                    check_expr(file, source, &fexpr.node, fexpr.span, env, scope, refs, bag);
                if let Some(pos) = declared.iter().position(|d| d == fname) {
                    if let Some(vt) = val_ty
                        && !types_compatible(&vt, &info.field_types[pos])
                    {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02101"),
                            span_for(file, source, fexpr.span),
                            format!(
                                "field `{fname}` expected `{}`, found `{vt}`",
                                info.field_types[pos]
                            ),
                        ));
                    }
                } else {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02108"),
                        span_for(file, source, fexpr.span),
                        format!("unknown field `{fname}` on record `{name}`"),
                    ));
                }
            }
            for req in declared {
                if !seen.contains(req) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02108"),
                        span_for(file, source, span),
                        format!("missing field `{req}` in record `{name}`"),
                    ));
                }
            }
            Some(CoreType::Named(
                info.type_name.clone(),
                info.type_params
                    .iter()
                    .map(|p| CoreType::Var(p.clone()))
                    .collect(),
            ))
        }
        Expr::FieldAccess { target, field } => {
            let target_ty = check_expr(
                file,
                source,
                &target.node,
                target.span,
                env,
                scope,
                refs,
                bag,
            )?;
            if let CoreType::Named(tname, _) = target_ty.unlazy() {
                for info in env.ctors.values() {
                    if info.type_name == *tname
                        && let Some(fnames) = &info.field_names
                        && let Some(idx) = fnames.iter().position(|f| f == field)
                    {
                        return Some(info.field_types[idx].clone());
                    }
                }
            }
            Some(CoreType::Var(format!("__field_{field}")))
        }
        Expr::Neg(inner) => {
            let inner_ty =
                check_expr(file, source, &inner.node, inner.span, env, scope, refs, bag)?;
            match inner_ty.unlazy().numeric_tier() {
                Some(NumericTier::Nat | NumericTier::Int) => Some(CoreType::Int),
                Some(NumericTier::Rat) => Some(CoreType::Rat),
                None if matches!(inner_ty.unlazy(), CoreType::Var(_)) => Some(inner_ty),
                None => {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        span_for(file, source, inner.span),
                        format!("unary `-` requires numeric operand, found `{inner_ty}`"),
                    ));
                    None
                }
            }
        }
        Expr::Lazy(inner) => {
            let inner_ty =
                check_expr(file, source, &inner.node, inner.span, env, scope, refs, bag)?;
            Some(CoreType::Lazy(Box::new(inner_ty)))
        }
        Expr::App(fun_e, arg_e) => {
            let fty = check_expr(file, source, &fun_e.node, fun_e.span, env, scope, refs, bag)?;
            let aty = check_expr(file, source, &arg_e.node, arg_e.span, env, scope, refs, bag)?;
            match fty.unlazy() {
                CoreType::Fun(p, r) => {
                    if !types_compatible(&aty, p) {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02101"),
                            span_for(file, source, arg_e.span),
                            format!("argument type mismatch: expected `{p}`, found `{aty}`"),
                        ));
                    }
                    Some(instantiate_return(p, r, &aty))
                }
                CoreType::Var(_) => Some(CoreType::Var("__app_ret".to_owned())),
                other => {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        span_for(file, source, fun_e.span),
                        format!("cannot apply non-function of type `{other}`"),
                    ));
                    None
                }
            }
        }
        Expr::BinOp { op, lhs, rhs } => {
            let l_opt = check_expr(file, source, &lhs.node, lhs.span, env, scope, refs, bag);
            let r_opt = check_expr(file, source, &rhs.node, rhs.span, env, scope, refs, bag);
            let (Some(lt), Some(rt)) = (l_opt, r_opt) else {
                return None;
            };
            check_binop(file, source, *op, &lt, &rt, span, bag)
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            if let Some(ct) = check_expr(file, source, &cond.node, cond.span, env, scope, refs, bag)
                && !types_compatible(&ct, &CoreType::Bool)
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02101"),
                    span_for(file, source, cond.span),
                    format!("ternary condition must have type `Bool`, found `{ct}`"),
                ));
            }
            let t_ty = check_expr(
                file,
                source,
                &then_br.node,
                then_br.span,
                env,
                scope,
                refs,
                bag,
            );
            let e_ty = check_expr(
                file,
                source,
                &else_br.node,
                else_br.span,
                env,
                scope,
                refs,
                bag,
            );
            match (t_ty, e_ty) {
                (Some(t), Some(e)) => match join_types(&t, &e) {
                    Some(j) => Some(j),
                    None => {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E02101"),
                            span_for(file, source, span),
                            format!("ternary branches have incompatible types `{t}` and `{e}`"),
                        ));
                        Some(t)
                    }
                },
                (Some(t), None) => Some(t),
                (None, Some(e)) => Some(e),
                (None, None) => None,
            }
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            let scr_ty = check_expr(
                file,
                source,
                &scrutinee.node,
                scrutinee.span,
                env,
                scope,
                refs,
                bag,
            );
            let mut result_ty: Option<CoreType> = None;
            for b in branches {
                let mut branch_scope = scope.clone();
                bind_pattern(
                    &b.node.pat.node,
                    b.node.pat.span,
                    scr_ty.as_ref(),
                    env,
                    &mut branch_scope,
                    file,
                    source,
                    bag,
                );
                if let Some(bt) = check_eq_body(
                    file,
                    source,
                    &b.node.body,
                    b.span,
                    env,
                    &branch_scope,
                    refs,
                    bag,
                ) {
                    result_ty = Some(match result_ty {
                        None => bt,
                        Some(prev) => join_types(&prev, &bt).unwrap_or(prev),
                    });
                }
            }
            result_ty
        }
        Expr::Assume { cond, body } => {
            if let Some(ct) = check_expr(file, source, &cond.node, cond.span, env, scope, refs, bag)
                && !types_compatible(&ct, &CoreType::Bool)
            {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02101"),
                    span_for(file, source, cond.span),
                    format!("`assume` predicate must have type `Bool`, found `{ct}`"),
                ));
            }
            check_expr(file, source, &body.node, body.span, env, scope, refs, bag)
        }
    }
}

fn check_binop(
    file: &str,
    source: &str,
    op: BinOp,
    lhs: &CoreType,
    rhs: &CoreType,
    span: ByteRange,
    bag: &mut DiagnosticBag,
) -> Option<CoreType> {
    let l = lhs.unlazy();
    let r = rhs.unlazy();
    if matches!(l, CoreType::Var(_)) || matches!(r, CoreType::Var(_)) {
        return match op {
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                Some(CoreType::Bool)
            }
            BinOp::And | BinOp::Or => Some(CoreType::Bool),
            BinOp::Cons => Some(if matches!(r, CoreType::List(_)) {
                r.clone()
            } else {
                CoreType::List(Box::new(l.clone()))
            }),
            _ => Some(if matches!(l, CoreType::Var(_)) {
                r.clone()
            } else {
                l.clone()
            }),
        };
    }

    match op {
        BinOp::And | BinOp::Or => {
            if !types_compatible(l, &CoreType::Bool) || !types_compatible(r, &CoreType::Bool) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02101"),
                    span_for(file, source, span),
                    format!("operator `{op}` requires `Bool` operands, found `{l}` and `{r}`"),
                ));
            }
            Some(CoreType::Bool)
        }
        BinOp::Concat => match (l, r) {
            (CoreType::String, CoreType::String) => Some(CoreType::String),
            (CoreType::List(a), CoreType::List(b)) => {
                let elem = join_types(a, b).unwrap_or_else(|| (**a).clone());
                Some(CoreType::List(Box::new(elem)))
            }
            _ => {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02101"),
                    span_for(file, source, span),
                    format!("operator `++` requires matching `String` or `List` operands, found `{l}` and `{r}`"),
                ));
                None
            }
        },
        BinOp::Cons => match r {
            CoreType::List(elem) => {
                if let Some(j) = join_types(l, elem) {
                    Some(CoreType::List(Box::new(j)))
                } else {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02101"),
                        span_for(file, source, span),
                        format!("cannot cons `{l}` onto `List {elem}`"),
                    ));
                    None
                }
            }
            _ => {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02101"),
                    span_for(file, source, span),
                    format!("right operand of `:` must be a `List`, found `{r}`"),
                ));
                None
            }
        },
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            if join_types(l, r).is_none() {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02101"),
                    span_for(file, source, span),
                    format!("cannot compare `{l}` with `{r}`"),
                ));
            }
            Some(CoreType::Bool)
        }
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
            let (Some(lt), Some(rt)) = (l.numeric_tier(), r.numeric_tier()) else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02101"),
                    span_for(file, source, span),
                    format!("arithmetic `{op}` requires numeric operands, found `{l}` and `{r}`"),
                ));
                return None;
            };
            let tier = join_numeric_tier(lt, rt);
            let res_tier = match op {
                BinOp::Div => NumericTier::Rat,
                BinOp::Sub if tier == NumericTier::Nat => NumericTier::Int,
                _ => tier,
            };
            Some(match res_tier {
                NumericTier::Nat => CoreType::Nat,
                NumericTier::Int => CoreType::Int,
                NumericTier::Rat => CoreType::Rat,
            })
        }
    }
}

fn ctor_signature(info: &CtorInfo) -> CoreType {
    let mut ty = match info.type_name.as_str() {
        "Bool" => CoreType::Bool,
        "Unit" => CoreType::Unit,
        "Maybe" => CoreType::Maybe(Box::new(CoreType::Var("a".to_owned()))),
        _ => CoreType::Named(
            info.type_name.clone(),
            info.type_params
                .iter()
                .map(|p| CoreType::Var(p.clone()))
                .collect(),
        ),
    };
    for ft in info.field_types.iter().rev() {
        ty = CoreType::Fun(Box::new(ft.clone()), Box::new(ty));
    }
    ty
}

fn types_compatible(actual: &CoreType, expected: &CoreType) -> bool {
    let a = actual.unlazy();
    let e = expected.unlazy();
    if matches!(a, CoreType::Var(_)) || matches!(e, CoreType::Var(_)) {
        return true;
    }
    if is_subtype(a, e) {
        return true;
    }
    match (a, e) {
        (CoreType::List(x), CoreType::List(y)) => types_compatible(x, y),
        (CoreType::Maybe(x), CoreType::Maybe(y)) => types_compatible(x, y),
        (CoreType::Tuple(xs), CoreType::Tuple(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys.iter())
                    .all(|(x, y)| types_compatible(x, y))
        }
        (CoreType::Named(n1, a1), CoreType::Named(n2, a2)) => {
            n1 == n2
                && a1.len() == a2.len()
                && a1
                    .iter()
                    .zip(a2.iter())
                    .all(|(x, y)| types_compatible(x, y))
        }
        _ => false,
    }
}

fn join_types(a: &CoreType, b: &CoreType) -> Option<CoreType> {
    let a = a.unlazy();
    let b = b.unlazy();
    if matches!(a, CoreType::Var(_)) {
        return Some(b.clone());
    }
    if matches!(b, CoreType::Var(_)) {
        return Some(a.clone());
    }
    if is_subtype(a, b) {
        return Some(b.clone());
    }
    if is_subtype(b, a) {
        return Some(a.clone());
    }
    match (a, b) {
        (CoreType::List(x), CoreType::List(y)) => {
            join_types(x, y).map(|t| CoreType::List(Box::new(t)))
        }
        (CoreType::Maybe(x), CoreType::Maybe(y)) => {
            join_types(x, y).map(|t| CoreType::Maybe(Box::new(t)))
        }
        (CoreType::Tuple(xs), CoreType::Tuple(ys)) if xs.len() == ys.len() => {
            let mut out = Vec::with_capacity(xs.len());
            for (x, y) in xs.iter().zip(ys.iter()) {
                out.push(join_types(x, y)?);
            }
            Some(CoreType::Tuple(out))
        }
        _ => None,
    }
}

fn instantiate_return(param: &CoreType, ret: &CoreType, actual: &CoreType) -> CoreType {
    if let CoreType::Var(v) = param.unlazy() {
        substitute_type_params(
            ret,
            std::slice::from_ref(v),
            std::slice::from_ref(actual.unlazy()),
        )
    } else {
        ret.clone()
    }
}
