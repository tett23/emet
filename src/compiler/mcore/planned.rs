//! The comparisons that call the written methods of `Eq` and `Ord` (Emet ADR 0152).
//!
//! Each type whose values reach a written instance gets a function that compares two values:
//! it calls the methods of the written instances and the functions of the types inside it.
//! The equality of two values is a `Bool`, and their order is the `Int` `-1`, `0`, or `1`.

use std::collections::{BTreeMap, BTreeSet};

use crate::comparison::{CompareKind, CompareNode, PlanId, split_name};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag};
use crate::instances::Evidence;
use crate::type_table::TypeId;

use super::comparisons::{alt, bool_lit, case, if_, let_, order_lit, prim, var};
use super::dictionaries::{GivenDict, function};
use super::{
    CoreAltTag, CoreExpr, CoreFunc, CtorMeta, FnLowerScope, LowerCtx, OperandRepr, PrimOp, Purity,
    build_saturated_call, copies, standard_name,
};

/// The most types whose functions one comparison needs.
const MAX_TYPES: usize = 256;

/// Before the name of a comparison in the name of a function of the standard library that
/// calls it in the place of `eq`.
pub(super) const BY: &str = "__by_";

/// The functions of the standard library with a body that calls `eq`.
const EQ_FUNCTIONS: [(&str, usize); 2] = [("List.elem", 2), ("List.nub", 1)];

/// What compares the values of a type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Comparer {
    /// An operator on the values.
    Repr(OperandRepr),
    /// A function that this module makes.
    Planned(String),
    /// The method of an instance, whose `compare` can return any `Int`.
    Method(String),
}

/// Where the comparison is written.
#[derive(Clone, Copy)]
pub(super) struct Site<'a> {
    pub(super) span: Option<ByteRange>,
    pub(super) scope: &'a FnLowerScope,
}

impl LowerCtx {
    /// What compares the values at `span` with the method of `kind`, when their type reaches
    /// a written instance.
    pub(super) fn planned_comparer(
        &mut self,
        kind: CompareKind,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<Comparer> {
        let site = Site { span, scope };
        let ty = self.planned_type(kind, site)?;
        Some(self.comparer(ty, kind, site, bag))
    }

    /// The type of the values that are compared at `site`, when it reaches a written instance.
    fn planned_type(&mut self, kind: CompareKind, site: Site<'_>) -> Option<TypeId> {
        let Site { span, scope } = site;
        let sites = self.class_sites.get(&scope.module_id)?;
        let ty = sites.numbers.operands.get(&span?)?.ty.clone();
        let ty = self.copies.types_mut().intern(&ty);
        if scope.growth_of.is_some() && self.copies.plans.has_written() {
            self.add_comparison_flows(ty, kind, site);
        }
        let ty = self.copies.types_mut().substitute(ty, &scope.evidence);
        // A version of a function without its evidence does not run this comparison.
        let types = self.copies.types();
        if !types.variables(ty).is_empty() {
            return None;
        }
        let is_planned = self.copies.plans.reaches(types, ty, kind);
        (is_planned || self.compares_by_dictionary(ty, kind)).then_some(ty)
    }

    /// Whether `max`, or `min`, at `span` returns the second one of two equal values, whose
    /// type reaches a written instance.
    pub(super) fn takes_second(
        &mut self,
        is_max: bool,
        kind: CompareKind,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> bool {
        self.planned_type(kind, Site { span, scope })
            .is_some_and(|ty| {
                let plan = self.copies.plans.plan(ty, kind);
                self.copies.takes_second(plan, is_max)
            })
    }

    /// The method `neq` that the instance for the values of `/=` at `span` writes.
    pub(super) fn written_neq(
        &mut self,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<String> {
        let kind = CompareKind::Eq;
        let ty = self.planned_type(kind, Site { span, scope })?;
        if self.compares_by_dictionary(ty, kind) {
            self.set_dictionary_site((scope.module_id.clone(), span));
            return self.dictionary_method((kind.class(), "neq"), &[ty], &Evidence::new(), scope);
        }
        let plan = self.copies.plans.plan(ty, kind);
        let CompareNode::Method { instance, evidence } = self.copies.plan_node(plan) else {
            return None;
        };
        self.written_copy(
            (kind.class(), "neq"),
            (&instance, evidence),
            span,
            scope,
            bag,
        )
    }

    /// Adds the types that a comparison of `ty`, which has the type variables of the
    /// function around it, gives to the methods.
    fn add_comparison_flows(&mut self, ty: TypeId, kind: CompareKind, site: Site<'_>) {
        let (Some(caller), Some(span)) = (site.scope.growth_of.clone(), site.span) else {
            return;
        };
        let first = self.copies.plans.plan(ty, kind);
        let mut seen = BTreeSet::from([first]);
        let mut queue = vec![first];
        while let Some(plan) = queue.pop() {
            let node = self.copies.plan_node(plan);
            if let CompareNode::Method { .. } = node {
                let ty = self.copies.plans.compared_type(plan);
                let call = copies::growing_call(kind.method(), span, site.scope);
                let neq = (kind == CompareKind::Eq).then_some("neq");
                for method in neq.into_iter().chain([kind.method()]) {
                    let method = (kind.class(), method);
                    self.copies
                        .add_method_flows(&caller, method, &[ty], &BTreeMap::new(), &call);
                }
            }
            if seen.len() > MAX_TYPES {
                return;
            }
            queue.extend(parts(&node).into_iter().filter(|&part| seen.insert(part)));
        }
    }

    fn comparer(
        &mut self,
        ty: TypeId,
        kind: CompareKind,
        site: Site<'_>,
        bag: &mut DiagnosticBag,
    ) -> Comparer {
        if self.compares_by_dictionary(ty, kind) {
            self.set_dictionary_site((site.scope.module_id.clone(), site.span));
            let method = (kind.class(), kind.method());
            return match self.dictionary_method(method, &[ty], &Evidence::new(), site.scope) {
                Some(method) => Comparer::Method(method),
                None => Comparer::Repr(self.compared_repr(ty, site.span, site.scope)),
            };
        }
        let first = self.copies.plans.plan(ty, kind);
        let mut queue = vec![first];
        let mut made: Vec<(PlanId, CompareNode)> = Vec::new();
        while let Some(plan) = queue.pop() {
            if self.comparers.contains_key(&plan) {
                continue;
            }
            let node = self.copies.plan_node(plan);
            let part = self.copies.plans.compared_type(plan);
            let comparer = match &node {
                CompareNode::Structural | CompareNode::ByValue => {
                    Comparer::Repr(self.compared_repr(part, site.span, site.scope))
                }
                CompareNode::Method { instance, evidence } => {
                    let method = self.written_copy(
                        (kind.class(), kind.method()),
                        (instance, evidence.clone()),
                        site.span,
                        site.scope,
                        bag,
                    );
                    Comparer::Method(method.unwrap_or_else(|| kind.method().to_owned()))
                }
                _ => {
                    if made.len() == MAX_TYPES {
                        self.report_too_many(ty, site, bag);
                        break;
                    }
                    queue.extend(parts(&node));
                    let name = self.fresh(&format!("__compare_{}", kind.method()));
                    self.fn_arities.insert(name.clone(), 2);
                    made.push((plan, node));
                    Comparer::Planned(name)
                }
            };
            self.comparers.insert(plan, comparer);
        }
        for (plan, node) in made {
            let Some(Comparer::Planned(name)) = self.comparers.get(&plan).cloned() else {
                continue;
            };
            let body = self.comparer_body(plan, &node, kind, site);
            self.extra_funcs.push(CoreFunc {
                name,
                is_pub: false,
                params: vec!["x".to_owned(), "y".to_owned()],
                return_type: None,
                purity: Purity::PartialPure,
                body,
            });
        }
        self.known_comparer(first)
    }

    /// The function that compares the values of `ty` by its structure, whose arguments are
    /// given or are too many for a function each (Emet ADR 0154).
    pub(super) fn structure_comparer(
        &mut self,
        ty: TypeId,
        kind: CompareKind,
        dicts: &[GivenDict],
        site: Site<'_>,
        bag: &mut DiagnosticBag,
    ) -> Comparer {
        if !self.compares_by_dictionary(ty, kind) {
            return self.comparer(ty, kind, site, bag);
        }
        let plan = self.copies.plans.plan(ty, kind);
        if let Some(comparer) = self.comparers.get(&plan) {
            return comparer.clone();
        }
        let name = self.fresh(&format!("__compare_{}_by", kind.method()));
        let params = || dicts.iter().map(|dict| dict.var.clone());
        let own = params().map(CoreExpr::Var).collect();
        let comparer = Comparer::Planned(self.with_dictionaries(name.clone(), own, 2));
        self.comparers.insert(plan, comparer.clone());
        let node = self.copies.expanded_node(ty, kind);
        for part in parts(&node) {
            if !self.comparers.contains_key(&part) {
                let ty = self.copies.plans.compared_type(part);
                let comparer = self.comparer(ty, kind, site, bag);
                self.comparers.insert(part, comparer);
            }
        }
        let body = self.comparer_body(plan, &node, kind, site);
        let params = params().chain(["x".to_owned(), "y".to_owned()]);
        self.extra_funcs
            .push(function(&name, params.collect(), body));
        comparer
    }

    /// The comparer of `plan`. After an error for too many types, some have none.
    fn known_comparer(&self, plan: PlanId) -> Comparer {
        let known = self.comparers.get(&plan).cloned();
        known.unwrap_or(Comparer::Repr(OperandRepr::Other))
    }

    fn report_too_many(&self, ty: TypeId, site: Site<'_>, bag: &mut DiagnosticBag) {
        let shown = self.copies.types().show(ty);
        bag.push(Diagnostic::error(
            copies::CODE,
            self.span(&site.scope.module_id, site.span),
            format!(
                "comparison of `{shown}` needs functions for more than {MAX_TYPES} types, \
                 since the type grows inside itself"
            ),
        ));
    }

    /// Compares `x` and `y` with `comparer`. The order is `-1`, `0`, or `1`.
    fn compare_with(
        &mut self,
        comparer: &Comparer,
        kind: CompareKind,
        x: CoreExpr,
        y: CoreExpr,
        is_tail: bool,
    ) -> CoreExpr {
        match comparer {
            Comparer::Repr(repr) => {
                let op = match kind {
                    CompareKind::Eq => PrimOp::Eq,
                    CompareKind::Ord => PrimOp::Compare,
                };
                prim(op, *repr, x, y)
            }
            Comparer::Planned(function) => self.saturated(function.clone(), vec![x, y], 2, is_tail),
            Comparer::Method(function) => {
                let arity = self.fn_arities.get(function).copied().unwrap_or(2);
                let is_eq = kind == CompareKind::Eq;
                let result = self.saturated(function.clone(), vec![x, y], arity, is_tail && is_eq);
                if is_eq {
                    return result;
                }
                let order = self.fresh("order");
                let is = |op| prim(op, OperandRepr::Exact, var(&order), order_lit(0));
                let body = if_(
                    is(PrimOp::Lt),
                    order_lit(-1),
                    if_(is(PrimOp::Gt), order_lit(1), order_lit(0)),
                );
                let_(order, result, body)
            }
        }
    }

    /// The operator `op` on `x` and `y`. Only `==` can be a tail call.
    pub(super) fn planned_operator(
        &mut self,
        op: PrimOp,
        comparer: &Comparer,
        x: CoreExpr,
        y: CoreExpr,
        is_tail: bool,
    ) -> CoreExpr {
        match op {
            PrimOp::Eq => self.compare_with(comparer, CompareKind::Eq, x, y, is_tail),
            PrimOp::Ne => {
                let equal = self.compare_with(comparer, CompareKind::Eq, x, y, false);
                if_(equal, bool_lit(false), bool_lit(true))
            }
            _ => {
                if let Comparer::Method(function) = comparer
                    && let Some(operator) = self.dictionary_operator(function, op)
                {
                    return self.saturated(operator, vec![x, y], 2, is_tail);
                }
                self.ordered(op, comparer, x, y)
            }
        }
    }

    /// The operator `op`, one of `<`, `<=`, `>`, and `>=`, by the order of `x` and `y`. For
    /// NaN, `compare` returns `1` although each of these is false.
    pub(super) fn ordered(
        &mut self,
        op: PrimOp,
        comparer: &Comparer,
        x: CoreExpr,
        y: CoreExpr,
    ) -> CoreExpr {
        if let Comparer::Repr(repr @ OperandRepr::Float(_)) = comparer {
            return prim(op, *repr, x, y);
        }
        let order = self.planned_order(comparer, x, y, false);
        prim(op, OperandRepr::Exact, order, order_lit(0))
    }

    /// The result of `compare` for `x` and `y`: that of a written method as it is.
    pub(super) fn planned_order(
        &mut self,
        comparer: &Comparer,
        x: CoreExpr,
        y: CoreExpr,
        is_tail: bool,
    ) -> CoreExpr {
        if let Comparer::Method(function) = comparer {
            let arity = self.fn_arities.get(function).copied().unwrap_or(2);
            return self.saturated(function.clone(), vec![x, y], arity, is_tail);
        }
        self.compare_with(comparer, CompareKind::Ord, x, y, is_tail)
    }

    fn comparer_body(
        &mut self,
        plan: PlanId,
        node: &CompareNode,
        kind: CompareKind,
        site: Site<'_>,
    ) -> CoreExpr {
        let ty = self.copies.plans.compared_type(plan);
        match node {
            CompareNode::Elements(elem) if self.copies.types().head_name(ty) == Some("List") => {
                self.compare_lists(plan, *elem, kind)
            }
            CompareNode::Tuple(plans) => {
                let tag = CoreAltTag::Tuple { arity: plans.len() };
                self.compare_constructor(&tag, plans, kind, None)
            }
            CompareNode::Down(value) => {
                let tag = ctor_tag(&self.base_ctors["Down"]);
                self.compare_constructor(&tag, &[*value], kind, None)
            }
            CompareNode::Fields(ctors) => self.compare_data(ty, ctors, kind),
            CompareNode::Via { from, to, target } => {
                let x = self.converted(var("x"), *from, *to);
                let y = self.converted(var("y"), *from, *to);
                let comparer = self.known_comparer(*target);
                self.compare_with(&comparer, kind, x, y, false)
            }
            // The compiled programs do not have the builtins that make the other sequences.
            _ => {
                let repr = self.compared_repr(ty, site.span, site.scope);
                self.compare_with(&Comparer::Repr(repr), kind, var("x"), var("y"), false)
            }
        }
    }

    fn compare_lists(&mut self, plan: PlanId, elem: PlanId, kind: CompareKind) -> CoreExpr {
        let result = |order: i64| match kind {
            CompareKind::Eq => bool_lit(order == 0),
            CompareKind::Ord => order_lit(order),
        };
        let xs = [self.fresh("x"), self.fresh("xs")];
        let ys = [self.fresh("y"), self.fresh("ys")];
        let both = self.compare_parts(&[elem, plan], &xs, &ys, kind, false);
        let empty = case(
            var("y"),
            vec![
                alt(CoreAltTag::ListNil, Vec::new(), result(0)),
                alt(
                    CoreAltTag::ListCons,
                    vec![self.fresh("y"), self.fresh("ys")],
                    result(-1),
                ),
            ],
            None,
        );
        let cons = case(
            var("y"),
            vec![
                alt(CoreAltTag::ListNil, Vec::new(), result(1)),
                alt(CoreAltTag::ListCons, ys.to_vec(), both),
            ],
            None,
        );
        case(
            var("x"),
            vec![
                alt(CoreAltTag::ListNil, Vec::new(), empty),
                alt(CoreAltTag::ListCons, xs.to_vec(), cons),
            ],
            None,
        )
    }

    fn compare_data(
        &mut self,
        ty: TypeId,
        ctors: &BTreeMap<String, Vec<PlanId>>,
        kind: CompareKind,
    ) -> CoreExpr {
        let mut metas: Vec<(CtorMeta, &Vec<PlanId>)> = ctors
            .iter()
            .filter_map(|(ctor, plans)| Some((self.compared_ctor(ty, ctor)?, plans)))
            .collect();
        metas.sort_by_key(|(meta, _)| meta.order);
        let mut alts = Vec::with_capacity(metas.len());
        for (index, (meta, plans)) in metas.iter().enumerate() {
            let other = (metas.len() > 1).then(|| match kind {
                CompareKind::Eq => bool_lit(false),
                CompareKind::Ord if index == 0 => order_lit(-1),
                CompareKind::Ord => {
                    let before = metas[..index]
                        .iter()
                        .map(|(meta, plans)| {
                            let bindings = plans.iter().map(|_| self.fresh("f")).collect();
                            alt(ctor_tag(meta), bindings, order_lit(1))
                        })
                        .collect();
                    case(var("y"), before, Some(order_lit(-1)))
                }
            });
            let CoreExpr::Case { alts: inner, .. } =
                self.compare_constructor(&ctor_tag(meta), plans, kind, other)
            else {
                continue;
            };
            alts.extend(inner);
        }
        if alts.is_empty() {
            return CoreExpr::MatchFail;
        }
        case(var("x"), alts, None)
    }

    /// Compares `x` and `y` when both have the constructor `tag`. `other` is the result when
    /// only `x` has it.
    fn compare_constructor(
        &mut self,
        tag: &CoreAltTag,
        plans: &[PlanId],
        kind: CompareKind,
        other: Option<CoreExpr>,
    ) -> CoreExpr {
        let is_down = kind == CompareKind::Ord
            && matches!(tag, CoreAltTag::Ctor { ctor_name, .. }
                if *ctor_name == self.base_ctors["Down"].ctor_name)
            && plans.len() == 1;
        let mut names =
            |prefix: &str| -> Vec<String> { plans.iter().map(|_| self.fresh(prefix)).collect() };
        let (xs, ys) = (names("x"), names("y"));
        let body = self.compare_parts(plans, &xs, &ys, kind, is_down);
        let inner = case(var("y"), vec![alt(tag.clone(), ys, body)], other);
        case(var("x"), vec![alt(tag.clone(), xs, inner)], None)
    }

    /// Compares the parts from the first. The last comparison is in the tail position.
    fn compare_parts(
        &mut self,
        plans: &[PlanId],
        xs: &[String],
        ys: &[String],
        kind: CompareKind,
        swapped: bool,
    ) -> CoreExpr {
        let mut result: Option<CoreExpr> = None;
        for ((plan, x), y) in plans.iter().zip(xs).zip(ys).rev() {
            let (x, y) = if swapped { (y, x) } else { (x, y) };
            let comparer = self.known_comparer(*plan);
            let order = self.compare_with(&comparer, kind, var(x), var(y), result.is_none());
            result = Some(match (result, kind) {
                (None, _) => order,
                (Some(rest), CompareKind::Eq) => if_(order, rest, bool_lit(false)),
                (Some(rest), CompareKind::Ord) => {
                    let name = self.fresh("order");
                    let is_equal = prim(PrimOp::Eq, OperandRepr::Exact, var(&name), order_lit(0));
                    let_(name.clone(), order, if_(is_equal, rest, var(&name)))
                }
            });
        }
        result.unwrap_or_else(|| match kind {
            CompareKind::Eq => bool_lit(true),
            CompareKind::Ord => order_lit(0),
        })
    }

    /// The constructor `ctor` of the type `ty`.
    fn compared_ctor(&self, ty: TypeId, ctor: &str) -> Option<CtorMeta> {
        let (name, _) = self.copies.types().parts(ty)?;
        let origin = &self.copies.plans.data(name)?.origin;
        self.module_ctors
            .get(&(origin.clone(), ctor.to_owned()))
            .or_else(|| self.base_ctors.get(ctor))
            .or_else(|| self.std_ctors.get(ctor))
            .filter(|meta| meta.type_name == split_name(name).0)
            .cloned()
    }

    /// The value `x` of the type `from` as a value of the type `to`, which has the same parts
    /// under its newtypes.
    fn converted(&mut self, x: CoreExpr, from: TypeId, to: TypeId) -> CoreExpr {
        if from == to {
            return x;
        }
        if let Some((meta, inner)) = self.newtype(from) {
            let field = self.fresh("field");
            let body = self.converted(var(&field), inner, to);
            return case(x, vec![alt(ctor_tag(&meta), vec![field], body)], None);
        }
        if let Some((meta, inner)) = self.newtype(to) {
            let field = self.converted(x, from, inner);
            return CoreExpr::MakeCon {
                type_name: meta.type_name,
                type_module: meta.type_module,
                tag: meta.tag,
                ctor_name: meta.ctor_name,
                field_names: meta.field_names,
                fields: vec![field],
            };
        }
        let function = self.conversion(from, to);
        build_saturated_call(function, vec![x], 1, false)
    }

    fn newtype(&mut self, ty: TypeId) -> Option<(CtorMeta, TypeId)> {
        let (name, _) = self.copies.types().parts(ty)?;
        let name = name.to_owned();
        let ctor = self.copies.plans.data(&name)?.newtype_ctor()?.to_owned();
        let field = self.copies.data_fields(&name, ty)?.pop()?.1.pop()?;
        Some((self.compared_ctor(ty, &ctor)?, field))
    }

    /// The function that converts the parts of a value whose type keeps its constructor.
    fn conversion(&mut self, from: TypeId, to: TypeId) -> String {
        if let Some(name) = self.conversions.get(&(from, to)) {
            return name.clone();
        }
        let name = self.fresh("__convert");
        self.fn_arities.insert(name.clone(), 1);
        self.conversions.insert((from, to), name.clone());
        let types = self.copies.types();
        let parts = |ty| {
            let (name, args) = types.parts(ty)?;
            Some((name.to_owned(), args))
        };
        let body = match (parts(from), parts(to)) {
            (Some((head, xs)), Some((other, ys))) if head == other => {
                self.converted_parts(&name, (from, xs), (to, ys), &head)
            }
            _ => var("x"),
        };
        self.extra_funcs.push(CoreFunc {
            name: name.clone(),
            is_pub: false,
            params: vec!["x".to_owned()],
            return_type: None,
            purity: Purity::PartialPure,
            body,
        });
        name
    }

    fn converted_parts(
        &mut self,
        function: &str,
        (from, xs): (TypeId, Vec<TypeId>),
        (to, ys): (TypeId, Vec<TypeId>),
        head: &str,
    ) -> CoreExpr {
        if head == "List" {
            let (elem, rest) = (self.fresh("x"), self.fresh("xs"));
            let first = self.converted(var(&elem), xs[0], ys[0]);
            let others = build_saturated_call(function.to_owned(), vec![var(&rest)], 1, false);
            let cons = prim(PrimOp::Cons, OperandRepr::Other, first, others);
            return case(
                var("x"),
                vec![
                    alt(
                        CoreAltTag::ListNil,
                        Vec::new(),
                        CoreExpr::MakeList(Vec::new()),
                    ),
                    alt(CoreAltTag::ListCons, vec![elem, rest], cons),
                ],
                None,
            );
        }
        if head.starts_with("__Tuple") {
            let names: Vec<String> = xs.iter().map(|_| self.fresh("x")).collect();
            let fields = names
                .iter()
                .zip(xs.iter().zip(&ys))
                .map(|(name, (&from, &to))| self.converted(var(name), from, to))
                .collect();
            let tag = CoreAltTag::Tuple { arity: names.len() };
            let tuple = CoreExpr::MakeTuple(fields);
            return case(var("x"), vec![alt(tag, names, tuple)], None);
        }
        let (Some(before), Some(after)) = (
            self.copies.data_fields(head, from),
            self.copies.data_fields(head, to),
        ) else {
            return var("x");
        };
        let mut alts = Vec::with_capacity(before.len());
        for ((ctor, xs), (_, ys)) in before.into_iter().zip(after) {
            let Some(meta) = self.compared_ctor(from, &ctor) else {
                continue;
            };
            let names: Vec<String> = xs.iter().map(|_| self.fresh("x")).collect();
            let fields = names
                .iter()
                .zip(xs.into_iter().zip(ys))
                .map(|(name, (from, to))| self.converted(var(name), from, to))
                .collect();
            let tag = ctor_tag(&meta);
            let value = CoreExpr::MakeCon {
                type_name: meta.type_name,
                type_module: meta.type_module,
                tag: meta.tag,
                ctor_name: meta.ctor_name,
                field_names: meta.field_names,
                fields,
            };
            alts.push(alt(tag, names, value));
        }
        case(var("x"), alts, None)
    }

    /// The function of the standard library that `expr` names, for values whose type reaches
    /// a written instance, with its number of parameters.
    pub(super) fn planned_standard(
        &mut self,
        expr: &crate::syntax::Expr,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<(String, usize)> {
        let name = standard_name(self, expr, scope)?;
        let &(name, arity) = EQ_FUNCTIONS.iter().find(|(known, _)| *known == name)?;
        let function = match self.planned_comparer(CompareKind::Eq, span, scope, bag)? {
            Comparer::Repr(_) => return None,
            Comparer::Method(function) if self.is_applied(&function) => {
                return Some((self.elements_by(name, function), arity));
            }
            Comparer::Planned(function) | Comparer::Method(function) => function,
        };
        Some((format!("{name}{BY}{function}"), arity))
    }
}

fn ctor_tag(meta: &CtorMeta) -> CoreAltTag {
    CoreAltTag::Ctor {
        ctor_name: meta.ctor_name.clone(),
        tag: meta.tag,
    }
}

/// The plans that the function for `node` uses.
fn parts(node: &CompareNode) -> Vec<PlanId> {
    match node {
        CompareNode::Structural
        | CompareNode::Given
        | CompareNode::ByValue
        | CompareNode::Method { .. } => Vec::new(),
        CompareNode::Via { target: plan, .. }
        | CompareNode::Elements(plan)
        | CompareNode::Down(plan) => vec![*plan],
        CompareNode::Entries { key: a, value: b } | CompareNode::Array { index: a, elem: b } => {
            vec![*a, *b]
        }
        CompareNode::Tuple(plans) => plans.to_vec(),
        CompareNode::Fields(ctors) => ctors.values().flatten().copied().collect(),
    }
}
