//! The copies of functions that depend on class evidence (Emet ADR 0054, ADR 0155).
//!
//! A function with a class constraint, a method of an instance with a context, and a
//! default method are lowered once for each evidence that a reference to them needs. The
//! bodies are lowered from a queue, so a long chain of calls does not use the stack.

mod standard;
pub(super) use standard::ENCLOSE;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use crate::comparison::{CompareKind, CompareNode, ComparePlans, PlanId};
use crate::compiler::spec_plan::{Flow, GrowingCall, GrowthGraph};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, RelatedSpan, Span};
use crate::instances::{Constraint, Evidence, InstanceId, InstanceTable, Selection};
use crate::syntax::{ClassMethodSig, FunEq, Spanned, TypeExpr, TypeParam};
use crate::type_table::{TypeId, TypeTable};
use crate::typesys::{ResolvedClassSites, Ty, bare_name, is_declared_class, ty_has_meta};

use super::dictionaries::{ClassShape, GivenDict};
use super::numbers::reduced;
use super::{
    FnLowerScope, LowerCtx, PackageModuleInput, PendingTopFn, collect_param_type_heads,
    constraint_vars, extract_type_constraints, lower_function, return_type_after_arity,
};

/// The deepest nesting of a type in the evidence of a copy.
const MAX_TYPE_DEPTH: u32 = 1024;

/// The most copies in one program.
const MAX_COPIES: usize = 65_536;

/// The most growing calls that a diagnostic points to.
const MAX_SHOWN_CALLS: usize = 4;

pub(super) const CODE: DiagnosticCode = DiagnosticCode::from_static("E09008");

/// The most versions of one function for concrete types, unless a dictionary cannot take the
/// place of the types.
const MAX_VERSIONS: usize = 256;

/// The type variables whose instances the functions receive as dictionaries.
#[derive(Debug, Default)]
pub(super) struct GivenVars {
    vars: BTreeSet<(CopySource, String)>,
    /// The functions that receive them only because of their number of versions.
    crowded: BTreeSet<CopySource>,
    /// The functions whose dictionaries need a builtin that a target does not have.
    barred: BTreeSet<CopySource>,
}

/// The types and the dictionaries of a version of a function.
pub(super) struct Version {
    pub(super) evidence: Evidence,
    pub(super) dicts: Vec<GivenDict>,
}

/// The function that a copy is made from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CopySource {
    Function(String),
    Method {
        instance: InstanceId,
        method: String,
    },
    Default {
        class: String,
        method: String,
    },
    /// A constrained function for the values of one type constructor, when no evidence is
    /// known.
    Head {
        function: String,
        head: String,
    },
    /// A function without a constraint whose numbers depend on its type variables.
    Open(String),
    /// A local function whose numbers depend on its type variables.
    Local(String),
}

/// Where the body of a method is written.
#[derive(Debug, Clone)]
pub(super) struct BodyOrigin {
    module_id: String,
    module_renames: Rc<BTreeMap<String, String>>,
    qualified_aliases: BTreeMap<String, String>,
}

impl BodyOrigin {
    pub(super) fn new(
        module: &PackageModuleInput<'_>,
        module_renames: &Rc<BTreeMap<String, String>>,
    ) -> Self {
        Self {
            module_id: module.module_id.clone(),
            module_renames: Rc::clone(module_renames),
            qualified_aliases: module.qualified_aliases.clone(),
        }
    }

    fn scope(self, evidence: Evidence) -> FnLowerScope {
        FnLowerScope {
            module_id: self.module_id,
            module_renames: self.module_renames,
            qualified_aliases: self.qualified_aliases,
            evidence,
            ..FnLowerScope::default()
        }
    }
}

#[derive(Debug, Clone)]
struct MethodBody {
    /// The function of the method of an instance without a context. The copies of other
    /// methods have this name and a number.
    core_name: String,
    eqs: Vec<FunEq>,
    origin: BodyOrigin,
}

impl MethodBody {
    fn arity(&self) -> usize {
        self.eqs.first().map_or(0, |eq| eq.params.len())
    }
}

/// An instance that a module declares, for a class of the package.
pub(super) struct DeclaredInstance {
    pub(super) id: InstanceId,
    pub(super) is_copied: bool,
    /// The methods with constraints of their own, which are copied for each use too (Emet ADR
    /// 0156).
    pub(super) with_own_vars: BTreeSet<String>,
}

pub(super) struct Copies {
    types: TypeTable,
    instances: InstanceTable,
    pub(super) plans: ComparePlans,
    methods: BTreeMap<(InstanceId, String), MethodBody>,
    defaults: BTreeMap<(String, String), DefaultBody>,
    names: BTreeMap<(CopySource, Evidence), String>,
    pending: VecDeque<PendingCopy>,
    /// The references already reported, since every copy of a body has them.
    reported: BTreeSet<(String, Option<ByteRange>)>,
    /// How the types grow from call to call (Emet ADR 0154).
    growth: GrowthGraph<CopySource>,
    /// The functions whose calls are in `growth`.
    measured: BTreeSet<CopySource>,
    /// The type variables that dictionaries stand for.
    given: GivenVars,
    /// Whether `given` changed, so that the program must be lowered again.
    retry: bool,
    /// The versions of each function.
    counts: BTreeMap<CopySource, usize>,
    /// The functions with too many versions, and their type variables.
    crowded: BTreeMap<CopySource, BTreeSet<String>>,
    /// Those that no dictionary can help.
    crowded_by_type: BTreeSet<CopySource>,
    /// The types that the functions in `given.crowded` receive.
    received: BTreeSet<(CopySource, TypeId)>,
    /// The errors that the lowering of an expression found.
    rejected: Vec<Diagnostic>,
    standard: standard::StandardUses,
}

/// A copy to lower.
struct PendingCopy {
    source: CopySource,
    evidence: Evidence,
    name: String,
    /// The module and the position of the first reference that needs the copy.
    reference: (String, Option<ByteRange>),
    /// The position of the call that gave the types of `evidence`, through other copies.
    origin: (String, Option<ByteRange>),
}

struct DefaultBody {
    body: MethodBody,
    /// The type variables of the class.
    params: Vec<String>,
    /// These and the type variables of the constraints of the method.
    vars: BTreeSet<String>,
}

impl Copies {
    pub(super) fn new(
        class_sites: &BTreeMap<String, ResolvedClassSites>,
        given: GivenVars,
    ) -> Self {
        let mut types = TypeTable::default();
        let modules = class_sites
            .iter()
            .map(|(module, sites)| (module, &sites.declared));
        let instances = InstanceTable::new(modules.clone(), &mut types);
        let plans = ComparePlans::new(modules, &instances, &mut types);
        Self {
            types,
            instances,
            plans,
            methods: BTreeMap::new(),
            defaults: BTreeMap::new(),
            names: BTreeMap::new(),
            pending: VecDeque::new(),
            reported: BTreeSet::new(),
            growth: GrowthGraph::default(),
            measured: BTreeSet::new(),
            given,
            retry: false,
            counts: BTreeMap::new(),
            crowded: BTreeMap::new(),
            crowded_by_type: BTreeSet::new(),
            received: BTreeSet::new(),
            rejected: Vec::new(),
            standard: standard::StandardUses::default(),
        }
    }

    pub(super) fn types(&self) -> &TypeTable {
        &self.types
    }

    pub(super) fn types_mut(&mut self) -> &mut TypeTable {
        &mut self.types
    }

    pub(super) fn types_and_instances(&mut self) -> (&mut TypeTable, &InstanceTable) {
        (&mut self.types, &self.instances)
    }

    /// Whether the builtin instance for `goal` would use one that the program writes. A given
    /// type can have any instance.
    pub(super) fn reaches_written(&mut self, goal: Constraint<TypeId>) -> bool {
        self.instances.has_written_standard()
            && self
                .instances
                .reaches_written(&mut self.types, &self.plans, vec![goal])
    }

    /// The type variables of the next attempt, when this one must be given up.
    pub(super) fn next_attempt(&mut self) -> Option<GivenVars> {
        self.retry.then(|| std::mem::take(&mut self.given))
    }

    /// The types of a version for the types `evidence` of a reference. A dictionary stands for
    /// the types that grow and for those that the caller does not know.
    fn version_key(&mut self, source: &CopySource, evidence: &Evidence) -> Evidence {
        let mut key = evidence.clone();
        for (var, ty) in &mut key {
            let is_given = self.types.has_given(*ty)
                || (!self.given.vars.is_empty()
                    && self.given.vars.contains(&(node(source, var), var.clone())));
            if is_given {
                *ty = self.types.given(var);
            }
        }
        key
    }

    fn count(&mut self, source: &CopySource, evidence: &Evidence) {
        let count = self.counts.entry(source.clone()).or_default();
        *count += 1;
        if *count > MAX_VERSIONS && !self.crowded_by_type.contains(source) {
            let vars = evidence.keys().cloned().collect();
            self.crowded.insert(source.clone(), vars);
        }
    }

    /// The type variables of the class of a default method.
    pub(super) fn default_params(&self, source: &CopySource) -> Vec<String> {
        let CopySource::Default { class, method } = source else {
            return Vec::new();
        };
        let default = self.defaults.get(&(class.clone(), method.clone()));
        default.map(|d| d.params.clone()).unwrap_or_default()
    }

    /// The type parameters that the fields of the type `generic` have, whose arguments are
    /// given types. `None` for a type without known constructors.
    pub(super) fn used_params(&mut self, generic: TypeId) -> Option<BTreeSet<String>> {
        let (name, args) = self.types.parts(generic)?;
        let name = name.to_owned();
        let fields = self.data_fields(&name, generic)?;
        let mut used = BTreeSet::new();
        for (i, arg) in args.into_iter().enumerate() {
            let mut fields = fields.iter().flat_map(|(_, fields)| fields);
            if fields.any(|&field| self.types.contains(field, arg)) {
                used.insert(i.to_string());
            }
        }
        Some(used)
    }

    /// How the values of `ty` are compared by the types inside it.
    pub(super) fn expanded_node(&mut self, ty: TypeId, kind: CompareKind) -> CompareNode {
        self.plans
            .expand(ty, kind, &mut self.types, &self.instances)
    }

    /// The type whose values `plan` compares.
    pub(super) fn plans_type(&self, plan: PlanId) -> TypeId {
        self.plans.compared_type(plan)
    }

    pub(super) fn plan_node(&mut self, plan: PlanId) -> CompareNode {
        self.plans.node(plan, &mut self.types, &self.instances)
    }

    /// Whether `max`, or `min`, of two equal values of the type of `plan` is the second one.
    pub(super) fn takes_second(&mut self, plan: PlanId, is_max: bool) -> bool {
        self.plans
            .takes_second(plan, is_max, &mut self.types, &self.instances)
    }

    /// Whether the values of the constructor of `ty` have floating-point numbers in them for
    /// every argument.
    pub(super) fn has_floating_head(&mut self, ty: TypeId) -> bool {
        let (generic, _) = self.types.generic(ty);
        self.plans.has_floating(&self.types, generic)
    }

    /// The types of the fields of each constructor of `ty`, a type of the constructor `name`.
    pub(super) fn data_fields(
        &mut self,
        name: &str,
        ty: TypeId,
    ) -> Option<Vec<(String, Vec<TypeId>)>> {
        self.plans.fields(name, ty, &mut self.types)
    }

    /// The constrained function `function`, unless a version of its body was lowered before.
    pub(super) fn first_version(&mut self, function: &str) -> Option<Rc<CopySource>> {
        self.measure(&CopySource::Function(function.to_owned()))
    }

    /// The function `function`, whose operators may depend on its type variables, unless a
    /// version of its body was lowered before.
    pub(super) fn first_open_version(
        &mut self,
        function: &str,
        is_open: bool,
    ) -> Option<Rc<CopySource>> {
        let source = if is_open {
            CopySource::Open
        } else {
            CopySource::Function
        };
        self.measure(&source(function.to_owned()))
    }

    fn measure(&mut self, source: &CopySource) -> Option<Rc<CopySource>> {
        self.measured
            .insert(source.clone())
            .then(|| Rc::new(source.clone()))
    }

    /// Adds that a reference at `call` in the body of `caller` gives the type variable `var`
    /// of `callee` the type `ty`.
    fn add_flow(
        &mut self,
        caller: &CopySource,
        callee: (&CopySource, &str),
        ty: TypeId,
        by_instance: bool,
        call: &GrowingCall,
    ) {
        for var in self.types.variables(ty) {
            let grows = (!self.types.is_variable(ty)).then(|| GrowingCall {
                message: format!("{} `{}`", call.message, self.types.show(ty)),
                var: var.clone(),
                ..call.clone()
            });
            let flow = Flow { grows, by_instance };
            let local = local_node(&var);
            self.growth
                .add((local.as_ref().unwrap_or(caller), &var), callee, flow);
        }
    }

    /// Adds that the reference `name` at `span` gives the variable `var` of `callee`, on which
    /// its operators depend, the type `ty`. The variables of a local function are unique, so
    /// the graph has them under the name of the function in the type checker.
    pub(super) fn add_number_flow(
        &mut self,
        scope: &FnLowerScope,
        (callee, var): (&CopySource, &str),
        (name, span): (&str, Option<ByteRange>),
        ty: TypeId,
    ) {
        let (Some(caller), Some(span)) = (&scope.growth_of, span) else {
            return;
        };
        let call = growing_call(name, span, scope);
        let callee = local_node(var).unwrap_or_else(|| callee.clone());
        self.add_flow(caller, (&callee, var), ty, false, &call);
    }

    /// Adds the types that the reference at `call` in `caller` to the method `name` of
    /// `class` gives to the methods of the instances that can apply to `args`.
    pub(super) fn add_method_flows(
        &mut self,
        caller: &CopySource,
        (class, name): (&str, &str),
        args: &[TypeId],
        vars: &BTreeMap<String, TypeId>,
        call: &GrowingCall,
    ) {
        let candidates: Vec<_> = self
            .instances
            .candidates(&self.types, class, args)
            .into_iter()
            .map(|(decl, bound)| {
                let own: Vec<(String, String)> = decl
                    .own_vars(name)
                    .map(|(var, inner)| (var.clone(), inner.clone()))
                    .collect();
                (decl.id.clone(), decl.context_vars(&self.types), own, bound)
            })
            .collect();
        let default = CopySource::Default {
            class: class.to_owned(),
            method: name.to_owned(),
        };
        let default_vars = self
            .defaults
            .get(&(class.to_owned(), name.to_owned()))
            .map(|default| (default.params.clone(), default.vars.clone()));
        for (instance, context_vars, own_vars, bound) in candidates {
            let written = self
                .methods
                .contains_key(&(instance.clone(), name.to_owned()));
            let method = CopySource::Method {
                instance,
                method: name.to_owned(),
            };
            // The types for the constraints of the method itself, which every instance that
            // may apply gets (Emet ADR 0156).
            for (var, inner) in &own_vars {
                if let Some(&ty) = vars.get(var) {
                    self.add_flow(caller, (&method, inner), ty, false, call);
                }
            }
            match (&bound, &default_vars) {
                (Some(_), Some((_, needed))) if !written => {
                    for (var, &ty) in vars.iter().filter(|(var, _)| needed.contains(*var)) {
                        self.add_flow(caller, (&default, var), ty, false, call);
                    }
                    continue;
                }
                (Some(bound), _) => {
                    for var in &context_vars {
                        if let Some(&ty) = bound.get(var) {
                            self.add_flow(caller, (&method, var), ty, false, call);
                        }
                    }
                }
                // The type that the caller gets decides which instance applies, and its
                // parts go into the variables of the instance.
                (None, _) => {
                    let flow = Flow {
                        grows: None,
                        by_instance: true,
                    };
                    let from: BTreeSet<String> = args
                        .iter()
                        .flat_map(|&arg| self.types.variables(arg))
                        .collect();
                    for var in &from {
                        for to in &context_vars {
                            self.growth.add((caller, var), (&method, to), flow.clone());
                        }
                    }
                }
            }
            // An instance without the method uses the default for the type of its head.
            if !written
                && let Some((params, needed)) = &default_vars
                && let CopySource::Method { instance, .. } = &method
            {
                if bound.is_none() {
                    for (var, &ty) in vars {
                        if needed.contains(var) && !params.contains(var) {
                            self.add_flow(caller, (&default, var), ty, false, call);
                        }
                    }
                }
                for (param, &head) in params.iter().zip(&instance.head) {
                    self.add_flow(&method, (&default, param), head, true, call);
                }
            }
        }
    }

    pub(super) fn add_method(
        &mut self,
        instance: InstanceId,
        core_name: &str,
        method: &str,
        eqs: &[FunEq],
        origin: &BodyOrigin,
    ) {
        let body = MethodBody {
            core_name: core_name.to_owned(),
            eqs: eqs.to_vec(),
            origin: origin.clone(),
        };
        self.methods.insert((instance, method.to_owned()), body);
    }
}

/// The local function that has the type variable `var`, by its name in the type checker.
fn local_node(var: &str) -> Option<CopySource> {
    let (function, _) = var.rsplit_once('.')?;
    Some(CopySource::Local(function.to_owned()))
}

/// The function that has the type variable `var` in the graph of the types.
fn node(source: &CopySource, var: &str) -> CopySource {
    local_node(var).unwrap_or_else(|| source.clone())
}

/// The type variables that are the argument of a constraint of `pending`.
fn constraint_heads(pending: &PendingTopFn) -> impl Iterator<Item = String> + '_ {
    pending
        .constraints
        .iter()
        .flat_map(|c| &c.args)
        .filter_map(|arg| match &arg.node {
            TypeExpr::Var(var) => Some(var.clone()),
            _ => None,
        })
}

/// The reference to `name` at `span`. The type that it gives follows the message.
pub(super) fn growing_call(name: &str, span: ByteRange, scope: &FnLowerScope) -> GrowingCall {
    GrowingCall {
        module: scope.module_id.clone(),
        span,
        var: String::new(),
        message: format!("this call uses `{name}` at"),
    }
}

/// What a reference to a method of a declared class or to a constrained function needs.
enum Target {
    /// A function that is always lowered.
    Function(String),
    Copy {
        source: CopySource,
        evidence: Evidence,
        core_name: String,
        arity: usize,
        /// The class and the function that a diagnostic names.
        class: String,
        name: String,
    },
    /// A method in a dictionary.
    Dictionary(String),
    /// A type variable leaves this constraint open.
    Open(Constraint<TypeId>),
    /// The instance of this class for this type does not write the method.
    Lacking(Constraint<TypeId>),
}

fn method_copy(
    source: CopySource,
    evidence: Evidence,
    body: &MethodBody,
    (class, name): (&str, &str),
) -> Target {
    Target::Copy {
        source,
        evidence,
        core_name: body.core_name.clone(),
        arity: body.arity(),
        class: class.to_owned(),
        name: name.to_owned(),
    }
}

impl LowerCtx {
    pub(super) fn declared_instance(
        &self,
        module_id: &str,
        declaration: ByteRange,
    ) -> Option<DeclaredInstance> {
        let declared = &self.class_sites.get(module_id)?.declared;
        let class = &declared.instances.get(&declaration)?.class;
        let instance = self
            .copies
            .instances
            .declared_at(module_id, class, declaration)?;
        Some(DeclaredInstance {
            id: instance.id.clone(),
            is_copied: !instance.context.is_empty()
                || instance.is_builtin()
                || self.is_generated(module_id, declaration),
            with_own_vars: declared
                .instances
                .get(&declaration)?
                .own_vars
                .keys()
                .cloned()
                .collect(),
        })
    }

    /// Keeps the default methods of the class at `declaration`, to copy them where an
    /// instance uses them.
    pub(super) fn add_default_bodies(
        &mut self,
        declaration: ByteRange,
        params: &[TypeParam],
        methods: &[Spanned<ClassMethodSig>],
        defaults: &[Spanned<FunEq>],
        origin: &BodyOrigin,
    ) {
        let Some(class) = self
            .class_sites
            .get(&origin.module_id)
            .and_then(|sites| sites.declared.classes.get(&declaration))
            .cloned()
        else {
            return;
        };
        self.add_shape(&class, ClassShape::new(params, methods));
        for method in methods {
            let name = &method.node.name;
            let eqs: Vec<FunEq> = defaults
                .iter()
                .filter(|eq| eq.node.name == *name)
                .map(|eq| eq.node.clone())
                .collect();
            if eqs.is_empty() {
                continue;
            }
            let constraints = extract_type_constraints(&method.node.ty.node);
            let vars = constraint_vars(&constraints)
                .into_iter()
                .chain(params.iter().map(|p| p.name.as_str()))
                .map(str::to_owned)
                .collect();
            let default = DefaultBody {
                body: MethodBody {
                    core_name: format!("__default_{}_{name}", bare_name(&class)),
                    eqs,
                    origin: origin.clone(),
                },
                params: params.iter().map(|p| p.name.clone()).collect(),
                vars,
            };
            self.copies
                .defaults
                .insert((class.clone(), name.clone()), default);
        }
    }

    /// The function for the reference at `span` to the method `name` of a class that a
    /// module declares. `None` when it is no such method, or when the type checker's types
    /// do not say: in code that has no evidence because no call reaches it.
    pub(super) fn declared_method(
        &mut self,
        name: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<String> {
        let target = self.method_target(name, span?, scope)?;
        self.use_target(target, name, span, scope, bag)
    }

    fn method_target(
        &mut self,
        name: &str,
        span: ByteRange,
        scope: &FnLowerScope,
    ) -> Option<Target> {
        let sites = self.class_sites.get(&scope.module_id)?;
        let class = sites.declared.methods.get(name)?.clone();
        self.class_target(&class, name, span, scope)
    }

    /// The function of the program for the reference at `span` to the method `name` of the
    /// class `class`, `Eq` or `Ord` of the standard library. `None` when no written method
    /// applies (Emet ADR 0147).
    pub(super) fn written_comparison(
        &mut self,
        (class, name): (&str, &str),
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<String> {
        let target = self.class_target(class, name, span?, scope)?;
        let has_method = match &target {
            Target::Open((_, args)) => {
                let instances = &self.copies.instances;
                !instances
                    .candidates(&self.copies.types, class, args)
                    .is_empty()
            }
            _ => true,
        };
        if !has_method {
            return None;
        }
        self.use_target(target, name, span, scope, bag)
    }

    fn class_target(
        &mut self,
        class: &str,
        name: &str,
        span: ByteRange,
        scope: &FnLowerScope,
    ) -> Option<Target> {
        self.instance_target((class, name), false, span, scope)
    }

    /// The method `name` of the instance for the reference at `span`: of one that a program
    /// writes, or with `of_builtin` of one whose body the standard library has.
    fn instance_target(
        &mut self,
        (class, name): (&str, &str),
        of_builtin: bool,
        span: ByteRange,
        scope: &FnLowerScope,
    ) -> Option<Target> {
        let sites = self.class_sites.get(&scope.module_id)?;
        let args = sites.methods.get(&span)?.get(class)?;
        if let Some(caller) = &scope.growth_of {
            let types = &mut self.copies.types;
            let args: Vec<_> = args.iter().map(|ty| types.intern(ty)).collect();
            let vars = sites.calls.get(&span).into_iter().flatten();
            let vars = vars
                .map(|(var, ty)| (var.clone(), types.intern(ty)))
                .collect();
            let call = growing_call(name, span, scope);
            self.copies
                .add_method_flows(caller, (class, name), &args, &vars, &call);
        }
        let Copies {
            types, instances, ..
        } = &mut self.copies;
        let args: Vec<_> = args
            .iter()
            .map(|ty| {
                let ty = types.intern(ty);
                types.substitute(ty, &scope.evidence)
            })
            .collect();
        let selected = if of_builtin {
            let (instance, evidence) = instances.select_body(types, class, &args)?;
            Selection::Found(instance, evidence)
        } else {
            // The comparison of a type decides by its instance or by its structure.
            if args.iter().any(|&arg| types.has_given(arg))
                && !(!matches!(class, "Eq" | "Ord")
                    && matches!(instances.select(types, class, &args), Selection::Found(..)))
            {
                self.set_dictionary_site((scope.module_id.clone(), Some(span)));
                let own = self.own_types(span, scope);
                let method = self.dictionary_method((class, name), &args, &own, scope);
                return Some(match method {
                    Some(method) => Target::Dictionary(method),
                    None => Target::Open((class.to_owned(), args)),
                });
            }
            instances.select(types, class, &args)
        };
        let (instance, mut evidence) = match selected {
            Selection::Found(instance, evidence) => (instance, evidence),
            Selection::Undetermined(goal) => return Some(Target::Open(goal)),
            Selection::Missing => return Some(Target::Open((class.to_owned(), args))),
        };
        if instance.lacks(name) {
            return Some(Target::Lacking((class.to_owned(), args)));
        }
        // The body has the constraints of the method itself too (Emet ADR 0156).
        for (var, inner) in instance.own_vars(name) {
            let ty = types.intern(sites.calls.get(&span)?.get(var)?);
            let ty = types.substitute(ty, &scope.evidence);
            if types.is_open(ty) {
                return Some(Target::Open((class.to_owned(), vec![ty])));
            }
            evidence.insert(inner.clone(), types.detach(ty));
        }
        let instance = instance.id.clone();
        if let Some(target) = self.method_of((class, name), &instance, evidence, scope) {
            return Some(target);
        }
        let Copies {
            types, defaults, ..
        } = &mut self.copies;
        let sites = self.class_sites.get(&scope.module_id)?;
        let DefaultBody { body, vars, .. } = defaults.get(&(class.to_owned(), name.to_owned()))?;
        let mut evidence = Evidence::new();
        for (var, ty) in sites.calls.get(&span)? {
            if !vars.contains(var) {
                continue;
            }
            let ty = types.intern(ty);
            let ty = types.substitute(ty, &scope.evidence);
            // The selection has solved the class; nothing solves a constraint of the
            // method itself.
            if types.is_open(ty) && !args.contains(&ty) {
                return Some(Target::Open((class.to_owned(), vec![ty])));
            }
            evidence.insert(var.clone(), types.detach(ty));
        }
        let source = CopySource::Default {
            class: class.to_owned(),
            method: name.to_owned(),
        };
        Some(method_copy(source, evidence, body, (class, name)))
    }

    /// The method `name` that `instance` writes, for the types `evidence` of its variables.
    fn method_of(
        &mut self,
        (class, name): (&str, &str),
        instance: &InstanceId,
        evidence: Evidence,
        scope: &FnLowerScope,
    ) -> Option<Target> {
        let sites = self.class_sites.get(&scope.module_id)?;
        let is_generated = self.is_generated_instance(instance);
        let Copies {
            types,
            instances,
            methods,
            ..
        } = &mut self.copies;
        let body = methods.get(&(instance.clone(), name.to_owned()))?;
        let declared = instances.declaration(instance)?;
        let mut vars = declared.context_vars(types);
        vars.extend(declared.own_vars(name).map(|(_, inner)| inner.clone()));
        let (mut context, mut others): (Evidence, Evidence) = evidence
            .into_iter()
            .partition(|(var, _)| vars.contains(var));
        if sites.numbers.is_open(name) {
            others.retain(|var, _| sites.numbers.depends_on(name, var));
            context.extend(reduced(types, &others));
        }
        // The bodies that the standard library or `deriving` writes are lowered only for a
        // reference.
        if context.is_empty() && !declared.is_builtin() && !is_generated {
            return Some(Target::Function(body.core_name.clone()));
        }
        let source = CopySource::Method {
            instance: instance.clone(),
            method: name.to_owned(),
        };
        Some(method_copy(source, context, body, (class, name)))
    }

    /// The function for the method of `instance` that a comparison at `span` calls.
    pub(super) fn written_copy(
        &mut self,
        (class, name): (&str, &str),
        (instance, evidence): (&InstanceId, Evidence),
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<String> {
        let target = self.method_of((class, name), instance, evidence, scope)?;
        self.use_target(target, name, span, scope, bag)
    }

    /// The copy of the constrained function `function` for the reference at `span`. `None`
    /// when it has no constraint, or when its evidence is not known and only standard
    /// classes need it.
    pub(super) fn constrained_call(
        &mut self,
        function: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<String> {
        let mut target = self.function_target(function, span?, scope)?;
        if let Target::Copy { evidence, .. } = &mut target {
            self.add_number_types(function, span?, scope, evidence);
        }
        self.use_target(target, function, span, scope, bag)
    }

    fn function_target(
        &mut self,
        function: &str,
        span: ByteRange,
        scope: &FnLowerScope,
    ) -> Option<Target> {
        let pending = self.constrained_fns.get(function)?;
        let vars = self.class_sites.get(&scope.module_id)?.calls.get(&span)?;
        let declared = self
            .class_sites
            .get(&pending.module_id)
            .and_then(|sites| sites.declared.functions.get(&pending.source_name));
        let constrained = constraint_vars(&pending.constraints);
        let source = CopySource::Function(function.to_owned());
        let mut evidence = Evidence::new();
        for (var, ty) in vars {
            if constrained.contains(var.as_str()) && (declared.is_some() || !ty_has_meta(ty)) {
                let ty = self.copies.types.intern(ty);
                if let Some(caller) = &scope.growth_of {
                    let call = growing_call(&pending.source_name, span, scope);
                    self.copies
                        .add_flow(caller, (&source, var), ty, false, &call);
                }
                let ty = self.copies.types.substitute(ty, &scope.evidence);
                evidence.insert(var.clone(), ty);
            }
        }
        let Copies {
            types, instances, ..
        } = &mut self.copies;
        if let Some(constraints) = declared {
            let constraints: Vec<Constraint<_>> = constraints
                .iter()
                .map(|(class, args)| {
                    let args = args.iter().map(|ty| types.intern(ty)).collect();
                    (class.clone(), args)
                })
                .collect();
            if let Err(goal) = instances.solve(types, &constraints, &evidence, 0) {
                return Some(Target::Open(goal));
            }
            for ty in evidence.values_mut() {
                *ty = types.detach(*ty);
            }
        } else if evidence.is_empty() || evidence.values().any(|&ty| types.is_open(ty)) {
            // A guess by the argument could miss the instance that the program writes.
            return self.open_written_goal(span, scope).map(Target::Open);
        }
        Some(Target::Copy {
            source,
            evidence,
            core_name: function.to_owned(),
            arity: pending.eqs.first().map_or(0, |eq| eq.params.len()),
            class: declared
                .and_then(|constraints| constraints.first())
                .map(|(class, _)| class.clone())
                .or_else(|| Some(pending.constraints.first()?.class_name.clone()))
                .unwrap_or_default(),
            name: pending.source_name.clone(),
        })
    }

    /// The function for `target`, which `reference` names in the source.
    fn use_target(
        &mut self,
        target: Target,
        reference: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<String> {
        match target {
            Target::Function(name) | Target::Dictionary(name) => Some(name),
            Target::Open((class, args)) => {
                // The version of a constrained function without evidence is never called
                // for these classes: each call is a copy or an error. The version for the values of
                // one type constructor does not run a method of `Eq` or `Ord` either.
                let is_head = !scope.spec_type_map.is_empty() && !is_declared_class(&class);
                if scope.without_evidence || is_head {
                    return None;
                }
                let types = &self.copies.types;
                let shown: Vec<String> = args.iter().map(|&ty| types.show(ty)).collect();
                let help = match args.iter().find_map(|&ty| types.variable(ty)) {
                    Some(var) => format!("add a type annotation that fixes `{var}`"),
                    None => "add a type annotation that fixes this type".to_owned(),
                };
                let message = format!(
                    "cannot choose an instance of `{}` for type `{}`",
                    bare_name(&class),
                    shown.join(" ")
                );
                let at = (scope.module_id.clone(), span);
                self.report(message, Some(help), ("", Vec::new()), at, bag);
                Some(reference.to_owned())
            }
            Target::Lacking(goal) => {
                let ty = crate::standard_classes::shown_types(&self.copies.types, &goal.1);
                let message = crate::standard_classes::lacking_method(&goal.0, &ty, reference);
                self.report_lacking(&goal, message, span, scope, bag);
                Some(reference.to_owned())
            }
            Target::Copy {
                source,
                evidence,
                core_name,
                arity,
                class,
                name,
            } => {
                let at = (scope.module_id.clone(), span);
                let key = self.copies.version_key(&source, &evidence);
                if self.gives_deep(&source, &key) {
                    return Some(reference.to_owned());
                }
                let copies = &self.copies;
                if let Some(&ty) = key
                    .values()
                    .find(|&&ty| copies.types.depth(ty) > MAX_TYPE_DEPTH)
                {
                    let message = format!(
                        "type for `{}` grows too deep while compiling `{name}`: {}",
                        bare_name(&class),
                        copies.types.show(ty)
                    );
                    let growing = self.copies.growth.growing_calls(&source);
                    self.report(message, None, ("may grow without bound", growing), at, bag);
                    return Some(reference.to_owned());
                }
                if copies.names.len() >= MAX_COPIES
                    && !copies.names.contains_key(&(source.clone(), key))
                {
                    let message = format!(
                        "more than {MAX_COPIES} copies of constrained functions while compiling `{name}`"
                    );
                    let growing = self.copies.growth.growing_calls(&source);
                    self.report(message, None, ("may grow without bound", growing), at, bag);
                    self.copies.pending.clear();
                    return Some(reference.to_owned());
                }
                let prefix = format!("{core_name}__ev");
                Some(self.copy(source, &evidence, &prefix, arity, (at, scope)))
            }
        }
    }

    /// Whether a type for `source` is too deep and a dictionary can stand for it.
    fn gives_deep(&mut self, source: &CopySource, key: &Evidence) -> bool {
        let copies = &mut self.copies;
        let types = &copies.types;
        let deep = key
            .iter()
            .filter(|&(_, &ty)| types.depth(ty) > MAX_TYPE_DEPTH);
        let deep: BTreeSet<String> = deep.map(|(var, _)| var.clone()).collect();
        let cycle = deep.iter().any(|var| {
            let node = node(source, var);
            !copies.growth.growing_calls(&node).is_empty()
        });
        cycle && self.give(source, &deep)
    }

    /// The default method `name` of the class at `args`.
    pub(super) fn default_copy(
        &mut self,
        (class, name): (&str, &str),
        (args, own): (&[TypeId], &Evidence),
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> Option<String> {
        let source = CopySource::Default {
            class: class.to_owned(),
            method: name.to_owned(),
        };
        let default = self
            .copies
            .defaults
            .get(&(class.to_owned(), name.to_owned()))?;
        let (core_name, arity) = (default.body.core_name.clone(), default.body.arity());
        let params = default.params.iter().cloned();
        let own = own.iter().map(|(var, &ty)| (var.clone(), ty));
        let evidence = own.chain(params.zip(args.iter().copied())).collect();
        let at = (scope.module_id.clone(), span);
        let prefix = format!("{core_name}__ev");
        Some(self.copy(source, &evidence, &prefix, arity, (at, scope)))
    }

    /// The types that the reference at `span` gives to the type variables of the constraints
    /// of the method or the function.
    pub(super) fn own_types(&mut self, span: ByteRange, scope: &FnLowerScope) -> Evidence {
        let sites = self.class_sites.get(&scope.module_id);
        let calls = sites.and_then(|sites| sites.calls.get(&span));
        let types = &mut self.copies.types;
        let calls = calls.into_iter().flatten().map(|(var, ty)| {
            let ty = types.intern(ty);
            (var.clone(), types.substitute(ty, &scope.evidence))
        });
        calls.collect()
    }

    /// Adds that an operation needs the type `ty` itself, when it is a type variable.
    pub(super) fn note_type_use(&mut self, ty: &Ty, scope: &FnLowerScope) {
        let types = &mut self.copies.types;
        let ty = types.intern(ty);
        if let (Some(caller), true) = (&scope.growth_of, types.is_variable(ty)) {
            for var in types.variables(ty) {
                self.copies.growth.needs_type(&node(caller, &var), &var);
            }
        }
    }

    /// Gives the type variables `vars` of `source` and those on their cycles, unless they get
    /// to an operation that no dictionary has.
    fn give(&mut self, source: &CopySource, vars: &BTreeSet<String>) -> bool {
        let keys: Vec<_> = vars.iter().map(|v| (node(source, v), v.clone())).collect();
        for (node, _) in &keys {
            let is_barred = self.copies.given.barred.contains(node);
            if is_barred || self.copies.growth.reaches_type_use(node) {
                return false;
            }
        }
        let copies = &mut self.copies;
        for (node, _) in &keys {
            copies.given.vars.extend(copies.growth.cycle(node));
            copies.given.crowded.insert(node.clone());
        }
        copies.given.vars.extend(keys);
        copies.retry = true;
        true
    }

    /// Whether some functions receive dictionaries only because of their number of versions.
    pub(super) fn gives_crowded(&self) -> bool {
        !self.copies.given.crowded.is_empty()
    }

    /// Lowers the program again with copies of the functions that receive the type `generic`
    /// with some arguments, whose dictionary has a builtin that a target does not have. They
    /// are all such functions when the type is only made inside them.
    pub(super) fn bar_dictionaries(&mut self, generic: TypeId) {
        let copies = &mut self.copies;
        let mut barred = BTreeSet::new();
        for (node, ty) in std::mem::take(&mut copies.received) {
            let mut seen = BTreeSet::from([ty]);
            let mut rest = vec![ty];
            while let Some(part) = rest.pop() {
                if copies.types.generic(part).0 == generic {
                    barred.insert(node);
                    break;
                }
                let args = copies.types.parts(part).map(|(_, args)| args);
                rest.extend(args.into_iter().flatten().filter(|&arg| seen.insert(arg)));
            }
        }
        let crowded = std::mem::take(&mut copies.given.crowded);
        let barred = if barred.is_empty() { crowded } else { barred };
        copies.given.barred.extend(barred);
        copies.given.vars.clear();
        copies.retry = true;
    }

    /// The next copy to lower. When a function has too many versions, one version of each
    /// other function comes first, since these show what the types are used for.
    fn next_copy(&mut self) -> Option<PendingCopy> {
        let copies = &mut self.copies;
        if copies.crowded.is_empty() {
            return copies.pending.pop_front();
        }
        let new = copies
            .pending
            .iter()
            .position(|copy| !copies.measured.contains(&copy.source));
        if let Some(new) = new {
            return copies.pending.remove(new);
        }
        for (source, vars) in std::mem::take(&mut copies.crowded) {
            if !self.give(&source, &vars) {
                self.copies.crowded_by_type.insert(source);
            }
        }
        if self.copies.retry {
            return None;
        }
        self.copies.pending.pop_front()
    }

    /// Rejects the number operation `op` at `span` when its operands have a given type, since
    /// arithmetic has no constraint and so no dictionary.
    pub(super) fn check_arithmetic(
        &mut self,
        op: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) {
        if scope.growth_of.is_none() && scope.evidence.is_empty() {
            return;
        }
        let ty = span.and_then(|span| {
            let sites = self.class_sites.get(&scope.module_id)?;
            Some(sites.numbers.operands.get(&span)?.ty.clone())
        });
        if let Some(ty) = ty {
            self.check_number_type(op, &ty, span, scope);
        }
    }

    /// Rejects `op` at `span` when `ty`, the type of its numbers, is a given type.
    pub(super) fn check_number_type(
        &mut self,
        op: &str,
        ty: &Ty,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) {
        self.note_type_use(ty, scope);
        let types = &mut self.copies.types;
        let ty = types.intern(ty);
        let given = types.substitute(ty, &scope.evidence);
        if !types.has_given(given) || types.parts(given).is_some() {
            return;
        }
        let var = types.show(given);
        let message = format!("cannot compile {op} on type variable `{var}`");
        let growth = &mut self.copies.growth;
        let growing = growth.all_growing();
        let own = scope.evidence.iter().find(|(_, ty)| **ty == given);
        let own = own.and_then(|(var, _)| growing.iter().find(|(_, name)| name == var));
        let call = own
            .or_else(|| growing.first())
            .cloned()
            .and_then(|(node, _)| growth.growing(&node));
        let calls = call.map(|(var, call)| GrowingCall { var, ..call });
        let help = Some("pass the operation as a function argument".to_owned());
        let growth = ("grows without bound", calls.into_iter().collect());
        let at = (scope.module_id.clone(), span);
        if let Some(diagnostic) = self.diagnostic(message, help, growth, at) {
            self.copies.rejected.push(diagnostic);
        }
    }

    pub(super) fn report(
        &mut self,
        message: String,
        help: Option<String>,
        (growth, calls): (&str, Vec<GrowingCall>),
        at: (String, Option<ByteRange>),
        bag: &mut DiagnosticBag,
    ) {
        if let Some(diagnostic) = self.diagnostic(message, help, (growth, calls), at) {
            bag.push(diagnostic);
        }
    }

    /// The error at `at`, unless there is one already.
    fn diagnostic(
        &mut self,
        message: String,
        help: Option<String>,
        (growth, calls): (&str, Vec<GrowingCall>),
        at: (String, Option<ByteRange>),
    ) -> Option<Diagnostic> {
        if !self.copies.reported.insert(at.clone()) {
            return None;
        }
        let mut diagnostic = Diagnostic::error(CODE, self.span(&at.0, at.1), message);
        for call in calls.into_iter().take(MAX_SHOWN_CALLS) {
            let span = self.span(&call.module, Some(call.span));
            diagnostic = diagnostic.with_related(RelatedSpan::new(
                span,
                format!("`{}` {growth}: {}", call.var, call.message),
            ));
        }
        Some(match help {
            Some(help) => diagnostic.with_help(help),
            None => diagnostic,
        })
    }

    pub(super) fn span(&self, module: &str, range: Option<ByteRange>) -> Span {
        self.class_sites.get(module).zip(range).map_or_else(
            || Span::new("", 1, 1, ByteRange::new(0, 0)),
            |(sites, range)| sites.declared.span(range),
        )
    }

    /// Reports `copy` when its types are too large or the program has too many copies.
    fn report_excess(&mut self, copy: &PendingCopy, bag: &mut DiagnosticBag) -> bool {
        if self.gives_deep(&copy.source, &copy.evidence) {
            return true;
        }
        let types = &self.copies.types;
        let deep = copy
            .evidence
            .values()
            .find(|&&ty| types.depth(ty) > MAX_TYPE_DEPTH);
        let message = match deep {
            Some(&ty) => format!("type grows too deep while compiling: {}", types.show(ty)),
            None if self.copies.names.len() > MAX_COPIES => {
                format!("more than {MAX_COPIES} copies of functions")
            }
            None => return false,
        };
        let growing = self.copies.growth.growing_calls(&copy.source);
        let growth = ("may grow without bound", growing);
        self.report(message, None, growth, copy.reference.clone(), bag);
        true
    }

    /// Whether the types of the function of `copy` grow without end and are not given yet. Then
    /// the program is lowered again with dictionaries for them.
    fn gives_growing(&mut self, copy: &PendingCopy) -> bool {
        let copies = &mut self.copies;
        let nodes: BTreeSet<_> = copy
            .evidence
            .keys()
            .map(|v| node(&copy.source, v))
            .collect();
        let growing = copies.growth.all_growing();
        let is_new = growing
            .iter()
            .any(|key| nodes.contains(&key.0) && !copies.given.vars.contains(key));
        if is_new {
            copies.given.vars.extend(growing);
            copies.retry = true;
        }
        is_new
    }

    /// The name of the version of `source` for `evidence`, which the queue lowers. It stands
    /// for the version with its dictionaries when it receives some.
    pub(super) fn copy(
        &mut self,
        source: CopySource,
        evidence: &Evidence,
        prefix: &str,
        arity: usize,
        (reference, scope): ((String, Option<ByteRange>), &FnLowerScope),
    ) -> String {
        for (var, &ty) in evidence {
            let node = node(&source, var);
            if self.copies.given.crowded.contains(&node) {
                self.copies.received.insert((node, ty));
            }
        }
        let key = self.copies.version_key(&source, evidence);
        let goals = self.dictionary_goals(&source, &key);
        self.set_dictionary_site(reference.clone());
        let name = self.version(source, key, prefix, arity, reference);
        if goals.is_empty() {
            return name;
        }
        let dicts = self.dictionaries_for(&name, &goals, evidence, scope);
        self.with_dictionaries(name, dicts, arity)
    }

    fn version(
        &mut self,
        source: CopySource,
        evidence: Evidence,
        prefix: &str,
        arity: usize,
        reference: (String, Option<ByteRange>),
    ) -> String {
        let key = (source, evidence);
        if let Some(name) = self.copies.names.get(&key) {
            return name.clone();
        }
        let name = match &key.0 {
            CopySource::Head { .. } => prefix.to_owned(),
            _ => {
                self.next_id += 1;
                format!("{prefix}_{}", self.next_id - 1)
            }
        };
        self.fn_arities.insert(name.clone(), arity);
        let (source, evidence) = key.clone();
        self.copies.count(&source, &evidence);
        self.copies.names.insert(key, name.clone());
        let origin = self.copies.standard.origin(&evidence, &reference);
        self.copies.pending.push_back(PendingCopy {
            source,
            evidence,
            name: name.clone(),
            reference,
            origin,
        });
        name
    }

    /// The copy of the constrained function `function` whose arguments have the type
    /// constructor `head`.
    pub(super) fn head_specialization(&mut self, function: &str, head: &str) -> Option<String> {
        let pending = self.constrained_fns.get(function)?;
        let arity = pending.eqs.first().map_or(0, |eq| eq.params.len());
        let source = CopySource::Head {
            function: function.to_owned(),
            head: head.to_owned(),
        };
        let name = format!("{function}__mono_{head}");
        let reference = (String::new(), None);
        let scope = FnLowerScope::default();
        Some(self.copy(source, &Evidence::new(), &name, arity, (reference, &scope)))
    }

    /// Lowers the copies that the functions lowered so far need, and those that these need,
    /// with the dictionaries that they receive.
    pub(super) fn lower_copies(&mut self, bag: &mut DiagnosticBag) {
        loop {
            while let Some(copy) = self.next_copy() {
                self.lower_copy(&copy, bag);
                if self.copies.retry {
                    return;
                }
            }
            if self.copies.retry || !self.make_dictionary_fields(bag) {
                break;
            }
        }
        self.finish_dictionaries(bag);
        for diagnostic in std::mem::take(&mut self.copies.rejected) {
            bag.push(diagnostic);
        }
    }

    fn lower_copy(&mut self, copy: &PendingCopy, bag: &mut DiagnosticBag) {
        if self.gives_growing(copy) || self.report_excess(copy, bag) {
            return;
        }
        let PendingCopy {
            source,
            evidence,
            name,
            ..
        } = copy;
        let growth_of = self.copies.measure(source);
        self.copies.standard.enter(evidence, &copy.origin);
        let goals = self.dictionary_goals(source, evidence);
        let dicts = self.given_dicts(name, &goals, evidence);
        let version = Version {
            evidence: evidence.clone(),
            dicts: dicts.clone(),
        };
        let function = match source {
            CopySource::Function(function) | CopySource::Head { function, .. } => {
                let Some(pending) = self.constrained_fns.get(function).cloned() else {
                    return;
                };
                let head = match source {
                    CopySource::Head { head, .. } => Some(head.as_str()),
                    _ => None,
                };
                self.lower_function_copy(&pending, name, head, version, bag)
            }
            CopySource::Open(function) => {
                let Some(pending) = self.open_fns.get(function).cloned() else {
                    return;
                };
                self.lower_function_copy(&pending, name, None, version, bag)
            }
            CopySource::Local(function) => self.lower_local_copy(function, name, version, bag),
            CopySource::Method { instance, method } => {
                let key = (instance.clone(), method.clone());
                let body = self.copies.methods.get(&key).cloned();
                self.lower_method_copy(body, name, version, growth_of, bag)
            }
            CopySource::Default { class, method } => {
                let key = (class.clone(), method.clone());
                let body = self.copies.defaults.get(&key).map(|d| d.body.clone());
                self.lower_method_copy(body, name, version, growth_of, bag)
            }
        };
        self.copies.standard.leave();
        // The first copy of a method shows how its types grow.
        self.gives_growing(copy);
        self.extra_funcs.extend(function.map(|mut function| {
            let dicts = dicts.into_iter().map(|dict| dict.var);
            function.params.splice(0..0, dicts);
            function
        }));
    }

    fn lower_method_copy(
        &mut self,
        body: Option<MethodBody>,
        name: &str,
        version: Version,
        growth_of: Option<Rc<CopySource>>,
        bag: &mut DiagnosticBag,
    ) -> Option<super::CoreFunc> {
        let MethodBody { eqs, origin, .. } = body?;
        let scope = FnLowerScope {
            growth_of,
            dicts: version.dicts,
            ..origin.scope(version.evidence)
        };
        lower_function(self, name, false, None, &eqs, &scope, bag).ok()
    }

    fn lower_function_copy(
        &mut self,
        pending: &PendingTopFn,
        name: &str,
        head: Option<&str>,
        version: Version,
        bag: &mut DiagnosticBag,
    ) -> Option<super::CoreFunc> {
        let arity = pending.eqs.first().map_or(0, |eq| eq.params.len());
        let spec_type_map: BTreeMap<String, String> = head
            .into_iter()
            .flat_map(|head| constraint_heads(pending).map(|var| (var, head.to_owned())))
            .collect();
        let return_type = pending
            .full_sig
            .as_ref()
            .map(|ty| return_type_after_arity(ty, arity));
        let var_types = pending
            .full_sig
            .as_ref()
            .map(|sig| collect_param_type_heads(sig, arity, &spec_type_map))
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(i, ty)| Some((format!("_arg_{i}"), ty?)))
            .collect();
        let without_evidence = head.is_some()
            && self
                .class_sites
                .get(&pending.module_id)
                .is_some_and(|sites| sites.declared.functions.contains_key(&pending.source_name));
        let scope = FnLowerScope {
            module_id: pending.module_id.clone(),
            module_renames: Rc::clone(&pending.module_renames),
            qualified_aliases: pending.qualified_aliases.clone(),
            var_types,
            spec_type_map,
            evidence: version.evidence,
            dicts: version.dicts,
            without_evidence,
            current_copies: BTreeMap::from([(pending.core_name.clone(), name.to_owned())]),
            ..FnLowerScope::default()
        };
        lower_function(self, name, false, return_type, &pending.eqs, &scope, bag).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::mcore::lower_module_to_mcore_for_lowering;
    use crate::syntax::{Module, parse_module};
    use crate::typesys::check_module_for_lowering;

    const SIZE: &str = "\
class Size a where {
  size :: a -> Int
}

instance Size Int where {
  size n = n
}

instance Size Bool where {
  size _ = 100
}

data Box a = Box a

instance Size a => Size (Box a) where {
  size (Box x) = size x + 1
}

one :: Int
one = 1

pub main :: Int
";

    fn parse(source: &str, bag: &mut DiagnosticBag) -> Module {
        parse_module("t.emet", source, bag).unwrap_or_else(|| panic!("parse: {:?}", bag.resolve()))
    }

    /// The names of the functions that instances give for the program with `main`.
    fn instance_functions(main: &str) -> Vec<String> {
        let source = format!("{SIZE}main = {main}\n");
        let mut bag = DiagnosticBag::new();
        let module = parse(&source, &mut bag);
        let sites = check_module_for_lowering("t.emet", &source, &module, &mut bag, None);
        assert!(!bag.has_errors(false), "{bag:?}");
        let lowered = lower_module_to_mcore_for_lowering(&module, Some(sites)).expect("lower");
        lowered
            .program
            .funcs
            .into_iter()
            .map(|f| f.name)
            .filter(|name| name.starts_with("__inst_"))
            .collect()
    }

    #[test]
    fn adr0155_i7_copies_only_for_used_types() {
        let copies = |main: &str| {
            let functions = instance_functions(main);
            functions.iter().filter(|n| n.contains("__ev_")).count()
        };
        assert_eq!(copies("size one"), 0);
        assert_eq!(copies("size (Box one) + size (Box one)"), 1);
        assert_eq!(copies("size (Box one) + size (Box True)"), 2);
        assert_eq!(copies("size (Box (Box one))"), 2);
    }

    #[test]
    fn adr0155_i4_open_type_is_reported_at_the_reference() {
        let source = format!("{SIZE}main = size (Box one)\n");
        let mut bag = DiagnosticBag::new();
        let module = parse(&source, &mut bag);
        let mut sites = check_module_for_lowering("t.emet", &source, &module, &mut bag, None);
        // The type checker rejects each program that leaves a context open, so the test
        // opens the type of the recorded reference in `main`.
        let args = sites
            .methods
            .values_mut()
            .last()
            .and_then(|classes| classes.values_mut().next())
            .expect("the reference in `main`");
        let open = Box::new(crate::typesys::Ty::Var("a".to_owned()));
        let crate::typesys::Ty::App(_, arg) = &mut args[0] else {
            panic!("{args:?}");
        };
        *arg = open;
        let bag = lower_module_to_mcore_for_lowering(&module, Some(sites)).expect_err("rejected");
        let diagnostics = bag.resolve();
        let [diagnostic] = diagnostics.as_slice() else {
            panic!("{diagnostics:?}");
        };
        assert_eq!(diagnostic.code().as_str(), "E09008");
        assert_eq!(
            diagnostic.message(),
            "cannot choose an instance of `Size` for type `a`"
        );
        assert_eq!(
            diagnostic.help(),
            Some("add a type annotation that fixes `a`")
        );
        let line = source.lines().count();
        assert_eq!(
            (diagnostic.span().line, diagnostic.span().column),
            (line, 8)
        );
    }
}
