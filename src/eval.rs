//! Iterative CEK / trampolined evaluator for Emet core.
//!
//! Implements:
//! - Left-to-right strict argument evaluation (`&&` and `||` short-circuiting)
//! - `where` 0-argument lazy memoization and explicit `lazy` call-by-need thunks
//! - Immediate cycle detection (`E04102`)
//! - Mutual tail-call optimization (constant non-tail frame depth, `I3`)
//! - Deterministic step limit (`E04100`) and non-tail depth limit (`E04101`)

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use crate::check::check_module;
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::effects::{BUILTIN_HOST_OPS, is_protected_host_effect};
pub use crate::effects::{HandlerKind, classify_handler_clause};
use crate::numeric::{BigInt, BigNat, BigRat, NumericError, NumericValue};
use crate::syntax::{
    BinOp, CaseBranch, CtorKind, Decl, EqBody, Expr, FunEq, GuardBranch, GuardCond, HandleOpClause,
    HandleReturnClause, Module, Pattern, TypeExpr, WhereItem, parse_module,
};

/// Default deterministic evaluation step budget.
pub const DEFAULT_STEP_LIMIT: u64 = 100_000_000;
/// Default maximum non-tail call depth before halting with `E04101`.
pub const DEFAULT_MAX_NON_TAIL_DEPTH: usize = 10_000;

/// Runtime checking mode for `assume p in e` expressions (ADR 0003 A3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssumeMode {
    /// Evaluate `p` at runtime and halt with `E04106` if `p` evaluates to `False`.
    #[default]
    Check,
    /// Trust static verification and erase the runtime `p` check.
    Trust,
}

/// Configuration for [`eval_function`] and [`compile_and_eval`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalConfig {
    pub step_limit: u64,
    pub max_non_tail_depth: usize,
    pub record_trace: bool,
    pub assume_mode: AssumeMode,
}

impl Default for EvalConfig {
    fn default() -> Self {
        Self {
            step_limit: DEFAULT_STEP_LIMIT,
            max_non_tail_depth: DEFAULT_MAX_NON_TAIL_DEPTH,
            record_trace: false,
            assume_mode: AssumeMode::Check,
        }
    }
}

/// Execution telemetry recorded by the CEK evaluator.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EvalStats {
    pub steps: u64,
    pub tail_calls: u64,
    pub max_non_tail_depth: usize,
    pub trace: Vec<String>,
}

/// Forced public runtime value returned by evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Unit,
    Bool(bool),
    Nat(BigNat),
    Int(BigInt),
    Rat(BigRat),
    Char(char),
    String(String),
    Symbol(String),
    Tuple(Vec<Value>),
    List(Vec<Value>),
    Data {
        type_name: String,
        ctor_name: String,
        fields: Vec<Value>,
        field_names: Option<Vec<String>>,
    },
    Function(String),
}

/// Result of successful evaluation together with execution statistics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalResult {
    pub value: Value,
    pub stats: EvalStats,
}

#[derive(Debug, Clone)]
enum RuntimeVal {
    Unit,
    Bool(bool),
    Nat(BigNat),
    Int(BigInt),
    Rat(BigRat),
    Char(char),
    String(String),
    Symbol(String),
    Tuple(Vec<RuntimeVal>),
    List(Rc<ListCell>),
    Data {
        type_name: String,
        ctor_name: String,
        fields: Vec<RuntimeVal>,
        field_names: Option<Vec<String>>,
    },
    PartialFn {
        fn_def: Rc<FnDef>,
        args: Vec<RuntimeVal>,
    },
    PartialCtor {
        type_name: String,
        ctor_name: String,
        arity: usize,
        field_names: Option<Vec<String>>,
        args: Vec<RuntimeVal>,
    },
    PartialClassMethod {
        name: String,
        arity: usize,
        args: Vec<RuntimeVal>,
    },
    BuiltinFn {
        name: String,
        arity: usize,
        args: Vec<RuntimeVal>,
    },
    Continuation(Rc<CapturedCont>),
    Thunk(Rc<RefCell<ThunkState>>),
}

#[derive(Debug, Clone)]
struct HandlerOpFrame {
    effect: Option<String>,
    op: String,
    params: Vec<Pattern>,
    body: Expr,
}

#[derive(Debug, Clone)]
struct HandlerFrame {
    return_clause: Option<HandleReturnClause>,
    op_clauses: Vec<HandlerOpFrame>,
    env: Env,
}

impl HandlerFrame {
    fn matches_op(&self, effect: Option<&str>, op: &str) -> bool {
        self.op_clauses.iter().any(|oc| {
            oc.op == op
                && match (effect, oc.effect.as_deref()) {
                    (Some(e1), Some(e2)) => e1 == e2,
                    (None, _) | (_, None) => true,
                }
        })
    }
}

#[derive(Debug, Clone)]
struct CapturedCont {
    handler: HandlerFrame,
    handle_tail: bool,
    frames: Vec<Frame>,
    call_return_count: usize,
    hints: Vec<String>,
}

#[derive(Debug, Clone)]
enum ListCell {
    Nil,
    Cons(RuntimeVal, Rc<ListCell>),
}

#[derive(Debug, Clone)]
enum ThunkState {
    Pending {
        trace_name: Option<String>,
        expr: Expr,
        env: Env,
    },
    Busy,
    Done(RuntimeVal),
}

#[derive(Debug, Clone)]
enum EnvNode {
    Scope {
        bindings: BTreeMap<String, RuntimeVal>,
        parent: Option<Env>,
    },
    WhereFrame {
        bindings: Rc<RefCell<BTreeMap<String, RuntimeVal>>>,
        parent: Option<Env>,
    },
}

#[derive(Debug, Clone)]
struct Env(Rc<EnvNode>);

impl Env {
    fn scope(bindings: BTreeMap<String, RuntimeVal>, parent: Option<Env>) -> Self {
        Self(Rc::new(EnvNode::Scope { bindings, parent }))
    }

    fn where_frame(
        bindings: Rc<RefCell<BTreeMap<String, RuntimeVal>>>,
        parent: Option<Env>,
    ) -> Self {
        Self(Rc::new(EnvNode::WhereFrame { bindings, parent }))
    }

    fn lookup(&self, name: &str) -> Option<RuntimeVal> {
        let mut cur = Some(self);
        while let Some(node) = cur {
            match &*node.0 {
                EnvNode::Scope { bindings, parent } => {
                    if let Some(v) = bindings.get(name) {
                        return Some(v.clone());
                    }
                    cur = parent.as_ref();
                }
                EnvNode::WhereFrame { bindings, parent } => {
                    if let Some(v) = bindings.borrow().get(name) {
                        return Some(v.clone());
                    }
                    cur = parent.as_ref();
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
struct FnDef {
    name: String,
    arity: usize,
    lazy_params: Vec<bool>,
    return_type: Option<TypeExpr>,
    equations: Vec<FunEq>,
    captured_env: Option<Env>,
}

#[derive(Debug, Clone)]
struct CtorDef {
    type_name: String,
    ctor_name: String,
    arity: usize,
    field_names: Option<Vec<String>>,
    type_params: Vec<String>,
    field_types: Vec<TypeExpr>,
}

#[derive(Debug, Clone)]
struct ClassMethodDispatch {
    arity: usize,
    dispatch_arg_pos: Option<usize>,
    instances: BTreeMap<String, Rc<FnDef>>,
    default_fn: Option<Rc<FnDef>>,
}

struct Program {
    functions: BTreeMap<String, Rc<FnDef>>,
    ctors: BTreeMap<String, CtorDef>,
    ctor_order: BTreeMap<String, usize>,
    class_methods: BTreeMap<String, ClassMethodDispatch>,
    op_to_effect: BTreeMap<String, Vec<String>>,
}

impl Program {
    fn from_module(module: &Module) -> Self {
        let mut sig_lazy: BTreeMap<String, Vec<bool>> = BTreeMap::new();
        let mut sig_ret: BTreeMap<String, TypeExpr> = BTreeMap::new();
        let mut ctors: BTreeMap<String, CtorDef> = BTreeMap::new();
        let mut ctor_order: BTreeMap<String, usize> = BTreeMap::new();
        let mut class_methods: BTreeMap<String, ClassMethodDispatch> = BTreeMap::new();
        let mut op_to_effect: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for host_op in BUILTIN_HOST_OPS {
            let entry = op_to_effect.entry(host_op.op.to_owned()).or_default();
            if !entry.iter().any(|e| e == host_op.effect) {
                entry.push(host_op.effect.to_owned());
            }
        }

        ctors.insert(
            "True".to_owned(),
            CtorDef {
                type_name: "Bool".to_owned(),
                ctor_name: "True".to_owned(),
                arity: 0,
                field_names: None,
                type_params: Vec::new(),
                field_types: Vec::new(),
            },
        );
        ctors.insert(
            "False".to_owned(),
            CtorDef {
                type_name: "Bool".to_owned(),
                ctor_name: "False".to_owned(),
                arity: 0,
                field_names: None,
                type_params: Vec::new(),
                field_types: Vec::new(),
            },
        );
        ctor_order.insert("False".to_owned(), 0);
        ctor_order.insert("True".to_owned(), 1);

        ctors.insert(
            "Nothing".to_owned(),
            CtorDef {
                type_name: "Maybe".to_owned(),
                ctor_name: "Nothing".to_owned(),
                arity: 0,
                field_names: None,
                type_params: vec!["a".to_owned()],
                field_types: Vec::new(),
            },
        );
        ctors.insert(
            "Just".to_owned(),
            CtorDef {
                type_name: "Maybe".to_owned(),
                ctor_name: "Just".to_owned(),
                arity: 1,
                field_names: None,
                type_params: vec!["a".to_owned()],
                field_types: vec![TypeExpr::Var("a".to_owned())],
            },
        );
        ctor_order.insert("Nothing".to_owned(), 0);
        ctor_order.insert("Just".to_owned(), 1);

        let mut eq_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
        for decl in &module.decls {
            match &decl.node {
                Decl::TypeSig { name, ty, .. } => {
                    sig_lazy.insert(name.clone(), extract_sig_laziness(&ty.node));
                    sig_ret.insert(name.clone(), ty.node.clone());
                }
                Decl::Data {
                    name,
                    params,
                    ctors: cs,
                    ..
                } => {
                    let pnames: Vec<String> = params.iter().map(|p| p.name.clone()).collect();
                    for (ord_idx, c) in cs.iter().enumerate() {
                        ctor_order.insert(c.node.name.clone(), ord_idx);
                        let (arity, field_names, field_types) = match &c.node.kind {
                            CtorKind::Positional(args) => (
                                args.len(),
                                None,
                                args.iter().map(|a| a.node.clone()).collect(),
                            ),
                            CtorKind::Record(fields) => (
                                fields.len(),
                                Some(fields.iter().map(|f| f.node.name.clone()).collect()),
                                fields.iter().map(|f| f.node.ty.node.clone()).collect(),
                            ),
                            CtorKind::Gadt(ty) => {
                                let ftys = extract_gadt_field_types(&ty.node);
                                (ftys.len(), None, ftys)
                            }
                        };
                        ctors.insert(
                            c.node.name.clone(),
                            CtorDef {
                                type_name: name.clone(),
                                ctor_name: c.node.name.clone(),
                                arity,
                                field_names,
                                type_params: pnames.clone(),
                                field_types,
                            },
                        );
                    }
                }
                Decl::Class {
                    params,
                    methods,
                    defaults,
                    ..
                } => {
                    let class_param_names: Vec<&str> =
                        params.iter().map(|p| p.name.as_str()).collect();
                    let mut def_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
                    for d in defaults {
                        def_groups
                            .entry(d.node.name.clone())
                            .or_default()
                            .push(d.node.clone());
                    }
                    for m in methods {
                        let arity = count_type_arrows(&m.node.ty.node);
                        let dispatch_arg_pos =
                            find_class_param_arg_pos(&m.node.ty.node, &class_param_names);
                        let default_fn = def_groups.remove(&m.node.name).map(|eqs| {
                            Rc::new(FnDef {
                                name: m.node.name.clone(),
                                arity,
                                lazy_params: vec![false; arity],
                                return_type: None,
                                equations: eqs,
                                captured_env: None,
                            })
                        });
                        class_methods.insert(
                            m.node.name.clone(),
                            ClassMethodDispatch {
                                arity,
                                dispatch_arg_pos,
                                instances: BTreeMap::new(),
                                default_fn,
                            },
                        );
                    }
                }
                Decl::Instance { args, methods, .. } => {
                    let head_name = args
                        .first()
                        .and_then(|a| type_expr_head_name(&a.node))
                        .unwrap_or_default();
                    let mut inst_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
                    for m in methods {
                        inst_groups
                            .entry(m.node.name.clone())
                            .or_default()
                            .push(m.node.clone());
                    }
                    for (mname, eqs) in inst_groups {
                        let arity = eqs.first().map_or(0, |e| e.params.len());
                        let fn_def = Rc::new(FnDef {
                            name: format!("{mname}@{head_name}"),
                            arity,
                            lazy_params: vec![false; arity],
                            return_type: None,
                            equations: eqs,
                            captured_env: None,
                        });
                        if let Some(disp) = class_methods.get_mut(&mname) {
                            disp.instances.insert(head_name.clone(), fn_def);
                        }
                    }
                }
                Decl::FunEq(eq) => {
                    eq_groups
                        .entry(eq.name.clone())
                        .or_default()
                        .push(eq.clone());
                }
                Decl::Effect { name, ops, .. } => {
                    for op_sig in ops {
                        let entry = op_to_effect.entry(op_sig.node.name.clone()).or_default();
                        if !entry.contains(name) {
                            entry.push(name.clone());
                        }
                    }
                }
                _ => {}
            }
        }

        let mut functions = BTreeMap::new();
        for (name, eqs) in eq_groups {
            let arity = eqs.first().map_or(0, |e| e.params.len());
            let mut lazy_params = sig_lazy.get(&name).cloned().unwrap_or_default();
            lazy_params.resize(arity, false);
            for eq in &eqs {
                for (i, p) in eq.params.iter().enumerate() {
                    if matches!(p.node, Pattern::Lazy(_)) {
                        lazy_params[i] = true;
                    }
                }
            }
            let return_type = sig_ret.get(&name).map(|t| extract_ret_type(t, arity));
            functions.insert(
                name.clone(),
                Rc::new(FnDef {
                    name,
                    arity,
                    lazy_params,
                    return_type,
                    equations: eqs,
                    captured_env: None,
                }),
            );
        }

        Self {
            functions,
            ctors,
            ctor_order,
            class_methods,
            op_to_effect,
        }
    }

    fn top_env(&self) -> Env {
        let mut bindings = BTreeMap::new();
        for (name, fn_def) in &self.functions {
            if fn_def.arity > 0 {
                bindings.insert(
                    name.clone(),
                    RuntimeVal::PartialFn {
                        fn_def: Rc::clone(fn_def),
                        args: Vec::new(),
                    },
                );
            }
        }
        Env::scope(bindings, None)
    }
}

fn extract_gadt_field_types(mut ty: &TypeExpr) -> Vec<TypeExpr> {
    let mut fields = Vec::new();
    while let TypeExpr::Constrained { ty: inner, .. } = ty {
        ty = &inner.node;
    }
    while let TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } = ty {
        fields.push(param.node.clone());
        ty = &ret.node;
    }
    fields
}

fn count_type_arrows(mut ty: &TypeExpr) -> usize {
    while let TypeExpr::Constrained { ty: inner, .. } = ty {
        ty = &inner.node;
    }
    match ty {
        TypeExpr::Fun { ret, .. } | TypeExpr::DepFun { ret, .. } => {
            1 + count_type_arrows(&ret.node)
        }
        _ => 0,
    }
}

fn find_class_param_arg_pos(mut ty: &TypeExpr, class_params: &[&str]) -> Option<usize> {
    while let TypeExpr::Constrained { ty: inner, .. } = ty {
        ty = &inner.node;
    }
    let mut idx = 0usize;
    loop {
        match ty {
            TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
                if type_expr_mentions_any(&param.node, class_params) {
                    return Some(idx);
                }
                idx += 1;
                ty = &ret.node;
            }
            _ => return None,
        }
    }
}

fn type_expr_mentions_any(ty: &TypeExpr, names: &[&str]) -> bool {
    match ty {
        TypeExpr::Var(v) => names.contains(&v.as_str()),
        TypeExpr::App(f, a) => {
            type_expr_mentions_any(&f.node, names) || type_expr_mentions_any(&a.node, names)
        }
        TypeExpr::Lazy(inner) | TypeExpr::Refined { base: inner, .. } => {
            type_expr_mentions_any(&inner.node, names)
        }
        TypeExpr::Tuple(xs) => xs.iter().any(|x| type_expr_mentions_any(&x.node, names)),
        _ => false,
    }
}

fn type_expr_head_name(ty: &TypeExpr) -> Option<String> {
    match ty {
        TypeExpr::Lazy(inner) | TypeExpr::Refined { base: inner, .. } => {
            type_expr_head_name(&inner.node)
        }
        TypeExpr::Constrained { ty, .. } | TypeExpr::EffectAnnotated { ty, .. } => {
            type_expr_head_name(&ty.node)
        }
        TypeExpr::Unit => Some("Unit".to_owned()),
        TypeExpr::Con(n) => Some(n.clone()),
        TypeExpr::App(f, _) => type_expr_head_name(&f.node),
        _ => None,
    }
}

fn unwrap_sig_wrappers(mut ty: &TypeExpr) -> &TypeExpr {
    loop {
        match ty {
            TypeExpr::Constrained { ty: inner, .. }
            | TypeExpr::EffectAnnotated { ty: inner, .. } => ty = &inner.node,
            _ => return ty,
        }
    }
}

fn extract_sig_laziness(mut ty: &TypeExpr) -> Vec<bool> {
    let mut out = Vec::new();
    loop {
        ty = unwrap_sig_wrappers(ty);
        match ty {
            TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
                out.push(matches!(param.node, TypeExpr::Lazy(_)));
                ty = &ret.node;
            }
            _ => break,
        }
    }
    out
}

fn extract_ret_type(mut ty: &TypeExpr, arity: usize) -> TypeExpr {
    ty = unwrap_sig_wrappers(ty);
    for _ in 0..arity {
        match ty {
            TypeExpr::Fun { ret, .. } | TypeExpr::DepFun { ret, .. } => {
                ty = unwrap_sig_wrappers(&ret.node);
            }
            _ => break,
        }
    }
    unwrap_sig_wrappers(ty).clone()
}

fn widen_value_for_type(
    val: Value,
    ty: Option<&TypeExpr>,
    ctors: &BTreeMap<String, CtorDef>,
) -> Value {
    let Some(mut t) = ty else {
        return val;
    };
    while let TypeExpr::Refined { base, .. } | TypeExpr::EffectAnnotated { ty: base, .. } = t {
        t = &base.node;
    }
    match (val, t) {
        (Value::Nat(n), TypeExpr::Con(c)) if c == "Int" => Value::Int(BigInt::from_nat(n)),
        (Value::Nat(n), TypeExpr::Con(c)) if c == "Rat" => Value::Rat(BigRat::from_nat(n)),
        (Value::Int(i), TypeExpr::Con(c)) if c == "Rat" => Value::Rat(BigRat::from_int(i)),
        (Value::List(xs), TypeExpr::App(f, a)) if matches!(&f.node, TypeExpr::Con(c) if c == "List") => {
            Value::List(
                xs.into_iter()
                    .map(|x| widen_value_for_type(x, Some(&a.node), ctors))
                    .collect(),
            )
        }
        (Value::Tuple(xs), TypeExpr::Tuple(ts)) if xs.len() == ts.len() => Value::Tuple(
            xs.into_iter()
                .zip(ts.iter())
                .map(|(x, ty_el)| widen_value_for_type(x, Some(&ty_el.node), ctors))
                .collect(),
        ),
        (
            Value::Data {
                type_name,
                ctor_name,
                mut fields,
                field_names,
            },
            app_ty,
        ) => {
            if let Some(cdef) = ctors.get(&ctor_name) {
                let ty_args = collect_type_expr_args(app_ty);
                let map: BTreeMap<String, TypeExpr> =
                    cdef.type_params.iter().cloned().zip(ty_args).collect();
                for (fval, fty) in fields.iter_mut().zip(cdef.field_types.iter()) {
                    let inst_fty = subst_type_expr(fty, &map);
                    *fval = widen_value_for_type(fval.clone(), Some(&inst_fty), ctors);
                }
            }
            Value::Data {
                type_name,
                ctor_name,
                fields,
                field_names,
            }
        }
        (other, _) => other,
    }
}

fn collect_type_expr_args(ty: &TypeExpr) -> Vec<TypeExpr> {
    match ty {
        TypeExpr::App(f, a) => {
            let mut args = collect_type_expr_args(&f.node);
            args.push(a.node.clone());
            args
        }
        _ => Vec::new(),
    }
}

fn subst_type_expr(ty: &TypeExpr, map: &BTreeMap<String, TypeExpr>) -> TypeExpr {
    match ty {
        TypeExpr::Var(v) => map.get(v).cloned().unwrap_or_else(|| ty.clone()),
        TypeExpr::App(f, a) => TypeExpr::App(
            Box::new(crate::syntax::Spanned::new(
                subst_type_expr(&f.node, map),
                f.span,
            )),
            Box::new(crate::syntax::Spanned::new(
                subst_type_expr(&a.node, map),
                a.span,
            )),
        ),
        TypeExpr::Tuple(xs) => TypeExpr::Tuple(
            xs.iter()
                .map(|x| crate::syntax::Spanned::new(subst_type_expr(&x.node, map), x.span))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Runtime sandbox hook for protected host effects (`File`, `Net`, `Console`, `Clock`, `Process`)
/// (ADR 0004 §5, ADR 0008).
pub trait HostEffectHandler {
    /// Executes a host effect operation with evaluated arguments and returns a host [`Value`].
    #[allow(clippy::result_large_err)]
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, Diagnostic>;
}

/// Parses, statically checks, and evaluates `fn_name(args)` in one step.
pub fn compile_and_eval(
    file: &str,
    source: &str,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
) -> Result<EvalResult, DiagnosticBag> {
    compile_and_eval_inner(file, source, fn_name, args, config, None)
}

/// Parses, statically checks, and evaluates `fn_name(args)` using `host` for host effects.
pub fn compile_and_eval_with_host(
    file: &str,
    source: &str,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: &dyn HostEffectHandler,
) -> Result<EvalResult, DiagnosticBag> {
    compile_and_eval_inner(file, source, fn_name, args, config, Some(host))
}

fn compile_and_eval_inner(
    file: &str,
    source: &str,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<EvalResult, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let Some(module) = parse_module(file, source, &mut bag) else {
        return Err(bag);
    };
    check_module(file, source, &module, &mut bag);
    if bag.has_errors(false) {
        return Err(bag);
    }
    eval_function_inner(&module, fn_name, args, config, host)
        .map_err(|diag| DiagnosticBag::new().with(diag))
}

/// Evaluates `fn_name` with the given forced `args` against a parsed [`Module`].
#[allow(clippy::result_large_err)]
pub fn eval_function(
    module: &Module,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
) -> Result<EvalResult, Diagnostic> {
    eval_function_inner(module, fn_name, args, config, None)
}

/// Evaluates `fn_name` against a parsed [`Module`] using `host` for host effects.
#[allow(clippy::result_large_err)]
pub fn eval_function_with_host(
    module: &Module,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: &dyn HostEffectHandler,
) -> Result<EvalResult, Diagnostic> {
    eval_function_inner(module, fn_name, args, config, Some(host))
}

#[allow(clippy::result_large_err)]
fn eval_function_inner(
    module: &Module,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<EvalResult, Diagnostic> {
    let program = Program::from_module(module);
    let Some(fn_def) = program.functions.get(fn_name).cloned() else {
        return Err(Diagnostic::error(
            DiagnosticCode::from_static("E02102"),
            Span::new("<eval>", 1, 1, ByteRange::new(0, 0)),
            format!("undefined function `{fn_name}`"),
        ));
    };
    let runtime_args: Vec<RuntimeVal> = args.into_iter().map(value_to_runtime).collect();
    let ret_ty = fn_def.return_type.clone();
    let mut machine = Machine::new(&program, config, host);
    let mut res = machine.run_function(fn_def, runtime_args).map_err(|b| *b)?;
    res.value = widen_value_for_type(res.value, ret_ty.as_ref(), &program.ctors);
    Ok(res)
}

fn value_to_runtime(val: Value) -> RuntimeVal {
    match val {
        Value::Unit => RuntimeVal::Unit,
        Value::Bool(b) => RuntimeVal::Bool(b),
        Value::Nat(n) => RuntimeVal::Nat(n),
        Value::Int(i) => RuntimeVal::Int(i),
        Value::Rat(r) => RuntimeVal::Rat(r),
        Value::Char(c) => RuntimeVal::Char(c),
        Value::String(s) => RuntimeVal::String(s),
        Value::Symbol(s) => RuntimeVal::Symbol(s),
        Value::Tuple(xs) => RuntimeVal::Tuple(xs.into_iter().map(value_to_runtime).collect()),
        Value::List(xs) => {
            let mut acc = Rc::new(ListCell::Nil);
            for item in xs.into_iter().rev() {
                acc = Rc::new(ListCell::Cons(value_to_runtime(item), acc));
            }
            RuntimeVal::List(acc)
        }
        Value::Data {
            type_name,
            ctor_name,
            fields,
            field_names,
        } => RuntimeVal::Data {
            type_name,
            ctor_name,
            fields: fields.into_iter().map(value_to_runtime).collect(),
            field_names,
        },
        Value::Function(name) => RuntimeVal::Symbol(name),
    }
}

fn runtime_to_value(val: &RuntimeVal) -> Value {
    match val {
        RuntimeVal::Unit => Value::Unit,
        RuntimeVal::Bool(b) => Value::Bool(*b),
        RuntimeVal::Nat(n) => Value::Nat(n.clone()),
        RuntimeVal::Int(i) => Value::Int(i.clone()),
        RuntimeVal::Rat(r) => Value::Rat(r.clone()),
        RuntimeVal::Char(c) => Value::Char(*c),
        RuntimeVal::String(s) => Value::String(s.clone()),
        RuntimeVal::Symbol(s) => Value::Symbol(s.clone()),
        RuntimeVal::Tuple(xs) => Value::Tuple(xs.iter().map(runtime_to_value).collect()),
        RuntimeVal::List(cell) => {
            let mut out = Vec::new();
            let mut cur = Rc::clone(cell);
            loop {
                match &*cur {
                    ListCell::Nil => break,
                    ListCell::Cons(h, t) => {
                        out.push(runtime_to_value(h));
                        cur = Rc::clone(t);
                    }
                }
            }
            Value::List(out)
        }
        RuntimeVal::Data {
            type_name,
            ctor_name,
            fields,
            field_names,
        } => Value::Data {
            type_name: type_name.clone(),
            ctor_name: ctor_name.clone(),
            fields: fields.iter().map(runtime_to_value).collect(),
            field_names: field_names.clone(),
        },
        RuntimeVal::PartialFn { fn_def, .. } => Value::Function(fn_def.name.clone()),
        RuntimeVal::PartialCtor { ctor_name, .. } => Value::Function(ctor_name.clone()),
        RuntimeVal::PartialClassMethod { name, .. } | RuntimeVal::BuiltinFn { name, .. } => {
            Value::Function(name.clone())
        }
        RuntimeVal::Continuation(_) => Value::Function("<continuation>".to_owned()),
        RuntimeVal::Thunk(cell) => match &*cell.borrow() {
            ThunkState::Done(inner) => runtime_to_value(inner),
            _ => Value::Unit,
        },
    }
}

enum Control {
    Eval {
        expr: Expr,
        env: Env,
        tail: bool,
    },
    ApplyVal {
        val: RuntimeVal,
        tail: bool,
    },
    InvokeFn {
        fn_def: Rc<FnDef>,
        args: Vec<RuntimeVal>,
        tail: bool,
    },
    MatchEqs {
        fn_def: Rc<FnDef>,
        eq_idx: usize,
        args: Vec<RuntimeVal>,
        fn_env: Env,
        tail: bool,
    },
    MatchCase {
        scrutinee: RuntimeVal,
        branches: Vec<CaseBranch>,
        branch_idx: usize,
        env: Env,
        tail: bool,
    },
}

#[derive(Debug, Clone)]
enum Frame {
    CallReturn {
        saved_hint_len: usize,
    },
    ForceThunk {
        cell: Rc<RefCell<ThunkState>>,
        tail: bool,
    },
    UnaryNeg,
    BinOpLhs {
        op: BinOp,
        rhs: Expr,
        env: Env,
    },
    BinOpRhs {
        op: BinOp,
        lhs: RuntimeVal,
    },
    ShortCircuit {
        is_or: bool,
        rhs: Expr,
        env: Env,
        tail: bool,
    },
    TernaryCond {
        then_br: Expr,
        else_br: Expr,
        env: Env,
        tail: bool,
    },
    AppHead {
        args: Vec<Expr>,
        env: Env,
        tail: bool,
    },
    AppArg {
        callee: RuntimeVal,
        evaluated: Vec<RuntimeVal>,
        remaining: VecDeque<(Expr, bool)>,
        env: Env,
        tail: bool,
    },
    ApplyExcess {
        extra: Vec<RuntimeVal>,
        tail: bool,
    },
    MakeTuple {
        done: Vec<RuntimeVal>,
        remaining: VecDeque<Expr>,
        env: Env,
    },
    MakeList {
        done: Vec<RuntimeVal>,
        remaining: VecDeque<Expr>,
        env: Env,
    },
    MakeRecord {
        ctor_name: String,
        current_field: String,
        done: Vec<(String, RuntimeVal)>,
        remaining: VecDeque<(String, Expr)>,
        env: Env,
    },
    FieldAccess {
        field: String,
    },
    CaseScrutinee {
        branches: Vec<CaseBranch>,
        env: Env,
        tail: bool,
    },
    GuardCond {
        guards: Vec<GuardBranch>,
        guard_idx: usize,
        pat_env: Env,
        fallback_eq: Option<(Rc<FnDef>, usize, Vec<RuntimeVal>, Env)>,
        fallback_case: Option<(RuntimeVal, Vec<CaseBranch>, usize, Env)>,
        tail: bool,
    },
    AssumeCond {
        body: Expr,
        env: Env,
        tail: bool,
    },
    ResumeEqMatch {
        fn_def: Rc<FnDef>,
        eq_idx: usize,
        args: Vec<RuntimeVal>,
        arg_idx: usize,
        fn_env: Env,
        tail: bool,
    },
    ResumeCaseMatch {
        branches: Vec<CaseBranch>,
        branch_idx: usize,
        env: Env,
        tail: bool,
    },
    Handle {
        handler: HandlerFrame,
        saved_hint_len: usize,
        tail: bool,
    },
    ResumeHandleReturn {
        handler: HandlerFrame,
        saved_hint_len: usize,
        tail: bool,
    },
    PerformArgs {
        effect: Option<String>,
        op: String,
        evaluated: Vec<RuntimeVal>,
        remaining: VecDeque<Expr>,
        env: Env,
        tail: bool,
    },
    PerformForceHostArgs {
        effect: String,
        op: String,
        args: Vec<RuntimeVal>,
        idx: usize,
        tail: bool,
    },
    ResumeOpMatch {
        handler: HandlerFrame,
        saved_hint_len: usize,
        handle_tail: bool,
        captured_frames: Vec<Frame>,
        call_return_count: usize,
        captured_hints: Vec<String>,
        clauses: Vec<HandlerOpFrame>,
        clause_idx: usize,
        args: Vec<RuntimeVal>,
        arg_idx: usize,
        acc_bindings: BTreeMap<String, RuntimeVal>,
    },
    TailResumptiveResume {
        handler: HandlerFrame,
        handle_tail: bool,
        captured_frames: Vec<Frame>,
        call_return_count: usize,
        captured_hints: Vec<String>,
    },
    ForceTopResult,
}

enum MatchStep {
    Matched(BTreeMap<String, RuntimeVal>),
    Mismatch,
    NeedForce(Rc<RefCell<ThunkState>>),
}

struct Machine<'a> {
    program: &'a Program,
    config: &'a EvalConfig,
    host_handler: Option<&'a dyn HostEffectHandler>,
    stats: EvalStats,
    non_tail_depth: usize,
    kont: Vec<Frame>,
    target_type_hints: Vec<String>,
}

type EvalRes<T> = Result<T, Box<Diagnostic>>;

impl<'a> Machine<'a> {
    fn new(
        program: &'a Program,
        config: &'a EvalConfig,
        host_handler: Option<&'a dyn HostEffectHandler>,
    ) -> Self {
        Self {
            program,
            config,
            host_handler,
            stats: EvalStats::default(),
            non_tail_depth: 0,
            kont: Vec::new(),
            target_type_hints: Vec::new(),
        }
    }

    fn err(code: &'static str, msg: impl Into<String>) -> Box<Diagnostic> {
        Box::new(Diagnostic::error(
            DiagnosticCode::from_static(code),
            Span::new("<eval>", 1, 1, ByteRange::new(0, 0)),
            msg,
        ))
    }

    fn tick(&mut self) -> EvalRes<()> {
        self.stats.steps += 1;
        if self.stats.steps > self.config.step_limit {
            Err(Self::err("E04100", "evaluation step limit exceeded"))
        } else {
            Ok(())
        }
    }

    fn push_non_tail_call(&mut self) -> EvalRes<()> {
        self.non_tail_depth += 1;
        if self.non_tail_depth > self.stats.max_non_tail_depth {
            self.stats.max_non_tail_depth = self.non_tail_depth;
        }
        if self.non_tail_depth > self.config.max_non_tail_depth {
            Err(Self::err("E04101", "non-tail call depth limit exceeded"))
        } else {
            self.kont.push(Frame::CallReturn {
                saved_hint_len: self.target_type_hints.len(),
            });
            Ok(())
        }
    }

    fn run_function(&mut self, fn_def: Rc<FnDef>, args: Vec<RuntimeVal>) -> EvalRes<EvalResult> {
        if args.len() > fn_def.arity {
            return Err(Self::err("E02105", "too many arguments passed to function"));
        }
        if args.len() < fn_def.arity {
            let val = RuntimeVal::PartialFn { fn_def, args };
            return Ok(EvalResult {
                value: runtime_to_value(&val),
                stats: self.stats.clone(),
            });
        }

        self.non_tail_depth = 1;
        self.stats.max_non_tail_depth = 1;
        self.kont.push(Frame::ForceTopResult);

        let mut control = Control::InvokeFn {
            fn_def,
            args,
            tail: true,
        };

        loop {
            self.tick()?;
            control = match control {
                Control::Eval { expr, env, tail } => self.step_eval(expr, env, tail)?,
                Control::InvokeFn { fn_def, args, tail } => {
                    self.step_invoke_fn(fn_def, args, tail)?
                }
                Control::MatchEqs {
                    fn_def,
                    eq_idx,
                    args,
                    fn_env,
                    tail,
                } => self.step_match_eqs(fn_def, eq_idx, args, fn_env, tail)?,
                Control::MatchCase {
                    scrutinee,
                    branches,
                    branch_idx,
                    env,
                    tail,
                } => self.step_match_case(scrutinee, branches, branch_idx, env, tail)?,
                Control::ApplyVal { val, tail } => match self.kont.pop() {
                    None => {
                        return Ok(EvalResult {
                            value: runtime_to_value(&val),
                            stats: self.stats.clone(),
                        });
                    }
                    Some(frame) => match self.step_frame(frame, val, tail)? {
                        StepResult::Next(next) => next,
                        StepResult::Done(final_val) => {
                            return Ok(EvalResult {
                                value: runtime_to_value(&final_val),
                                stats: self.stats.clone(),
                            });
                        }
                    },
                },
            };
        }
    }

    fn force_or_continue(&mut self, val: RuntimeVal, tail: bool) -> EvalRes<Control> {
        if let RuntimeVal::Thunk(cell) = &val {
            let state = cell.borrow().clone();
            match state {
                ThunkState::Done(v) => return self.force_or_continue(v, tail),
                ThunkState::Busy => {
                    return Err(Self::err(
                        "E04102",
                        "cyclic evaluation detected in `where` or `lazy` thunk",
                    ));
                }
                ThunkState::Pending {
                    trace_name,
                    expr,
                    env,
                } => {
                    *cell.borrow_mut() = ThunkState::Busy;
                    if self.config.record_trace
                        && let Some(tname) = trace_name
                    {
                        self.stats.trace.push(tname);
                    }
                    self.kont.push(Frame::ForceThunk {
                        cell: Rc::clone(cell),
                        tail,
                    });
                    return Ok(Control::Eval {
                        expr,
                        env,
                        tail: true,
                    });
                }
            }
        }
        Ok(Control::ApplyVal { val, tail })
    }

    fn step_eval(&mut self, expr: Expr, env: Env, tail: bool) -> EvalRes<Control> {
        match expr {
            Expr::Unit => Ok(Control::ApplyVal {
                val: RuntimeVal::Unit,
                tail,
            }),
            Expr::Nat(n) => Ok(Control::ApplyVal {
                val: RuntimeVal::Nat(n),
                tail,
            }),
            Expr::Rat(r) => Ok(Control::ApplyVal {
                val: RuntimeVal::Rat(r),
                tail,
            }),
            Expr::Char(c) => Ok(Control::ApplyVal {
                val: RuntimeVal::Char(c),
                tail,
            }),
            Expr::String(s) => Ok(Control::ApplyVal {
                val: RuntimeVal::String(s),
                tail,
            }),
            Expr::Symbol(s) => Ok(Control::ApplyVal {
                val: RuntimeVal::Symbol(s),
                tail,
            }),
            Expr::Lazy(inner) => {
                let thunk = Rc::new(RefCell::new(ThunkState::Pending {
                    trace_name: None,
                    expr: inner.node,
                    env,
                }));
                Ok(Control::ApplyVal {
                    val: RuntimeVal::Thunk(thunk),
                    tail,
                })
            }
            Expr::Var(name) => {
                if let Some(val) = env.lookup(&name) {
                    if let RuntimeVal::PartialFn { fn_def, args } = &val
                        && fn_def.arity == 0
                        && args.is_empty()
                    {
                        if tail {
                            self.stats.tail_calls += 1;
                        } else {
                            self.push_non_tail_call()?;
                        }
                        return Ok(Control::InvokeFn {
                            fn_def: Rc::clone(fn_def),
                            args: Vec::new(),
                            tail: true,
                        });
                    }
                    Ok(Control::ApplyVal { val, tail })
                } else if let Some(fn_def) = self.program.functions.get(&name).cloned() {
                    if fn_def.arity == 0 {
                        if tail {
                            self.stats.tail_calls += 1;
                        } else {
                            self.push_non_tail_call()?;
                        }
                        Ok(Control::InvokeFn {
                            fn_def,
                            args: Vec::new(),
                            tail: true,
                        })
                    } else {
                        Ok(Control::ApplyVal {
                            val: RuntimeVal::PartialFn {
                                fn_def,
                                args: Vec::new(),
                            },
                            tail,
                        })
                    }
                } else if let Some(disp) = self.program.class_methods.get(&name) {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::PartialClassMethod {
                            name,
                            arity: disp.arity,
                            args: Vec::new(),
                        },
                        tail,
                    })
                } else if name == "show" || name == "eq" || name == "compare" || name == "not" {
                    let arity = if name == "show" || name == "not" {
                        1
                    } else {
                        2
                    };
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::BuiltinFn {
                            name,
                            arity,
                            args: Vec::new(),
                        },
                        tail,
                    })
                } else {
                    Err(Self::err("E02102", format!("unbound identifier `{name}`")))
                }
            }
            Expr::Con(name) => {
                if name == "True" {
                    return Ok(Control::ApplyVal {
                        val: RuntimeVal::Bool(true),
                        tail,
                    });
                }
                if name == "False" {
                    return Ok(Control::ApplyVal {
                        val: RuntimeVal::Bool(false),
                        tail,
                    });
                }
                let Some(cdef) = self.program.ctors.get(&name) else {
                    return Err(Self::err("E02102", format!("unbound constructor `{name}`")));
                };
                let val = if cdef.arity == 0 {
                    RuntimeVal::Data {
                        type_name: cdef.type_name.clone(),
                        ctor_name: cdef.ctor_name.clone(),
                        fields: Vec::new(),
                        field_names: cdef.field_names.clone(),
                    }
                } else {
                    RuntimeVal::PartialCtor {
                        type_name: cdef.type_name.clone(),
                        ctor_name: cdef.ctor_name.clone(),
                        arity: cdef.arity,
                        field_names: cdef.field_names.clone(),
                        args: Vec::new(),
                    }
                };
                Ok(Control::ApplyVal { val, tail })
            }
            Expr::Neg(inner) => {
                self.kont.push(Frame::UnaryNeg);
                Ok(Control::Eval {
                    expr: inner.node,
                    env,
                    tail: false,
                })
            }
            Expr::BinOp { op, lhs, rhs } => match op {
                BinOp::And => {
                    self.kont.push(Frame::ShortCircuit {
                        is_or: false,
                        rhs: rhs.node,
                        env: env.clone(),
                        tail,
                    });
                    Ok(Control::Eval {
                        expr: lhs.node,
                        env,
                        tail: false,
                    })
                }
                BinOp::Or => {
                    self.kont.push(Frame::ShortCircuit {
                        is_or: true,
                        rhs: rhs.node,
                        env: env.clone(),
                        tail,
                    });
                    Ok(Control::Eval {
                        expr: lhs.node,
                        env,
                        tail: false,
                    })
                }
                _ => {
                    self.kont.push(Frame::BinOpLhs {
                        op,
                        rhs: rhs.node,
                        env: env.clone(),
                    });
                    Ok(Control::Eval {
                        expr: lhs.node,
                        env,
                        tail: false,
                    })
                }
            },
            Expr::Ternary {
                cond,
                then_br,
                else_br,
            } => {
                self.kont.push(Frame::TernaryCond {
                    then_br: then_br.node,
                    else_br: else_br.node,
                    env: env.clone(),
                    tail,
                });
                Ok(Control::Eval {
                    expr: cond.node,
                    env,
                    tail: false,
                })
            }
            Expr::App(_, _) => {
                let mut spine = Vec::new();
                let mut cur = expr;
                while let Expr::App(f, a) = cur {
                    spine.push(a.node);
                    cur = f.node;
                }
                spine.reverse();
                self.kont.push(Frame::AppHead {
                    args: spine,
                    env: env.clone(),
                    tail,
                });
                Ok(Control::Eval {
                    expr: cur,
                    env,
                    tail: false,
                })
            }
            Expr::Tuple(elems) => {
                let mut q: VecDeque<Expr> = elems.into_iter().map(|e| e.node).collect();
                if let Some(first) = q.pop_front() {
                    self.kont.push(Frame::MakeTuple {
                        done: Vec::new(),
                        remaining: q,
                        env: env.clone(),
                    });
                    Ok(Control::Eval {
                        expr: first,
                        env,
                        tail: false,
                    })
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Unit,
                        tail,
                    })
                }
            }
            Expr::List(elems) => {
                let mut q: VecDeque<Expr> = elems.into_iter().map(|e| e.node).collect();
                if let Some(first) = q.pop_front() {
                    self.kont.push(Frame::MakeList {
                        done: Vec::new(),
                        remaining: q,
                        env: env.clone(),
                    });
                    Ok(Control::Eval {
                        expr: first,
                        env,
                        tail: false,
                    })
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::List(Rc::new(ListCell::Nil)),
                        tail,
                    })
                }
            }
            Expr::Record { name, fields } => {
                let mut q: VecDeque<(String, Expr)> =
                    fields.into_iter().map(|(k, v)| (k, v.node)).collect();
                if let Some((fname, fexpr)) = q.pop_front() {
                    self.kont.push(Frame::MakeRecord {
                        ctor_name: name,
                        current_field: fname,
                        done: Vec::new(),
                        remaining: q,
                        env: env.clone(),
                    });
                    Ok(Control::Eval {
                        expr: fexpr,
                        env,
                        tail: false,
                    })
                } else {
                    Err(Self::err("E01011", "empty record literal"))
                }
            }
            Expr::FieldAccess { target, field } => {
                self.kont.push(Frame::FieldAccess { field });
                Ok(Control::Eval {
                    expr: target.node,
                    env,
                    tail: false,
                })
            }
            Expr::Case {
                scrutinee,
                branches,
            } => {
                self.kont.push(Frame::CaseScrutinee {
                    branches: branches.into_iter().map(|b| b.node).collect(),
                    env: env.clone(),
                    tail,
                });
                Ok(Control::Eval {
                    expr: scrutinee.node,
                    env,
                    tail: false,
                })
            }
            Expr::Assume { cond, body } => match self.config.assume_mode {
                AssumeMode::Trust => Ok(Control::Eval {
                    expr: body.node,
                    env,
                    tail,
                }),
                AssumeMode::Check => {
                    self.kont.push(Frame::AssumeCond {
                        body: body.node,
                        env: env.clone(),
                        tail,
                    });
                    Ok(Control::Eval {
                        expr: cond.node,
                        env,
                        tail: false,
                    })
                }
            },
            Expr::Perform { effect, op, args } => {
                let mut expr_args: VecDeque<Expr> = args.into_iter().map(|a| a.node).collect();
                if let Some(first) = expr_args.pop_front() {
                    self.kont.push(Frame::PerformArgs {
                        effect,
                        op,
                        evaluated: Vec::new(),
                        remaining: expr_args,
                        env: env.clone(),
                        tail,
                    });
                    Ok(Control::Eval {
                        expr: first,
                        env,
                        tail: false,
                    })
                } else {
                    self.dispatch_perform(effect, op, Vec::new(), tail)
                }
            }
            Expr::Handle {
                body,
                return_clauses,
                op_clauses,
            } => {
                if return_clauses.len() > 1 {
                    return Err(Self::err(
                        "E04005",
                        "multiple `return` clauses in `handle` block",
                    ));
                }
                let op_frames = self.build_handler_op_frames(op_clauses)?;
                let handler = HandlerFrame {
                    return_clause: return_clauses.into_iter().next().map(|r| r.node),
                    op_clauses: op_frames,
                    env: env.clone(),
                };
                self.kont.push(Frame::Handle {
                    handler,
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                Ok(Control::Eval {
                    expr: body.node,
                    env,
                    tail: true,
                })
            }
            Expr::Resume => {
                let Some(val) = env.lookup("__resume") else {
                    return Err(Self::err(
                        "E04007",
                        "`resume` used outside a handler operation clause",
                    ));
                };
                Ok(Control::ApplyVal { val, tail })
            }
            Expr::Qualified(segs) => Err(Self::err(
                "E01013",
                format!("unsupported qualified symbol `{}`", segs.join(".")),
            )),
        }
    }

    fn resolve_effect_name(&self, explicit: Option<String>, op: &str) -> Option<String> {
        if explicit.is_some() {
            return explicit;
        }
        let candidates = self.program.op_to_effect.get(op)?;
        if candidates.len() == 1 {
            Some(candidates[0].clone())
        } else {
            None
        }
    }

    fn build_handler_op_frames(
        &self,
        op_clauses: Vec<crate::syntax::Spanned<HandleOpClause>>,
    ) -> EvalRes<Vec<HandlerOpFrame>> {
        let mut out = Vec::with_capacity(op_clauses.len());
        for oc in op_clauses {
            let oc = oc.node;
            let resolved = self.resolve_effect_name(oc.effect, &oc.op);
            if let Some(ref eff_name) = resolved
                && is_protected_host_effect(eff_name)
            {
                return Err(Self::err(
                    "E04006",
                    format!("cannot handle protected host effect `{eff_name}`"),
                ));
            }
            out.push(HandlerOpFrame {
                effect: resolved,
                op: oc.op,
                params: oc.params.into_iter().map(|p| p.node).collect(),
                body: oc.body.node,
            });
        }
        Ok(out)
    }

    fn invoke_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        let Some(host) = self.host_handler else {
            return Err(Self::err(
                "E04001",
                format!("unhandled host effect `{effect}.{op}`"),
            ));
        };
        let host_args: Vec<Value> = args.iter().map(runtime_to_value).collect();
        let ret = host
            .handle_host_effect(effect, op, &host_args)
            .map_err(Box::new)?;
        Ok(Control::ApplyVal {
            val: value_to_runtime(ret),
            tail,
        })
    }

    fn dispatch_perform(
        &mut self,
        effect: Option<String>,
        op: String,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        let resolved_effect = self.resolve_effect_name(effect, &op);
        if let Some(ref eff_name) = resolved_effect
            && is_protected_host_effect(eff_name)
        {
            if let Some(thunk_idx) = args.iter().position(|a| matches!(a, RuntimeVal::Thunk(_))) {
                let thunk = args[thunk_idx].clone();
                self.kont.push(Frame::PerformForceHostArgs {
                    effect: eff_name.clone(),
                    op,
                    args,
                    idx: thunk_idx,
                    tail,
                });
                return self.force_or_continue(thunk, false);
            }
            return self.invoke_host_effect(eff_name, &op, args, tail);
        }

        let Some(handler_idx) = self.kont.iter().rposition(|frame| match frame {
            Frame::Handle { handler, .. } => handler.matches_op(resolved_effect.as_deref(), &op),
            _ => false,
        }) else {
            let label = match resolved_effect {
                Some(e) => format!("{e}.{op}"),
                None => op,
            };
            return Err(Self::err(
                "E04001",
                format!("unhandled effect operation `{label}`"),
            ));
        };

        let captured_frames: Vec<Frame> = self.kont.drain(handler_idx + 1..).collect();
        let Some(Frame::Handle {
            handler,
            saved_hint_len,
            tail: handle_tail,
        }) = self.kont.pop()
        else {
            unreachable!("handler_idx pointed to Frame::Handle");
        };

        let call_return_count = captured_frames
            .iter()
            .filter(|f| matches!(f, Frame::CallReturn { .. }))
            .count();
        self.non_tail_depth = self.non_tail_depth.saturating_sub(call_return_count);
        let captured_hints = if saved_hint_len <= self.target_type_hints.len() {
            self.target_type_hints.split_off(saved_hint_len)
        } else {
            Vec::new()
        };

        let clauses: Vec<HandlerOpFrame> = handler
            .op_clauses
            .iter()
            .filter(|oc| {
                oc.op == op
                    && match (resolved_effect.as_deref(), oc.effect.as_deref()) {
                        (Some(e1), Some(e2)) => e1 == e2,
                        (None, _) | (_, None) => true,
                    }
            })
            .cloned()
            .collect();

        self.step_match_op_clauses(
            handler,
            saved_hint_len,
            handle_tail,
            captured_frames,
            call_return_count,
            captured_hints,
            clauses,
            0,
            args,
            0,
            BTreeMap::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn step_match_op_clauses(
        &mut self,
        handler: HandlerFrame,
        saved_hint_len: usize,
        handle_tail: bool,
        captured_frames: Vec<Frame>,
        call_return_count: usize,
        captured_hints: Vec<String>,
        clauses: Vec<HandlerOpFrame>,
        mut clause_idx: usize,
        args: Vec<RuntimeVal>,
        mut arg_idx: usize,
        mut acc_bindings: BTreeMap<String, RuntimeVal>,
    ) -> EvalRes<Control> {
        while clause_idx < clauses.len() {
            let clause = &clauses[clause_idx];
            if clause.params.len() != args.len() {
                clause_idx += 1;
                arg_idx = 0;
                acc_bindings.clear();
                continue;
            }
            let mut matched = true;
            while arg_idx < args.len() {
                match try_match_pattern(&clause.params[arg_idx], &args[arg_idx]) {
                    MatchStep::Matched(b) => {
                        acc_bindings.extend(b);
                        arg_idx += 1;
                    }
                    MatchStep::Mismatch => {
                        matched = false;
                        break;
                    }
                    MatchStep::NeedForce(cell) => {
                        self.kont.push(Frame::ResumeOpMatch {
                            handler,
                            saved_hint_len,
                            handle_tail,
                            captured_frames,
                            call_return_count,
                            captured_hints,
                            clauses,
                            clause_idx,
                            args,
                            arg_idx,
                            acc_bindings,
                        });
                        return self.force_or_continue(RuntimeVal::Thunk(cell), false);
                    }
                }
            }
            if matched {
                let body = clause.body.clone();
                let kind = classify_handler_clause(&body);
                if matches!(kind, HandlerKind::TailResumptive)
                    && let Expr::App(ref callee, ref resume_arg) = body
                    && matches!(callee.node, Expr::Resume)
                {
                    let clause_env = Env::scope(acc_bindings, Some(handler.env.clone()));
                    let resume_arg_expr = resume_arg.node.clone();
                    self.kont.push(Frame::TailResumptiveResume {
                        handler,
                        handle_tail,
                        captured_frames,
                        call_return_count,
                        captured_hints,
                    });
                    return Ok(Control::Eval {
                        expr: resume_arg_expr,
                        env: clause_env,
                        tail: false,
                    });
                }

                if !matches!(kind, HandlerKind::Abortive) {
                    let cont = Rc::new(CapturedCont {
                        handler: handler.clone(),
                        handle_tail,
                        frames: captured_frames,
                        call_return_count,
                        hints: captured_hints,
                    });
                    acc_bindings.insert("__resume".to_owned(), RuntimeVal::Continuation(cont));
                }
                let clause_env = Env::scope(acc_bindings, Some(handler.env.clone()));
                return Ok(Control::Eval {
                    expr: body,
                    env: clause_env,
                    tail: handle_tail,
                });
            }
            clause_idx += 1;
            arg_idx = 0;
            acc_bindings.clear();
        }
        Err(Self::err(
            "E04105",
            "non-exhaustive pattern match in effect handler clause",
        ))
    }

    fn finish_handle_return(
        &mut self,
        handler: HandlerFrame,
        saved_hint_len: usize,
        handle_tail: bool,
        val: RuntimeVal,
    ) -> EvalRes<Control> {
        self.target_type_hints.truncate(saved_hint_len);
        let Some(ret_clause) = handler.return_clause.clone() else {
            return Ok(Control::ApplyVal {
                val,
                tail: handle_tail,
            });
        };
        match try_match_pattern(&ret_clause.pat.node, &val) {
            MatchStep::Matched(bindings) => {
                let ret_env = Env::scope(bindings, Some(handler.env));
                Ok(Control::Eval {
                    expr: ret_clause.body.node,
                    env: ret_env,
                    tail: handle_tail,
                })
            }
            MatchStep::Mismatch => Err(Self::err(
                "E04105",
                "non-exhaustive pattern match in `handle` return clause",
            )),
            MatchStep::NeedForce(cell) => {
                self.kont.push(Frame::ResumeHandleReturn {
                    handler,
                    saved_hint_len,
                    tail: handle_tail,
                });
                self.force_or_continue(RuntimeVal::Thunk(cell), false)
            }
        }
    }

    fn resume_captured_cont(
        &mut self,
        cont: &CapturedCont,
        val: RuntimeVal,
        tail: bool,
        extra_args: Vec<RuntimeVal>,
    ) -> EvalRes<Control> {
        let handle_tail = if !extra_args.is_empty() {
            self.kont.push(Frame::ApplyExcess {
                extra: extra_args,
                tail,
            });
            self.push_non_tail_call()?;
            true
        } else if tail {
            cont.handle_tail
        } else {
            self.push_non_tail_call()?;
            true
        };
        self.kont.push(Frame::Handle {
            handler: cont.handler.clone(),
            saved_hint_len: self.target_type_hints.len(),
            tail: handle_tail,
        });
        self.target_type_hints.extend(cont.hints.iter().cloned());
        if cont.call_return_count > 0 {
            self.non_tail_depth += cont.call_return_count;
            if self.non_tail_depth > self.stats.max_non_tail_depth {
                self.stats.max_non_tail_depth = self.non_tail_depth;
            }
            if self.non_tail_depth > self.config.max_non_tail_depth {
                return Err(Self::err("E04101", "non-tail call depth limit exceeded"));
            }
        }
        self.kont.extend(cont.frames.iter().cloned());
        Ok(Control::ApplyVal { val, tail: true })
    }

    fn step_invoke_fn(
        &mut self,
        fn_def: Rc<FnDef>,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        if self.config.record_trace {
            self.stats.trace.push(format!("call:{}", fn_def.name));
        }
        if let Some(ref rt) = fn_def.return_type
            && let Some(head_name) = type_expr_head_name(rt)
        {
            self.target_type_hints.push(head_name);
        }
        let base_env = fn_def
            .captured_env
            .clone()
            .unwrap_or_else(|| self.program.top_env());
        let fn_env = self.build_where_env(&fn_def, base_env);
        Ok(Control::MatchEqs {
            fn_def,
            eq_idx: 0,
            args,
            fn_env,
            tail,
        })
    }

    fn build_where_env(&self, fn_def: &FnDef, base_env: Env) -> Env {
        let Some(last_eq) = fn_def.equations.last() else {
            return base_env;
        };
        if last_eq.where_clauses.is_empty() {
            return base_env;
        }
        let where_map = Rc::new(RefCell::new(BTreeMap::new()));
        let where_env = Env::where_frame(Rc::clone(&where_map), Some(base_env));

        let mut where_eqs: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
        for wc in &last_eq.where_clauses {
            for item in &wc.node {
                if let WhereItem::Eq(weq) = &item.node {
                    where_eqs
                        .entry(weq.name.clone())
                        .or_default()
                        .push(weq.clone());
                }
            }
        }

        let mut map_ref = where_map.borrow_mut();
        for (wname, weqs) in where_eqs {
            let arity = weqs.first().map_or(0, |e| e.params.len());
            if arity == 0
                && weqs.len() == 1
                && let EqBody::Simple(body_expr) = &weqs[0].body
            {
                let thunk = Rc::new(RefCell::new(ThunkState::Pending {
                    trace_name: Some(format!("thunk:{wname}")),
                    expr: body_expr.node.clone(),
                    env: where_env.clone(),
                }));
                map_ref.insert(wname, RuntimeVal::Thunk(thunk));
            } else {
                let mut lazy_params = vec![false; arity];
                for eq in &weqs {
                    for (i, p) in eq.params.iter().enumerate() {
                        if matches!(p.node, Pattern::Lazy(_)) {
                            lazy_params[i] = true;
                        }
                    }
                }
                let local_def = Rc::new(FnDef {
                    name: wname.clone(),
                    arity,
                    lazy_params,
                    return_type: None,
                    equations: weqs,
                    captured_env: Some(where_env.clone()),
                });
                map_ref.insert(
                    wname,
                    RuntimeVal::PartialFn {
                        fn_def: local_def,
                        args: Vec::new(),
                    },
                );
            }
        }
        drop(map_ref);
        where_env
    }

    fn step_match_eqs(
        &mut self,
        fn_def: Rc<FnDef>,
        eq_idx: usize,
        args: Vec<RuntimeVal>,
        fn_env: Env,
        tail: bool,
    ) -> EvalRes<Control> {
        if eq_idx >= fn_def.equations.len() {
            return Err(Self::err(
                "E04105",
                format!("non-exhaustive pattern match in `{}`", fn_def.name),
            ));
        }
        let eq = &fn_def.equations[eq_idx];
        let mut combined_bindings = BTreeMap::new();
        for (arg_idx, (pat, val)) in eq.params.iter().zip(args.iter()).enumerate() {
            match try_match_pattern(&pat.node, val) {
                MatchStep::Matched(b) => combined_bindings.extend(b),
                MatchStep::Mismatch => {
                    return Ok(Control::MatchEqs {
                        fn_def,
                        eq_idx: eq_idx + 1,
                        args,
                        fn_env,
                        tail,
                    });
                }
                MatchStep::NeedForce(cell) => {
                    self.kont.push(Frame::ResumeEqMatch {
                        fn_def,
                        eq_idx,
                        args,
                        arg_idx,
                        fn_env,
                        tail,
                    });
                    return self.force_or_continue(RuntimeVal::Thunk(cell), false);
                }
            }
        }

        let body_env = Env::scope(combined_bindings, Some(fn_env.clone()));
        match &eq.body {
            EqBody::Simple(e) => Ok(Control::Eval {
                expr: e.node.clone(),
                env: body_env,
                tail,
            }),
            EqBody::Guarded(guards) => self.eval_guard_at(
                guards.iter().map(|g| g.node.clone()).collect(),
                0,
                body_env,
                Some((fn_def, eq_idx, args, fn_env)),
                None,
                tail,
            ),
        }
    }

    fn step_match_case(
        &mut self,
        scrutinee: RuntimeVal,
        branches: Vec<CaseBranch>,
        branch_idx: usize,
        env: Env,
        tail: bool,
    ) -> EvalRes<Control> {
        if branch_idx >= branches.len() {
            return Err(Self::err(
                "E04105",
                "non-exhaustive pattern match in `case` expression",
            ));
        }
        match try_match_pattern(&branches[branch_idx].pat.node, &scrutinee) {
            MatchStep::Matched(bindings) => {
                let branch_env = Env::scope(bindings, Some(env.clone()));
                match &branches[branch_idx].body {
                    EqBody::Simple(e) => Ok(Control::Eval {
                        expr: e.node.clone(),
                        env: branch_env,
                        tail,
                    }),
                    EqBody::Guarded(guards) => self.eval_guard_at(
                        guards.iter().map(|g| g.node.clone()).collect(),
                        0,
                        branch_env,
                        None,
                        Some((scrutinee, branches, branch_idx, env)),
                        tail,
                    ),
                }
            }
            MatchStep::Mismatch => Ok(Control::MatchCase {
                scrutinee,
                branches,
                branch_idx: branch_idx + 1,
                env,
                tail,
            }),
            MatchStep::NeedForce(cell) => {
                self.kont.push(Frame::ResumeCaseMatch {
                    branches,
                    branch_idx,
                    env,
                    tail,
                });
                self.force_or_continue(RuntimeVal::Thunk(cell), false)
            }
        }
    }

    fn eval_guard_at(
        &mut self,
        guards: Vec<GuardBranch>,
        guard_idx: usize,
        pat_env: Env,
        fallback_eq: Option<(Rc<FnDef>, usize, Vec<RuntimeVal>, Env)>,
        fallback_case: Option<(RuntimeVal, Vec<CaseBranch>, usize, Env)>,
        tail: bool,
    ) -> EvalRes<Control> {
        if guard_idx >= guards.len() {
            if let Some((fn_def, eq_idx, args, fn_env)) = fallback_eq {
                return Ok(Control::MatchEqs {
                    fn_def,
                    eq_idx: eq_idx + 1,
                    args,
                    fn_env,
                    tail,
                });
            }
            if let Some((scrutinee, branches, branch_idx, env)) = fallback_case {
                return Ok(Control::MatchCase {
                    scrutinee,
                    branches,
                    branch_idx: branch_idx + 1,
                    env,
                    tail,
                });
            }
            return Err(Self::err("E04105", "guard chain exhausted"));
        }

        let g = &guards[guard_idx];
        match &g.cond.node {
            GuardCond::Otherwise => Ok(Control::Eval {
                expr: g.body.node.clone(),
                env: pat_env,
                tail,
            }),
            GuardCond::Expr(cond_e) => {
                let cond_expr = cond_e.node.clone();
                self.kont.push(Frame::GuardCond {
                    guards,
                    guard_idx,
                    pat_env: pat_env.clone(),
                    fallback_eq,
                    fallback_case,
                    tail,
                });
                Ok(Control::Eval {
                    expr: cond_expr,
                    env: pat_env,
                    tail: false,
                })
            }
        }
    }

    fn step_frame(&mut self, frame: Frame, val: RuntimeVal, tail: bool) -> EvalRes<StepResult> {
        match frame {
            Frame::ForceTopResult => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::ForceTopResult);
                    return Ok(StepResult::Next(self.force_or_continue(val, true)?));
                }
                Ok(StepResult::Done(val))
            }
            Frame::CallReturn { saved_hint_len } => {
                self.non_tail_depth = self.non_tail_depth.saturating_sub(1);
                self.target_type_hints.truncate(saved_hint_len);
                Ok(StepResult::Next(Control::ApplyVal { val, tail }))
            }
            Frame::ForceThunk {
                cell,
                tail: outer_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::ForceThunk {
                        cell,
                        tail: outer_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, true)?));
                }
                *cell.borrow_mut() = ThunkState::Done(val.clone());
                Ok(StepResult::Next(Control::ApplyVal {
                    val,
                    tail: outer_tail,
                }))
            }
            Frame::UnaryNeg => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::UnaryNeg);
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let negated = match val {
                    RuntimeVal::Nat(n) => RuntimeVal::Int(BigInt::from_nat(n).negate()),
                    RuntimeVal::Int(i) => RuntimeVal::Int(i.negate()),
                    RuntimeVal::Rat(r) => RuntimeVal::Rat(r.negate()),
                    _ => return Err(Self::err("E02101", "unary `-` requires numeric operand")),
                };
                Ok(StepResult::Next(Control::ApplyVal { val: negated, tail }))
            }
            Frame::BinOpLhs { op, rhs, env } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::BinOpLhs { op, rhs, env });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                self.kont.push(Frame::BinOpRhs { op, lhs: val });
                Ok(StepResult::Next(Control::Eval {
                    expr: rhs,
                    env,
                    tail: false,
                }))
            }
            Frame::BinOpRhs { op, lhs } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::BinOpRhs { op, lhs });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let res = eval_binop(op, lhs, val, &self.program.ctor_order)?;
                Ok(StepResult::Next(Control::ApplyVal { val: res, tail }))
            }
            Frame::ShortCircuit {
                is_or,
                rhs,
                env,
                tail: sc_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::ShortCircuit {
                        is_or,
                        rhs,
                        env,
                        tail: sc_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let RuntimeVal::Bool(b) = val else {
                    return Err(Self::err("E02101", "logical operator requires `Bool`"));
                };
                if is_or && b {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Bool(true),
                        tail: sc_tail,
                    }))
                } else if !is_or && !b {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Bool(false),
                        tail: sc_tail,
                    }))
                } else {
                    Ok(StepResult::Next(Control::Eval {
                        expr: rhs,
                        env,
                        tail: sc_tail,
                    }))
                }
            }
            Frame::TernaryCond {
                then_br,
                else_br,
                env,
                tail: tern_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::TernaryCond {
                        then_br,
                        else_br,
                        env,
                        tail: tern_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let RuntimeVal::Bool(b) = val else {
                    return Err(Self::err("E02101", "ternary condition must be `Bool`"));
                };
                Ok(StepResult::Next(Control::Eval {
                    expr: if b { then_br } else { else_br },
                    env,
                    tail: tern_tail,
                }))
            }
            Frame::AppHead {
                args,
                env,
                tail: app_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::AppHead {
                        args,
                        env,
                        tail: app_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let mut remaining = VecDeque::with_capacity(args.len());
                let lazy_flags: Vec<bool> = match &val {
                    RuntimeVal::PartialFn { fn_def, args: prev } => (0..args.len())
                        .map(|i| {
                            fn_def
                                .lazy_params
                                .get(prev.len() + i)
                                .copied()
                                .unwrap_or(false)
                        })
                        .collect(),
                    _ => vec![false; args.len()],
                };
                for (expr, is_lazy) in args.into_iter().zip(lazy_flags) {
                    remaining.push_back((expr, is_lazy));
                }
                self.advance_app_args(val, Vec::new(), remaining, env, app_tail)
            }
            Frame::AppArg {
                callee,
                mut evaluated,
                remaining,
                env,
                tail: app_tail,
            } => {
                evaluated.push(val);
                self.advance_app_args(callee, evaluated, remaining, env, app_tail)
            }
            Frame::ApplyExcess {
                extra,
                tail: ex_tail,
            } => self.apply_saturated(val, extra, ex_tail),
            Frame::MakeTuple {
                mut done,
                mut remaining,
                env,
            } => {
                done.push(val);
                if let Some(next_expr) = remaining.pop_front() {
                    self.kont.push(Frame::MakeTuple {
                        done,
                        remaining,
                        env: env.clone(),
                    });
                    Ok(StepResult::Next(Control::Eval {
                        expr: next_expr,
                        env,
                        tail: false,
                    }))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Tuple(done),
                        tail,
                    }))
                }
            }
            Frame::MakeList {
                mut done,
                mut remaining,
                env,
            } => {
                done.push(val);
                if let Some(next_expr) = remaining.pop_front() {
                    self.kont.push(Frame::MakeList {
                        done,
                        remaining,
                        env: env.clone(),
                    });
                    Ok(StepResult::Next(Control::Eval {
                        expr: next_expr,
                        env,
                        tail: false,
                    }))
                } else {
                    let mut acc = Rc::new(ListCell::Nil);
                    for item in done.into_iter().rev() {
                        acc = Rc::new(ListCell::Cons(item, acc));
                    }
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::List(acc),
                        tail,
                    }))
                }
            }
            Frame::MakeRecord {
                ctor_name,
                current_field,
                mut done,
                mut remaining,
                env,
            } => {
                done.push((current_field, val));
                if let Some((next_field, next_expr)) = remaining.pop_front() {
                    self.kont.push(Frame::MakeRecord {
                        ctor_name,
                        current_field: next_field,
                        done,
                        remaining,
                        env: env.clone(),
                    });
                    Ok(StepResult::Next(Control::Eval {
                        expr: next_expr,
                        env,
                        tail: false,
                    }))
                } else {
                    let Some(cdef) = self.program.ctors.get(&ctor_name) else {
                        return Err(Self::err(
                            "E02102",
                            format!("unbound record constructor `{ctor_name}`"),
                        ));
                    };
                    let Some(ordered_names) = &cdef.field_names else {
                        return Err(Self::err(
                            "E02108",
                            format!("constructor `{ctor_name}` is not a record"),
                        ));
                    };
                    let mut ordered_vals = Vec::with_capacity(ordered_names.len());
                    for req in ordered_names {
                        let Some((_, v)) = done.iter().find(|(k, _)| k == req) else {
                            return Err(Self::err(
                                "E02108",
                                format!("missing field `{req}` in record `{ctor_name}`"),
                            ));
                        };
                        ordered_vals.push(v.clone());
                    }
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name: cdef.type_name.clone(),
                            ctor_name,
                            fields: ordered_vals,
                            field_names: Some(ordered_names.clone()),
                        },
                        tail,
                    }))
                }
            }
            Frame::FieldAccess { field } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::FieldAccess { field });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                if let RuntimeVal::Data {
                    fields,
                    field_names: Some(names),
                    ..
                } = val
                    && let Some(idx) = names.iter().position(|n| n == &field)
                {
                    let extracted = fields[idx].clone();
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: extracted,
                        tail,
                    }));
                }
                Err(Self::err(
                    "E02108",
                    format!("field `{field}` not found on value"),
                ))
            }
            Frame::CaseScrutinee {
                branches,
                env,
                tail: case_tail,
            } => Ok(StepResult::Next(Control::MatchCase {
                scrutinee: val,
                branches,
                branch_idx: 0,
                env,
                tail: case_tail,
            })),
            Frame::GuardCond {
                guards,
                guard_idx,
                pat_env,
                fallback_eq,
                fallback_case,
                tail: guard_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::GuardCond {
                        guards,
                        guard_idx,
                        pat_env,
                        fallback_eq,
                        fallback_case,
                        tail: guard_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let RuntimeVal::Bool(b) = val else {
                    return Err(Self::err(
                        "E02101",
                        "guard condition must evaluate to `Bool`",
                    ));
                };
                if b {
                    Ok(StepResult::Next(Control::Eval {
                        expr: guards[guard_idx].body.node.clone(),
                        env: pat_env,
                        tail: guard_tail,
                    }))
                } else {
                    Ok(StepResult::Next(self.eval_guard_at(
                        guards,
                        guard_idx + 1,
                        pat_env,
                        fallback_eq,
                        fallback_case,
                        guard_tail,
                    )?))
                }
            }
            Frame::AssumeCond {
                body,
                env,
                tail: assume_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::AssumeCond {
                        body,
                        env,
                        tail: assume_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                match val {
                    RuntimeVal::Bool(true) => Ok(StepResult::Next(Control::Eval {
                        expr: body,
                        env,
                        tail: assume_tail,
                    })),
                    RuntimeVal::Bool(false) => Err(Self::err(
                        "E04106",
                        "runtime `assume` predicate evaluated to `False`",
                    )),
                    _ => Err(Self::err(
                        "E02101",
                        "`assume` predicate must evaluate to `Bool`",
                    )),
                }
            }
            Frame::ResumeEqMatch {
                fn_def,
                eq_idx,
                mut args,
                arg_idx,
                fn_env,
                tail: eq_tail,
            } => {
                args[arg_idx] = val;
                Ok(StepResult::Next(Control::MatchEqs {
                    fn_def,
                    eq_idx,
                    args,
                    fn_env,
                    tail: eq_tail,
                }))
            }
            Frame::ResumeCaseMatch {
                branches,
                branch_idx,
                env,
                tail: case_tail,
            } => Ok(StepResult::Next(Control::MatchCase {
                scrutinee: val,
                branches,
                branch_idx,
                env,
                tail: case_tail,
            })),
            Frame::Handle {
                handler,
                saved_hint_len,
                tail: handle_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::Handle {
                        handler,
                        saved_hint_len,
                        tail: handle_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, true)?));
                }
                Ok(StepResult::Next(self.finish_handle_return(
                    handler,
                    saved_hint_len,
                    handle_tail,
                    val,
                )?))
            }
            Frame::ResumeHandleReturn {
                handler,
                saved_hint_len,
                tail: handle_tail,
            } => Ok(StepResult::Next(self.finish_handle_return(
                handler,
                saved_hint_len,
                handle_tail,
                val,
            )?)),
            Frame::PerformArgs {
                effect,
                op,
                mut evaluated,
                mut remaining,
                env,
                tail: perf_tail,
            } => {
                evaluated.push(val);
                if let Some(next_expr) = remaining.pop_front() {
                    self.kont.push(Frame::PerformArgs {
                        effect,
                        op,
                        evaluated,
                        remaining,
                        env: env.clone(),
                        tail: perf_tail,
                    });
                    Ok(StepResult::Next(Control::Eval {
                        expr: next_expr,
                        env,
                        tail: false,
                    }))
                } else {
                    Ok(StepResult::Next(
                        self.dispatch_perform(effect, op, evaluated, perf_tail)?,
                    ))
                }
            }
            Frame::PerformForceHostArgs {
                effect,
                op,
                mut args,
                idx,
                tail: perf_tail,
            } => {
                args[idx] = val;
                if let Some(next_idx) = args
                    .iter()
                    .enumerate()
                    .skip(idx + 1)
                    .find_map(|(i, a)| matches!(a, RuntimeVal::Thunk(_)).then_some(i))
                {
                    let thunk = args[next_idx].clone();
                    self.kont.push(Frame::PerformForceHostArgs {
                        effect,
                        op,
                        args,
                        idx: next_idx,
                        tail: perf_tail,
                    });
                    Ok(StepResult::Next(self.force_or_continue(thunk, false)?))
                } else {
                    Ok(StepResult::Next(
                        self.invoke_host_effect(&effect, &op, args, perf_tail)?,
                    ))
                }
            }
            Frame::ResumeOpMatch {
                handler,
                saved_hint_len,
                handle_tail,
                captured_frames,
                call_return_count,
                captured_hints,
                clauses,
                clause_idx,
                mut args,
                arg_idx,
                acc_bindings,
            } => {
                args[arg_idx] = val;
                Ok(StepResult::Next(self.step_match_op_clauses(
                    handler,
                    saved_hint_len,
                    handle_tail,
                    captured_frames,
                    call_return_count,
                    captured_hints,
                    clauses,
                    clause_idx,
                    args,
                    arg_idx,
                    acc_bindings,
                )?))
            }
            Frame::TailResumptiveResume {
                handler,
                handle_tail,
                captured_frames,
                call_return_count,
                captured_hints,
            } => {
                let cont = CapturedCont {
                    handler,
                    handle_tail,
                    frames: captured_frames,
                    call_return_count,
                    hints: captured_hints,
                };
                Ok(StepResult::Next(self.resume_captured_cont(
                    &cont,
                    val,
                    true,
                    Vec::new(),
                )?))
            }
        }
    }

    fn advance_app_args(
        &mut self,
        callee: RuntimeVal,
        mut evaluated: Vec<RuntimeVal>,
        mut remaining: VecDeque<(Expr, bool)>,
        env: Env,
        tail: bool,
    ) -> EvalRes<StepResult> {
        while let Some((arg_expr, is_lazy)) = remaining.pop_front() {
            if is_lazy {
                let thunk = Rc::new(RefCell::new(ThunkState::Pending {
                    trace_name: None,
                    expr: arg_expr,
                    env: env.clone(),
                }));
                evaluated.push(RuntimeVal::Thunk(thunk));
            } else {
                self.kont.push(Frame::AppArg {
                    callee,
                    evaluated,
                    remaining,
                    env: env.clone(),
                    tail,
                });
                return Ok(StepResult::Next(Control::Eval {
                    expr: arg_expr,
                    env,
                    tail: false,
                }));
            }
        }

        self.apply_saturated(callee, evaluated, tail)
    }

    fn apply_saturated(
        &mut self,
        callee: RuntimeVal,
        new_args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<StepResult> {
        match callee {
            RuntimeVal::PartialFn { fn_def, mut args } => {
                args.extend(new_args);
                if args.len() < fn_def.arity {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::PartialFn { fn_def, args },
                        tail,
                    }))
                } else if args.len() == fn_def.arity {
                    if tail {
                        self.stats.tail_calls += 1;
                    } else {
                        self.push_non_tail_call()?;
                    }
                    Ok(StepResult::Next(Control::InvokeFn {
                        fn_def,
                        args,
                        tail: true,
                    }))
                } else {
                    let rest = args.split_off(fn_def.arity);
                    self.kont.push(Frame::ApplyExcess { extra: rest, tail });
                    self.push_non_tail_call()?;
                    Ok(StepResult::Next(Control::InvokeFn {
                        fn_def,
                        args,
                        tail: true,
                    }))
                }
            }
            RuntimeVal::PartialCtor {
                type_name,
                ctor_name,
                arity,
                field_names,
                mut args,
            } => {
                args.extend(new_args);
                if args.len() < arity {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::PartialCtor {
                            type_name,
                            ctor_name,
                            arity,
                            field_names,
                            args,
                        },
                        tail,
                    }))
                } else if args.len() == arity {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name,
                            ctor_name,
                            fields: args,
                            field_names,
                        },
                        tail,
                    }))
                } else {
                    Err(Self::err(
                        "E02105",
                        format!("too many arguments to constructor `{ctor_name}`"),
                    ))
                }
            }
            RuntimeVal::PartialClassMethod {
                name,
                arity,
                mut args,
            } => {
                args.extend(new_args);
                if args.len() < arity {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::PartialClassMethod { name, arity, args },
                        tail,
                    }))
                } else {
                    let rest = if args.len() > arity {
                        args.split_off(arity)
                    } else {
                        Vec::new()
                    };
                    let fn_def = self.resolve_class_method_fn(&name, &args)?;
                    if !rest.is_empty() {
                        self.kont.push(Frame::ApplyExcess { extra: rest, tail });
                        self.push_non_tail_call()?;
                        Ok(StepResult::Next(Control::InvokeFn {
                            fn_def,
                            args,
                            tail: true,
                        }))
                    } else {
                        if tail {
                            self.stats.tail_calls += 1;
                        } else {
                            self.push_non_tail_call()?;
                        }
                        Ok(StepResult::Next(Control::InvokeFn {
                            fn_def,
                            args,
                            tail: true,
                        }))
                    }
                }
            }
            RuntimeVal::BuiltinFn {
                name,
                arity,
                mut args,
            } => {
                args.extend(new_args);
                if args.len() < arity {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::BuiltinFn { name, arity, args },
                        tail,
                    }))
                } else {
                    let res = self.eval_builtin_fn(&name, &args)?;
                    Ok(StepResult::Next(Control::ApplyVal { val: res, tail }))
                }
            }
            RuntimeVal::Continuation(cont) => {
                let mut iter = new_args.into_iter();
                let Some(first) = iter.next() else {
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Continuation(cont),
                        tail,
                    }));
                };
                let extra: Vec<RuntimeVal> = iter.collect();
                Ok(StepResult::Next(
                    self.resume_captured_cont(&cont, first, tail, extra)?,
                ))
            }
            _ => Err(Self::err("E02101", "attempted to call non-function value")),
        }
    }

    fn resolve_class_method_fn(&self, name: &str, args: &[RuntimeVal]) -> EvalRes<Rc<FnDef>> {
        let Some(disp) = self.program.class_methods.get(name) else {
            return Err(Self::err(
                "E02102",
                format!("unknown class method `{name}`"),
            ));
        };
        if let Some(pos) = disp.dispatch_arg_pos
            && let Some(arg) = args.get(pos)
            && let Some(tname) = runtime_val_type_name(arg)
            && let Some(fn_def) = disp.instances.get(tname)
        {
            return Ok(Rc::clone(fn_def));
        }
        if let Some(hint) = self.target_type_hints.last()
            && let Some(fn_def) = disp.instances.get(hint)
        {
            return Ok(Rc::clone(fn_def));
        }
        if disp.instances.len() == 1
            && let Some(fn_def) = disp.instances.values().next()
        {
            return Ok(Rc::clone(fn_def));
        }
        if let Some(def) = &disp.default_fn {
            return Ok(Rc::clone(def));
        }
        Err(Self::err(
            "E02114",
            format!("could not resolve instance for class method `{name}`"),
        ))
    }

    fn eval_builtin_fn(&self, name: &str, args: &[RuntimeVal]) -> EvalRes<RuntimeVal> {
        match (name, args) {
            ("show", [v]) => Ok(RuntimeVal::String(show_runtime_val(v))),
            ("not", [RuntimeVal::Bool(b)]) => Ok(RuntimeVal::Bool(!b)),
            ("eq", [a, b]) => {
                let ord = compare_vals(a, b, &self.program.ctor_order)?;
                Ok(RuntimeVal::Bool(ord == Ordering::Equal))
            }
            ("compare", [a, b]) => {
                let ord = compare_vals(a, b, &self.program.ctor_order)?;
                let v = match ord {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                };
                Ok(RuntimeVal::Int(BigInt::from_i64(v)))
            }
            _ => Err(Self::err(
                "E02101",
                format!("invalid builtin call `{name}`"),
            )),
        }
    }
}

fn runtime_val_type_name(val: &RuntimeVal) -> Option<&str> {
    match val {
        RuntimeVal::Unit => Some("Unit"),
        RuntimeVal::Bool(_) => Some("Bool"),
        RuntimeVal::Nat(_) => Some("Nat"),
        RuntimeVal::Int(_) => Some("Int"),
        RuntimeVal::Rat(_) => Some("Rat"),
        RuntimeVal::Char(_) => Some("Char"),
        RuntimeVal::String(_) => Some("String"),
        RuntimeVal::Symbol(_) => Some("Symbol"),
        RuntimeVal::List(_) => Some("List"),
        RuntimeVal::Data { type_name, .. } => Some(type_name.as_str()),
        _ => None,
    }
}

fn show_runtime_val(val: &RuntimeVal) -> String {
    match val {
        RuntimeVal::Unit => "()".to_owned(),
        RuntimeVal::Bool(true) => "True".to_owned(),
        RuntimeVal::Bool(false) => "False".to_owned(),
        RuntimeVal::Nat(n) => n.to_string(),
        RuntimeVal::Int(i) => i.to_string(),
        RuntimeVal::Rat(r) => r.to_string(),
        RuntimeVal::Char(c) => format!("{c:?}"),
        RuntimeVal::String(s) => format!("{s:?}"),
        RuntimeVal::Symbol(s) => format!(":{s}"),
        RuntimeVal::Tuple(xs) => {
            let parts: Vec<String> = xs.iter().map(show_runtime_val).collect();
            format!("({})", parts.join(", "))
        }
        RuntimeVal::List(cell) => {
            let mut parts = Vec::new();
            let mut cur = Rc::clone(cell);
            while let ListCell::Cons(h, t) = &*cur {
                parts.push(show_runtime_val(h));
                cur = Rc::clone(t);
            }
            format!("[{}]", parts.join(", "))
        }
        RuntimeVal::Data {
            ctor_name, fields, ..
        } => {
            if fields.is_empty() {
                ctor_name.clone()
            } else {
                let parts: Vec<String> = fields
                    .iter()
                    .map(|f| match f {
                        RuntimeVal::Data { fields: fs, .. } if !fs.is_empty() => {
                            format!("({})", show_runtime_val(f))
                        }
                        _ => show_runtime_val(f),
                    })
                    .collect();
                format!("{ctor_name} {}", parts.join(" "))
            }
        }
        RuntimeVal::Thunk(cell) => match &*cell.borrow() {
            ThunkState::Done(inner) => show_runtime_val(inner),
            _ => "<thunk>".to_owned(),
        },
        _ => "<function>".to_owned(),
    }
}

enum StepResult {
    Next(Control),
    Done(RuntimeVal),
}

fn try_match_pattern(pat: &Pattern, val: &RuntimeVal) -> MatchStep {
    match pat {
        Pattern::Wildcard => MatchStep::Matched(BTreeMap::new()),
        Pattern::Var(name) => {
            let mut m = BTreeMap::new();
            m.insert(name.clone(), val.clone());
            MatchStep::Matched(m)
        }
        Pattern::Lazy(inner) => try_match_pattern(&inner.node, val),
        _ => {
            if let RuntimeVal::Thunk(cell) = val {
                return MatchStep::NeedForce(Rc::clone(cell));
            }
            match (pat, val) {
                (Pattern::Unit, RuntimeVal::Unit) => MatchStep::Matched(BTreeMap::new()),
                (Pattern::Bool(a), RuntimeVal::Bool(b)) if a == b => {
                    MatchStep::Matched(BTreeMap::new())
                }
                (Pattern::Nat(a), RuntimeVal::Nat(b)) if a == b => {
                    MatchStep::Matched(BTreeMap::new())
                }
                (Pattern::Nat(a), RuntimeVal::Int(b)) if &BigInt::from_nat(a.clone()) == b => {
                    MatchStep::Matched(BTreeMap::new())
                }
                (Pattern::NegNat(a), RuntimeVal::Int(b))
                    if &BigInt::from_nat(a.clone()).negate() == b =>
                {
                    MatchStep::Matched(BTreeMap::new())
                }
                (Pattern::Rat(a), RuntimeVal::Rat(b)) if a == b => {
                    MatchStep::Matched(BTreeMap::new())
                }
                (Pattern::NegRat(a), RuntimeVal::Rat(b)) if &a.negate() == b => {
                    MatchStep::Matched(BTreeMap::new())
                }
                (Pattern::Char(a), RuntimeVal::Char(b)) if a == b => {
                    MatchStep::Matched(BTreeMap::new())
                }
                (Pattern::String(a), RuntimeVal::String(b)) if a == b => {
                    MatchStep::Matched(BTreeMap::new())
                }
                (Pattern::Symbol(a), RuntimeVal::Symbol(b)) if a == b => {
                    MatchStep::Matched(BTreeMap::new())
                }
                (Pattern::Tuple(ps), RuntimeVal::Tuple(vs)) if ps.len() == vs.len() => {
                    let mut acc = BTreeMap::new();
                    for (p, v) in ps.iter().zip(vs.iter()) {
                        match try_match_pattern(&p.node, v) {
                            MatchStep::Matched(b) => acc.extend(b),
                            other => return other,
                        }
                    }
                    MatchStep::Matched(acc)
                }
                (Pattern::List(ps), RuntimeVal::List(cell)) => {
                    let mut cur = Rc::clone(cell);
                    let mut acc = BTreeMap::new();
                    for p in ps {
                        match &*cur {
                            ListCell::Nil => return MatchStep::Mismatch,
                            ListCell::Cons(h, t) => {
                                match try_match_pattern(&p.node, h) {
                                    MatchStep::Matched(b) => acc.extend(b),
                                    other => return other,
                                }
                                cur = Rc::clone(t);
                            }
                        }
                    }
                    if matches!(&*cur, ListCell::Nil) {
                        MatchStep::Matched(acc)
                    } else {
                        MatchStep::Mismatch
                    }
                }
                (Pattern::Cons(hp, tp), RuntimeVal::List(cell)) => match &**cell {
                    ListCell::Cons(h, t) => {
                        let mut acc = BTreeMap::new();
                        match try_match_pattern(&hp.node, h) {
                            MatchStep::Matched(b) => acc.extend(b),
                            other => return other,
                        }
                        match try_match_pattern(&tp.node, &RuntimeVal::List(Rc::clone(t))) {
                            MatchStep::Matched(b) => acc.extend(b),
                            other => return other,
                        }
                        MatchStep::Matched(acc)
                    }
                    ListCell::Nil => MatchStep::Mismatch,
                },
                (
                    Pattern::Con { name, args },
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ) if name == ctor_name && args.len() == fields.len() => {
                    let mut acc = BTreeMap::new();
                    for (p, v) in args.iter().zip(fields.iter()) {
                        match try_match_pattern(&p.node, v) {
                            MatchStep::Matched(b) => acc.extend(b),
                            other => return other,
                        }
                    }
                    MatchStep::Matched(acc)
                }
                (
                    Pattern::Record {
                        name,
                        fields: pfields,
                    },
                    RuntimeVal::Data {
                        ctor_name,
                        fields,
                        field_names: Some(fnames),
                        ..
                    },
                ) if name == ctor_name => {
                    let mut acc = BTreeMap::new();
                    for (fname, fpat) in pfields {
                        let Some(idx) = fnames.iter().position(|n| n == fname) else {
                            return MatchStep::Mismatch;
                        };
                        match try_match_pattern(&fpat.node, &fields[idx]) {
                            MatchStep::Matched(b) => acc.extend(b),
                            other => return other,
                        }
                    }
                    MatchStep::Matched(acc)
                }
                _ => MatchStep::Mismatch,
            }
        }
    }
}

fn to_numeric(val: &RuntimeVal) -> Option<NumericValue> {
    match val {
        RuntimeVal::Nat(n) => Some(NumericValue::Nat(n.clone())),
        RuntimeVal::Int(i) => Some(NumericValue::Int(i.clone())),
        RuntimeVal::Rat(r) => Some(NumericValue::Rat(r.clone())),
        _ => None,
    }
}

fn map_num_err(err: NumericError) -> Box<Diagnostic> {
    let code = match err {
        NumericError::DivisionByZero => "E04103",
        NumericError::MagnitudeLimitExceeded => "E04104",
        NumericError::InvalidLiteral(_) | NumericError::NegativeExponent => "E02101",
    };
    Machine::err(code, err.to_string())
}

fn eval_binop(
    op: BinOp,
    lhs: RuntimeVal,
    rhs: RuntimeVal,
    ctor_order: &BTreeMap<String, usize>,
) -> EvalRes<RuntimeVal> {
    match op {
        BinOp::Concat => match (lhs, rhs) {
            (RuntimeVal::String(a), RuntimeVal::String(b)) => {
                Ok(RuntimeVal::String(format!("{a}{b}")))
            }
            (RuntimeVal::List(a), RuntimeVal::List(b)) => {
                let mut items = Vec::new();
                let mut cur = a;
                while let ListCell::Cons(h, t) = &*cur {
                    items.push(h.clone());
                    cur = Rc::clone(t);
                }
                let mut acc = b;
                for item in items.into_iter().rev() {
                    acc = Rc::new(ListCell::Cons(item, acc));
                }
                Ok(RuntimeVal::List(acc))
            }
            _ => Err(Machine::err("E02101", "`++` operands must match")),
        },
        BinOp::Cons => match rhs {
            RuntimeVal::List(tail) => Ok(RuntimeVal::List(Rc::new(ListCell::Cons(lhs, tail)))),
            _ => Err(Machine::err("E02101", "right operand of `:` must be List")),
        },
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let ord = compare_vals(&lhs, &rhs, ctor_order)?;
            let b = match op {
                BinOp::Eq => ord == Ordering::Equal,
                BinOp::Ne => ord != Ordering::Equal,
                BinOp::Lt => ord == Ordering::Less,
                BinOp::Le => ord != Ordering::Greater,
                BinOp::Gt => ord == Ordering::Greater,
                BinOp::Ge => ord != Ordering::Less,
                _ => unreachable!(),
            };
            Ok(RuntimeVal::Bool(b))
        }
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
            let (Some(a), Some(b)) = (to_numeric(&lhs), to_numeric(&rhs)) else {
                return Err(Machine::err("E02101", "numeric operation on non-number"));
            };
            eval_numeric_binop(op, a, b).map_err(map_num_err)
        }
        BinOp::And | BinOp::Or => unreachable!("short-circuited"),
    }
}

fn compare_vals(
    a: &RuntimeVal,
    b: &RuntimeVal,
    ctor_order: &BTreeMap<String, usize>,
) -> EvalRes<Ordering> {
    if let (Some(na), Some(nb)) = (to_numeric(a), to_numeric(b)) {
        return Ok(na.cmp(&nb));
    }
    match (a, b) {
        (RuntimeVal::Unit, RuntimeVal::Unit) => Ok(Ordering::Equal),
        (RuntimeVal::Bool(x), RuntimeVal::Bool(y)) => Ok(x.cmp(y)),
        (RuntimeVal::Char(x), RuntimeVal::Char(y)) => Ok(x.cmp(y)),
        (RuntimeVal::String(x), RuntimeVal::String(y)) => Ok(x.cmp(y)),
        (RuntimeVal::Symbol(x), RuntimeVal::Symbol(y)) => Ok(x.cmp(y)),
        (RuntimeVal::Tuple(xs), RuntimeVal::Tuple(ys)) if xs.len() == ys.len() => {
            for (x, y) in xs.iter().zip(ys.iter()) {
                let ord = compare_vals(x, y, ctor_order)?;
                if ord != Ordering::Equal {
                    return Ok(ord);
                }
            }
            Ok(Ordering::Equal)
        }
        (RuntimeVal::List(c1), RuntimeVal::List(c2)) => {
            let mut cur1 = Rc::clone(c1);
            let mut cur2 = Rc::clone(c2);
            loop {
                match (&*cur1, &*cur2) {
                    (ListCell::Nil, ListCell::Nil) => return Ok(Ordering::Equal),
                    (ListCell::Nil, ListCell::Cons(_, _)) => return Ok(Ordering::Less),
                    (ListCell::Cons(_, _), ListCell::Nil) => return Ok(Ordering::Greater),
                    (ListCell::Cons(h1, t1), ListCell::Cons(h2, t2)) => {
                        let ord = compare_vals(h1, h2, ctor_order)?;
                        if ord != Ordering::Equal {
                            return Ok(ord);
                        }
                        cur1 = Rc::clone(t1);
                        cur2 = Rc::clone(t2);
                    }
                }
            }
        }
        (
            RuntimeVal::Data {
                type_name: t1,
                ctor_name: c1,
                fields: f1,
                ..
            },
            RuntimeVal::Data {
                type_name: t2,
                ctor_name: c2,
                fields: f2,
                ..
            },
        ) if t1 == t2 => {
            let o1 = ctor_order.get(c1).copied().unwrap_or(0);
            let o2 = ctor_order.get(c2).copied().unwrap_or(0);
            if o1 != o2 {
                return Ok(o1.cmp(&o2));
            }
            for (x, y) in f1.iter().zip(f2.iter()) {
                let ord = compare_vals(x, y, ctor_order)?;
                if ord != Ordering::Equal {
                    return Ok(ord);
                }
            }
            Ok(Ordering::Equal)
        }
        _ => Err(Machine::err("E02101", "values are not comparable")),
    }
}

fn eval_numeric_binop(
    op: BinOp,
    a: NumericValue,
    b: NumericValue,
) -> Result<RuntimeVal, NumericError> {
    match op {
        BinOp::Add => match (&a, &b) {
            (NumericValue::Nat(x), NumericValue::Nat(y)) => Ok(RuntimeVal::Nat(x.checked_add(y)?)),
            (NumericValue::Rat(_), _) | (_, NumericValue::Rat(_)) => Ok(RuntimeVal::Rat(
                a.widen_to_rat().checked_add(&b.widen_to_rat())?,
            )),
            _ => Ok(RuntimeVal::Int(
                a.widen_to_int()
                    .expect("not rat")
                    .checked_add(&b.widen_to_int().expect("not rat"))?,
            )),
        },
        BinOp::Sub => match (&a, &b) {
            (NumericValue::Rat(_), _) | (_, NumericValue::Rat(_)) => Ok(RuntimeVal::Rat(
                a.widen_to_rat().checked_sub(&b.widen_to_rat())?,
            )),
            (NumericValue::Nat(x), NumericValue::Nat(y)) if x >= y => {
                Ok(RuntimeVal::Nat(x.sub_nonneg(y).expect("x >= y")))
            }
            _ => Ok(RuntimeVal::Int(
                a.widen_to_int()
                    .expect("not rat")
                    .checked_sub(&b.widen_to_int().expect("not rat"))?,
            )),
        },
        BinOp::Mul => match (&a, &b) {
            (NumericValue::Nat(x), NumericValue::Nat(y)) => Ok(RuntimeVal::Nat(x.checked_mul(y)?)),
            (NumericValue::Rat(_), _) | (_, NumericValue::Rat(_)) => Ok(RuntimeVal::Rat(
                a.widen_to_rat().checked_mul(&b.widen_to_rat())?,
            )),
            _ => Ok(RuntimeVal::Int(
                a.widen_to_int()
                    .expect("not rat")
                    .checked_mul(&b.widen_to_int().expect("not rat"))?,
            )),
        },
        BinOp::Div => Ok(RuntimeVal::Rat(
            a.widen_to_rat().checked_div(&b.widen_to_rat())?,
        )),
        BinOp::Mod => match (a, b) {
            (NumericValue::Nat(x), NumericValue::Nat(y)) => {
                let (_, rem) = x.div_rem(&y)?;
                Ok(RuntimeVal::Nat(rem))
            }
            (x, y) => {
                let ix = x.widen_to_int().ok_or(NumericError::InvalidLiteral(
                    "`%` requires Nat or Int operands".to_owned(),
                ))?;
                let iy = y.widen_to_int().ok_or(NumericError::InvalidLiteral(
                    "`%` requires Nat or Int operands".to_owned(),
                ))?;
                let (_, rem) = ix.div_rem_trunc(&iy)?;
                Ok(RuntimeVal::Int(rem))
            }
        },
        BinOp::Pow => match (a, b) {
            (NumericValue::Nat(x), NumericValue::Nat(y)) => Ok(RuntimeVal::Nat(x.checked_pow(&y)?)),
            (NumericValue::Rat(x), y) => {
                let exp = y.widen_to_int().ok_or(NumericError::InvalidLiteral(
                    "exponent must be integer".to_owned(),
                ))?;
                Ok(RuntimeVal::Rat(x.checked_pow(&exp)?))
            }
            (x, y) => {
                let ix = x.widen_to_int().expect("not rat");
                let iy = y.widen_to_int().ok_or(NumericError::InvalidLiteral(
                    "exponent must be integer".to_owned(),
                ))?;
                Ok(RuntimeVal::Int(ix.checked_pow(&iy)?))
            }
        },
        _ => unreachable!(),
    }
}
