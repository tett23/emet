//! The methods of the classes that a program declares, selected by the types that the type
//! checker resolved (Emet ADR 0155).

mod standard;

use super::comparison::{CompareOp, PLANNED, Planned};
use super::*;
use crate::comparison::{CompareKind, CompareNode, ComparePlans, PlanId};
use crate::instances::{Constraint, InstanceId, InstanceTable, Selection};

/// The evidence that a reference had under the evidence of the function around it.
#[derive(Debug, Clone)]
struct Cached<T> {
    outer: Option<Rc<Evidence>>,
    value: T,
}

impl<T: Clone> Cached<T> {
    fn get(cell: &RefCell<Option<Self>>, outer: Option<&Rc<Evidence>>) -> Option<T> {
        let cached = cell.borrow();
        let cached = cached.as_ref()?;
        let same = match (&cached.outer, outer) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        same.then(|| cached.value.clone())
    }

    fn set(cell: &RefCell<Option<Self>>, outer: Option<&Rc<Evidence>>, value: T) {
        *cell.borrow_mut() = Some(Self {
            outer: outer.cloned(),
            value,
        });
    }
}

/// What a reference to a method means under the evidence of the function around it.
#[derive(Debug, Clone)]
pub(super) enum Selected {
    /// The function of the method, with the evidence that its body needs.
    Function(Rc<FnDef>, Option<Rc<Evidence>>),
    /// The builtin method or function of the standard library (Emet ADR 0156).
    Builtin,
    /// The instance does not write the method, which has no default.
    Lacking,
    /// The types leave the instance open.
    Open,
}

/// What a [`MethodRef`] names.
#[derive(Debug, Clone)]
enum Subject {
    /// A method of a class for these arguments.
    Method { class: String, args: Vec<TypeId> },
    /// A function of the standard library with a body, and its constraints.
    Function(Vec<Constraint<TypeId>>),
}

/// A reference to a method of a declared class, or to a method or a function of the standard
/// library that may use an instance that the program writes.
#[derive(Debug)]
pub(super) struct MethodRef {
    name: String,
    subject: Subject,
    /// The types of the variables of the signature of the method.
    vars: Evidence,
    cache: RefCell<Option<Cached<Selected>>>,
    /// Selects by the value of an argument, when the types leave the instance open.
    fallback: Option<EvalExprRef>,
    /// The constraints of a reference to a method of the standard library, with those of the
    /// method itself.
    goals: Vec<Constraint<TypeId>>,
    /// The builtin of a method or a function of the standard library.
    builtin: Option<EvalExprRef>,
    site: Site,
}

/// Where a reference is: the module, and the position in it.
#[derive(Debug, Clone, Default)]
pub(super) struct Site {
    source: Option<(String, Arc<str>)>,
    range: Option<ByteRange>,
}

impl Site {
    fn new(sites: &ResolvedClassSites, range: ByteRange) -> Self {
        Self {
            source: sites.declared.source.clone(),
            range: Some(range),
        }
    }

    fn span(&self) -> Span {
        match (&self.source, self.range) {
            (Some((file, text)), Some(range)) => {
                Span::from_source(file.clone(), text, range.start, range.end)
            }
            _ => Span::new("<eval>", 1, 1, ByteRange::new(0, 0)),
        }
    }
}

impl MethodRef {
    pub(super) fn or_else(mut self, fallback: EvalExprRef) -> Self {
        self.fallback = Some(fallback);
        self
    }

    pub(super) fn fallback(&self) -> EvalExprRef {
        self.fallback
            .clone()
            .unwrap_or_else(|| EvalExprRef::new(EvalExpr::Unit))
    }

    pub(super) fn builtin(&self) -> EvalExprRef {
        self.builtin.clone().unwrap_or_else(|| self.fallback())
    }
}

/// A reference to a constrained function.
#[derive(Debug)]
pub(super) struct FunctionRef {
    pub(super) fn_idx: usize,
    types: PassedTypes,
    /// The position, when a diagnostic can need it.
    site: Option<Site>,
}

/// The types that a reference passes to a function.
#[derive(Debug)]
pub(super) struct PassedTypes {
    vars: Evidence,
    cache: RefCell<Option<Cached<Rc<Evidence>>>>,
}

/// A reference to an operator or to a builtin that compares values or joins those with keys,
/// where the types may reach a written instance of `Eq` or `Ord` (Emet ADR 0152).
#[derive(Debug)]
pub(super) struct ComparisonRef {
    name: Rc<str>,
    arity: usize,
    ty: TypeId,
    kind: CompareKind,
    is_joined: bool,
    cache: RefCell<Option<Cached<PlanId>>>,
}

impl ComparisonRef {
    /// Whether the builtin joins values, which can have keys or fixed-width totals.
    pub(super) const fn is_joined(&self) -> bool {
        self.is_joined
    }

    fn with_plan(&self, plan: PlanId) -> RuntimeVal {
        let planned = if self.is_joined {
            Planned::Joined(plan)
        } else {
            Planned::Values(plan)
        };
        RuntimeVal::BuiltinFn {
            name: PLANNED.to_owned(),
            arity: self.arity + 2,
            args: fields![planned.encode(), RuntimeVal::String(self.name.to_string())],
        }
    }
}

/// The expression `builtin`, or the plan of `joined` when the types need one.
pub(super) fn or_joined(joined: Option<&Rc<ComparisonRef>>, builtin: EvalExprRef) -> EvalExprRef {
    match joined {
        Some(joined) => EvalExprRef::new(EvalExpr::Joined(Rc::clone(joined), builtin)),
        None => builtin,
    }
}

#[derive(Default)]
pub(super) struct ClassRuntime {
    types: RefCell<TypeTable>,
    instances: InstanceTable,
    plans: RefCell<ComparePlans>,
    /// The declarations of the modules by module and position.
    declared: BTreeMap<(String, ByteRange), Declared>,
    methods: RefCell<BTreeMap<(InstanceId, String), Rc<FnDef>>>,
    defaults: RefCell<BTreeMap<(String, String), Rc<FnDef>>>,
    /// The functions of the standard library with a body, by their canonical names.
    functions: RefCell<BTreeMap<String, Rc<FnDef>>>,
    has_written_standard: bool,
    /// Whether an instance of a standard class lacks a method without a default.
    has_lacking: bool,
    /// The last call that gave a function each evidence, for the diagnostic of such a method.
    calls: RefCell<BTreeMap<Evidence, Site>>,
    /// Each evidence once, so that a reference recognizes the one it had before.
    evidence: RefCell<BTreeMap<Evidence, Rc<Evidence>>>,
}

enum Declared {
    Class(String),
    Instance(InstanceId),
}

impl ClassRuntime {
    pub(super) fn new(class_sites: Option<&BTreeMap<String, ResolvedClassSites>>) -> Self {
        let mut types = TypeTable::default();
        let modules = || {
            class_sites
                .into_iter()
                .flatten()
                .map(|(module, sites)| (module, &sites.declared))
        };
        let instances = InstanceTable::new(modules(), &mut types);
        let plans = ComparePlans::new(modules(), &instances, &mut types);
        let mut declared = BTreeMap::new();
        for (module, classes) in modules() {
            for (&at, class) in &classes.classes {
                declared.insert((module.clone(), at), Declared::Class(class.clone()));
            }
            for (&at, instance) in &classes.instances {
                if let Some(instance) = instances.declared_at(module, &instance.class, at) {
                    let id = instance.id.clone();
                    declared.insert((module.clone(), at), Declared::Instance(id));
                }
            }
        }
        let has_written_standard = instances.has_written_standard();
        let runtime = Self {
            types: RefCell::new(types),
            has_lacking: instances.has_lacking(),
            instances,
            plans: RefCell::new(plans),
            declared,
            has_written_standard,
            ..Self::default()
        };
        if has_written_standard {
            runtime.with_standard_bodies()
        } else {
            runtime
        }
    }

    /// Lowers the methods of the classes and instances that `module` declares.
    pub(super) fn define(
        &self,
        module: &str,
        decls: &[Spanned<Decl>],
        ctx: &LowerCtx<'_>,
        env: Option<&Env>,
    ) {
        let derived = ctx.class_sites.map(|sites| &sites.declared.derived);
        for decl in decls.iter().chain(derived.into_iter().flatten()) {
            let bodies = match &decl.node {
                Decl::Class { defaults, .. } => defaults,
                Decl::Instance { methods, .. } => methods,
                _ => continue,
            };
            let Some(declared) = self.declared.get(&(module.to_owned(), decl.span)) else {
                continue;
            };
            let mut groups: BTreeMap<&str, Vec<FunEq>> = BTreeMap::new();
            for eq in bodies {
                groups
                    .entry(&eq.node.name)
                    .or_default()
                    .push(eq.node.clone());
            }
            for (name, eqs) in groups {
                let arity = eqs.first().map_or(0, |eq| eq.params.len());
                let function = method_fn_def(name.to_owned(), arity, eqs, ctx, env.cloned());
                match declared {
                    Declared::Class(class) => {
                        let key = (class.clone(), name.to_owned());
                        self.defaults.borrow_mut().insert(key, function);
                    }
                    Declared::Instance(id) => {
                        let key = (id.clone(), name.to_owned());
                        self.methods.borrow_mut().insert(key, function);
                    }
                }
            }
        }
    }

    fn intern_all<'t>(
        &self,
        vars: impl IntoIterator<Item = (&'t String, &'t crate::typesys::Ty)>,
    ) -> Vec<(String, TypeId)> {
        let mut types = self.types.borrow_mut();
        vars.into_iter()
            .map(|(name, ty)| (name.clone(), types.intern(ty)))
            .collect()
    }

    pub(super) fn standard_params(
        &self,
        sites: &ResolvedClassSites,
        span: ByteRange,
    ) -> Vec<(String, TypeId)> {
        self.intern_all(sites.standard_params(span))
    }

    /// The reference at `span` to `name`, when it is a method of a declared class.
    pub(super) fn method_ref(
        &self,
        sites: &ResolvedClassSites,
        name: &str,
        span: ByteRange,
    ) -> Option<MethodRef> {
        let class = sites.declared.methods.get(name)?;
        let args = sites.methods.get(&span)?.get(class)?;
        let vars = self.intern_all(sites.calls.get(&span).into_iter().flatten());
        let goals = self.standard_goals(sites, span);
        let mut types = self.types.borrow_mut();
        Some(MethodRef {
            name: name.to_owned(),
            subject: Subject::Method {
                class: class.clone(),
                args: args.iter().map(|ty| types.intern(ty)).collect(),
            },
            vars: vars.into_iter().collect(),
            cache: RefCell::new(None),
            fallback: None,
            goals,
            builtin: None,
            site: Site::default(),
        })
    }

    pub(super) fn function_ref(
        &self,
        fn_idx: usize,
        evidence: &BTreeMap<String, crate::typesys::Ty>,
        (sites, span): (&ResolvedClassSites, ByteRange),
    ) -> FunctionRef {
        FunctionRef {
            fn_idx,
            types: self.passed_types(evidence),
            site: self.has_lacking.then(|| Site::new(sites, span)),
        }
    }

    pub(super) fn passed_types(
        &self,
        evidence: &BTreeMap<String, crate::typesys::Ty>,
    ) -> PassedTypes {
        PassedTypes {
            vars: self.intern_all(evidence).into_iter().collect(),
            cache: RefCell::new(None),
        }
    }

    /// The evidence of a local function: `types`, and the types of the function around it,
    /// which its body also sees (Emet ADR 0144).
    pub(super) fn local_evidence(
        &self,
        types: &PassedTypes,
        outer: Option<&Rc<Evidence>>,
    ) -> Rc<Evidence> {
        if let Some(evidence) = Cached::get(&types.cache, outer) {
            return evidence;
        }
        let mut evidence = Evidence::clone(&self.pass(&types.vars, outer));
        for (var, ty) in outer.into_iter().flat_map(|outer| outer.iter()) {
            evidence.entry(var.clone()).or_insert(*ty);
        }
        let evidence = self.share(evidence);
        Cached::set(&types.cache, outer, Rc::clone(&evidence));
        evidence
    }

    pub(super) fn effect_type(&self, ty: &crate::typesys::Ty) -> TypeId {
        self.types.borrow_mut().intern(ty)
    }

    pub(super) fn resolve_effect_type(
        &self,
        ty: TypeId,
        evidence: Option<&Rc<Evidence>>,
    ) -> TypeId {
        match evidence {
            Some(evidence) => self.types.borrow_mut().substitute(ty, evidence),
            None => ty,
        }
    }

    /// The fixed-width integer type that `evidence` gives the type variable `var`.
    pub(super) fn type_name(&self, var: &str, evidence: &Evidence) -> Option<String> {
        let types = self.types.borrow();
        types.head_name(*evidence.get(var)?).map(str::to_owned)
    }

    /// The types `vars` of a reference in a function with the evidence `outer`, for the
    /// function that it refers to.
    fn pass(&self, vars: &Evidence, outer: Option<&Rc<Evidence>>) -> Rc<Evidence> {
        let mut types = self.types.borrow_mut();
        let passed = vars
            .iter()
            .map(|(var, &ty)| {
                let ty = match outer {
                    Some(outer) => types.substitute(ty, outer),
                    None => ty,
                };
                (var.clone(), types.detach(ty))
            })
            .collect();
        self.share(passed)
    }

    pub(super) fn share(&self, evidence: Evidence) -> Rc<Evidence> {
        let mut all = self.evidence.borrow_mut();
        if let Some(shared) = all.get(&evidence) {
            return Rc::clone(shared);
        }
        let shared = Rc::new(evidence.clone());
        all.insert(evidence, Rc::clone(&shared));
        shared
    }

    pub(super) fn evidence(
        &self,
        function: &FunctionRef,
        outer: Option<&Rc<Evidence>>,
    ) -> Rc<Evidence> {
        let evidence = Cached::get(&function.types.cache, outer).unwrap_or_else(|| {
            let evidence = self.pass(&function.types.vars, outer);
            Cached::set(&function.types.cache, outer, Rc::clone(&evidence));
            evidence
        });
        if let Some(site) = &function.site {
            self.note_call(&evidence, outer, site);
        }
        evidence
    }

    /// The standard instances of `params` under `evidence`.
    pub(super) fn standard_instances(
        &self,
        params: &[(String, TypeId)],
        evidence: &Evidence,
    ) -> BTreeMap<String, &'static str> {
        let mut types = self.types.borrow_mut();
        let mut instances = BTreeMap::new();
        for (class, ty) in params {
            let ty = types.substitute(*ty, evidence);
            instances.extend(concretize_type(class, ty, &types));
        }
        instances
    }

    /// What `method` means in a function with the evidence `outer`.
    pub(super) fn select(&self, method: &MethodRef, outer: Option<&Rc<Evidence>>) -> Selected {
        if let Some(selected) = Cached::get(&method.cache, outer) {
            return selected;
        }
        let selected = match &method.subject {
            Subject::Method { class, args } => self.select_method(method, class, args, outer),
            Subject::Function(goals) => self.select_function(method, goals, outer),
        };
        Cached::set(&method.cache, outer, selected.clone());
        selected
    }

    fn select_method(
        &self,
        method: &MethodRef,
        class: &str,
        args: &[TypeId],
        outer: Option<&Rc<Evidence>>,
    ) -> Selected {
        let mut types = self.types.borrow_mut();
        let args: Vec<TypeId> = args
            .iter()
            .map(|&ty| outer.map_or(ty, |outer| types.substitute(ty, outer)))
            .collect();
        let (instance, mut evidence) = match self.instances.select(&mut types, class, &args) {
            Selection::Found(instance, evidence) => (instance, evidence),
            Selection::Missing if !args.iter().any(|&arg| types.is_open(arg)) => {
                let goals = close(&method.goals, outer, &mut types);
                let plans = self.plans.borrow();
                let selected = if self.instances.reaches_written(&mut types, &plans, goals) {
                    self.instances.select_body(&types, class, &args)
                } else {
                    None
                };
                match selected {
                    Some(selected) => selected,
                    None => return Selected::Builtin,
                }
            }
            Selection::Missing | Selection::Undetermined(_) => return Selected::Open,
        };
        if instance.lacks(&method.name) {
            return Selected::Lacking;
        }
        // The body has the constraints of the method itself too (Emet ADR 0156).
        for (var, inner) in instance.own_vars(&method.name) {
            let Some(&ty) = method.vars.get(var) else {
                return Selected::Open;
            };
            let ty = outer.map_or(ty, |outer| types.substitute(ty, outer));
            evidence.insert(inner.clone(), types.detach(ty));
        }
        drop(types);
        let key = (instance.id.clone(), method.name.clone());
        if let Some(function) = self.methods.borrow().get(&key) {
            let evidence = (!evidence.is_empty()).then(|| self.share(evidence));
            return Selected::Function(Rc::clone(function), evidence);
        }
        let key = (class.to_owned(), method.name.clone());
        match self.defaults.borrow().get(&key) {
            Some(function) => {
                let evidence = self.pass(&method.vars, outer);
                Selected::Function(Rc::clone(function), Some(evidence))
            }
            None if instance.is_builtin() => Selected::Builtin,
            None => Selected::Open,
        }
    }

    /// Whether the program writes an instance of `Eq` or `Ord`.
    pub(super) fn has_written_comparison(&self) -> bool {
        self.plans.borrow().has_written()
    }

    /// The reference at `span` to the operator or the builtin `name`, whose signature has
    /// `class` for the type of the compared values. `None` when no written method is reached.
    pub(super) fn comparison_ref(
        &self,
        sites: Option<&ResolvedClassSites>,
        (name, arity): (Rc<str>, usize),
        class: &str,
        span: ByteRange,
    ) -> Option<ComparisonRef> {
        let kind = match class {
            "Eq" => CompareKind::Eq,
            "Ord" | "Semigroup" | "Monoid" => CompareKind::Ord,
            _ => return None,
        };
        let is_joined = !matches!(class, "Eq" | "Ord");
        // `mempty` has no values to join.
        if is_joined && arity == 0 {
            return None;
        }
        if !is_joined && !self.has_written_comparison() {
            return None;
        }
        let ty = sites.and_then(|sites| sites.numbers.compared_type(span));
        let mut types = self.types.borrow_mut();
        let ty = match ty {
            Some(ty) => types.intern(ty),
            None => types.unknown(),
        };
        let plans = self.plans.borrow();
        let joins_fixed = is_joined && plans.joins_fixed(&types, ty);
        if !types.is_open(ty) && !joins_fixed && !plans.reaches(&types, ty, kind) {
            return None;
        }
        Some(ComparisonRef {
            name,
            arity,
            ty,
            kind,
            is_joined,
            cache: RefCell::new(None),
        })
    }

    /// The function that `reference` means in a function with the evidence `outer`.
    pub(super) fn planned_comparison(
        &self,
        reference: &ComparisonRef,
        outer: Option<&Rc<Evidence>>,
    ) -> RuntimeVal {
        let plan = self.plan_of(reference, outer);
        let is_structural = matches!(self.plan_node(plan), CompareNode::Structural);
        if is_structural && CompareOp::operator_of(&reference.name).is_none() {
            return RuntimeVal::BuiltinFn {
                name: reference.name.to_string(),
                arity: reference.arity,
                args: Fields::default(),
            };
        }
        reference.with_plan(plan)
    }

    /// The function that joins values by the plan for `reference` in a function with the
    /// evidence `outer`. `None` when their type needs no plan.
    pub(super) fn planned_joining(
        &self,
        reference: &ComparisonRef,
        outer: Option<&Rc<Evidence>>,
    ) -> Option<RuntimeVal> {
        let plan = self.plan_of(reference, outer);
        let is_needed = self.joins_fixed(plan)
            || self.has_written_comparison()
                && !matches!(self.plan_node(plan), CompareNode::Structural);
        is_needed.then(|| reference.with_plan(plan))
    }

    fn plan_of(&self, reference: &ComparisonRef, outer: Option<&Rc<Evidence>>) -> PlanId {
        Cached::get(&reference.cache, outer).unwrap_or_else(|| {
            let ty = match outer {
                Some(outer) => self.types.borrow_mut().substitute(reference.ty, outer),
                None => reference.ty,
            };
            let plan = self.plans.borrow_mut().plan(ty, reference.kind);
            Cached::set(&reference.cache, outer, plan);
            plan
        })
    }

    fn joins_fixed(&self, plan: PlanId) -> bool {
        let plans = self.plans.borrow();
        plans.joins_fixed(&self.types.borrow(), plans.compared_type(plan))
    }

    /// The fixed-width integer that a value of the type of `plan`, a `Sum` or a `Product`,
    /// has.
    pub(super) fn total_type(&self, plan: PlanId) -> Option<FixedTy> {
        let types = self.types.borrow();
        let (_, args) = types.parts(self.plans.borrow().compared_type(plan))?;
        FixedTy::from_name(types.head_name(*args.first()?)?)
    }

    /// The plan for the type that the `Semigroup` instance of the type of `plan` is derived
    /// via.
    pub(super) fn joined_via(&self, plan: PlanId) -> Option<PlanId> {
        let mut types = self.types.borrow_mut();
        let mut plans = self.plans.borrow_mut();
        let ty = plans.compared_type(plan);
        let name = types.parts(ty)?.0.to_owned();
        let via = plans.via_type(&name, ty, "Semigroup", &mut types)?;
        Some(plans.plan(via, CompareKind::Ord))
    }

    /// The plans for the fields of the constructor `ctor` of the type of `plan`.
    pub(super) fn joined_fields(&self, plan: PlanId, ctor: &str) -> Option<Vec<PlanId>> {
        let mut types = self.types.borrow_mut();
        let mut plans = self.plans.borrow_mut();
        let ty = plans.compared_type(plan);
        let name = types.parts(ty)?.0.to_owned();
        let ctors = plans.fields(&name, ty, &mut types)?;
        let (_, fields) = ctors.into_iter().find(|(name, _)| name == ctor)?;
        let fields = fields.into_iter();
        Some(fields.map(|ty| plans.plan(ty, CompareKind::Ord)).collect())
    }

    /// How a builtin joins values whose type is not known.
    pub(super) fn unknown_joined(&self) -> Option<Planned> {
        self.has_written_comparison().then(|| {
            let ty = self.types.borrow_mut().unknown();
            Planned::Joined(self.plans.borrow_mut().plan(ty, CompareKind::Ord))
        })
    }

    /// Whether `max`, or `min`, returns the second one of two values that `compare` finds
    /// equal. `has_floating` tells whether the values have floating-point numbers in them,
    /// which decides when the type is not known. Without a written method, two equal values
    /// differ only in the zeros in them.
    pub(super) fn takes_second(
        &self,
        plan: Option<PlanId>,
        is_max: bool,
        has_floating: bool,
    ) -> bool {
        let Some(plan) = plan else {
            return is_max;
        };
        if matches!(self.plan_node(plan), CompareNode::ByValue) {
            return is_max && has_floating;
        }
        self.plans.borrow_mut().takes_second(
            plan,
            is_max,
            &mut self.types.borrow_mut(),
            &self.instances,
        )
    }

    pub(super) fn compare_kind(&self, plan: PlanId) -> CompareKind {
        self.plans.borrow().kind(plan)
    }

    fn plan_node(&self, plan: PlanId) -> CompareNode {
        self.plans
            .borrow_mut()
            .node(plan, &mut self.types.borrow_mut(), &self.instances)
    }

    /// How values of the type of `plan` are compared, one of which is `value`.
    pub(super) fn compare_node(&self, plan: PlanId, value: &RuntimeVal) -> EvalRes<CompareNode> {
        let node = self.plan_node(plan);
        if !matches!(node, CompareNode::ByValue) {
            return Ok(node);
        }
        let (type_name, module) = match value {
            RuntimeVal::Data {
                type_name,
                type_module,
                ..
            } => (type_name, type_module.as_deref()),
            RuntimeVal::List(_)
            | RuntimeVal::Tuple(_)
            | RuntimeVal::MapTree(_)
            | RuntimeVal::SetTree(_)
            | RuntimeVal::IntMapTree(_)
            | RuntimeVal::SeqTree(_)
            | RuntimeVal::ArrayVal(_)
            | RuntimeVal::DenseArrayVal(_) => {
                return Ok(CompareNode::Elements(self.unknown_plan(plan)));
            }
            _ => return Ok(CompareNode::Structural),
        };
        let kind = self.compare_kind(plan);
        let name = module.map_or_else(
            || type_name.clone(),
            |module| crate::typesys::declared_name(type_name, module),
        );
        let name = if self.plans.borrow().data(&name).is_some() {
            name
        } else {
            type_name.clone()
        };
        let closed = self.plans.borrow().closed_type(&name, &self.types.borrow());
        if let Some(ty) = closed {
            let plan = self.plans.borrow_mut().plan(ty, kind);
            return Ok(self.plan_node(plan));
        }
        let types = self.types.borrow();
        let written = ComparePlans::written_for(&name, kind, &types, &self.instances);
        match written.as_slice() {
            [] => {}
            [instance] => {
                return Ok(CompareNode::Method {
                    instance: (*instance).clone(),
                    evidence: Evidence::new(),
                });
            }
            _ => {
                return Err(Machine::err(
                    "E02114",
                    format!(
                        "more than one `{}` instance applies to `{type_name}`, and the type of \
                         this comparison is not known",
                        kind.class()
                    ),
                ));
            }
        }
        drop(types);
        Ok(CompareNode::Elements(self.unknown_plan(plan)))
    }

    /// The plan for the parts of values whose type is not known.
    fn unknown_plan(&self, plan: PlanId) -> PlanId {
        let kind = self.compare_kind(plan);
        let ty = self.types.borrow_mut().unknown();
        self.plans.borrow_mut().plan(ty, kind)
    }

    /// The plan for the argument `index` of the type of `plan`.
    pub(super) fn type_argument(&self, plan: PlanId, index: usize, kind: CompareKind) -> PlanId {
        let mut types = self.types.borrow_mut();
        let mut plans = self.plans.borrow_mut();
        let argument = types
            .parts(plans.compared_type(plan))
            .and_then(|(_, args)| args.get(index).copied());
        let ty = match argument {
            Some(ty) => ty,
            None => types.unknown(),
        };
        plans.plan(ty, kind)
    }

    /// The method `name` that `instance` writes.
    pub(super) fn written_method(&self, instance: &InstanceId, name: &str) -> Option<Rc<FnDef>> {
        let key = (instance.clone(), name.to_owned());
        self.methods.borrow().get(&key).cloned()
    }

    /// The name of the newtype `ty` and the type of its field.
    pub(super) fn newtype(&self, ty: TypeId) -> Option<(String, TypeId)> {
        let mut types = self.types.borrow_mut();
        let plans = self.plans.borrow();
        let name = types.parts(ty)?.0.to_owned();
        if !plans.data(&name)?.is_newtype {
            return None;
        }
        let field = *plans.fields(&name, ty, &mut types)?.first()?.1.first()?;
        Some((name, field))
    }

    pub(super) fn newtype_ctor(&self, name: &str) -> Option<String> {
        let plans = self.plans.borrow();
        plans.data(name)?.newtype_ctor().map(str::to_owned)
    }

    /// The types of the parts of `val`, a value of the type `from`, before and after it
    /// becomes a value of the type `to`.
    pub(super) fn converted_parts(
        &self,
        val: &RuntimeVal,
        from: TypeId,
        to: TypeId,
    ) -> Vec<(TypeId, TypeId)> {
        let mut types = self.types.borrow_mut();
        let parts = |ty| {
            let (name, args) = types.parts(ty)?;
            Some((name.to_owned(), args))
        };
        let (Some((name, from_args)), Some((other, to_args))) = (parts(from), parts(to)) else {
            return Vec::new();
        };
        if name != other {
            return Vec::new();
        }
        let RuntimeVal::Data { ctor_name, .. } = val else {
            return from_args.into_iter().zip(to_args).collect();
        };
        let plans = self.plans.borrow();
        let mut fields = |ty| {
            let ctors = plans.fields(&name, ty, &mut types)?;
            ctors.into_iter().find(|(ctor, _)| ctor == ctor_name)
        };
        match (fields(from), fields(to)) {
            (Some((_, from)), Some((_, to))) => from.into_iter().zip(to).collect(),
            _ => Vec::new(),
        }
    }
}

/// `goals` for the types of the function around the reference.
fn close(
    goals: &[Constraint<TypeId>],
    outer: Option<&Rc<Evidence>>,
    types: &mut TypeTable,
) -> Vec<Constraint<TypeId>> {
    goals
        .iter()
        .map(|(class, args)| {
            let args = args
                .iter()
                .map(|&ty| outer.map_or(ty, |outer| types.substitute(ty, outer)));
            (class.clone(), args.collect())
        })
        .collect()
}
