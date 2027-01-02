//! The comparison of values (Emet ADR 0147). The pairs still to compare are kept in a list,
//! so that a comparison can stop at a thunk, and continue after the thunk is evaluated. The
//! depth of the values does not use the stack.
//!
//! Where the type of the values reaches a written instance of `Eq` or `Ord`, the comparison
//! also follows a plan, and stops to call the methods (Emet ADR 0152).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::comparison::{CompareKind, CompareNode, PlanId, split_name};
use crate::diagnostic::ByteRange;
use crate::fixed_int::FixedTy;
use crate::instances::{Evidence, InstanceId};
use crate::numeric::BigInt;
use crate::syntax::BinOp;
use crate::type_table::TypeId;

use super::name::Name;
use super::{
    ComparisonMeter, Control, EvalConfig, EvalRes, EvalStats, Fields, FnDef, Frame,
    HostEffectHandler, ListCell, Machine, Program, ResolvedThunk, RuntimeVal, StepMeter, TestRng,
    ValueOrder, bytes_runtime_data, list_cell_to_vec, list_uncons_step, map_num_err,
    note_pending_thunk, to_numeric, unit, vec_to_list_val,
};

/// The builtin that runs another one with a plan: the plan and the name come before the
/// arguments of the other builtin.
pub(super) const PLANNED: &str = "__planned_comparison";

/// What the program does with the order of two values.
#[derive(Debug, Clone, Copy)]
pub(super) enum CompareOp {
    Operator(BinOp),
    Compare,
    Ordering,
    Min,
    Max,
}

impl CompareOp {
    pub(super) fn operator(op: BinOp) -> Option<Self> {
        matches!(
            op,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        )
        .then_some(Self::Operator(op))
    }

    /// The method of `Eq` or `Ord` with the canonical name `name`.
    pub(super) fn method(name: &str) -> Option<Self> {
        Some(match name {
            "eq" => Self::Operator(BinOp::Eq),
            "Eq.neq" => Self::Operator(BinOp::Ne),
            "compare" => Self::Compare,
            "Ord.ordering" => Self::Ordering,
            "Ord.min" => Self::Min,
            "Ord.max" => Self::Max,
            _ => return None,
        })
    }

    /// The operator or the method that a [`PLANNED`] comparison names.
    pub(super) fn named(name: &str) -> Option<Self> {
        Some(Self::Operator(match name {
            "==" => BinOp::Eq,
            "/=" => BinOp::Ne,
            "<" => BinOp::Lt,
            "<=" => BinOp::Le,
            ">" => BinOp::Gt,
            ">=" => BinOp::Ge,
            _ => return Self::method(name),
        }))
    }

    /// The operator that [`Self::named`] knows by `name`.
    pub(super) fn operator_of(name: &str) -> Option<Self> {
        Self::method(name)
            .is_none()
            .then(|| Self::named(name))
            .flatten()
    }

    /// The name of the operator `op` for [`Self::named`].
    pub(super) const fn operator_name(op: BinOp) -> Option<&'static str> {
        Some(match op {
            BinOp::Eq => "==",
            BinOp::Ne => "/=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            _ => return None,
        })
    }

    pub(super) const fn kind(self) -> CompareKind {
        match self {
            Self::Operator(BinOp::Eq | BinOp::Ne) => CompareKind::Eq,
            _ => CompareKind::Ord,
        }
    }

    /// The method of an instance whose result is the result of the comparison.
    const fn own_method(self) -> Option<&'static str> {
        Some(match self {
            Self::Operator(BinOp::Eq) => "eq",
            Self::Operator(BinOp::Ne) => "neq",
            Self::Operator(_) => return None,
            Self::Compare => "compare",
            Self::Ordering => "ordering",
            Self::Min => "min",
            Self::Max => "max",
        })
    }

    /// Whether this is `max`, for a method that returns one of the values.
    const fn choice(self) -> Option<bool> {
        match self {
            Self::Min => Some(false),
            Self::Max => Some(true),
            _ => None,
        }
    }

    /// The result for the order `ord`. `takes_second` tells which one of two equal values
    /// `min` or `max` returns.
    pub(super) fn result(
        self,
        ord: Ordering,
        takes_second: bool,
        lhs: RuntimeVal,
        rhs: RuntimeVal,
    ) -> RuntimeVal {
        match self {
            Self::Operator(op) => RuntimeVal::Bool(match op {
                BinOp::Eq => ord.is_eq(),
                BinOp::Ne => ord.is_ne(),
                BinOp::Lt => ord.is_lt(),
                BinOp::Le => ord.is_le(),
                BinOp::Gt => ord.is_gt(),
                BinOp::Ge => ord.is_ge(),
                _ => unreachable!("not a comparison"),
            }),
            Self::Compare => RuntimeVal::Int(BigInt::from_i64(ord as i64)),
            Self::Ordering => RuntimeVal::Data {
                type_name: Name::of(&"Ordering"),
                ctor_name: match ord {
                    Ordering::Less => Name::of(&"LT"),
                    Ordering::Equal => Name::of(&"EQ"),
                    Ordering::Greater => Name::of(&"GT"),
                },
                type_module: None,
                fields: Fields::default(),
                field_names: None,
                test_registration: None,
            },
            Self::Min | Self::Max => {
                let is_second = match ord {
                    Ordering::Equal => takes_second,
                    ord => ord.is_lt() == matches!(self, Self::Max),
                };
                if is_second { rhs } else { lhs }
            }
        }
    }
}

/// The parts of two values, compared from the first one.
#[derive(Debug, Clone)]
enum Parts {
    /// The elements from `next` on, then the numbers of elements.
    Fields {
        lhs: Fields,
        rhs: Fields,
        next: usize,
    },
    Lists(Rc<ListCell>, Rc<ListCell>),
}

/// What the outermost constructors of two values tell.
enum Heads {
    Order(Ordering),
    Same(Parts),
}

impl Heads {
    fn fields(lhs: Fields, rhs: Fields) -> Self {
        Self::Same(Parts::Fields { lhs, rhs, next: 0 })
    }
}

/// How the parts of two values are compared.
#[derive(Debug, Clone)]
enum Plans {
    Structural,
    Same(PlanId),
    /// The keys and the values of a map.
    Entries(PlanId, PlanId),
    /// The two bounds of an array and its elements.
    Array(PlanId, PlanId),
    Each(Rc<[PlanId]>),
}

impl Plans {
    fn get(&self, index: usize) -> Option<PlanId> {
        match self {
            Self::Structural => None,
            Self::Same(plan) => Some(*plan),
            Self::Entries(key, value) => Some(if index.is_multiple_of(2) {
                *key
            } else {
                *value
            }),
            Self::Array(bound, elem) => Some(if index < 2 { *bound } else { *elem }),
            Self::Each(plans) => plans.get(index).copied(),
        }
    }

    /// The plans for the parts of the values that `node` compares.
    fn of(node: &CompareNode, value: &RuntimeVal) -> Self {
        match node {
            CompareNode::Structural
            | CompareNode::ByValue
            | CompareNode::Given
            | CompareNode::Method { .. }
            | CompareNode::Via { .. } => Self::Structural,
            CompareNode::Elements(plan) | CompareNode::Down(plan) => Self::Same(*plan),
            CompareNode::Entries { key, value } => Self::Entries(*key, *value),
            CompareNode::Array { index, elem } => Self::Array(*index, *elem),
            CompareNode::Tuple(plans) => Self::Each(Rc::clone(plans)),
            CompareNode::Fields(ctors) => match value {
                RuntimeVal::Data { ctor_name, .. } => ctors
                    .get(ctor_name.as_str())
                    .map_or(Self::Structural, |plans| {
                        Self::Each(plans.as_slice().into())
                    }),
                _ => Self::Structural,
            },
        }
    }
}

/// Two values to compare, by their structure when they have no plan.
#[derive(Debug, Clone)]
struct Pair {
    lhs: RuntimeVal,
    rhs: RuntimeVal,
    plan: Option<PlanId>,
}

/// The pairs of values that are not compared yet.
#[derive(Debug, Clone, Default)]
struct Comparison {
    /// The pair to compare next.
    current: Option<Pair>,
    /// What follows it, the innermost values last.
    pending: Vec<(Parts, Plans)>,
    /// The kind of the method whose result the comparison waits for.
    called: Option<CompareKind>,
    /// The order, when a method decided it.
    decided: Option<Ordering>,
    /// Whether the current pair is inside the two values.
    is_inside: bool,
    /// Whether the two values are floating-point numbers, one of which is NaN.
    is_unordered: bool,
    /// Whether the values have floating-point numbers in them.
    has_floating: bool,
}

enum Compared {
    Order(Ordering),
    /// The comparison needs the value of this thunk to continue.
    Demands(ResolvedThunk),
    /// The comparison needs the result of a method for the current pair.
    Calls(CompareKind, InstanceId, Evidence),
    /// The current pair has to be converted to the second type.
    Converts(TypeId, TypeId, PlanId),
}

impl Comparison {
    fn run(&mut self, order: &ValueOrder<'_>) -> EvalRes<Compared> {
        loop {
            if let Some(ord) = self.decided {
                return Ok(Compared::Order(ord));
            }
            if let Some(Pair { lhs, rhs, plan }) = &self.current {
                if let RuntimeVal::Thunk(thunk) = lhs {
                    return Ok(Compared::Demands(thunk.clone()));
                }
                if let RuntimeVal::Thunk(thunk) = rhs {
                    return Ok(Compared::Demands(thunk.clone()));
                }
                let node = match plan {
                    Some(plan) => order.classes.compare_node(*plan, lhs)?,
                    None => CompareNode::Structural,
                };
                match node {
                    CompareNode::Method { instance, evidence } => {
                        let kind =
                            plan.map_or(CompareKind::Eq, |plan| order.classes.compare_kind(plan));
                        return Ok(Compared::Calls(kind, instance, evidence));
                    }
                    CompareNode::Via { from, to, target } => {
                        return Ok(Compared::Converts(from, to, target));
                    }
                    _ => {}
                }
                if let (RuntimeVal::Floating(x), RuntimeVal::Floating(y)) = (lhs, rhs) {
                    self.has_floating = true;
                    self.is_unordered = !self.is_inside && x.is_unordered(*y);
                }
                match compare_heads(lhs, rhs, order)? {
                    Heads::Order(Ordering::Equal) => {}
                    Heads::Order(ord) => return Ok(Compared::Order(ord)),
                    Heads::Same(parts) => {
                        let is_eq =
                            plan.is_some_and(|p| order.classes.compare_kind(p) == CompareKind::Eq);
                        // `eq` of `Down` takes the values in their order.
                        let parts = match parts {
                            Parts::Fields {
                                lhs: x,
                                rhs: y,
                                next,
                            } if is_eq && is_down(lhs) => Parts::Fields {
                                lhs: y,
                                rhs: x,
                                next,
                            },
                            parts => parts,
                        };
                        self.pending.push((parts, Plans::of(&node, lhs)));
                    }
                }
                self.current = None;
            }
            let Some((parts, plans)) = self.pending.last_mut() else {
                return Ok(Compared::Order(Ordering::Equal));
            };
            let (lhs, rhs, plan) = match parts {
                Parts::Fields { lhs, rhs, next } => {
                    if let (Some(x), Some(y)) = (lhs.get(*next), rhs.get(*next)) {
                        let pair = (x.clone(), y.clone(), plans.get(*next));
                        *next += 1;
                        // The last field of a value does not wait for its comparison.
                        if *next == lhs.len() && *next == rhs.len() {
                            self.pending.pop();
                        }
                        pair
                    } else {
                        let ord = lhs.len().cmp(&rhs.len());
                        if ord.is_ne() {
                            return Ok(Compared::Order(ord));
                        }
                        self.pending.pop();
                        continue;
                    }
                }
                Parts::Lists(lhs, rhs) => {
                    let (x, y) = match (list_uncons_step(lhs), list_uncons_step(rhs)) {
                        (Err(thunk), _) | (_, Err(thunk)) => return Ok(Compared::Demands(thunk)),
                        (Ok(x), Ok(y)) => (x, y),
                    };
                    match (x, y) {
                        (None, None) => {
                            self.pending.pop();
                            continue;
                        }
                        (None, Some(_)) => return Ok(Compared::Order(Ordering::Less)),
                        (Some(_), None) => return Ok(Compared::Order(Ordering::Greater)),
                        (Some((x, xs)), Some((y, ys))) => {
                            (*lhs, *rhs) = (xs, ys);
                            (x, y, plans.get(0))
                        }
                    }
                }
            };
            order.meter.tick_pair()?;
            self.is_inside = true;
            self.current = Some(Pair { lhs, rhs, plan });
        }
    }

    /// Takes the value of the thunk that the comparison demanded, or the result of the
    /// method. The tail of a list keeps its own value.
    fn resume(&mut self, val: RuntimeVal) -> EvalRes<()> {
        if let Some(kind) = self.called.take() {
            let ord = method_order(kind, &val)?;
            self.current = None;
            self.decided = ord.is_ne().then_some(ord);
            return Ok(());
        }
        if let Some(Pair { lhs, rhs, .. }) = &mut self.current {
            if matches!(lhs, RuntimeVal::Thunk(_)) {
                *lhs = val;
            } else {
                *rhs = val;
            }
        }
        Ok(())
    }
}

/// The order that the result `val` of `eq` or `compare` gives.
fn method_order(kind: CompareKind, val: &RuntimeVal) -> EvalRes<Ordering> {
    match (kind, val) {
        (CompareKind::Eq, RuntimeVal::Bool(true)) => return Ok(Ordering::Equal),
        (CompareKind::Eq, RuntimeVal::Bool(false)) => return Ok(Ordering::Less),
        (CompareKind::Eq, _) => {}
        (CompareKind::Ord, val) => {
            if let Some(n) = to_numeric(val).and_then(|n| n.widen_to_int()) {
                return Ok(if n.is_neg() {
                    Ordering::Less
                } else if n.is_zero() {
                    Ordering::Equal
                } else {
                    Ordering::Greater
                });
            }
        }
    }
    Err(Machine::err(
        "E02101",
        format!("`{}` returned a value of another type", kind.method()),
    ))
}

fn is_down(value: &RuntimeVal) -> bool {
    matches!(
        value,
        RuntimeVal::Data { type_name, type_module: None, .. } if type_name == "Down"
    )
}

/// A comparison of the program, which evaluates the thunks that it reaches.
#[derive(Debug, Clone)]
pub(super) struct ProgramComparison {
    op: CompareOp,
    plan: Option<PlanId>,
    lhs: RuntimeVal,
    rhs: RuntimeVal,
    rest: Comparison,
    tail: bool,
    /// The range of the call in a test.
    range: Option<ByteRange>,
}

impl ProgramComparison {
    /// Calls `visit` with each value that is left to compare (Emet ADR 0190).
    pub(super) fn for_each_value(&self, visit: &mut impl FnMut(&RuntimeVal)) {
        [&self.lhs, &self.rhs].into_iter().for_each(&mut *visit);
        if let Some(Pair { lhs, rhs, plan: _ }) = &self.rest.current {
            [lhs, rhs].into_iter().for_each(&mut *visit);
        }
        for (parts, _) in &self.rest.pending {
            match parts {
                Parts::Fields { lhs, rhs, next: _ } => {
                    lhs.iter().chain(rhs.iter()).for_each(&mut *visit);
                }
                Parts::Lists(lhs, rhs) => {
                    for cell in [lhs, rhs] {
                        visit(&RuntimeVal::List(Rc::clone(cell)));
                    }
                }
            }
        }
    }
}

impl<'a> Machine<'a> {
    /// The calls of written methods from the builtins of this machine.
    fn methods(&self) -> Rc<Methods<'a>> {
        if let Some((_, methods)) = &self.order.planned
            && methods.depth == self.non_tail_depth + 1
        {
            return Rc::clone(methods);
        }
        Rc::new(Methods::new(self))
    }

    /// Compares two values with an operator or with a method of `Eq` or `Ord`.
    pub(super) fn compare(
        &mut self,
        op: CompareOp,
        lhs: RuntimeVal,
        rhs: RuntimeVal,
        tail: bool,
        range: Option<ByteRange>,
    ) -> EvalRes<Control> {
        self.compare_planned(op, None, lhs, rhs, tail, range)
    }

    /// [`Self::compare`] for the values of the type of `plan`.
    pub(super) fn compare_planned(
        &mut self,
        op: CompareOp,
        plan: Option<PlanId>,
        lhs: RuntimeVal,
        rhs: RuntimeVal,
        tail: bool,
        range: Option<ByteRange>,
    ) -> EvalRes<Control> {
        if let Some(plan) = plan
            && let Some(method) = op.own_method()
            && let CompareNode::Method { instance, evidence } =
                self.program.classes.compare_node(plan, &lhs)?
            && let Some(function) = self.program.classes.written_method(&instance, method)
        {
            return self.call_method(function, evidence, vec![lhs, rhs], tail);
        }
        let rest = Comparison {
            current: Some(Pair {
                lhs: lhs.clone(),
                rhs: rhs.clone(),
                plan,
            }),
            ..Comparison::default()
        };
        self.continue_comparison(Box::new(ProgramComparison {
            op,
            plan,
            lhs,
            rhs,
            rest,
            tail,
            range,
        }))
    }

    pub(super) fn resume_comparison(
        &mut self,
        mut comparison: Box<ProgramComparison>,
        val: RuntimeVal,
    ) -> EvalRes<Control> {
        if comparison.rest.called.is_some() && matches!(val, RuntimeVal::Thunk(_)) {
            self.kont.push(Frame::Compare(comparison));
            return self.force_or_continue(val, false);
        }
        comparison.rest.resume(val)?;
        self.continue_comparison(comparison)
    }

    fn continue_comparison(&mut self, mut comparison: Box<ProgramComparison>) -> EvalRes<Control> {
        loop {
            let compared = comparison.rest.run(&self.order).map_err(|mut diagnostic| {
                if let Some(range) = comparison.range {
                    diagnostic.add_test_range(range);
                }
                diagnostic
            })?;
            let Compared::Converts(from, to, target) = compared else {
                return self.follow_comparison(comparison, compared);
            };
            if let Some(Pair { lhs, rhs, plan }) = &mut comparison.rest.current {
                *lhs = self.convert(lhs.clone(), from, to)?;
                *rhs = self.convert(rhs.clone(), from, to)?;
                *plan = Some(target);
                comparison.rest.is_inside = true;
            }
        }
    }

    fn follow_comparison(
        &mut self,
        mut comparison: Box<ProgramComparison>,
        compared: Compared,
    ) -> EvalRes<Control> {
        match compared {
            Compared::Converts(..) => self.continue_comparison(comparison),
            Compared::Calls(kind, instance, evidence) => {
                let method = kind.method();
                let function = self
                    .program
                    .classes
                    .written_method(&instance, method)
                    .ok_or_else(|| {
                        Self::err("E02114", format!("the instance has no method `{method}`"))
                    })?;
                let args = match &comparison.rest.current {
                    Some(Pair { lhs, rhs, .. }) => vec![lhs.clone(), rhs.clone()],
                    None => Vec::new(),
                };
                comparison.rest.called = Some(kind);
                self.kont.push(Frame::Compare(comparison));
                self.call_method(function, evidence, args, false)
            }
            Compared::Order(ord) => {
                let ProgramComparison {
                    op,
                    plan,
                    lhs,
                    rhs,
                    rest,
                    tail,
                    ..
                } = *comparison;
                let val = match op {
                    CompareOp::Operator(op) if rest.is_unordered => {
                        RuntimeVal::Bool(op == BinOp::Ne)
                    }
                    _ => {
                        let classes = &self.program.classes;
                        let takes_second = ord.is_eq()
                            && op.choice().is_some_and(|is_max| {
                                classes.takes_second(plan, is_max, rest.has_floating)
                            });
                        op.result(ord, takes_second, lhs, rhs)
                    }
                };
                Ok(Control::ApplyVal { val, tail })
            }
            Compared::Demands(thunk) => {
                self.kont.push(Frame::Compare(comparison));
                self.force_or_continue(RuntimeVal::Thunk(thunk), false)
            }
        }
    }

    /// Calls the method `function` of an instance with the types `evidence`.
    fn call_method(
        &mut self,
        function: Rc<FnDef>,
        evidence: Evidence,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        if function.arity == 0 {
            self.kont.push(Frame::ApplyExcess { extra: args, tail });
            return if evidence.is_empty() {
                self.invoke_or_partial_fn(function, false)
            } else {
                let evidence = self.program.classes.share(evidence);
                self.invoke_with_evidence(function, evidence, false)
            };
        }
        let defining = (!evidence.is_empty()).then(|| {
            let base = function
                .captured_env
                .clone()
                .unwrap_or_else(|| self.program.top_env());
            super::Env::with_evidence(self.program.classes.share(evidence), base)
        });
        let method = RuntimeVal::PartialFn {
            fn_def: function,
            defining,
            args: Fields::default(),
        };
        self.apply_saturated_ctrl(method, args, tail)
    }

    /// The value `val` of the type `from` as a value of the type `to`, which has the same
    /// parts under its newtypes.
    fn convert(&mut self, val: RuntimeVal, from: TypeId, to: TypeId) -> EvalRes<RuntimeVal> {
        if from == to {
            return Ok(val);
        }
        let val = self.force_single_thunk(val)?;
        let classes = &self.program.classes;
        if let RuntimeVal::Data { fields, .. } = &val
            && let [field] = &fields[..]
            && let Some((_, inner)) = classes.newtype(from)
        {
            return self.convert(field.clone(), inner, to);
        }
        if let Some((name, inner)) = classes.newtype(to) {
            let ctor_name = classes.newtype_ctor(&name).unwrap_or_default();
            let field = self.convert(val, from, inner)?;
            let (type_name, module) = split_name(&name);
            return Ok(RuntimeVal::Data {
                type_name: Name::from(type_name),
                ctor_name: Name::from(ctor_name),
                type_module: module.map(Into::into),
                fields: [field].into_iter().collect(),
                field_names: None,
                test_registration: None,
            });
        }
        let parts = classes.converted_parts(&val, from, to);
        match val {
            RuntimeVal::List(cell) => {
                let mut elems = Vec::new();
                for elem in list_cell_to_vec(&cell) {
                    elems.push(match parts.first() {
                        Some(&(from, to)) => self.convert(elem, from, to)?,
                        None => elem,
                    });
                }
                Ok(vec_to_list_val(elems))
            }
            RuntimeVal::Tuple(fields) => Ok(RuntimeVal::Tuple(self.convert_all(fields, &parts)?)),
            RuntimeVal::Data {
                type_name,
                ctor_name,
                type_module,
                fields,
                field_names,
                test_registration,
            } => Ok(RuntimeVal::Data {
                type_name,
                ctor_name,
                type_module,
                fields: self.convert_all(fields, &parts)?,
                field_names,
                test_registration,
            }),
            val => Ok(val),
        }
    }

    fn convert_all(&mut self, fields: Fields, parts: &[(TypeId, TypeId)]) -> EvalRes<Fields> {
        let mut out = Vec::with_capacity(fields.len());
        for (index, field) in fields.into_iter().enumerate() {
            out.push(match parts.get(index) {
                Some(&(from, to)) => self.convert(field, from, to)?,
                None => field,
            });
        }
        Ok(out.into())
    }

    /// The order for a builtin that joins values. The types of the values select the
    /// instances when nothing tells the type.
    pub(super) fn joined_order(&self) -> ValueOrder<'a> {
        let mut order = self.order.clone();
        if order.planned.is_none()
            && let Some(planned) = self.program.classes.unknown_joined()
        {
            order.planned = Some((planned, self.methods()));
        }
        order
    }

    /// The order for a handler that joins values by `planned`, when its type is known.
    pub(super) fn joined_order_by(&self, planned: Option<Planned>) -> ValueOrder<'a> {
        let Some(planned) = planned else {
            return self.joined_order();
        };
        let mut order = self.order.clone();
        order.planned = Some((planned, self.methods()));
        order
    }

    /// Runs the builtin of a [`PLANNED`] call.
    pub(super) fn run_planned(
        &mut self,
        mut args: Vec<RuntimeVal>,
        tail: bool,
        range: Option<ByteRange>,
    ) -> EvalRes<Control> {
        let rest = args.split_off(2);
        let [RuntimeVal::Int(plan), RuntimeVal::String(name)] = args.as_slice() else {
            return Err(Self::err("E02101", "a comparison without a plan"));
        };
        let plan = Planned::decode(plan);
        if let Some(op) = CompareOp::named(name)
            && let Ok([lhs, rhs]) = <[RuntimeVal; 2]>::try_from(rest.clone())
        {
            return self.compare_planned(op, plan.map(Planned::plan), lhs, rhs, tail, range);
        }
        match plan {
            Some(plan) => self.with_plan(plan, |machine| {
                machine.eval_builtin_fn_control_inner(name, rest, tail)
            }),
            None => self.eval_builtin_fn_control_inner(name, rest, tail),
        }
    }

    /// Runs `run` while the builtins compare by `plan`. The frames that a builtin pushes to
    /// continue later keep the plan.
    pub(super) fn with_plan<T>(
        &mut self,
        plan: Planned,
        run: impl FnOnce(&mut Self) -> EvalRes<T>,
    ) -> EvalRes<T> {
        let methods = self.methods();
        let len = self.kont.len();
        let outer = self.order.planned.replace((plan, Rc::clone(&methods)));
        let result = run(self);
        self.order.planned = outer;
        self.stats.trace.extend(methods.trace.take());
        let len = len.min(self.kont.len());
        for frame in &mut self.kont[len..] {
            if matches!(
                frame,
                Frame::StdHo(_) | Frame::RetryBuiltin { .. } | Frame::ForceBuiltinArgs { .. }
            ) {
                let inner = std::mem::replace(frame, Frame::SubcallStop);
                *frame = Frame::Planned(plan, Box::new(inner));
            }
        }
        result
    }
}

/// What a builtin compares values by.
#[derive(Debug, Clone, Copy)]
pub(super) enum Planned {
    /// The values have the type of the plan.
    Values(PlanId),
    /// The builtin joins values of the type of the plan, which can have keys.
    Joined(PlanId),
}

impl Planned {
    const fn plan(self) -> PlanId {
        match self {
            Self::Values(plan) | Self::Joined(plan) => plan,
        }
    }

    pub(super) fn encode(self) -> RuntimeVal {
        let flag = i64::from(matches!(self, Self::Joined(_)));
        RuntimeVal::Int(BigInt::from_i64(i64::from(self.plan().number()) * 2 + flag))
    }

    fn decode(n: &BigInt) -> Option<Self> {
        let n = u32::try_from(crate::fixed_int::to_i64(n)?).ok()?;
        let plan = PlanId::from_number(n / 2);
        Some(if n % 2 == 0 {
            Self::Values(plan)
        } else {
            Self::Joined(plan)
        })
    }
}

/// Calls the written methods inside a builtin.
pub(super) struct Methods<'a> {
    program: &'a Program,
    config: &'a EvalConfig,
    effective_config: EvalConfig,
    host_handler: Option<&'a dyn HostEffectHandler>,
    cafs: super::Cafs,
    depth: usize,
    trace: std::cell::RefCell<Vec<String>>,
    #[cfg(test)]
    merges_steps: bool,
}

impl<'a> Methods<'a> {
    pub(super) fn new(machine: &Machine<'a>) -> Self {
        Self {
            program: machine.program,
            config: machine.config,
            effective_config: machine.effective_config.clone(),
            host_handler: machine.host_handler,
            cafs: Rc::clone(&machine.cafs),
            depth: machine.non_tail_depth + 1,
            trace: std::cell::RefCell::default(),
            #[cfg(test)]
            merges_steps: machine.merges_steps,
        }
    }

    fn compare(
        &self,
        plan: PlanId,
        a: &RuntimeVal,
        b: &RuntimeVal,
        meter: &Rc<StepMeter>,
    ) -> EvalRes<Ordering> {
        let mut machine = Machine {
            program: self.program,
            config: self.config,
            effective_config: self.effective_config.clone(),
            host_handler: self.host_handler,
            rng: TestRng::new(self.config.seed),
            stats: EvalStats::default(),
            profiler: None,
            #[cfg(test)]
            merges_steps: self.merges_steps,
            order: ValueOrder::new(self.program, Rc::clone(meter)),
            _reentrant_guard: None,
            non_tail_depth: self.depth,
            id: super::next_machine_id(),
            kont: vec![Frame::SubcallStop],
            target_type_hints: Vec::new(),
            exit_code: None,
            cafs: Rc::clone(&self.cafs),
        };
        let kind = self.program.classes.compare_kind(plan);
        let op = match kind {
            CompareKind::Eq => CompareOp::Operator(BinOp::Eq),
            CompareKind::Ord => CompareOp::Compare,
        };
        let control = machine.compare_planned(op, Some(plan), a.clone(), b.clone(), true, None)?;
        let val = machine.run_to_value(control)?;
        let val = machine.force_single_thunk(val)?;
        self.trace.borrow_mut().append(&mut machine.stats.trace);
        method_order(kind, &val)
    }
}

impl<'a> ValueOrder<'a> {
    pub(super) fn new(program: &'a Program, meter: Rc<StepMeter>) -> Self {
        Self {
            ctor_order: &program.ctor_order,
            classes: &program.classes,
            planned: None,
            meter,
        }
    }

    /// The order of the keys of the values that a builtin joins.
    pub(super) fn keys(&self) -> Self {
        self.part(0, Planned::Values, CompareKind::Ord)
    }

    /// The order for the part `index` of the values that a builtin joins.
    pub(super) fn joined_part(&self, index: usize) -> Self {
        self.part(index, Planned::Joined, CompareKind::Ord)
    }

    /// The fixed-width integer that the values, which are a `Sum` or a `Product`, have.
    pub(super) fn total_type(&self) -> Option<FixedTy> {
        self.classes.total_type(self.joined_plan()?)
    }

    /// The order for the type that the `Semigroup` instance of the values is derived via.
    pub(super) fn joined_via(&self) -> Self {
        let plan = self
            .joined_plan()
            .and_then(|plan| self.classes.joined_via(plan));
        plan.map_or_else(|| self.unknown_part(), |plan| self.joined_by(plan))
    }

    /// The orders for the `count` fields of the constructor `ctor`, which a builtin joins.
    pub(super) fn joined_fields(&self, ctor: &str, count: usize) -> Vec<Self> {
        let plans = self
            .joined_plan()
            .and_then(|plan| self.classes.joined_fields(plan, ctor));
        match plans {
            Some(plans) if plans.len() == count => {
                plans.into_iter().map(|plan| self.joined_by(plan)).collect()
            }
            _ => vec![self.unknown_part(); count],
        }
    }

    fn joined_plan(&self) -> Option<PlanId> {
        match self.planned {
            Some((Planned::Joined(plan), _)) => Some(plan),
            _ => None,
        }
    }

    fn joined_by(&self, plan: PlanId) -> Self {
        let mut order = self.clone();
        if let Some((planned, _)) = &mut order.planned {
            *planned = Planned::Joined(plan);
        }
        order
    }

    /// The order for parts whose types are not known.
    pub(super) fn unknown_part(&self) -> Self {
        self.part(usize::MAX, Planned::Joined, CompareKind::Ord)
    }

    /// The value of `min` or `max` for `x` and `y`.
    pub(super) fn choose(
        &self,
        op: CompareOp,
        x: RuntimeVal,
        y: RuntimeVal,
    ) -> EvalRes<RuntimeVal> {
        let ord = compare_vals(&x, &y, self)?;
        let plan = match &self.planned {
            Some((Planned::Values(plan), _)) => Some(*plan),
            _ => None,
        };
        let takes_second = ord.is_eq()
            && op.choice().is_some_and(|is_max| {
                let has_floating = matches!(x, RuntimeVal::Floating(_));
                self.classes.takes_second(plan, is_max, has_floating)
            });
        Ok(op.result(ord, takes_second, x, y))
    }

    fn part(&self, index: usize, planned: fn(PlanId) -> Planned, kind: CompareKind) -> Self {
        let mut order = self.clone();
        if let Some((Planned::Joined(plan), _)) = &self.planned {
            let part = self.classes.type_argument(*plan, index, kind);
            if let Some((plan, _)) = &mut order.planned {
                *plan = planned(part);
            }
        }
        order
    }
}

/// Compares two values inside a builtin, which does not evaluate thunks. A thunk that is not
/// evaluated yet is noted for the machine, which runs the builtin again.
pub(super) fn compare_vals(
    a: &RuntimeVal,
    b: &RuntimeVal,
    order: &ValueOrder<'_>,
) -> EvalRes<Ordering> {
    if let Some((Planned::Values(plan), methods)) = &order.planned {
        return methods.compare(*plan, a, b, &order.meter);
    }
    let mut comparison = match compare_heads(a, b, order) {
        Ok(Heads::Order(ord)) => return Ok(ord),
        Ok(Heads::Same(parts)) => Comparison {
            pending: vec![(parts, Plans::Structural)],
            ..Comparison::default()
        },
        Err(_) if [a, b].iter().any(|val| matches!(val, RuntimeVal::Thunk(_))) => Comparison {
            current: Some(Pair {
                lhs: a.clone(),
                rhs: b.clone(),
                plan: None,
            }),
            ..Comparison::default()
        },
        Err(err) => return Err(err),
    };
    loop {
        match comparison.run(order)? {
            Compared::Order(ord) => return Ok(ord),
            Compared::Demands(thunk) => match thunk.map_done(Clone::clone) {
                Some(val) if comparison.current.is_some() => comparison.resume(val)?,
                _ => {
                    note_pending_thunk(thunk);
                    return Err(not_comparable());
                }
            },
            Compared::Calls(..) | Compared::Converts(..) => return Err(not_comparable()),
        }
    }
}

/// Sorts `items`, equal ones in their order. The order need not be total: the first half and
/// the rest are sorted alone, and a later item comes first only when it is less.
pub(super) fn merge_sort<T>(
    mut items: Vec<T>,
    compare: &mut dyn FnMut(&T, &T) -> EvalRes<Ordering>,
) -> EvalRes<Vec<T>> {
    if items.len() < 2 {
        return Ok(items);
    }
    let rest = items.split_off(items.len() / 2);
    let len = items.len() + rest.len();
    let mut lhs = merge_sort(items, compare)?.into_iter().peekable();
    let mut rhs = merge_sort(rest, compare)?.into_iter().peekable();
    let mut out = Vec::with_capacity(len);
    while let (Some(x), Some(y)) = (lhs.peek(), rhs.peek()) {
        let next = if compare(x, y)?.is_gt() {
            rhs.next()
        } else {
            lhs.next()
        };
        out.extend(next);
    }
    out.extend(lhs);
    out.extend(rhs);
    Ok(out)
}

fn not_comparable() -> Box<crate::diagnostic::Diagnostic> {
    Machine::err("E02101", "values are not comparable")
}

/// The position of the constructor `ctor` in its type. A name that two modules give
/// different positions is only listed with the module (see [`unit`]).
fn ctor_rank(order: &BTreeMap<String, usize>, module: Option<&str>, ctor: &str) -> usize {
    order
        .get(ctor)
        .or_else(|| order.get(&unit::module_ctor_key(module, ctor)))
        .copied()
        .unwrap_or(0)
}

fn compare_heads(a: &RuntimeVal, b: &RuntimeVal, order: &ValueOrder<'_>) -> EvalRes<Heads> {
    if let (Some(na), Some(nb)) = (to_numeric(a), to_numeric(b)) {
        let order = na.checked_cmp(&nb, &mut ComparisonMeter(&order.meter));
        return order.map(Heads::Order).map_err(map_num_err);
    }
    let ord = match (a, b) {
        (RuntimeVal::Unit, RuntimeVal::Unit) => Ordering::Equal,
        (RuntimeVal::Bool(x), RuntimeVal::Bool(y)) => x.cmp(y),
        (RuntimeVal::Char(x), RuntimeVal::Char(y)) => x.cmp(y),
        (RuntimeVal::String(x), RuntimeVal::String(y))
        | (RuntimeVal::Symbol(x), RuntimeVal::Symbol(y)) => x.cmp(y),
        (RuntimeVal::Bytes(x), RuntimeVal::Bytes(y))
        | (RuntimeVal::ByteString(x), RuntimeVal::ByteString(y)) => x.as_slice().cmp(y.as_slice()),
        (RuntimeVal::Text(x), RuntimeVal::Text(y)) => x.as_str().cmp(y.as_str()),
        (RuntimeVal::IntSetTree(x), RuntimeVal::IntSetTree(y)) => x.to_vec().cmp(&y.to_vec()),
        (RuntimeVal::GraphVal(x), RuntimeVal::GraphVal(y)) => {
            (x.bounds, &x.edge_list).cmp(&(y.bounds, &y.edge_list))
        }
        (
            RuntimeVal::HostOpaque {
                type_tag: t1,
                handle: h1,
            },
            RuntimeVal::HostOpaque {
                type_tag: t2,
                handle: h2,
            },
        ) if t1 == t2 => h1.cmp(h2),
        (RuntimeVal::MapTree(x), RuntimeVal::MapTree(y)) => {
            let entries = |tree: Vec<(RuntimeVal, RuntimeVal)>| {
                tree.into_iter().flat_map(|(k, v)| [k, v]).collect()
            };
            return Ok(Heads::fields(entries(x.to_vec()), entries(y.to_vec())));
        }
        (RuntimeVal::IntMapTree(x), RuntimeVal::IntMapTree(y)) => {
            let entries = |tree: Vec<(i64, RuntimeVal)>| {
                tree.into_iter()
                    .flat_map(|(k, v)| [RuntimeVal::Int(BigInt::from_i64(k)), v])
                    .collect()
            };
            return Ok(Heads::fields(entries(x.to_vec()), entries(y.to_vec())));
        }
        (RuntimeVal::SetTree(x), RuntimeVal::SetTree(y)) => {
            return Ok(Heads::fields(x.to_vec().into(), y.to_vec().into()));
        }
        (RuntimeVal::SeqTree(x), RuntimeVal::SeqTree(y)) => {
            return Ok(Heads::fields(x.to_vec().into(), y.to_vec().into()));
        }
        (RuntimeVal::ArrayVal(x), RuntimeVal::ArrayVal(y)) => {
            let parts = |array: &super::ArrayData| {
                [&array.lo, &array.hi]
                    .into_iter()
                    .chain(array.elems.iter())
                    .cloned()
                    .collect()
            };
            return Ok(Heads::fields(parts(x), parts(y)));
        }
        (RuntimeVal::DenseArrayVal(x), RuntimeVal::DenseArrayVal(y)) => {
            return Ok(Heads::fields(x.to_vec().into(), y.to_vec().into()));
        }
        (RuntimeVal::Tuple(x), RuntimeVal::Tuple(y)) if x.len() == y.len() => {
            return Ok(Heads::fields(x.clone(), y.clone()));
        }
        (RuntimeVal::List(x), RuntimeVal::List(y)) => {
            return Ok(Heads::Same(Parts::Lists(Rc::clone(x), Rc::clone(y))));
        }
        (RuntimeVal::Bytes(x), RuntimeVal::Data { type_name, .. }) if type_name == "Bytes" => {
            return compare_heads(&bytes_runtime_data(x), b, order);
        }
        (RuntimeVal::Data { type_name, .. }, RuntimeVal::Bytes(y)) if type_name == "Bytes" => {
            return compare_heads(a, &bytes_runtime_data(y), order);
        }
        (
            RuntimeVal::Data {
                type_name: t1,
                ctor_name: c1,
                type_module: m1,
                fields: f1,
                ..
            },
            RuntimeVal::Data {
                type_name: t2,
                ctor_name: c2,
                type_module: m2,
                fields: f2,
                ..
            },
        ) if t1 == t2 => {
            // `Down` of the standard library reverses the order.
            if t1 == "Down" && m1.is_none() && f1.len() == 1 && f2.len() == 1 {
                return Ok(Heads::fields(f2.clone(), f1.clone()));
            }
            let ord = if c1 == c2 {
                Ordering::Equal
            } else {
                ctor_rank(order.ctor_order, m1.as_deref(), c1).cmp(&ctor_rank(
                    order.ctor_order,
                    m2.as_deref(),
                    c2,
                ))
            };
            if ord.is_eq() {
                return Ok(Heads::fields(f1.clone(), f2.clone()));
            }
            ord
        }
        (RuntimeVal::Floating(x), RuntimeVal::Floating(y)) => x.compare(*y),
        _ => return Err(not_comparable()),
    };
    Ok(Heads::Order(ord))
}
