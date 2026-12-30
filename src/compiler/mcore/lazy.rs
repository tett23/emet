//! Explicit `lazy` thunks and cyclic `where` bindings in `mCore` (Emet ADR
//! 0134).
//!
//! `lazy e` becomes a `Blackhole` thunk that stays a value where it is put.
//! A `where` binding that requests itself, directly or through other
//! bindings, becomes a `Blackhole` thunk of a `LetRec`, and every reference
//! to it is forced, so that requesting it while it is evaluated is
//! `E04102` instead of a cyclic structure.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    CoreAlt, CoreExpr, CoreFunc, CoreHandler, CoreRecBinding, OperandRepr, PrimOp,
    expr_mentions_var,
};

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

/// Names of the `where` bindings that an unevaluated argument of Haskell mentions, directly or
/// through other bindings that are such. They must stay thunks: Haskell may never use the
/// argument (Emet ADR 0142).
pub(super) fn deferred_where_names(
    thunks: &[(String, CoreExpr)],
    body: &CoreExpr,
) -> BTreeSet<String> {
    let mut in_arguments = Vec::new();
    for expr in thunks.iter().map(|(_, value)| value).chain([body]) {
        visit(expr, &mut |e| {
            if let CoreExpr::LetThunk { name, value, .. } = e
                && is_explicit_lazy_thunk(name)
            {
                in_arguments.push(value.as_ref().clone());
            }
        });
    }
    let mut out = BTreeSet::new();
    while let Some(expr) = in_arguments.pop() {
        for (name, value) in thunks {
            if !out.contains(name) && expr_mentions_var(&expr, name) {
                out.insert(name.clone());
                in_arguments.push(value.clone());
            }
        }
    }
    out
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

/// Whether a value in `funcs` can be a thunk: one of an explicit `lazy`, or of an argument of
/// Haskell.
pub(crate) fn has_lazy_thunks(funcs: &[CoreFunc]) -> bool {
    funcs.iter().any(|func| {
        let mut found = false;
        visit(&func.body, &mut |expr| {
            found |=
                matches!(expr, CoreExpr::LetThunk { name, .. } if is_explicit_lazy_thunk(name));
        });
        found
    })
}

/// Calls `f` on `expr` and on every expression inside it.
pub(crate) fn visit(expr: &CoreExpr, f: &mut impl FnMut(&CoreExpr)) {
    let mut stack = vec![expr];
    while let Some(expr) = stack.pop() {
        f(expr);
        push_children(expr, &mut stack);
    }
}

/// Pushes the expressions directly inside `expr`.
pub(crate) fn push_children<'e>(expr: &'e CoreExpr, out: &mut Vec<&'e CoreExpr>) {
    match expr {
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => {}
        CoreExpr::MakeEffectWitness { arg } => arg.visit_values(&mut |value| out.push(value)),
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
        | CoreExpr::FieldGet { target: inner, .. }
        | CoreExpr::RecordGet { record: inner, .. }
        | CoreExpr::RecordRest { record: inner, .. } => out.push(inner),
        CoreExpr::RecordMake { fields } => out.extend(fields.iter().map(|(_, value)| value)),
        CoreExpr::RecordSet { record, value, .. } => {
            out.push(record);
            out.push(value);
        }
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

/// Applies [`force_demanded_values`] to every function, and forces the values that a strict
/// position of Emet takes: the arguments of the calls and the fields of the constructors. The
/// arguments of the Haskell functions `haskell_functions` and the fields of the constructors
/// of Haskell stay as they are, and so does `lazy e` written there (Emet ADR 0142).
pub(super) fn force_haskell_values_in(
    funcs: &mut [CoreFunc],
    haskell_functions: &BTreeSet<String>,
) {
    for func in funcs {
        let body = std::mem::replace(&mut func.body, CoreExpr::Erased);
        let mut next_name = 0;
        func.body = force_strict_positions(
            force_demanded_values(body),
            haskell_functions,
            &mut next_name,
        );
    }
}

fn force_strict_positions(
    expr: CoreExpr,
    haskell_functions: &BTreeSet<String>,
    next_name: &mut usize,
) -> CoreExpr {
    let expr = map_children(expr, &mut |e| {
        force_strict_positions(e, haskell_functions, next_name)
    });
    match expr {
        CoreExpr::App {
            func,
            args,
            is_tail,
        } if !haskell_functions.contains(&func) => {
            with_forced(args, next_name, |args| CoreExpr::App {
                func,
                args,
                is_tail,
            })
        }
        CoreExpr::CallClosure {
            callee,
            args,
            is_tail,
        } => with_forced(args, next_name, |args| CoreExpr::CallClosure {
            callee,
            args,
            is_tail,
        }),
        CoreExpr::Prim {
            op: PrimOp::Cons,
            args,
            ..
        } => with_forced(args, next_name, |args| CoreExpr::Prim {
            op: PrimOp::Cons,
            repr: OperandRepr::Other,
            args,
        }),
        // The names of the constructors of Haskell are qualified.
        CoreExpr::MakeCon {
            type_name,
            type_module,
            tag,
            ctor_name,
            field_names,
            fields,
        } if !ctor_name.contains('.') => {
            with_forced(fields, next_name, |fields| CoreExpr::MakeCon {
                type_name,
                type_module,
                tag,
                ctor_name,
                field_names,
                fields,
            })
        }
        CoreExpr::MakeTuple(items) => with_forced(items, next_name, CoreExpr::MakeTuple),
        CoreExpr::MakeList(items) => with_forced(items, next_name, CoreExpr::MakeList),
        other => other,
    }
}

/// Builds an expression from the forced `args`. A forced variable gets a name: mimoid takes a
/// forced variable for a value without a failure, and drops it with the parameter that does
/// not use it, unless a binding declares that it may fail.
fn with_forced(
    args: Vec<CoreExpr>,
    next_name: &mut usize,
    build: impl FnOnce(Vec<CoreExpr>) -> CoreExpr,
) -> CoreExpr {
    let is_forced_var = |e: &CoreExpr| matches!(e, CoreExpr::Force(inner) if matches!(inner.as_ref(), CoreExpr::Var(_)));
    let mut args: Vec<CoreExpr> = args.into_iter().map(force_argument).collect();
    // The arguments before the last forced variable are named too, to keep their order.
    let named = args.iter().rposition(is_forced_var).map_or(0, |i| i + 1);
    let mut bindings = Vec::new();
    for arg in &mut args[..named] {
        if matches!(
            arg,
            CoreExpr::Var(_)
                | CoreExpr::Lit(_)
                | CoreExpr::Closure { .. }
                | CoreExpr::LetThunk { .. }
        ) {
            continue;
        }
        let name = format!("_forced_{next_name}");
        *next_name += 1;
        bindings.push((name.clone(), std::mem::replace(arg, CoreExpr::Var(name))));
    }
    bindings
        .into_iter()
        .rev()
        .fold(build(args), |body, (name, value)| CoreExpr::Let {
            name,
            purity: value.purity(),
            value: Box::new(value),
            body: Box::new(body),
        })
}

/// Forces an argument unless it is `lazy e`.
fn force_argument(expr: CoreExpr) -> CoreExpr {
    match expr {
        CoreExpr::LetThunk { ref name, .. } if is_explicit_lazy_thunk(name) => expr,
        other => force_value(other),
    }
}

/// Forces the values that an operation demands, because a value can be an
/// explicit `lazy` thunk anywhere: the scrutinee of `Case`, the condition of
/// `If` and `Assume`, the operands of primitives other than `:`, the callee
/// of a closure call, and the target of a field access or an operation on a record.
pub(crate) fn force_demanded_values(expr: CoreExpr) -> CoreExpr {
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
        CoreExpr::Prim { op, repr, args } if op != PrimOp::Cons => CoreExpr::Prim {
            repr,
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
        CoreExpr::FieldGet {
            target,
            field,
            type_name,
        } => CoreExpr::FieldGet {
            target: Box::new(force_value(*target)),
            field,
            type_name,
        },
        CoreExpr::RecordGet { record, label } => CoreExpr::RecordGet {
            record: Box::new(force_value(*record)),
            label,
        },
        CoreExpr::RecordSet {
            record,
            label,
            value,
        } => CoreExpr::RecordSet {
            record: Box::new(force_value(*record)),
            label,
            value,
        },
        CoreExpr::RecordRest { record, removed } => CoreExpr::RecordRest {
            record: Box::new(force_value(*record)),
            removed,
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
        | CoreExpr::RecordMake { .. }
        | CoreExpr::RecordSet { .. }
        | CoreExpr::RecordRest { .. }
        | CoreExpr::Closure { .. } => expr,
        CoreExpr::Prim { op, .. } if op != PrimOp::Cons => expr,
        other => CoreExpr::Force(Box::new(other)),
    }
}

/// Rebuilds an expression with `f` applied to each direct child.
fn map_children(expr: CoreExpr, f: &mut impl FnMut(CoreExpr) -> CoreExpr) -> CoreExpr {
    fn map_effect_arg(
        arg: super::CoreEffectKeyArg,
        f: &mut impl FnMut(CoreExpr) -> CoreExpr,
    ) -> super::CoreEffectKeyArg {
        match arg {
            super::CoreEffectKeyArg::Type { origin, name, args } => super::CoreEffectKeyArg::Type {
                origin,
                name,
                args: args.into_iter().map(|a| map_effect_arg(a, f)).collect(),
            },
            super::CoreEffectKeyArg::Tuple(items) => super::CoreEffectKeyArg::Tuple(
                items.into_iter().map(|a| map_effect_arg(a, f)).collect(),
            ),
            super::CoreEffectKeyArg::FromValue { value, kind } => {
                super::CoreEffectKeyArg::FromValue {
                    value: Box::new(f(*value)),
                    kind,
                }
            }
            other => other,
        }
    }
    fn map_effect_key(
        key: super::CoreEffectKey,
        f: &mut impl FnMut(CoreExpr) -> CoreExpr,
    ) -> super::CoreEffectKey {
        super::CoreEffectKey {
            effect: key.effect,
            args: key.args.into_iter().map(|a| map_effect_arg(a, f)).collect(),
        }
    }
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
        CoreExpr::Prim { op, repr, args } => CoreExpr::Prim {
            repr,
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
        CoreExpr::FieldGet {
            target,
            field,
            type_name,
        } => CoreExpr::FieldGet {
            target: boxed(target, f),
            field,
            type_name,
        },
        CoreExpr::RecordMake { fields } => CoreExpr::RecordMake {
            fields: fields.into_iter().map(|(l, v)| (l, f(v))).collect(),
        },
        CoreExpr::RecordGet { record, label } => CoreExpr::RecordGet {
            record: boxed(record, f),
            label,
        },
        CoreExpr::RecordSet {
            record,
            label,
            value,
        } => CoreExpr::RecordSet {
            record: boxed(record, f),
            label,
            value: boxed(value, f),
        },
        CoreExpr::RecordRest { record, removed } => CoreExpr::RecordRest {
            record: boxed(record, f),
            removed,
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
        CoreExpr::Perform {
            effect,
            op,
            effect_key,
            args,
        } => CoreExpr::Perform {
            effect,
            op,
            effect_key: effect_key.map(|key| map_effect_key(key, f)),
            args: args.into_iter().map(&mut *f).collect(),
        },
        CoreExpr::MakeEffectWitness { arg } => CoreExpr::MakeEffectWitness {
            arg: map_effect_arg(arg, f),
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
                    effect: h.effect.clone(),
                    effect_match: h.effect_match.map(|m| match m {
                        super::CoreEffectMatch::Exact(key) => {
                            super::CoreEffectMatch::Exact(map_effect_key(key, f))
                        }
                        other => other,
                    }),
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
