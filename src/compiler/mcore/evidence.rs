//! Generalized Evidence Passing transformation for algebraic effects in `mCore`
//! (Emet ADR 0088).
//!
//! Lowers tail-resumptive `Handle` / `Perform` / `Resume` operations into explicit
//! `EvidenceVector` parameter passing and direct closure/function calls without
//! continuation capture.

use std::collections::{BTreeMap, BTreeSet};

use crate::numeric::BigInt;

use super::{
    CoreAlt, CoreAltTag, CoreExpr, CoreFunc, CoreHandler, CoreLit, CoreProgram, CoreRecBinding,
    CtorMeta, HandlerKind, OptimizationStats, PrimOp, Purity,
};

const EV_TYPE: &str = "__EvVec";
const EV_NIL_CTOR: &str = "__EvNil";
const EV_CONS_CTOR: &str = "__EvCons";
const EV_LOOKUP_FN: &str = "__ev_lookup";
const EV_PARAM: &str = "__ev";

#[derive(Clone)]
struct LocalHandler {
    func: String,
    captures: Vec<String>,
}

struct EvPassCtx {
    op_ids: BTreeMap<String, i64>,
    ev_transformed: BTreeSet<String>,
    may_bypass_ev: BTreeSet<String>,
    top_fns: BTreeSet<String>,
    extra_funcs: Vec<CoreFunc>,
    next_id: usize,
    used_lookup: bool,
    stats: OptimizationStats,
}

impl EvPassCtx {
    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!("{prefix}_{id}")
    }

    fn op_id(&mut self, op: &str) -> i64 {
        if let Some(&id) = self.op_ids.get(op) {
            return id;
        }
        let id = self.op_ids.len() as i64;
        self.op_ids.insert(op.to_owned(), id);
        id
    }
}

/// Runs Generalized Evidence Passing and tail-resumptive direct-call lowering on `program`.
pub fn run_evidence_passing(program: &mut CoreProgram, stats: &mut OptimizationStats) {
    if !program.funcs.iter().any(|f| expr_has_effects(&f.body)) {
        return;
    }

    let mut op_ids = BTreeMap::new();
    for f in &program.funcs {
        collect_ops(&f.body, &mut op_ids);
    }

    // Collect functions that appear as values (Var or Closure) or are public entry points,
    // plus call edges and direct unhandled operations.
    let top_fns: BTreeSet<String> = program.funcs.iter().map(|f| f.name.clone()).collect();
    let mut escaped_fns = BTreeSet::new();
    let mut func_unhandled: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut func_calls: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut has_non_tr_handle = BTreeSet::new();

    for f in &program.funcs {
        let mut unhandled = BTreeSet::new();
        let mut calls = BTreeSet::new();
        let mut non_tr = false;
        analyze_expr(
            &f.body,
            &top_fns,
            &BTreeSet::new(),
            &mut unhandled,
            &mut calls,
            &mut escaped_fns,
            &mut non_tr,
        );
        if f.is_pub {
            escaped_fns.insert(f.name.clone());
        }
        if non_tr {
            has_non_tr_handle.insert(f.name.clone());
        }
        func_unhandled.insert(f.name.clone(), unhandled);
        func_calls.insert(f.name.clone(), calls);
    }

    // Fixed-point propagation of effectful functions needing an EvidenceVector parameter.
    let mut needs_ev: BTreeSet<String> = func_unhandled
        .iter()
        .filter(|(name, ops)| !ops.is_empty() && !has_non_tr_handle.contains(*name))
        .map(|(name, _)| name.clone())
        .collect();

    loop {
        let mut changed = false;
        for (fname, callees) in &func_calls {
            if needs_ev.contains(fname) || has_non_tr_handle.contains(fname) {
                continue;
            }
            if callees.iter().any(|c| needs_ev.contains(c)) {
                needs_ev.insert(fname.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Only transform functions that are not escaped as bare function values / public entries.
    let ev_transformed: BTreeSet<String> = needs_ev
        .into_iter()
        .filter(|name| !escaped_fns.contains(name))
        .collect();

    // Functions whose body may execute an effect via an indirect closure call or an escaped
    // (non-evidence-transformed) function cannot safely elide enclosing `Handle` nodes.
    let mut may_bypass_ev: BTreeSet<String> = program
        .funcs
        .iter()
        .filter(|f| {
            expr_has_closure_call(&f.body)
                || (escaped_fns.contains(&f.name) && expr_has_effects(&f.body))
        })
        .map(|f| f.name.clone())
        .collect();
    loop {
        let mut changed = false;
        for (fname, callees) in &func_calls {
            if may_bypass_ev.contains(fname) {
                continue;
            }
            if callees.iter().any(|c| may_bypass_ev.contains(c)) {
                may_bypass_ev.insert(fname.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut ctx = EvPassCtx {
        op_ids,
        ev_transformed: ev_transformed.clone(),
        may_bypass_ev,
        top_fns,
        extra_funcs: Vec::new(),
        next_id: 0,
        used_lookup: false,
        stats: *stats,
    };

    for func in &mut program.funcs {
        let takes_ev = ev_transformed.contains(&func.name);
        let init_ev = if takes_ev {
            func.params.insert(0, EV_PARAM.to_owned());
            ctx.stats.evidence_passed_funcs += 1;
            Some(EV_PARAM)
        } else {
            None
        };
        let body = std::mem::replace(&mut func.body, CoreExpr::Erased);
        let local_handlers = BTreeMap::new();
        func.body = rewrite_expr(&mut ctx, body, init_ev, &local_handlers);
        func.purity = func.body.purity();
    }

    if !ctx.extra_funcs.is_empty() || ctx.used_lookup {
        program
            .ctors
            .entry(EV_NIL_CTOR.to_owned())
            .or_insert(CtorMeta {
                type_name: EV_TYPE.to_owned(),
                type_module: None,
                ctor_name: EV_NIL_CTOR.to_owned(),
                tag: 0,
                order: 0,
                arity: 0,
                field_names: None,
            });
        program
            .ctors
            .entry(EV_CONS_CTOR.to_owned())
            .or_insert(CtorMeta {
                type_name: EV_TYPE.to_owned(),
                type_module: None,
                ctor_name: EV_CONS_CTOR.to_owned(),
                tag: 1,
                order: 1,
                arity: 3,
                field_names: None,
            });
    }

    if ctx.used_lookup && !program.funcs.iter().any(|f| f.name == EV_LOOKUP_FN) {
        program.funcs.push(build_ev_lookup_fn());
    }
    program.funcs.extend(ctx.extra_funcs);
    *stats = ctx.stats;
}

fn build_ev_lookup_fn() -> CoreFunc {
    let ev = "ev".to_owned();
    let op_id = "op_id".to_owned();
    let id_var = "_id".to_owned();
    let fn_var = "_fn".to_owned();
    let rest_var = "_rest".to_owned();
    let body = CoreExpr::Case {
        scrutinee: Box::new(CoreExpr::Var(ev.clone())),
        alts: vec![
            CoreAlt {
                pat: CoreAltTag::Ctor {
                    ctor_name: EV_CONS_CTOR.to_owned(),
                    tag: 1,
                },
                bindings: vec![id_var.clone(), fn_var.clone(), rest_var.clone()],
                body: CoreExpr::If {
                    cond: Box::new(CoreExpr::Prim {
                        op: PrimOp::Eq,
                        args: vec![CoreExpr::Var(id_var), CoreExpr::Var(op_id.clone())],
                    }),
                    then_br: Box::new(CoreExpr::Var(fn_var)),
                    else_br: Box::new(CoreExpr::App {
                        func: EV_LOOKUP_FN.to_owned(),
                        args: vec![CoreExpr::Var(rest_var), CoreExpr::Var(op_id.clone())],
                        is_tail: true,
                    }),
                },
            },
            CoreAlt {
                pat: CoreAltTag::Ctor {
                    ctor_name: EV_NIL_CTOR.to_owned(),
                    tag: 0,
                },
                bindings: Vec::new(),
                body: CoreExpr::MatchFail,
            },
        ],
        default: None,
    };
    CoreFunc {
        name: EV_LOOKUP_FN.to_owned(),
        is_pub: false,
        params: vec![ev, op_id],
        return_type: None,
        purity: Purity::PartialPure,
        body,
    }
}

fn ev_nil_expr() -> CoreExpr {
    CoreExpr::MakeCon {
        type_name: EV_TYPE.to_owned(),
        type_module: None,
        tag: 0,
        ctor_name: EV_NIL_CTOR.to_owned(),
        field_names: None,
        fields: Vec::new(),
    }
}

fn ev_cons_expr(op_id: i64, closure: CoreExpr, rest: CoreExpr) -> CoreExpr {
    CoreExpr::MakeCon {
        type_name: EV_TYPE.to_owned(),
        type_module: None,
        tag: 1,
        ctor_name: EV_CONS_CTOR.to_owned(),
        field_names: None,
        fields: vec![
            CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(op_id))),
            closure,
            rest,
        ],
    }
}

fn expr_has_closure_call(expr: &CoreExpr) -> bool {
    match expr {
        CoreExpr::CallClosure { .. } => true,
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => false,
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => expr_has_closure_call(e),
        CoreExpr::RecordMake { fields } => {
            fields.iter().any(|(_, field)| expr_has_closure_call(field))
        }
        CoreExpr::RecordSet { record, value, .. } => {
            expr_has_closure_call(record) || expr_has_closure_call(value)
        }
        CoreExpr::Let { value, body, .. } | CoreExpr::LetThunk { value, body, .. } => {
            expr_has_closure_call(value) || expr_has_closure_call(body)
        }
        CoreExpr::LetRec { bindings, body } => {
            bindings.iter().any(|b| expr_has_closure_call(&b.value)) || expr_has_closure_call(body)
        }
        CoreExpr::Join { body, cont, .. } => {
            expr_has_closure_call(body) || expr_has_closure_call(cont)
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::App { args, .. }
        | CoreExpr::Perform { args, .. }
        | CoreExpr::Closure { captures: args, .. } => args.iter().any(expr_has_closure_call),
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            expr_has_closure_call(scrutinee)
                || alts.iter().any(|a| expr_has_closure_call(&a.body))
                || default.as_ref().is_some_and(|d| expr_has_closure_call(d))
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            expr_has_closure_call(cond)
                || expr_has_closure_call(then_br)
                || expr_has_closure_call(else_br)
        }
        CoreExpr::Assume { cond, body } => {
            expr_has_closure_call(cond) || expr_has_closure_call(body)
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            expr_has_closure_call(body)
                || handlers.iter().any(|h| expr_has_closure_call(&h.body))
                || ret.as_ref().is_some_and(|(_, r)| expr_has_closure_call(r))
        }
    }
}

fn expr_may_bypass_ev(expr: &CoreExpr, may_bypass_ev: &BTreeSet<String>) -> bool {
    match expr {
        CoreExpr::CallClosure { .. } => true,
        CoreExpr::App { func, args, .. } => {
            may_bypass_ev.contains(func)
                || args.iter().any(|a| expr_may_bypass_ev(a, may_bypass_ev))
        }
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => false,
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => expr_may_bypass_ev(e, may_bypass_ev),
        CoreExpr::RecordMake { fields } => fields
            .iter()
            .any(|(_, field)| expr_may_bypass_ev(field, may_bypass_ev)),
        CoreExpr::RecordSet { record, value, .. } => {
            expr_may_bypass_ev(record, may_bypass_ev) || expr_may_bypass_ev(value, may_bypass_ev)
        }
        CoreExpr::Let { value, body, .. } | CoreExpr::LetThunk { value, body, .. } => {
            expr_may_bypass_ev(value, may_bypass_ev) || expr_may_bypass_ev(body, may_bypass_ev)
        }
        CoreExpr::LetRec { bindings, body } => {
            bindings
                .iter()
                .any(|b| expr_may_bypass_ev(&b.value, may_bypass_ev))
                || expr_may_bypass_ev(body, may_bypass_ev)
        }
        CoreExpr::Join { body, cont, .. } => {
            expr_may_bypass_ev(body, may_bypass_ev) || expr_may_bypass_ev(cont, may_bypass_ev)
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::Perform { args, .. }
        | CoreExpr::Closure { captures: args, .. } => {
            args.iter().any(|a| expr_may_bypass_ev(a, may_bypass_ev))
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            expr_may_bypass_ev(scrutinee, may_bypass_ev)
                || alts
                    .iter()
                    .any(|a| expr_may_bypass_ev(&a.body, may_bypass_ev))
                || default
                    .as_ref()
                    .is_some_and(|d| expr_may_bypass_ev(d, may_bypass_ev))
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            expr_may_bypass_ev(cond, may_bypass_ev)
                || expr_may_bypass_ev(then_br, may_bypass_ev)
                || expr_may_bypass_ev(else_br, may_bypass_ev)
        }
        CoreExpr::Assume { cond, body } => {
            expr_may_bypass_ev(cond, may_bypass_ev) || expr_may_bypass_ev(body, may_bypass_ev)
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            expr_may_bypass_ev(body, may_bypass_ev)
                || handlers
                    .iter()
                    .any(|h| expr_may_bypass_ev(&h.body, may_bypass_ev))
                || ret
                    .as_ref()
                    .is_some_and(|(_, r)| expr_may_bypass_ev(r, may_bypass_ev))
        }
    }
}

fn expr_has_effects(expr: &CoreExpr) -> bool {
    match expr {
        CoreExpr::Perform { .. } | CoreExpr::Handle { .. } | CoreExpr::Resume(_) => true,
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => false,
        CoreExpr::Force(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => expr_has_effects(e),
        CoreExpr::RecordMake { fields } => fields.iter().any(|(_, field)| expr_has_effects(field)),
        CoreExpr::RecordSet { record, value, .. } => {
            expr_has_effects(record) || expr_has_effects(value)
        }
        CoreExpr::Let { value, body, .. } | CoreExpr::LetThunk { value, body, .. } => {
            expr_has_effects(value) || expr_has_effects(body)
        }
        CoreExpr::LetRec { bindings, body } => {
            bindings.iter().any(|b| expr_has_effects(&b.value)) || expr_has_effects(body)
        }
        CoreExpr::Join { body, cont, .. } => expr_has_effects(body) || expr_has_effects(cont),
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::App { args, .. }
        | CoreExpr::Closure { captures: args, .. } => args.iter().any(expr_has_effects),
        CoreExpr::CallClosure { callee, args, .. } => {
            expr_has_effects(callee) || args.iter().any(expr_has_effects)
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            expr_has_effects(scrutinee)
                || alts.iter().any(|a| expr_has_effects(&a.body))
                || default.as_ref().is_some_and(|d| expr_has_effects(d))
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => expr_has_effects(cond) || expr_has_effects(then_br) || expr_has_effects(else_br),
        CoreExpr::Assume { cond, body } => expr_has_effects(cond) || expr_has_effects(body),
    }
}

fn collect_ops(expr: &CoreExpr, op_ids: &mut BTreeMap<String, i64>) {
    match expr {
        CoreExpr::Perform { op, args, .. } => {
            if !op_ids.contains_key(op) {
                let id = op_ids.len() as i64;
                op_ids.insert(op.clone(), id);
            }
            for a in args {
                collect_ops(a, op_ids);
            }
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            collect_ops(body, op_ids);
            for h in handlers {
                if !op_ids.contains_key(&h.op) {
                    let id = op_ids.len() as i64;
                    op_ids.insert(h.op.clone(), id);
                }
                collect_ops(&h.body, op_ids);
            }
            if let Some((_, r)) = ret {
                collect_ops(r, op_ids);
            }
        }
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => {}
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => {
            collect_ops(e, op_ids);
        }
        CoreExpr::RecordMake { fields } => {
            for (_, field) in fields {
                collect_ops(field, op_ids);
            }
        }
        CoreExpr::RecordSet { record, value, .. } => {
            collect_ops(record, op_ids);
            collect_ops(value, op_ids);
        }
        CoreExpr::Let { value, body, .. } | CoreExpr::LetThunk { value, body, .. } => {
            collect_ops(value, op_ids);
            collect_ops(body, op_ids);
        }
        CoreExpr::LetRec { bindings, body } => {
            for b in bindings {
                collect_ops(&b.value, op_ids);
            }
            collect_ops(body, op_ids);
        }
        CoreExpr::Join { body, cont, .. } => {
            collect_ops(body, op_ids);
            collect_ops(cont, op_ids);
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::App { args, .. }
        | CoreExpr::Closure { captures: args, .. } => {
            for a in args {
                collect_ops(a, op_ids);
            }
        }
        CoreExpr::CallClosure { callee, args, .. } => {
            collect_ops(callee, op_ids);
            for a in args {
                collect_ops(a, op_ids);
            }
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            collect_ops(scrutinee, op_ids);
            for a in alts {
                collect_ops(&a.body, op_ids);
            }
            if let Some(d) = default {
                collect_ops(d, op_ids);
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_ops(cond, op_ids);
            collect_ops(then_br, op_ids);
            collect_ops(else_br, op_ids);
        }
        CoreExpr::Assume { cond, body } => {
            collect_ops(cond, op_ids);
            collect_ops(body, op_ids);
        }
    }
}

fn analyze_expr(
    expr: &CoreExpr,
    top_fns: &BTreeSet<String>,
    handled_ops: &BTreeSet<String>,
    unhandled: &mut BTreeSet<String>,
    calls: &mut BTreeSet<String>,
    escaped_fns: &mut BTreeSet<String>,
    non_tr: &mut bool,
) {
    match expr {
        CoreExpr::Var(name) => {
            if top_fns.contains(name) {
                escaped_fns.insert(name.clone());
            }
        }
        CoreExpr::Closure { func, captures } => {
            if top_fns.contains(func) {
                escaped_fns.insert(func.clone());
            }
            for c in captures {
                analyze_expr(
                    c,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
        }
        CoreExpr::App { func, args, .. } => {
            if top_fns.contains(func) {
                calls.insert(func.clone());
            }
            for a in args {
                analyze_expr(
                    a,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
        }
        CoreExpr::Perform { op, args, .. } => {
            if !handled_ops.contains(op) {
                unhandled.insert(op.clone());
            }
            for a in args {
                analyze_expr(
                    a,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            let all_tr = handlers.iter().all(is_pure_tail_resumptive_handler);
            if !all_tr {
                *non_tr = true;
            }
            let mut inner_handled = handled_ops.clone();
            for h in handlers {
                inner_handled.insert(h.op.clone());
                analyze_expr(
                    &h.body,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
            analyze_expr(
                body,
                top_fns,
                &inner_handled,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
            if let Some((_, r)) = ret {
                analyze_expr(
                    r,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
        }
        CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => {}
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => {
            analyze_expr(
                e,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
        }
        CoreExpr::RecordMake { fields } => {
            for (_, field) in fields {
                analyze_expr(
                    field,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
        }
        CoreExpr::RecordSet { record, value, .. } => {
            analyze_expr(
                record,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
            analyze_expr(
                value,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
        }
        CoreExpr::Let { value, body, .. } | CoreExpr::LetThunk { value, body, .. } => {
            analyze_expr(
                value,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
            analyze_expr(
                body,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
        }
        CoreExpr::LetRec { bindings, body } => {
            for b in bindings {
                analyze_expr(
                    &b.value,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
            analyze_expr(
                body,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
        }
        CoreExpr::Join { body, cont, .. } => {
            analyze_expr(
                body,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
            analyze_expr(
                cont,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args) => {
            for a in args {
                analyze_expr(
                    a,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
        }
        CoreExpr::CallClosure { callee, args, .. } => {
            analyze_expr(
                callee,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
            for a in args {
                analyze_expr(
                    a,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            analyze_expr(
                scrutinee,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
            for a in alts {
                analyze_expr(
                    &a.body,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
            if let Some(d) = default {
                analyze_expr(
                    d,
                    top_fns,
                    handled_ops,
                    unhandled,
                    calls,
                    escaped_fns,
                    non_tr,
                );
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            analyze_expr(
                cond,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
            analyze_expr(
                then_br,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
            analyze_expr(
                else_br,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
        }
        CoreExpr::Assume { cond, body } => {
            analyze_expr(
                cond,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
            analyze_expr(
                body,
                top_fns,
                handled_ops,
                unhandled,
                calls,
                escaped_fns,
                non_tr,
            );
        }
    }
}

fn is_pure_tail_resumptive_handler(h: &CoreHandler) -> bool {
    h.kind == HandlerKind::TailResumptive
        && matches!(&h.body, CoreExpr::Resume(inner) if !contains_resume(inner))
}

fn contains_resume(expr: &CoreExpr) -> bool {
    match expr {
        CoreExpr::Resume(_) => true,
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => false,
        CoreExpr::Force(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => contains_resume(e),
        CoreExpr::RecordMake { fields } => fields.iter().any(|(_, field)| contains_resume(field)),
        CoreExpr::RecordSet { record, value, .. } => {
            contains_resume(record) || contains_resume(value)
        }
        CoreExpr::Let { value, body, .. }
        | CoreExpr::LetThunk { value, body, .. }
        | CoreExpr::Join {
            body, cont: value, ..
        } => contains_resume(value) || contains_resume(body),
        CoreExpr::LetRec { bindings, body } => {
            bindings.iter().any(|b| contains_resume(&b.value)) || contains_resume(body)
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::App { args, .. }
        | CoreExpr::Closure { captures: args, .. }
        | CoreExpr::Perform { args, .. } => args.iter().any(contains_resume),
        CoreExpr::CallClosure { callee, args, .. } => {
            contains_resume(callee) || args.iter().any(contains_resume)
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            contains_resume(scrutinee)
                || alts.iter().any(|a| contains_resume(&a.body))
                || default.as_ref().is_some_and(|d| contains_resume(d))
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => contains_resume(cond) || contains_resume(then_br) || contains_resume(else_br),
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            contains_resume(body)
                || handlers.iter().any(|h| contains_resume(&h.body))
                || ret.as_ref().is_some_and(|(_, r)| contains_resume(r))
        }
        CoreExpr::Assume { cond, body } => contains_resume(cond) || contains_resume(body),
    }
}

fn collect_free_vars(
    expr: &CoreExpr,
    bound: &BTreeSet<String>,
    top_fns: &BTreeSet<String>,
    out: &mut BTreeSet<String>,
) {
    match expr {
        CoreExpr::Var(v) => {
            if !bound.contains(v) && !top_fns.contains(v) {
                out.insert(v.clone());
            }
        }
        CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => {}
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => {
            collect_free_vars(e, bound, top_fns, out);
        }
        CoreExpr::RecordMake { fields } => {
            for (_, field) in fields {
                collect_free_vars(field, bound, top_fns, out);
            }
        }
        CoreExpr::RecordSet { record, value, .. } => {
            collect_free_vars(record, bound, top_fns, out);
            collect_free_vars(value, bound, top_fns, out);
        }
        CoreExpr::Let {
            name, value, body, ..
        }
        | CoreExpr::LetThunk {
            name, value, body, ..
        } => {
            collect_free_vars(value, bound, top_fns, out);
            let mut inner = bound.clone();
            inner.insert(name.clone());
            collect_free_vars(body, &inner, top_fns, out);
        }
        CoreExpr::LetRec { bindings, body } => {
            let mut inner = bound.clone();
            for b in bindings {
                inner.insert(b.name.clone());
            }
            for b in bindings {
                collect_free_vars(&b.value, &inner, top_fns, out);
            }
            collect_free_vars(body, &inner, top_fns, out);
        }
        CoreExpr::Join {
            name,
            params,
            body,
            cont,
        } => {
            let mut inner = bound.clone();
            inner.insert(name.clone());
            for p in params {
                inner.insert(p.clone());
            }
            collect_free_vars(body, &inner, top_fns, out);
            let mut cont_bound = bound.clone();
            cont_bound.insert(name.clone());
            collect_free_vars(cont, &cont_bound, top_fns, out);
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::App { args, .. }
        | CoreExpr::Closure { captures: args, .. }
        | CoreExpr::Perform { args, .. } => {
            for a in args {
                collect_free_vars(a, bound, top_fns, out);
            }
        }
        CoreExpr::CallClosure { callee, args, .. } => {
            collect_free_vars(callee, bound, top_fns, out);
            for a in args {
                collect_free_vars(a, bound, top_fns, out);
            }
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            collect_free_vars(scrutinee, bound, top_fns, out);
            for a in alts {
                let mut inner = bound.clone();
                for b in &a.bindings {
                    inner.insert(b.clone());
                }
                collect_free_vars(&a.body, &inner, top_fns, out);
            }
            if let Some(d) = default {
                collect_free_vars(d, bound, top_fns, out);
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_free_vars(cond, bound, top_fns, out);
            collect_free_vars(then_br, bound, top_fns, out);
            collect_free_vars(else_br, bound, top_fns, out);
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            collect_free_vars(body, bound, top_fns, out);
            for h in handlers {
                let mut inner = bound.clone();
                for p in &h.params {
                    inner.insert(p.clone());
                }
                collect_free_vars(&h.body, &inner, top_fns, out);
            }
            if let Some((rv, rb)) = ret {
                let mut inner = bound.clone();
                inner.insert(rv.clone());
                collect_free_vars(rb, &inner, top_fns, out);
            }
        }
        CoreExpr::Assume { cond, body } => {
            collect_free_vars(cond, bound, top_fns, out);
            collect_free_vars(body, bound, top_fns, out);
        }
    }
}

fn rewrite_expr(
    ctx: &mut EvPassCtx,
    expr: CoreExpr,
    ev_var: Option<&str>,
    local_handlers: &BTreeMap<String, LocalHandler>,
) -> CoreExpr {
    match expr {
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } if handlers.iter().all(is_pure_tail_resumptive_handler)
            && !expr_may_bypass_ev(&body, &ctx.may_bypass_ev) =>
        {
            let mut ev_acc = ev_var
                .map(|v| CoreExpr::Var(v.to_owned()))
                .unwrap_or_else(ev_nil_expr);
            let mut next_local = local_handlers.clone();

            for h in handlers {
                let CoreExpr::Resume(inner) = h.body else {
                    unreachable!("checked by is_pure_tail_resumptive_handler");
                };
                let rewritten_inner = rewrite_expr(ctx, *inner, ev_var, local_handlers);
                let mut bound: BTreeSet<String> = h.params.iter().cloned().collect();
                let mut fvs = BTreeSet::new();
                collect_free_vars(&rewritten_inner, &bound, &ctx.top_fns, &mut fvs);
                let captures: Vec<String> = fvs.into_iter().collect();
                for c in &captures {
                    bound.insert(c.clone());
                }
                let handler_fn = ctx.fresh("__ev_h");
                let mut fn_params = captures.clone();
                fn_params.extend(h.params);
                let purity = rewritten_inner.purity();
                ctx.extra_funcs.push(CoreFunc {
                    name: handler_fn.clone(),
                    is_pub: false,
                    params: fn_params,
                    return_type: None,
                    purity,
                    body: rewritten_inner,
                });
                ctx.top_fns.insert(handler_fn.clone());

                let closure_expr = CoreExpr::Closure {
                    func: handler_fn.clone(),
                    captures: captures.iter().cloned().map(CoreExpr::Var).collect(),
                };
                let op_id = ctx.op_id(&h.op);
                ev_acc = ev_cons_expr(op_id, closure_expr, ev_acc);
                next_local.insert(
                    h.op,
                    LocalHandler {
                        func: handler_fn,
                        captures,
                    },
                );
            }

            let ev_name = ctx.fresh("__ev_vec");
            let lowered_body = rewrite_expr(ctx, *body, Some(&ev_name), &next_local);
            let body_purity = lowered_body.purity();
            let scoped_body = CoreExpr::Let {
                name: ev_name,
                value: Box::new(ev_acc),
                body: Box::new(lowered_body),
                purity: body_purity,
            };

            if let Some((ret_var, ret_body)) = ret {
                let lowered_ret = rewrite_expr(ctx, *ret_body, ev_var, local_handlers);
                let ret_purity = scoped_body.purity();
                CoreExpr::Let {
                    name: ret_var,
                    value: Box::new(scoped_body),
                    body: Box::new(lowered_ret),
                    purity: ret_purity,
                }
            } else {
                scoped_body
            }
        }
        CoreExpr::Perform { effect, op, args } => {
            let lowered_args: Vec<CoreExpr> = args
                .into_iter()
                .map(|a| rewrite_expr(ctx, a, ev_var, local_handlers))
                .collect();
            if let Some(local) = local_handlers.get(&op) {
                ctx.stats.tail_resumptive_direct_calls += 1;
                let mut direct_args: Vec<CoreExpr> =
                    local.captures.iter().cloned().map(CoreExpr::Var).collect();
                direct_args.extend(lowered_args);
                CoreExpr::App {
                    func: local.func.clone(),
                    args: direct_args,
                    is_tail: false,
                }
            } else if let Some(ev) = ev_var {
                ctx.stats.tail_resumptive_direct_calls += 1;
                ctx.used_lookup = true;
                let op_id = ctx.op_id(&op);
                let h_var = ctx.fresh("__ev_fn");
                CoreExpr::Let {
                    name: h_var.clone(),
                    value: Box::new(CoreExpr::App {
                        func: EV_LOOKUP_FN.to_owned(),
                        args: vec![
                            CoreExpr::Var(ev.to_owned()),
                            CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(op_id))),
                        ],
                        is_tail: false,
                    }),
                    body: Box::new(CoreExpr::CallClosure {
                        callee: Box::new(CoreExpr::Var(h_var)),
                        args: lowered_args,
                        is_tail: false,
                    }),
                    purity: Purity::TotalPure,
                }
            } else {
                CoreExpr::Perform {
                    effect,
                    op,
                    args: lowered_args,
                }
            }
        }
        CoreExpr::App {
            func,
            args,
            is_tail,
        } => {
            let mut lowered_args: Vec<CoreExpr> = args
                .into_iter()
                .map(|a| rewrite_expr(ctx, a, ev_var, local_handlers))
                .collect();
            if ctx.ev_transformed.contains(&func)
                && let Some(ev) = ev_var
            {
                lowered_args.insert(0, CoreExpr::Var(ev.to_owned()));
            }
            CoreExpr::App {
                func,
                args: lowered_args,
                is_tail,
            }
        }
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => expr,
        CoreExpr::Force(e) => {
            CoreExpr::Force(Box::new(rewrite_expr(ctx, *e, ev_var, local_handlers)))
        }
        CoreExpr::Resume(e) => {
            CoreExpr::Resume(Box::new(rewrite_expr(ctx, *e, ev_var, local_handlers)))
        }
        CoreExpr::FieldGet {
            target,
            field,
            type_name,
        } => CoreExpr::FieldGet {
            target: Box::new(rewrite_expr(ctx, *target, ev_var, local_handlers)),
            field,
            type_name,
        },
        CoreExpr::RecordMake { fields } => CoreExpr::RecordMake {
            fields: fields
                .into_iter()
                .map(|(label, value)| (label, rewrite_expr(ctx, value, ev_var, local_handlers)))
                .collect(),
        },
        CoreExpr::RecordGet { record, label } => CoreExpr::RecordGet {
            record: Box::new(rewrite_expr(ctx, *record, ev_var, local_handlers)),
            label,
        },
        CoreExpr::RecordSet {
            record,
            label,
            value,
        } => CoreExpr::RecordSet {
            record: Box::new(rewrite_expr(ctx, *record, ev_var, local_handlers)),
            label,
            value: Box::new(rewrite_expr(ctx, *value, ev_var, local_handlers)),
        },
        CoreExpr::RecordRest { record, removed } => CoreExpr::RecordRest {
            record: Box::new(rewrite_expr(ctx, *record, ev_var, local_handlers)),
            removed,
        },
        CoreExpr::Let {
            name,
            value,
            body,
            purity,
        } => CoreExpr::Let {
            name,
            value: Box::new(rewrite_expr(ctx, *value, ev_var, local_handlers)),
            body: Box::new(rewrite_expr(ctx, *body, ev_var, local_handlers)),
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
            value: Box::new(rewrite_expr(ctx, *value, ev_var, local_handlers)),
            body: Box::new(rewrite_expr(ctx, *body, ev_var, local_handlers)),
        },
        CoreExpr::LetRec { bindings, body } => CoreExpr::LetRec {
            bindings: bindings
                .into_iter()
                .map(|b| CoreRecBinding {
                    name: b.name,
                    cycle_mode: b.cycle_mode,
                    value: rewrite_expr(ctx, b.value, ev_var, local_handlers),
                })
                .collect(),
            body: Box::new(rewrite_expr(ctx, *body, ev_var, local_handlers)),
        },
        CoreExpr::Join {
            name,
            params,
            body,
            cont,
        } => CoreExpr::Join {
            name,
            params,
            body: Box::new(rewrite_expr(ctx, *body, ev_var, local_handlers)),
            cont: Box::new(rewrite_expr(ctx, *cont, ev_var, local_handlers)),
        },
        CoreExpr::Jump { name, args } => CoreExpr::Jump {
            name,
            args: args
                .into_iter()
                .map(|a| rewrite_expr(ctx, a, ev_var, local_handlers))
                .collect(),
        },
        CoreExpr::Prim { op, args } => CoreExpr::Prim {
            op,
            args: args
                .into_iter()
                .map(|a| rewrite_expr(ctx, a, ev_var, local_handlers))
                .collect(),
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
            fields: fields
                .into_iter()
                .map(|f| rewrite_expr(ctx, f, ev_var, local_handlers))
                .collect(),
        },
        CoreExpr::MakeTuple(items) => CoreExpr::MakeTuple(
            items
                .into_iter()
                .map(|i| rewrite_expr(ctx, i, ev_var, local_handlers))
                .collect(),
        ),
        CoreExpr::MakeList(items) => CoreExpr::MakeList(
            items
                .into_iter()
                .map(|i| rewrite_expr(ctx, i, ev_var, local_handlers))
                .collect(),
        ),
        CoreExpr::Closure { func, captures } => CoreExpr::Closure {
            func,
            captures: captures
                .into_iter()
                .map(|c| rewrite_expr(ctx, c, ev_var, local_handlers))
                .collect(),
        },
        CoreExpr::CallClosure {
            callee,
            args,
            is_tail,
        } => CoreExpr::CallClosure {
            callee: Box::new(rewrite_expr(ctx, *callee, ev_var, local_handlers)),
            args: args
                .into_iter()
                .map(|a| rewrite_expr(ctx, a, ev_var, local_handlers))
                .collect(),
            is_tail,
        },
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => CoreExpr::Case {
            scrutinee: Box::new(rewrite_expr(ctx, *scrutinee, ev_var, local_handlers)),
            alts: alts
                .into_iter()
                .map(|a| CoreAlt {
                    pat: a.pat,
                    bindings: a.bindings,
                    body: rewrite_expr(ctx, a.body, ev_var, local_handlers),
                })
                .collect(),
            default: default.map(|d| Box::new(rewrite_expr(ctx, *d, ev_var, local_handlers))),
        },
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => CoreExpr::If {
            cond: Box::new(rewrite_expr(ctx, *cond, ev_var, local_handlers)),
            then_br: Box::new(rewrite_expr(ctx, *then_br, ev_var, local_handlers)),
            else_br: Box::new(rewrite_expr(ctx, *else_br, ev_var, local_handlers)),
        },
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => CoreExpr::Handle {
            body: Box::new(rewrite_expr(ctx, *body, ev_var, local_handlers)),
            handlers: handlers
                .into_iter()
                .map(|h| CoreHandler {
                    op: h.op,
                    params: h.params,
                    kind: h.kind,
                    body: rewrite_expr(ctx, h.body, ev_var, local_handlers),
                })
                .collect(),
            ret: ret.map(|(rv, rb)| (rv, Box::new(rewrite_expr(ctx, *rb, ev_var, local_handlers)))),
        },
        CoreExpr::Assume { cond, body } => CoreExpr::Assume {
            cond: Box::new(rewrite_expr(ctx, *cond, ev_var, local_handlers)),
            body: Box::new(rewrite_expr(ctx, *body, ev_var, local_handlers)),
        },
    }
}
