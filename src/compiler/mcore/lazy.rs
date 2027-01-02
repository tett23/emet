//! Explicit `lazy` thunks and cyclic `where` bindings in `mCore` (Emet ADR
//! 0134).
//!
//! `lazy e` becomes a `Blackhole` thunk that stays a value where it is put.
//! A `where` binding that requests itself, directly or through other
//! bindings, becomes a `Blackhole` thunk of a `LetRec`, and every reference
//! to it is forced, so that requesting it while it is evaluated is
//! `E04102` instead of a cyclic structure. Any other `where` binding is such a thunk too,
//! unless it can be evaluated where it is requested (Emet ADR 0189).

use std::collections::{BTreeMap, BTreeSet};

use super::{
    CoreAlt, CoreExpr, CoreFunc, CoreHandler, CoreRecBinding, CycleMode, OperandRepr, PrimOp,
    Purity, expr_mentions_var,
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
    requested: &BTreeSet<String>,
    origins: &BTreeMap<String, u32>,
    body: CoreExpr,
) -> CoreExpr {
    let bindings = thunks
        .into_iter()
        .map(|(name, value)| CoreRecBinding {
            cycle_mode: if cyclic.contains(&name) || requested.contains(&name) {
                // The cycle names the binding (Emet ADR 0135).
                origins
                    .get(&name)
                    .map_or(CycleMode::Blackhole, |o| CycleMode::BlackholeAt(*o))
            } else {
                CycleMode::StrictCycleError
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
    if can_be_thunk(&expr) {
        CoreExpr::Force(Box::new(expr))
    } else {
        expr
    }
}

/// Whether the value of `expr` can be a thunk, in a program that has some.
pub(crate) fn can_be_thunk(expr: &CoreExpr) -> bool {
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
        | CoreExpr::Closure { .. } => false,
        CoreExpr::Prim { op, .. } => *op == PrimOp::Cons,
        _ => true,
    }
}

/// The functions of `funcs`, a program that has thunks, whose result can be one. The other
/// functions give a value that is already evaluated.
pub(crate) fn functions_with_thunk_results(funcs: &[CoreFunc]) -> BTreeSet<&str> {
    let results: Vec<(&str, Vec<&CoreExpr>)> = funcs
        .iter()
        .map(|func| (func.name.as_str(), result_exprs(&func.body)))
        .collect();
    let mut evaluated: BTreeSet<&str> = results.iter().map(|(name, _)| *name).collect();
    loop {
        let found: Vec<&str> = results
            .iter()
            .filter(|(name, exprs)| {
                evaluated.contains(name)
                    && exprs.iter().any(|expr| match expr {
                        CoreExpr::App { func, .. } => !evaluated.contains(func.as_str()),
                        expr => can_be_thunk(expr),
                    })
            })
            .map(|(name, _)| *name)
            .collect();
        if found.is_empty() {
            break;
        }
        for name in found {
            evaluated.remove(name);
        }
    }
    let names = funcs.iter().map(|func| func.name.as_str());
    names.filter(|name| !evaluated.contains(name)).collect()
}

/// The expressions in `body` whose value is the value of `body`.
fn result_exprs(body: &CoreExpr) -> Vec<&CoreExpr> {
    let mut results = Vec::new();
    let mut stack = vec![body];
    while let Some(expr) = stack.pop() {
        match expr {
            CoreExpr::Let { body, .. }
            | CoreExpr::LetThunk { body, .. }
            | CoreExpr::LetRec { body, .. }
            | CoreExpr::Assume { body, .. } => stack.push(body),
            CoreExpr::If {
                then_br, else_br, ..
            } => stack.extend([&**then_br, &**else_br]),
            CoreExpr::Case { alts, default, .. } => {
                stack.extend(alts.iter().map(|alt| &alt.body));
                stack.extend(default.as_deref());
            }
            expr => results.push(expr),
        }
    }
    results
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
                    effect: h.effect.clone(),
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

/// The `where` bindings without a cycle, each after the ones that it mentions. A binding in
/// `requested` is a thunk that its references force (Emet ADR 0189).
pub(super) fn requested_where(
    thunks: Vec<(String, CoreExpr)>,
    requested: &BTreeSet<String>,
    origins: &BTreeMap<String, u32>,
    body: CoreExpr,
) -> CoreExpr {
    let mut rest = thunks;
    let mut ordered = Vec::new();
    while !rest.is_empty() {
        let at = (0..rest.len())
            .find(|&i| {
                let mut others = rest.iter().enumerate().filter(|(j, _)| *j != i);
                others.all(|(_, (other, _))| !expr_mentions_var(&rest[i].1, other))
            })
            .unwrap_or(0);
        ordered.push(rest.remove(at));
    }
    ordered
        .into_iter()
        .rev()
        .fold(body, |body, (name, value)| CoreExpr::LetThunk {
            cycle_mode: if requested.contains(&name) {
                origins
                    .get(&name)
                    .map_or(CycleMode::Blackhole, |o| CycleMode::BlackholeAt(*o))
            } else {
                CycleMode::StrictCycleError
            },
            name,
            value: Box::new(value),
            body: Box::new(body),
        })
}

/// Avoids the thunks of the `where` bindings where that does not change when they are
/// evaluated: moves each binding into the branches that request it, and evaluates at once the
/// one that is requested before anything else can happen (Emet ADR 0189).
///
/// This runs after the forces of the explicit `lazy` are in, because a variable that can hold
/// such a thunk can fail when it is requested.
pub(super) fn place_where_bindings(funcs: &mut [CoreFunc]) {
    let performing = performing_functions(funcs);
    for func in funcs {
        let mut found = false;
        visit(&func.body, &mut |e| found |= where_thunk(e).is_some());
        if found {
            let body = std::mem::replace(&mut func.body, CoreExpr::Erased);
            let body = sink_bindings(body, &performing, &BTreeSet::new());
            func.body = evaluate_first(body, &BTreeSet::new());
        }
    }
}

/// The name of the binding if `e` is the thunk of a `where` binding without a cycle.
fn where_thunk(e: &CoreExpr) -> Option<&str> {
    match e {
        CoreExpr::LetThunk {
            name, cycle_mode, ..
        } if *cycle_mode != CycleMode::StrictCycleError && !is_explicit_lazy_thunk(name) => {
            Some(name)
        }
        _ => None,
    }
}

/// The functions that may perform an effect when they are called.
fn performing_functions(funcs: &[CoreFunc]) -> BTreeSet<String> {
    let mut performing = BTreeSet::new();
    loop {
        let before = performing.len();
        for func in funcs {
            if !performing.contains(&func.name)
                && performs(&func.body, &performing, &BTreeSet::new())
            {
                performing.insert(func.name.clone());
            }
        }
        if performing.len() == before {
            return performing;
        }
    }
}

/// Whether the evaluation of `e` may perform an effect, after which a handler can resume more
/// than once. `quiet` has the thunks whose values perform none.
fn performs(e: &CoreExpr, performing: &BTreeSet<String>, quiet: &BTreeSet<String>) -> bool {
    let mut found = false;
    visit(e, &mut |e| {
        found |= match e {
            CoreExpr::Perform { .. } | CoreExpr::Resume(_) | CoreExpr::CallClosure { .. } => true,
            CoreExpr::App { func, .. } => performing.contains(func),
            CoreExpr::Force(inner) => {
                matches!(inner.as_ref(), CoreExpr::Var(v) if !quiet.contains(v))
            }
            _ => false,
        };
    });
    found
}

/// The largest value, in nodes, that is copied into more than one branch.
const MAX_COPIED_NODES: usize = 24;

struct Binding<'a> {
    name: String,
    cycle_mode: CycleMode,
    value: CoreExpr,
    /// The variables of `value`.
    free: BTreeSet<String>,
    /// Whether `value` is small enough to be in more than one branch.
    copied: bool,
    performing: &'a BTreeSet<String>,
    quiet: &'a BTreeSet<String>,
}

fn sink_bindings(e: CoreExpr, performing: &BTreeSet<String>, quiet: &BTreeSet<String>) -> CoreExpr {
    if where_thunk(&e).is_none() {
        return map_children(e, &mut |c| sink_bindings(c, performing, quiet));
    }
    let CoreExpr::LetThunk {
        name,
        cycle_mode,
        value,
        body,
    } = e
    else {
        return e;
    };
    let mut inner = quiet.clone();
    if performs(&value, performing, quiet) {
        inner.remove(&name);
    } else {
        inner.insert(name.clone());
    }
    let body = sink_bindings(*body, performing, &inner);
    let mut free = BTreeSet::new();
    super::collect_core_free_vars(&value, &BTreeSet::new(), &mut free);
    let mut nodes = 0;
    visit(&value, &mut |_| nodes += 1);
    Binding {
        name,
        cycle_mode,
        value: *value,
        free,
        copied: nodes <= MAX_COPIED_NODES,
        performing,
        quiet: &inner,
    }
    .sink(body)
}

impl Binding<'_> {
    fn used(&self, e: &CoreExpr) -> bool {
        expr_mentions_var(e, &self.name)
    }

    /// Whether the code after `e` can have the binding: `e` does not request it, and does not
    /// continue more than once.
    fn passes(&self, e: &CoreExpr) -> bool {
        !self.used(e) && !performs(e, self.performing, self.quiet)
    }

    /// Whether the variable `name` would hide the binding or a variable of its value.
    fn hidden_by(&self, name: &String) -> bool {
        *name == self.name || self.free.contains(name)
    }

    fn around(&self, body: CoreExpr) -> CoreExpr {
        CoreExpr::LetThunk {
            name: self.name.clone(),
            cycle_mode: self.cycle_mode,
            value: Box::new(self.value.clone()),
            body: Box::new(body),
        }
    }

    /// `body` with the binding around the parts that request it. A run goes through at most
    /// one of them.
    fn sink(&self, body: CoreExpr) -> CoreExpr {
        if !self.used(&body) {
            return body;
        }
        match body {
            CoreExpr::If {
                cond,
                then_br,
                else_br,
            } if self.passes(&cond)
                && (self.copied || !(self.used(&then_br) && self.used(&else_br))) =>
            {
                CoreExpr::If {
                    cond,
                    then_br: Box::new(self.sink(*then_br)),
                    else_br: Box::new(self.sink(*else_br)),
                }
            }
            CoreExpr::Case {
                scrutinee,
                alts,
                default,
            } if self.passes(&scrutinee)
                && !alts
                    .iter()
                    .any(|a| a.bindings.iter().any(|n| self.hidden_by(n)))
                && (self.copied
                    || alts
                        .iter()
                        .map(|a| &a.body)
                        .chain(default.as_deref())
                        .filter(|e| self.used(e))
                        .count()
                        <= 1) =>
            {
                CoreExpr::Case {
                    scrutinee,
                    alts: alts
                        .into_iter()
                        .map(|a| CoreAlt {
                            body: self.sink(a.body),
                            ..a
                        })
                        .collect(),
                    default: default.map(|d| Box::new(self.sink(*d))),
                }
            }
            CoreExpr::Let {
                name,
                value,
                body,
                purity,
            } if self.passes(&value) && !self.hidden_by(&name) => CoreExpr::Let {
                name,
                value,
                body: Box::new(self.sink(*body)),
                purity,
            },
            CoreExpr::LetThunk {
                name,
                cycle_mode,
                value,
                body,
            } if !self.used(&value) && !self.hidden_by(&name) => CoreExpr::LetThunk {
                name,
                cycle_mode,
                value,
                body: Box::new(self.sink(*body)),
            },
            CoreExpr::Join {
                name,
                params,
                body,
                cont,
            } if !params.iter().any(|n| self.hidden_by(n))
                && (!self.used(&body) || self.passes(&cont)) =>
            {
                CoreExpr::Join {
                    name,
                    params,
                    body: Box::new(self.sink(*body)),
                    cont: Box::new(self.sink(*cont)),
                }
            }
            other => self.around(other),
        }
    }
}

/// What the evaluation of an expression does first with respect to a binding.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    /// It requests the binding before anything that can fail, perform an effect, or not end.
    First,
    /// It does none of these, and does not request the binding.
    Clean,
    Unknown,
}

impl Need {
    fn then(self, next: impl FnOnce() -> Self) -> Self {
        if self == Self::Clean { next() } else { self }
    }

    /// The need of a choice between branches.
    fn either(branches: impl IntoIterator<Item = Self>) -> Self {
        branches
            .into_iter()
            .reduce(|a, b| if a == b { a } else { Self::Unknown })
            .unwrap_or(Self::Unknown)
    }

    /// The need for `name` of expressions that are evaluated in order.
    fn of_all<'e>(
        exprs: impl IntoIterator<Item = &'e CoreExpr>,
        name: &str,
        known: &BTreeSet<String>,
    ) -> Self {
        exprs
            .into_iter()
            .map(|e| Self::of(e, name, known))
            .find(|need| *need != Self::Clean)
            .unwrap_or(Self::Clean)
    }

    /// The need of `e` for `name`. `known` has the bindings that are evaluated already.
    fn of(e: &CoreExpr, name: &str, known: &BTreeSet<String>) -> Self {
        let of = |e: &CoreExpr| Self::of(e, name, known);
        let unknown = || Self::Unknown;
        match e {
            CoreExpr::Force(inner) => match inner.as_ref() {
                CoreExpr::Var(v) if v == name => Self::First,
                CoreExpr::Var(v) if known.contains(v) => Self::Clean,
                other => of(other).then(unknown),
            },
            CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::Closure { .. } => {
                Self::Clean
            }
            CoreExpr::LetThunk { body, .. } => of(body),
            CoreExpr::Let { value, body, .. } => of(value).then(|| of(body)),
            CoreExpr::Prim { op, repr, args } => Self::of_all(args, name, known).then(|| {
                if repr.purity(*op) == Purity::TotalPure {
                    Self::Clean
                } else {
                    Self::Unknown
                }
            }),
            CoreExpr::MakeCon { fields, .. }
            | CoreExpr::MakeTuple(fields)
            | CoreExpr::MakeList(fields) => Self::of_all(fields, name, known),
            CoreExpr::App { args, .. } | CoreExpr::Perform { args, .. } => {
                Self::of_all(args, name, known).then(unknown)
            }
            CoreExpr::CallClosure { callee, args, .. } => {
                let parts = std::iter::once(callee.as_ref()).chain(args);
                Self::of_all(parts, name, known).then(unknown)
            }
            CoreExpr::If {
                cond,
                then_br,
                else_br,
            } => of(cond).then(|| Self::either([of(then_br), of(else_br)])),
            CoreExpr::Case {
                scrutinee,
                alts,
                default,
            } => of(scrutinee).then(|| {
                let bodies = alts.iter().map(|a| &a.body).chain(default.as_deref());
                Self::either(bodies.map(of))
            }),
            CoreExpr::Join { cont, .. } => of(cont).then(unknown),
            _ => Self::Unknown,
        }
    }
}

/// Evaluates at once the bindings that are requested first. `known` has the ones around `e`.
fn evaluate_first(e: CoreExpr, known: &BTreeSet<String>) -> CoreExpr {
    match e {
        CoreExpr::LetThunk {
            name,
            value,
            body,
            cycle_mode,
        } if cycle_mode != CycleMode::StrictCycleError
            && is_requested_first(&name, &body, known) =>
        {
            let mut inner = known.clone();
            inner.insert(name.clone());
            let value = evaluate_first(*value, known);
            CoreExpr::Let {
                purity: value.purity(),
                value: Box::new(value),
                body: Box::new(evaluate_first(without_force(*body, &name), &inner)),
                name,
            }
        }
        other => map_children(other, &mut |c| evaluate_first(c, known)),
    }
}

/// Whether the thunk `name` around `body` can be its value instead. A variable of the same
/// name inside could hold a thunk of its own.
fn is_requested_first(name: &String, body: &CoreExpr, known: &BTreeSet<String>) -> bool {
    !is_explicit_lazy_thunk(name)
        && Need::of(body, name, known) == Need::First
        && !binds_again(body, name)
}

fn binds_again(e: &CoreExpr, name: &String) -> bool {
    let mut found = false;
    visit(e, &mut |e| {
        found |= match e {
            CoreExpr::Let { name: n, .. } | CoreExpr::LetThunk { name: n, .. } => n == name,
            CoreExpr::LetRec { bindings, .. } => bindings.iter().any(|b| b.name == *name),
            CoreExpr::Case { alts, .. } => alts.iter().any(|a| a.bindings.contains(name)),
            CoreExpr::Join { params, .. } => params.contains(name),
            CoreExpr::Handle { handlers, ret, .. } => {
                handlers.iter().any(|h| h.params.contains(name))
                    || ret.as_ref().is_some_and(|(n, _)| n == name)
            }
            _ => false,
        };
    });
    found
}

/// `e` with the variable `name` in place of its requests.
fn without_force(e: CoreExpr, name: &str) -> CoreExpr {
    match e {
        CoreExpr::Force(inner) if matches!(inner.as_ref(), CoreExpr::Var(v) if v == name) => *inner,
        other => map_children(other, &mut |c| without_force(c, name)),
    }
}
