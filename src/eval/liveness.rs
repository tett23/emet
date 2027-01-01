//! Finds out whether what is left of a run can still resume a suspended evaluation
//! (Emet ADR 0190).
//!
//! The search starts from the frames of the machine and follows only the variables that the
//! expressions which are left to evaluate use. It reads the values and changes nothing.
//!
//! The matches name every kind of frame, value and expression, so that a new kind does not
//! compile until the search knows what it holds.

use std::collections::HashSet;

use super::comparison::ProgramComparison;
use super::typeclassopedia::Continuation;
use super::{
    Arc, CapturedCont, Env, EvalCaseBranch, EvalEqBody, EvalExpr, EvalExprRef, EvalFunEq,
    EvalGlobalTarget, EvalGuardBranch, EvalGuardCond, EvalHandlerOp, EvalPattern, EvalRes,
    EvalReturnClause, Fields, FnDef, ForceGuard, Frame, HandlerFrame, LazySpec, ListCell,
    ListCellInner, LocalBinding, Machine, MemoCell, Rc, ResolvedThunk, RuntimeVal, StdEffectKind,
    StdHoState, ThunkState, TraverseKind, VecDeque,
};

/// What holds values that the search has to follow.
pub(super) trait Trace {
    fn trace(&self, search: &mut Search);
}

macro_rules! trace {
    ($search:expr, $($part:expr),+) => {{ $($part.trace($search);)+ }};
}

/// Follows the fields in braces. Those in brackets hold no value of the program; they are named
/// so that a new field does not compile until it is put on one side.
macro_rules! trace_variants {
    ($enum:ident { $($variant:ident { $($part:ident),* } [$($rest:ident),*],)+ }) => {
        impl Trace for $enum {
            fn trace(&self, search: &mut Search) {
                match self {
                    $($enum::$variant { $($part,)* $($rest: _,)* } => { $($part.trace(search);)* })+
                }
            }
        }
    };
}

impl Trace for RuntimeVal {
    fn trace(&self, search: &mut Search) {
        if !self.is_leaf() {
            search.work.push(self.clone());
        }
    }
}

impl<T: Trace> Trace for [T] {
    fn trace(&self, search: &mut Search) {
        self.iter().for_each(|part| part.trace(search));
    }
}

impl<T: Trace> Trace for Vec<T> {
    fn trace(&self, search: &mut Search) {
        self.as_slice().trace(search);
    }
}

impl<T: Trace> Trace for VecDeque<T> {
    fn trace(&self, search: &mut Search) {
        self.iter().for_each(|part| part.trace(search));
    }
}

impl<T: Trace> Trace for Option<T> {
    fn trace(&self, search: &mut Search) {
        self.as_slice().trace(search);
    }
}

impl<T: Trace> Trace for Box<T> {
    fn trace(&self, search: &mut Search) {
        (**self).trace(search);
    }
}

impl<A: Trace, B: Trace> Trace for (A, B) {
    fn trace(&self, search: &mut Search) {
        trace!(search, self.0, self.1);
    }
}

impl Trace for MemoCell<LazySpec> {
    fn trace(&self, search: &mut Search) {
        RuntimeVal::Thunk(ResolvedThunk::Lazy(Arc::clone(self))).trace(search);
    }
}

impl Trace for ProgramComparison {
    fn trace(&self, search: &mut Search) {
        self.for_each_value(&mut |val| val.trace(search));
    }
}

/// An environment and the names that the expression in hand binds over it.
struct Scope<'e> {
    env: &'e Env,
    bound: Vec<Rc<str>>,
}

impl<'e> Scope<'e> {
    fn new(env: &'e Env) -> Self {
        Self {
            env,
            bound: Vec::new(),
        }
    }

    fn bind(&mut self, pat: &EvalPattern) {
        match pat {
            EvalPattern::Var(name) => self.bound.push(Rc::clone(name)),
            EvalPattern::Lazy(inner) => self.bind(inner),
            EvalPattern::Tuple(pats)
            | EvalPattern::List(pats)
            | EvalPattern::Or(pats)
            | EvalPattern::Con { args: pats, .. } => pats.iter().for_each(|pat| self.bind(pat)),
            EvalPattern::Cons(head, tail) => {
                self.bind(head);
                self.bind(tail);
            }
            EvalPattern::Record { fields, .. } => {
                fields.iter().for_each(|(_, pat)| self.bind(pat));
            }
            EvalPattern::AnonRecord { fields, rest } => {
                fields.iter().for_each(|(_, pat)| self.bind(pat));
                self.bound.extend(rest.clone());
            }
            EvalPattern::Wildcard
            | EvalPattern::Unit
            | EvalPattern::Bool(_)
            | EvalPattern::Nat { .. }
            | EvalPattern::NegNat(_)
            | EvalPattern::Rat(_)
            | EvalPattern::NegRat(_)
            | EvalPattern::Char(_)
            | EvalPattern::String(_)
            | EvalPattern::Symbol(_) => {}
        }
    }
}

pub(super) struct Search {
    guard: *const ForceGuard,
    /// The addresses of what the search has met. All of it stays alive during the search.
    seen: HashSet<(usize, usize)>,
    work: Vec<RuntimeVal>,
    is_found: bool,
    /// The frames and values looked at, which count as steps (Emet ADR 0165).
    steps: u64,
}

impl Machine<'_> {
    /// Whether a frame that writes the value of `thunk`, whose evaluation `guard` marks, runs
    /// now or can be resumed by what is left of this run.
    pub(super) fn can_still_finish(
        &self,
        thunk: &ResolvedThunk,
        guard: *const ForceGuard,
    ) -> EvalRes<bool> {
        let mut search = Search {
            guard,
            seen: HashSet::new(),
            work: vec![RuntimeVal::Thunk(thunk.clone())],
            is_found: self.kont.iter().any(|frame| is_writer(frame, guard)),
            steps: 0,
        };
        if !search.is_found {
            for caf in self.cafs.borrow().values() {
                caf.map_done(|val| val.trace(&mut search));
            }
            search.frames(&self.kont);
            search.run();
        }
        self.work().add(search.steps)?;
        Ok(search.is_found)
    }
}

fn is_writer(frame: &Frame, of: *const ForceGuard) -> bool {
    matches!(frame, Frame::ForceThunk { guard, .. } if std::ptr::eq(Arc::as_ptr(guard), of))
}

impl Search {
    fn run(&mut self) {
        while !self.is_found
            && let Some(val) = self.work.pop()
        {
            self.steps += 1;
            self.value(&val);
        }
    }

    fn is_new<T: ?Sized>(&mut self, what: *const T) -> bool {
        self.seen.insert((what.addr(), 0))
    }

    fn shared<T: ?Sized>(&mut self, what: &Rc<T>, follow: impl FnOnce(&T, &mut Self)) {
        if self.is_new(Rc::as_ptr(what)) {
            follow(what, self);
        }
    }

    fn value(&mut self, val: &RuntimeVal) {
        match val {
            RuntimeVal::Unit
            | RuntimeVal::Bool(_)
            | RuntimeVal::Nat(_)
            | RuntimeVal::Int(_)
            | RuntimeVal::Rat(_)
            | RuntimeVal::Floating(_)
            | RuntimeVal::Char(_)
            | RuntimeVal::String(_)
            | RuntimeVal::Symbol(_)
            | RuntimeVal::Bytes(_)
            | RuntimeVal::ByteString(_)
            | RuntimeVal::Text(_)
            | RuntimeVal::IntSetTree(_)
            | RuntimeVal::GraphVal(_)
            | RuntimeVal::HostOpaque { .. } => {}
            RuntimeVal::Tuple(fields)
            | RuntimeVal::Data { fields, .. }
            | RuntimeVal::PartialCtor { args: fields, .. }
            | RuntimeVal::PartialClassMethod { args: fields, .. }
            | RuntimeVal::BuiltinFn { args: fields, .. } => self.fields(fields),
            RuntimeVal::List(cell) => self.list(cell),
            RuntimeVal::MapTree(tree) => {
                self.shared(tree, |tree, search| tree.to_vec().trace(search))
            }
            RuntimeVal::SetTree(tree) => {
                self.shared(tree, |tree, search| tree.to_vec().trace(search))
            }
            RuntimeVal::SeqTree(tree) => {
                self.shared(tree, |tree, search| tree.to_vec().trace(search))
            }
            RuntimeVal::IntMapTree(tree) => self.shared(tree, |tree, search| {
                tree.to_vec().iter().for_each(|(_, val)| val.trace(search));
            }),
            RuntimeVal::ArrayVal(array) => self.shared(array, |array, search| {
                trace!(search, array.lo, array.hi, array.elems);
            }),
            RuntimeVal::DenseArrayVal(elems) => {
                self.shared(elems, |elems, search| elems.trace(search))
            }
            RuntimeVal::MutRefVal(cell) => {
                self.shared(cell, |cell, search| cell.borrow().trace(search));
            }
            RuntimeVal::MutArrayVal(array) => self.shared(array, |array, search| {
                let array = array.borrow();
                trace!(search, array.lo, array.hi, array.elems);
            }),
            RuntimeVal::PartialFn {
                fn_def,
                defining,
                args,
            } => {
                self.fields(args);
                if let Some(env) = defining.as_ref().or(fn_def.captured_env.as_ref())
                    && self
                        .seen
                        .insert((Rc::as_ptr(fn_def).addr(), Rc::as_ptr(&env.0).addr()))
                {
                    self.function(fn_def, &mut Scope::new(env));
                }
            }
            RuntimeVal::Continuation(cont) => self.shared(cont, |cont: &CapturedCont, search| {
                search.handler(&cont.handler);
                search.frames(&cont.frames);
            }),
            RuntimeVal::Thunk(thunk) => self.thunk(thunk),
        }
    }

    fn fields(&mut self, fields: &Fields) {
        if let Some(elems) = &fields.0 {
            self.shared(elems, |elems, search| elems.trace(search));
        }
    }

    fn list(&mut self, cell: &Rc<ListCell>) {
        let mut rest = vec![Rc::clone(cell)];
        while let Some(cell) = rest.pop() {
            self.shared(&cell, |cell, search| match &cell.0 {
                ListCellInner::Nil => {}
                ListCellInner::Cons(head, tail) => {
                    head.trace(search);
                    rest.push(Rc::clone(tail));
                }
                ListCellInner::Append(left, right) => {
                    rest.extend([Rc::clone(left), Rc::clone(right)]);
                }
                ListCellInner::Lazy(thunk) => RuntimeVal::Thunk(thunk.clone()).trace(search),
            });
        }
    }

    /// The value of an evaluated cell, or what evaluates it. A cell that is being evaluated can
    /// start again, so it counts as not evaluated.
    fn thunk(&mut self, thunk: &ResolvedThunk) {
        let (is_new, code) = match thunk {
            ResolvedThunk::Lazy(cell) => {
                let code = match &*cell.lock() {
                    ThunkState::Pending(spec) | ThunkState::Busy { spec, .. } => match spec {
                        LazySpec::Expr(lazy) => Some((lazy.expr.clone(), lazy.env.clone())),
                        LazySpec::Knot | LazySpec::Caf(_) => None,
                    },
                    ThunkState::Done(_) => None,
                };
                (self.is_new(Arc::as_ptr(cell)), code)
            }
            ResolvedThunk::Local { cell, defining } => {
                let code = match &*cell.lock() {
                    ThunkState::Pending(spec) | ThunkState::Busy { spec, .. } => {
                        Some((spec.expr.clone(), defining.clone()))
                    }
                    ThunkState::Done(_) => None,
                };
                (self.is_new(Arc::as_ptr(cell)), code)
            }
        };
        if !is_new {
            return;
        }
        match code {
            Some((expr, env)) => self.expr(&expr, &mut Scope::new(&env)),
            None => {
                thunk.map_done(|val| val.trace(self));
            }
        }
    }

    /// Runs `follow` with the variables of `pats` bound.
    fn within<'p>(
        &mut self,
        pats: impl IntoIterator<Item = &'p EvalPattern>,
        scope: &mut Scope,
        follow: impl FnOnce(&mut Self, &mut Scope),
    ) {
        let outer = scope.bound.len();
        pats.into_iter().for_each(|pat| scope.bind(pat));
        follow(self, scope);
        scope.bound.truncate(outer);
    }

    fn function(&mut self, fn_def: &FnDef, scope: &mut Scope) {
        self.within([], scope, |search, scope| {
            let template = fn_def.equations.last();
            if let Some(template) = template.and_then(|eq| eq.where_template.as_ref()) {
                let thunks = template.thunks.iter().map(|spec| &spec.name);
                let fns = template.fns.iter().map(|spec| &spec.name);
                let names = thunks.chain(fns).map(|name| Rc::from(name.as_str()));
                scope.bound.extend(names);
                search.exprs(template.thunks.iter().map(|spec| &spec.expr), scope);
                for spec in &template.fns {
                    search.function(&spec.fn_def_template, scope);
                }
            }
            search.equations(&fn_def.equations, scope);
        });
    }

    fn equations(&mut self, equations: &[EvalFunEq], scope: &mut Scope) {
        for eq in equations {
            self.within(eq.params.iter(), scope, |search, scope| {
                search.eq_body(&eq.body, scope);
            });
        }
    }

    fn branches(&mut self, branches: &[EvalCaseBranch], scope: &mut Scope) {
        for branch in branches {
            self.within([&branch.pat], scope, |search, scope| {
                search.eq_body(&branch.body, scope);
            });
        }
    }

    fn eq_body(&mut self, body: &EvalEqBody, scope: &mut Scope) {
        match body {
            EvalEqBody::Simple(expr) => self.expr(expr, scope),
            EvalEqBody::Guarded(guards) => self.guards(guards, scope),
        }
    }

    fn guards(&mut self, guards: &[EvalGuardBranch], scope: &mut Scope) {
        for guard in guards {
            if let EvalGuardCond::Expr(cond) = &guard.cond {
                self.expr(cond, scope);
            }
            self.expr(&guard.body, scope);
        }
    }

    fn handler(&mut self, handler: &HandlerFrame) {
        let scope = &mut Scope::new(&handler.env);
        self.return_clause(handler.return_clause.as_deref(), scope);
        self.op_clauses(&handler.op_clauses, scope);
    }

    fn return_clause(&mut self, clause: Option<&EvalReturnClause>, scope: &mut Scope) {
        if let Some(clause) = clause {
            self.within([&clause.pat], scope, |search, scope| {
                search.expr(&clause.body, scope);
            });
        }
    }

    fn op_clauses(&mut self, clauses: &[EvalHandlerOp], scope: &mut Scope) {
        for clause in clauses {
            self.within(clause.params.iter(), scope, |search, scope| {
                scope.bound.push(Rc::from("__resume"));
                search.expr(&clause.body, scope);
                search.exprs(&clause.tail_resume_arg, scope);
            });
        }
    }

    fn variable(&mut self, name: &str, module_only: bool, scope: &Scope) {
        if scope.bound.iter().any(|bound| bound.as_ref() == name) {
            return;
        }
        let found = scope.env.find_binding(
            name,
            module_only,
            |val| (!val.is_leaf()).then(|| val.clone()),
            |binding, defining| {
                Some(match binding {
                    LocalBinding::Function(fn_def) => RuntimeVal::PartialFn {
                        fn_def: Rc::clone(fn_def),
                        defining: Some(defining.clone()),
                        args: Fields::default(),
                    },
                    LocalBinding::Delayed(cell) => RuntimeVal::Thunk(ResolvedThunk::Local {
                        cell: Arc::clone(cell),
                        defining: defining.clone(),
                    }),
                })
            },
        );
        self.work.extend(found.flatten());
    }

    fn exprs<'x>(&mut self, exprs: impl IntoIterator<Item = &'x EvalExprRef>, scope: &mut Scope) {
        for expr in exprs {
            self.expr(expr, scope);
        }
    }

    /// Follows the variables that `expr` uses and `scope` does not bind.
    fn expr(&mut self, expr: &EvalExprRef, scope: &mut Scope) {
        match &**expr {
            EvalExpr::Unit
            | EvalExpr::Bool(_)
            | EvalExpr::Nat(_)
            | EvalExpr::Rat(_)
            | EvalExpr::Floating(_)
            | EvalExpr::Char(_)
            | EvalExpr::String(_)
            | EvalExpr::Symbol(_)
            | EvalExpr::Qualified(_)
            | EvalExpr::EvidenceFn(_)
            | EvalExpr::Comparison(_)
            | EvalExpr::Con(_) => {}
            EvalExpr::Var {
                name,
                is_local,
                in_captured_module,
                global_target,
            } => {
                let is_unresolved = matches!(global_target, EvalGlobalTarget::Unresolved);
                if *is_local || (*in_captured_module && is_unresolved) {
                    self.variable(name, !is_local, scope);
                }
            }
            EvalExpr::Resume => self.variable("__resume", false, scope),
            EvalExpr::DeclaredMethod(method) => {
                self.exprs(&[method.builtin(), method.fallback()], scope);
            }
            EvalExpr::Joined(_, inner)
            | EvalExpr::Neg(inner)
            | EvalExpr::Lazy(inner)
            | EvalExpr::EvidenceMethod {
                fallback: inner, ..
            }
            | EvalExpr::NumberMethod {
                fallback: inner, ..
            }
            | EvalExpr::InRange { value: inner, .. }
            | EvalExpr::ToRat { value: inner, .. }
            | EvalExpr::OpenLiteral { exact: inner, .. }
            | EvalExpr::LocalEvidence {
                function: inner, ..
            }
            | EvalExpr::FieldAccess { target: inner, .. }
            | EvalExpr::FieldChain { target: inner, .. } => self.expr(inner, scope),
            EvalExpr::Tuple(exprs)
            | EvalExpr::List(exprs)
            | EvalExpr::Perform { args: exprs, .. } => self.exprs(exprs.iter(), scope),
            EvalExpr::Record { fields, .. } | EvalExpr::AnonRecord { fields } => {
                self.exprs(fields.iter().map(|(_, expr)| expr), scope);
            }
            EvalExpr::RecordUpdate { base, ops } => {
                self.expr(base, scope);
                self.exprs(ops.iter().map(|(_, _, expr)| expr), scope);
            }
            EvalExpr::App { head, args, .. } => {
                self.expr(head, scope);
                self.exprs(args.iter(), scope);
            }
            EvalExpr::BinOp { lhs, rhs, .. }
            | EvalExpr::ShortCircuit { lhs, rhs, .. }
            | EvalExpr::Assume {
                cond: lhs,
                body: rhs,
            } => self.exprs([lhs, rhs], scope),
            EvalExpr::Ternary {
                cond,
                then_br,
                else_br,
            } => self.exprs([cond, then_br, else_br], scope),
            EvalExpr::Case {
                scrutinee,
                branches,
            } => {
                self.expr(scrutinee, scope);
                self.branches(branches, scope);
            }
            EvalExpr::Handle {
                body,
                return_clause,
                op_clauses,
                too_many_returns: _,
            } => {
                self.expr(body, scope);
                self.return_clause(return_clause.as_deref(), scope);
                self.op_clauses(op_clauses, scope);
            }
            EvalExpr::Lambda(fn_def) => self.function(fn_def, scope),
        }
    }

    fn frames(&mut self, frames: &[Frame]) {
        frames.iter().for_each(|frame| self.frame(frame));
    }

    fn frame(&mut self, frame: &Frame) {
        self.steps += 1;
        match frame {
            Frame::ForceThunk { .. } => self.is_found |= is_writer(frame, self.guard),
            Frame::CallReturn { .. }
            | Frame::UnaryNeg
            | Frame::InRange(_)
            | Frame::ToRat
            | Frame::LocalEvidence(_)
            | Frame::FieldAccess { .. }
            | Frame::SubcallStop
            | Frame::ForceTopResult => {}
            Frame::BinOpLhs { rhs: expr, env, .. }
            | Frame::ShortCircuit { rhs: expr, env, .. }
            | Frame::AssumeCond {
                body: expr, env, ..
            } => self.expr(expr, &mut Scope::new(env)),
            Frame::BinOpRhs { lhs, .. } => lhs.trace(self),
            Frame::Compare(comparison) => comparison.trace(self),
            Frame::Planned(_, inner) => self.frame(inner),
            Frame::RetryBuiltin { args, .. }
            | Frame::ForceBuiltinArgs { args, .. }
            | Frame::PerformForceHostArgs { args, .. }
            | Frame::ApplyExcess { extra: args, .. } => args.trace(self),
            Frame::TernaryCond {
                then_br,
                else_br,
                env,
                ..
            } => self.exprs([then_br, else_br], &mut Scope::new(env)),
            Frame::AppHead { args, env, .. } => self.exprs(args.iter(), &mut Scope::new(env)),
            Frame::AppArg {
                callee,
                evaluated,
                args,
                idx,
                env,
                ..
            } => {
                trace!(self, callee, evaluated);
                self.exprs(&args[*idx..], &mut Scope::new(env));
            }
            Frame::MakeTuple {
                done,
                elems,
                idx,
                env,
            }
            | Frame::MakeList {
                done,
                elems,
                idx,
                env,
            }
            | Frame::PerformArgs {
                evaluated: done,
                args: elems,
                idx,
                env,
                ..
            } => {
                done.trace(self);
                self.exprs(&elems[*idx..], &mut Scope::new(env));
            }
            Frame::MakeRecord {
                done,
                fields,
                idx,
                env,
                ..
            }
            | Frame::MakeAnonRecord {
                done,
                fields,
                idx,
                env,
                ..
            } => {
                done.iter().for_each(|(_, val)| val.trace(self));
                let rest = fields[*idx..].iter().map(|(_, expr)| expr);
                self.exprs(rest, &mut Scope::new(env));
            }
            Frame::RecordUpdateBase { ops, env } => {
                self.exprs(ops.iter().map(|(_, _, expr)| expr), &mut Scope::new(env));
            }
            Frame::RecordUpdateOp {
                base_fields,
                done,
                ops,
                idx,
                env,
                ..
            } => {
                base_fields.iter().for_each(|(_, val)| val.trace(self));
                done.iter().for_each(|(_, _, val)| val.trace(self));
                let rest = ops[*idx..].iter().map(|(_, _, expr)| expr);
                self.exprs(rest, &mut Scope::new(env));
            }
            Frame::CaseScrutinee { branches, env, .. } => {
                self.branches(branches, &mut Scope::new(env));
            }
            Frame::GuardCond {
                guards,
                guard_idx,
                pat_env,
                fallback_eq,
                fallback_case,
                ..
            } => {
                let scope = &mut Scope::new(pat_env);
                self.expr(&guards[*guard_idx].body, scope);
                self.guards(&guards[*guard_idx + 1..], scope);
                if let Some(next) = fallback_eq {
                    next.args.trace(self);
                    let rest = &next.fn_def.equations[next.eq_idx + 1..];
                    self.equations(rest, &mut Scope::new(&next.fn_env));
                }
                if let Some(next) = fallback_case {
                    next.scrutinee.trace(self);
                    let rest = &next.branches[next.branch_idx + 1..];
                    self.branches(rest, &mut Scope::new(&next.env));
                }
            }
            Frame::ResumeEqMatch {
                fn_def,
                eq_idx,
                args,
                fn_env,
                ..
            } => {
                args.trace(self);
                self.equations(&fn_def.equations[*eq_idx..], &mut Scope::new(fn_env));
            }
            Frame::ResumeCaseMatch {
                scrutinee,
                branches,
                branch_idx,
                env,
                ..
            } => {
                scrutinee.trace(self);
                self.branches(&branches[*branch_idx..], &mut Scope::new(env));
            }
            Frame::Handle { handler, .. } => self.handler(handler),
            Frame::ResumeHandleReturn { handler, val, .. } => {
                val.trace(self);
                let clause = handler.return_clause.as_deref();
                self.return_clause(clause, &mut Scope::new(&handler.env));
            }
            Frame::ResumeOpMatch {
                handler,
                captured_frames,
                args,
                acc_bindings,
                ..
            } => {
                args.trace(self);
                acc_bindings.iter().for_each(|(_, val)| val.trace(self));
                self.handler(handler);
                self.frames(captured_frames);
            }
            Frame::TailResumptiveResume {
                handler,
                captured_frames,
                ..
            } => {
                self.handler(handler);
                self.frames(captured_frames);
            }
            Frame::StdHo(state) => state.trace(self),
            Frame::StdEffectHandler { kind, .. } => match kind {
                StdEffectKind::Reader { val }
                | StdEffectKind::State { val, .. }
                | StdEffectKind::ExceptCatch { handler: val } => val.trace(self),
                StdEffectKind::Writer {
                    acc,
                    mempty_fallback,
                    ..
                } => trace!(self, acc, mempty_fallback),
                StdEffectKind::ExceptRun => {}
                StdEffectKind::BracketExcept { resource, release } => {
                    trace!(self, resource, release);
                }
            },
        }
    }
}

trace_variants! {
    StdHoState {
        Typeclassopedia { next } [tail],
        WrapJust {} [],
        WrapJustTail {} [tail],
        WrapRightTail {} [tail],
        StateModifyPut {} [tail],
        EitherMapLeft {} [tail],
        ApplyOuter { outer } [tail],
        OnStep1 { op, f, y } [tail],
        OnStep2 { op, fx } [tail],
        WrapDerivedDataTail { prefix } [type_name, ctor_name, type_module, field_names, tail],
        WrapNonEmptyHead { f, tail_list } [tail],
        MapIntoNonEmpty { head, f, rem, acc } [tail],
        WrapTupleLast { prefix } [tail],
        FoldMap { f, rem, acc } [tail],
        ListAp { fs, orig_xs, cur_f, rem_xs, acc } [is_non_empty, tail],
        ListLiftA2 { f, rem_a, orig_b, cur_a, rem_b, acc } [is_non_empty, tail],
        NonEmptyBind { f, rem, acc } [tail],
        Traverse { f, kind, rem, acc } [tail],
        Map { f, rem, acc } [tail],
        StringMap { f } [rem, acc, tail],
        Foldl { f, rem } [tail],
        Foldr { f, rem } [tail],
        Select { p, cur, rem, acc } [tail],
        ConcatMap { f, rem, acc } [tail],
        Any { p, rem } [tail],
        All { p, rem } [tail],
        Find { p, cur, rem } [tail],
        TakeWhile { p, cur, rem, acc } [tail],
        DropWhile { p, cur, rem } [tail],
        ZipWith { f, rem_a, rem_b, acc } [tail],
        MapMap { f, cur_k, rem, acc } [tail],
        UntilPred { p, f, cur } [tail],
        UntilStep { p, f } [tail],
        Scanl { f, rem, acc } [tail],
        Scanr { f, rem, acc } [tail],
        Span { p, cur, rem, acc } [invert, tail],
        ZipWith3 { f, rem_a, rem_b, rem_c, acc } [tail],
        MapM_ { f, rem } [kind, count, tail],
        ReaderAsks { f } [tail],
        ReaderLocal { thunk } [tail],
        StateGets { f } [tail],
        StateModifyApply { f } [tail],
        ComparingStep1 { f, y } [tail],
        ComparingStep2 { fx } [tail],
        MonadKleisli { g } [tail],
        FilterMStep { p, cur, rem, acc } [monad_head, tail],
        FoldMStep { f, rem } [monad_head, tail],
        Partition { p, cur, rem, trues, falses } [tail],
        GroupBy { eq, cur, rem, cur_group, groups } [tail],
        NubBy { eq, cur, rem, acc } [check_idx, tail],
        DeleteBy { eq, target, cur, rem, prefix } [tail],
        UnionByNub { eq, xs, cur, rem, ys_nub } [check_idx, tail],
        UnionByFilter { eq, xs, cur_y, rem_y, kept_y } [x_idx, tail],
        IntersectBy { eq, ys, cur_x, rem_x, acc } [y_idx, tail],
        InsertBy { cmp, elem, cur, rem, prefix } [tail],
        SortOn { f, cur, rem, pairs } [tail],
        FindIndex { p, rem } [idx, tail],
        FindIndices { p, rem, acc } [idx, tail],
        ExtremumBy { cmp, best, cur, rem } [find_max, tail],
        Unfoldr { f, acc } [tail],
        IterateN { f, acc } [rem_count, tail],
        MapMaybe { f, rem, acc } [tail],
        VecMap { f, rem, acc } [tail],
        BracketUse { release, use_fn } [mode, tail],
        BracketRelease { resource, release } [tail],
        BracketReturn { result } [tail],
        BracketRethrow { err } [tail],
        WithLinearUse { release, use_fn } [either, tail],
        WithLinearResult { release } [either, tail],
        WithLinearEitherPair { release } [ctor_name, tail],

    }
}

trace_variants! {
    Continuation {
        Pair { other } [second],
        MapSecond { mapper, value } [],
        Wrap {} [type_name, constructor],
        MapPure {} [monad],
        Fix { cell, function, results } [],
        Phantom { contramap, discard } [],
        Loop { cell } [],
        LoopPair { cell } [],
        ReaderBind { callback, environment } [],
        KleisliLoop { cell, function, input, results } [],
        MapWith { mapper } [],
        BindWith { callback } [],
        AppendAlternative { left } [],
        AlternativeFirst { right, input } [],
    }
}

impl Trace for TraverseKind {
    fn trace(&self, search: &mut Search) {
        match self {
            Self::List
            | Self::Identity
            | Self::Maybe
            | Self::NonEmpty
            | Self::EitherRight
            | Self::DenseArray
            | Self::DerivedData { .. } => {}
            Self::Map(keys) => keys.trace(search),
            Self::Array(bounds) => bounds.trace(search),
        }
    }
}
