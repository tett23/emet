//! Explicit `lazy` thunks and cyclic `where` bindings in `mCore` (Emet ADR
//! 0134).
//!
//! `lazy e` becomes a `Blackhole` thunk that stays a value where it is put.
//! A `where` binding that requests itself, directly or through other
//! bindings, becomes a `Blackhole` thunk of a `LetRec`, and every reference
//! to it is forced, so that requesting it while it is evaluated is
//! `E04102` instead of a cyclic structure.

use std::collections::{BTreeMap, BTreeSet};

use super::{CoreAlt, CoreExpr, CoreFunc, CoreHandler, CoreRecBinding, PrimOp, expr_mentions_var};

/// Prefix of the fresh names of explicit `lazy` thunks.
pub(super) const LAZY_THUNK_PREFIX: &str = "lazy";

/// Whether a `LetThunk` binds an explicit `lazy` thunk, which an optimiser
/// must not turn into a strict binding.
pub(super) fn is_explicit_lazy_thunk(name: &str) -> bool {
    name.strip_prefix('_')
        .and_then(|rest| rest.strip_prefix(LAZY_THUNK_PREFIX))
        .is_some_and(|rest| rest.starts_with('_'))
}

/// Names of the `where` 0-arity bindings that request themselves through
/// other bindings. A binding whose value is a lambda does not request the
/// names in its body when it is evaluated, so its edges are left out.
pub(super) fn cyclic_where_names(thunks: &[(String, CoreExpr)]) -> BTreeSet<String> {
    let edges: BTreeMap<&str, Vec<&str>> = thunks
        .iter()
        .map(|(name, value)| {
            let deps = if matches!(value, CoreExpr::Closure { .. }) {
                Vec::new()
            } else {
                thunks
                    .iter()
                    .filter(|(other, _)| expr_mentions_var(value, other))
                    .map(|(other, _)| other.as_str())
                    .collect()
            };
            (name.as_str(), deps)
        })
        .collect();
    thunks
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|start| reaches(&edges, start, start))
        .map(str::to_owned)
        .collect()
}

fn reaches(edges: &BTreeMap<&str, Vec<&str>>, from: &str, target: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<&str> = edges.get(from).cloned().unwrap_or_default();
    while let Some(next) = stack.pop() {
        if next == target {
            return true;
        }
        if seen.insert(next) {
            stack.extend(edges.get(next).into_iter().flatten().copied());
        }
    }
    false
}

/// Builds the `LetRec` of `where` bindings with cyclic ones: those become
/// `Blackhole` thunks, and every reference to them is forced.
pub(super) fn cyclic_where_letrec(
    thunks: Vec<(String, CoreExpr)>,
    cyclic: &BTreeSet<String>,
    origins: &BTreeMap<String, u32>,
    body: CoreExpr,
) -> CoreExpr {
    let bindings = thunks
        .into_iter()
        .map(|(name, value)| CoreRecBinding {
            cycle_mode: if cyclic.contains(&name) {
                // The cycle names the binding (Emet ADR 0135).
                origins.get(&name).map_or(super::CycleMode::Blackhole, |o| {
                    super::CycleMode::BlackholeAt(*o)
                })
            } else {
                super::CycleMode::StrictCycleError
            },
            value: force_refs(value, cyclic),
            name,
        })
        .collect();
    CoreExpr::LetRec {
        bindings,
        body: Box::new(force_refs(body, cyclic)),
    }
}

/// Wraps every free reference to `names` in `Force`.
fn force_refs(expr: CoreExpr, names: &BTreeSet<String>) -> CoreExpr {
    if names.is_empty() {
        return expr;
    }
    match expr {
        CoreExpr::Var(name) if names.contains(&name) => {
            CoreExpr::Force(Box::new(CoreExpr::Var(name)))
        }
        CoreExpr::Force(inner) if matches!(inner.as_ref(), CoreExpr::Var(n) if names.contains(n)) => {
            CoreExpr::Force(inner)
        }
        other => {
            let bound = bound_names(&other);
            if bound.iter().any(|b| names.contains(b)) {
                let inner: BTreeSet<String> = names.difference(&bound).cloned().collect();
                map_children(other, &mut |child| force_refs(child, &inner))
            } else {
                map_children(other, &mut |child| force_refs(child, names))
            }
        }
    }
}

/// Names bound by an expression for some of its children. The binding of
/// a `Let` value or a `Case` scrutinee does not cover them; shadowing is
/// rare in lowered code, so treating the names as bound in every child
/// only skips a `Force` that a shadowed name would not need.
fn bound_names(expr: &CoreExpr) -> BTreeSet<String> {
    match expr {
        CoreExpr::Let { name, .. } | CoreExpr::LetThunk { name, .. } => {
            BTreeSet::from([name.clone()])
        }
        CoreExpr::LetRec { bindings, .. } => bindings.iter().map(|b| b.name.clone()).collect(),
        CoreExpr::Join { params, .. } => params.iter().cloned().collect(),
        CoreExpr::Case { alts, .. } => alts
            .iter()
            .flat_map(|alt| alt.bindings.iter().cloned())
            .collect(),
        CoreExpr::Handle { handlers, ret, .. } => handlers
            .iter()
            .flat_map(|h| h.params.iter().cloned())
            .chain(ret.iter().map(|(v, _)| v.clone()))
            .collect(),
        _ => BTreeSet::new(),
    }
}

/// Applies [`force_demanded_values`] to the functions that a `lazy` thunk
/// can reach: those connected, through references in either direction, to a
/// function that writes `lazy e`. A thunk moves only through arguments,
/// results, and captures, so the other functions never see one, and they
/// keep their bodies (Emet ADR 0134).
pub(super) fn force_demanded_values_in(funcs: &mut [CoreFunc]) {
    let index: BTreeMap<String, usize> = funcs
        .iter()
        .enumerate()
        .map(|(i, func)| (func.name.clone(), i))
        .collect();
    let mut neighbours: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); funcs.len()];
    let mut queue = Vec::new();
    for (i, func) in funcs.iter().enumerate() {
        let mut names = BTreeSet::new();
        let mut writes_lazy = false;
        visit(&func.body, &mut |expr| match expr {
            CoreExpr::Var(name)
            | CoreExpr::App { func: name, .. }
            | CoreExpr::Closure { func: name, .. } => {
                names.insert(name.clone());
            }
            CoreExpr::LetThunk { name, .. } if is_explicit_lazy_thunk(name) => {
                writes_lazy = true;
            }
            _ => {}
        });
        for name in &names {
            if let Some(&j) = index.get(name) {
                neighbours[i].insert(j);
                neighbours[j].insert(i);
            }
        }
        if writes_lazy {
            queue.push(i);
        }
    }
    let mut reached = vec![false; funcs.len()];
    for &i in &queue {
        reached[i] = true;
    }
    while let Some(i) = queue.pop() {
        for &j in &neighbours[i] {
            if !reached[j] {
                reached[j] = true;
                queue.push(j);
            }
        }
    }
    for (func, reached) in funcs.iter_mut().zip(reached) {
        if reached {
            let body = std::mem::replace(&mut func.body, CoreExpr::Erased);
            func.body = force_demanded_values(body);
        }
    }
}

/// Calls `f` on `expr` and on every expression inside it.
fn visit(expr: &CoreExpr, f: &mut impl FnMut(&CoreExpr)) {
    let mut stack = vec![expr];
    while let Some(expr) = stack.pop() {
        f(expr);
        push_children(expr, &mut stack);
    }
}

/// Pushes the expressions directly inside `expr`.
fn push_children<'e>(expr: &'e CoreExpr, out: &mut Vec<&'e CoreExpr>) {
    match expr {
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => {}
        CoreExpr::Let { value, body, .. } | CoreExpr::LetThunk { value, body, .. } => {
            out.push(value);
            out.push(body);
        }
        CoreExpr::LetRec { bindings, body } => {
            out.extend(bindings.iter().map(|b| &b.value));
            out.push(body);
        }
        CoreExpr::Force(inner)
        | CoreExpr::Resume(inner)
        | CoreExpr::FieldGet { target: inner, .. } => out.push(inner),
        CoreExpr::Join { body, cont, .. } => {
            out.push(body);
            out.push(cont);
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::App { args, .. }
        | CoreExpr::Closure { captures: args, .. }
        | CoreExpr::Perform { args, .. } => out.extend(args),
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            out.push(scrutinee);
            out.extend(alts.iter().map(|alt| &alt.body));
            out.extend(default.as_deref());
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            out.push(cond);
            out.push(then_br);
            out.push(else_br);
        }
        CoreExpr::CallClosure { callee, args, .. } => {
            out.push(callee);
            out.extend(args);
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            out.push(body);
            out.extend(handlers.iter().map(|h| &h.body));
            out.extend(ret.as_ref().map(|(_, rb)| rb.as_ref()));
        }
        CoreExpr::Assume { cond, body } => {
            out.push(cond);
            out.push(body);
        }
    }
}

/// Forces the values that an operation demands, because a value can be an
/// explicit `lazy` thunk anywhere: the scrutinee of `Case`, the condition of
/// `If` and `Assume`, the operands of primitives other than `:`, the callee
/// of a closure call, and the target of a field access.
pub(super) fn force_demanded_values(expr: CoreExpr) -> CoreExpr {
    let expr = map_children(expr, &mut force_demanded_values);
    match expr {
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => CoreExpr::Case {
            scrutinee: Box::new(force_value(*scrutinee)),
            alts,
            default,
        },
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => CoreExpr::If {
            cond: Box::new(force_value(*cond)),
            then_br,
            else_br,
        },
        CoreExpr::Assume { cond, body } => CoreExpr::Assume {
            cond: Box::new(force_value(*cond)),
            body,
        },
        CoreExpr::Prim { op, args } if op != PrimOp::Cons => CoreExpr::Prim {
            op,
            args: args.into_iter().map(force_value).collect(),
        },
        CoreExpr::CallClosure {
            callee,
            args,
            is_tail,
        } => CoreExpr::CallClosure {
            callee: Box::new(force_value(*callee)),
            args,
            is_tail,
        },
        CoreExpr::FieldGet { target, field } => CoreExpr::FieldGet {
            target: Box::new(force_value(*target)),
            field,
        },
        other => other,
    }
}

/// Wraps a value in `Force` unless it is already in weak head normal form.
fn force_value(expr: CoreExpr) -> CoreExpr {
    match expr {
        CoreExpr::Force(_)
        | CoreExpr::Lit(_)
        | CoreExpr::Erased
        | CoreExpr::MatchFail
        | CoreExpr::MakeCon { .. }
        | CoreExpr::MakeTuple(_)
        | CoreExpr::MakeList(_)
        | CoreExpr::Closure { .. } => expr,
        CoreExpr::Prim { op, .. } if op != PrimOp::Cons => expr,
        other => CoreExpr::Force(Box::new(other)),
    }
}

/// Rebuilds an expression with `f` applied to each direct child.
fn map_children(expr: CoreExpr, f: &mut impl FnMut(CoreExpr) -> CoreExpr) -> CoreExpr {
    #[allow(clippy::boxed_local)]
    fn boxed(e: Box<CoreExpr>, f: &mut impl FnMut(CoreExpr) -> CoreExpr) -> Box<CoreExpr> {
        Box::new(f(*e))
    }
    match expr {
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => expr,
        CoreExpr::Let {
            name,
            value,
            body,
            purity,
        } => CoreExpr::Let {
            name,
            value: boxed(value, f),
            body: boxed(body, f),
            purity,
        },
        CoreExpr::LetThunk {
            name,
            cycle_mode,
            value,
            body,
        } => CoreExpr::LetThunk {
            name,
            cycle_mode,
            value: boxed(value, f),
            body: boxed(body, f),
        },
        CoreExpr::LetRec { bindings, body } => CoreExpr::LetRec {
            bindings: bindings
                .into_iter()
                .map(|b| CoreRecBinding {
                    name: b.name,
                    cycle_mode: b.cycle_mode,
                    value: f(b.value),
                })
                .collect(),
            body: boxed(body, f),
        },
        CoreExpr::Force(inner) => CoreExpr::Force(boxed(inner, f)),
        CoreExpr::Resume(inner) => CoreExpr::Resume(boxed(inner, f)),
        CoreExpr::Join {
            name,
            params,
            body,
            cont,
        } => CoreExpr::Join {
            name,
            params,
            body: boxed(body, f),
            cont: boxed(cont, f),
        },
        CoreExpr::Jump { name, args } => CoreExpr::Jump {
            name,
            args: args.into_iter().map(&mut *f).collect(),
        },
        CoreExpr::Prim { op, args } => CoreExpr::Prim {
            op,
            args: args.into_iter().map(&mut *f).collect(),
        },
        CoreExpr::MakeCon {
            type_name,
            type_module,
            tag,
            ctor_name,
            field_names,
            fields,
        } => CoreExpr::MakeCon {
            type_name,
            type_module,
            tag,
            ctor_name,
            field_names,
            fields: fields.into_iter().map(&mut *f).collect(),
        },
        CoreExpr::MakeTuple(items) => CoreExpr::MakeTuple(items.into_iter().map(&mut *f).collect()),
        CoreExpr::MakeList(items) => CoreExpr::MakeList(items.into_iter().map(&mut *f).collect()),
        CoreExpr::FieldGet { target, field } => CoreExpr::FieldGet {
            target: boxed(target, f),
            field,
        },
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => CoreExpr::Case {
            scrutinee: boxed(scrutinee, f),
            alts: alts
                .into_iter()
                .map(|alt| CoreAlt {
                    pat: alt.pat,
                    bindings: alt.bindings,
                    body: f(alt.body),
                })
                .collect(),
            default: default.map(|d| boxed(d, f)),
        },
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => CoreExpr::If {
            cond: boxed(cond, f),
            then_br: boxed(then_br, f),
            else_br: boxed(else_br, f),
        },
        CoreExpr::App {
            func,
            args,
            is_tail,
        } => CoreExpr::App {
            func,
            args: args.into_iter().map(&mut *f).collect(),
            is_tail,
        },
        CoreExpr::Closure { func, captures } => CoreExpr::Closure {
            func,
            captures: captures.into_iter().map(&mut *f).collect(),
        },
        CoreExpr::CallClosure {
            callee,
            args,
            is_tail,
        } => CoreExpr::CallClosure {
            callee: boxed(callee, f),
            args: args.into_iter().map(&mut *f).collect(),
            is_tail,
        },
        CoreExpr::Perform { effect, op, args } => CoreExpr::Perform {
            effect,
            op,
            args: args.into_iter().map(&mut *f).collect(),
        },
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => CoreExpr::Handle {
            body: boxed(body, f),
            handlers: handlers
                .into_iter()
                .map(|h| CoreHandler {
                    op: h.op,
                    params: h.params,
                    kind: h.kind,
                    body: f(h.body),
                })
                .collect(),
            ret: ret.map(|(v, rb)| (v, boxed(rb, f))),
        },
        CoreExpr::Assume { cond, body } => CoreExpr::Assume {
            cond: boxed(cond, f),
            body: boxed(body, f),
        },
    }
}
