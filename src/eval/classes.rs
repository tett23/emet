//! The methods of the classes that a program declares, selected by the types that the type
//! checker resolved (Emet ADR 0155).

use super::*;
use crate::instances::{InstanceId, InstanceTable, Selection};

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

/// The function of a method, with the evidence that its body needs.
type Selected = (Rc<FnDef>, Option<Rc<Evidence>>);

/// A reference to a method of a declared class.
#[derive(Debug)]
pub(super) struct MethodRef {
    name: String,
    class: String,
    args: Vec<TypeId>,
    /// The types of the variables of the signature of the method.
    vars: Evidence,
    cache: RefCell<Option<Cached<Option<Selected>>>>,
    /// Selects by the value of an argument, when the types leave the instance open.
    fallback: Option<EvalExprRef>,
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
}

/// A reference to a constrained function.
#[derive(Debug)]
pub(super) struct FunctionRef {
    pub(super) fn_idx: usize,
    types: PassedTypes,
}

/// The types that a reference passes to a function.
#[derive(Debug)]
pub(super) struct PassedTypes {
    vars: Evidence,
    cache: RefCell<Option<Cached<Rc<Evidence>>>>,
}

#[derive(Default)]
pub(super) struct ClassRuntime {
    types: RefCell<TypeTable>,
    instances: InstanceTable,
    /// The declarations of the modules by module and position.
    declared: BTreeMap<(String, ByteRange), Declared>,
    methods: RefCell<BTreeMap<(InstanceId, String), Rc<FnDef>>>,
    defaults: RefCell<BTreeMap<(String, String), Rc<FnDef>>>,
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
        Self {
            types: RefCell::new(types),
            instances,
            declared,
            ..Self::default()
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
        for decl in decls {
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
        let mut types = self.types.borrow_mut();
        Some(MethodRef {
            name: name.to_owned(),
            class: class.clone(),
            args: args.iter().map(|ty| types.intern(ty)).collect(),
            vars: vars.into_iter().collect(),
            cache: RefCell::new(None),
            fallback: None,
        })
    }

    pub(super) fn function_ref(
        &self,
        fn_idx: usize,
        evidence: &BTreeMap<String, crate::typesys::Ty>,
    ) -> FunctionRef {
        FunctionRef {
            fn_idx,
            types: self.passed_types(evidence),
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

    /// The fixed-width integer type that `evidence` gives the type variable `var`.
    pub(super) fn fixed_type(&self, var: &str, evidence: &Evidence) -> Option<FixedTy> {
        FixedTy::from_name(self.types.borrow().head_name(*evidence.get(var)?)?)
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

    fn share(&self, evidence: Evidence) -> Rc<Evidence> {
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
        if let Some(evidence) = Cached::get(&function.types.cache, outer) {
            return evidence;
        }
        let evidence = self.pass(&function.types.vars, outer);
        Cached::set(&function.types.cache, outer, Rc::clone(&evidence));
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

    /// The method that `method` selects in a function with the evidence `outer`. `None` when
    /// the types leave the instance open.
    pub(super) fn select(
        &self,
        method: &MethodRef,
        outer: Option<&Rc<Evidence>>,
    ) -> Option<Selected> {
        if let Some(selected) = Cached::get(&method.cache, outer) {
            return selected;
        }
        let selected = self.select_uncached(method, outer);
        Cached::set(&method.cache, outer, selected.clone());
        selected
    }

    fn select_uncached(
        &self,
        method: &MethodRef,
        outer: Option<&Rc<Evidence>>,
    ) -> Option<Selected> {
        let mut types = self.types.borrow_mut();
        let args: Vec<TypeId> = method
            .args
            .iter()
            .map(|&ty| outer.map_or(ty, |outer| types.substitute(ty, outer)))
            .collect();
        let Selection::Found(instance, evidence) =
            self.instances.select(&mut types, &method.class, &args)
        else {
            return None;
        };
        drop(types);
        let key = (instance.id.clone(), method.name.clone());
        if let Some(function) = self.methods.borrow().get(&key) {
            let evidence = (!evidence.is_empty()).then(|| self.share(evidence));
            return Some((Rc::clone(function), evidence));
        }
        let key = (method.class.clone(), method.name.clone());
        let function = Rc::clone(self.defaults.borrow().get(&key)?);
        Some((function, Some(self.pass(&method.vars, outer))))
    }
}
