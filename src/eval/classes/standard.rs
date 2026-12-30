//! The instances of the standard classes that a program writes (Emet ADR 0156).

use super::*;
use crate::diagnostic::RelatedSpan;
use crate::standard_classes::{self, CheckedModule};

/// A function that has only the body of the standard library.
const SHOW_FIELD: &str = "builtin.showField";

impl ClassRuntime {
    /// Whether the program writes an instance of a standard class other than `Eq` and `Ord`.
    pub(in super::super) const fn has_written_standard(&self) -> bool {
        self.has_written_standard
    }

    /// Adds the default methods and the constrained functions that the standard library
    /// writes.
    pub(super) fn with_standard_bodies(mut self) -> Self {
        let modules = standard_classes::checked_modules();
        for CheckedModule { key, sites, .. } in modules {
            for (&at, class) in &sites.declared.classes {
                self.declared
                    .insert((key.clone(), at), Declared::Class(class.clone()));
            }
        }
        let instances = standard_classes::checked_instances();
        for decl in self.instances.bodies() {
            self.declared.insert(
                (decl.id.module.clone(), decl.declaration),
                Declared::Instance(decl.id.clone()),
            );
        }
        for checked in modules.iter().chain(instances) {
            self.define_standard(checked);
        }
        self
    }

    fn define_standard(&self, checked: &CheckedModule) {
        let CheckedModule {
            name,
            key,
            module,
            sites,
        } = checked;
        let mut names = BTreeMap::new();
        let mut exports = crate::stdlib::prelude_exports();
        exports.extend(standard_classes::imported_exports(module));
        // The names of the module hide those that it imports.
        exports.extend(crate::stdlib::module_exports(name));
        for export in exports {
            names.insert(export.name.to_owned(), (export.canonical, export.arity));
        }
        let ctx = LowerCtx {
            scope: None,
            class_sites: Some(sites),
            in_captured_module: false,
            fn_indices: &BTreeMap::new(),
            dep_builtins: &BTreeMap::new(),
            class_method_indices: &BTreeMap::new(),
            classes: self,
            std_unqualified: &names,
            host_fn_indices: &BTreeMap::new(),
            op_to_effect: &BTreeMap::new(),
            custom_host_effects: &BTreeSet::new(),
        };
        let env = Env::module_scope(BTreeMap::new(), key.clone());
        self.define(key, &module.decls, &ctx, Some(&env));
        for function in standard_classes::constrained_functions(module) {
            let Some(export) = standard_classes::body_export(name, function) else {
                continue;
            };
            if !standard_classes::has_body(export.canonical) {
                continue;
            }
            let eqs: Vec<FunEq> = module
                .decls
                .iter()
                .filter_map(|decl| match &decl.node {
                    Decl::FunEq(eq) if eq.name == function => Some(eq.clone()),
                    _ => None,
                })
                .collect();
            let arity = eqs.first().map_or(0, |eq| eq.params.len());
            let body = method_fn_def(function.to_owned(), arity, eqs, &ctx, Some(env.clone()));
            self.functions
                .borrow_mut()
                .insert(export.canonical.to_owned(), body);
        }
    }

    /// The constraints of the standard classes at `span`.
    pub(super) fn standard_goals(
        &self,
        sites: &ResolvedClassSites,
        span: ByteRange,
    ) -> Vec<Constraint<TypeId>> {
        let mut types = self.types.borrow_mut();
        sites
            .methods
            .get(&span)
            .into_iter()
            .flatten()
            .filter(|(class, _)| standard_classes::is_class(class))
            .map(|(class, args)| {
                let args = args.iter().map(|ty| types.intern(ty)).collect();
                (class.clone(), args)
            })
            .collect()
    }

    /// The reference at `span` to the method or the function `canonical` of the standard
    /// library, when it may use an instance that the program writes.
    pub(in super::super) fn standard_ref(
        &self,
        sites: &ResolvedClassSites,
        canonical: &str,
        span: ByteRange,
    ) -> Option<MethodRef> {
        let goals = self.standard_goals(sites, span);
        let all = goals.clone();
        let (name, subject) = match standard_classes::method_of(canonical) {
            Some((class, method)) => {
                let (class, args) = goals.into_iter().find(|goal| goal.0 == class)?;
                (method.to_owned(), Subject::Method { class, args })
            }
            None if standard_classes::has_body(canonical) && !goals.is_empty() => {
                (canonical.to_owned(), Subject::Function(goals))
            }
            None => return None,
        };
        let vars = self.intern_all(sites.calls.get(&span).into_iter().flatten());
        Some(MethodRef {
            name,
            subject,
            vars: vars.into_iter().collect(),
            cache: RefCell::new(None),
            fallback: None,
            goals: all,
            builtin: None,
            site: Site::new(sites, span),
        })
    }

    /// The expression for `reference`, whose lowering without written instances is
    /// `fallback`. A reference whose types are known to need a builtin calls it.
    pub(in super::super) fn standard_expr(
        &self,
        mut reference: MethodRef,
        joined: Option<&Rc<ComparisonRef>>,
        sites: &ResolvedClassSites,
        canonical: &str,
        span: ByteRange,
        fallback: EvalExprRef,
    ) -> EvalExprRef {
        // Without a written instance of its class, a method keeps its present path.
        let builtin = match &reference.subject {
            Subject::Method { class, .. } if self.instances.of_class(class).is_empty() => {
                fallback.clone()
            }
            _ => self.builtin_expr(sites, canonical, span, &fallback),
        };
        let builtin = or_joined(joined, builtin);
        let fallback = or_joined(joined, fallback);
        let is_closed = {
            let types = self.types.borrow();
            // The constraints of the method itself select what a builtin instance runs too.
            let args = reference.goals.iter().flat_map(|(_, args)| args);
            args.into_iter().all(|&arg| !types.is_open(arg))
        };
        if is_closed && matches!(self.select(&reference, None), Selected::Builtin) {
            return builtin;
        }
        // The methods that the program writes may not be there yet.
        reference.cache.take();
        reference.builtin = Some(builtin);
        EvalExprRef::new(EvalExpr::DeclaredMethod(Rc::new(
            reference.or_else(fallback),
        )))
    }

    /// The builtin `canonical`, which does not look for an instance by the name of a type.
    fn builtin_expr(
        &self,
        sites: &ResolvedClassSites,
        canonical: &str,
        span: ByteRange,
        fallback: &EvalExprRef,
    ) -> EvalExprRef {
        // The types selected a builtin of one instance.
        if sites.concrete.contains_key(&span) && matches!(&**fallback, EvalExpr::Qualified(_)) {
            return fallback.clone();
        }
        let Some(export) = crate::stdlib::lookup_by_canonical(canonical) else {
            return fallback.clone();
        };
        let builtin = EvalExprRef::new(EvalExpr::Qualified(EvalQualifiedTarget::Builtin {
            canonical: Name::from(export.canonical),
            arity: export.arity,
        }));
        let params = self.standard_params(sites, span);
        if params.is_empty() {
            return builtin;
        }
        EvalExprRef::new(EvalExpr::EvidenceMethod {
            canonical: Name::from(canonical),
            params: Rc::from(params),
            fallback: builtin,
        })
    }

    pub(super) fn select_function(
        &self,
        function: &MethodRef,
        goals: &[Constraint<TypeId>],
        outer: Option<&Rc<Evidence>>,
    ) -> Selected {
        let mut types = self.types.borrow_mut();
        let goals = close(goals, outer, &mut types);
        let is_open = goals
            .iter()
            .flat_map(|(_, args)| args)
            .any(|&arg| types.is_variable(arg));
        let is_written = self
            .instances
            .reaches_written(&mut types, &self.plans.borrow(), goals);
        drop(types);
        // The evaluator implements the other functions too.
        if !is_written && function.name != SHOW_FIELD {
            return if is_open {
                Selected::Open
            } else {
                Selected::Builtin
            };
        }
        if is_written && standard_classes::operator_of(&function.name).is_some() {
            return Selected::Lacking;
        }
        match self.functions.borrow().get(&function.name) {
            Some(body) => {
                let evidence = self.pass(&function.vars, outer);
                self.note_call(&evidence, outer, &function.site);
                Selected::Function(Rc::clone(body), Some(evidence))
            }
            None => Selected::Builtin,
        }
    }

    /// The call that gave the types which `evidence` shares with the function around it.
    fn origin(&self, evidence: &Evidence, outer: Option<&Rc<Evidence>>) -> Option<Site> {
        let shared = |other: &Evidence| {
            let types = self.types.borrow();
            evidence
                .values()
                .any(|ty| !types.is_open(*ty) && other.values().any(|o| o == ty))
        };
        let outer = outer.filter(|outer| shared(outer))?;
        let calls = self.calls.borrow();
        let site = calls.get(&**outer).or_else(|| {
            // A local function also has the types of the function around it.
            let found = calls.iter().find(|(call, _)| {
                !call.is_empty() && call.iter().all(|(var, ty)| outer.get(var) == Some(ty))
            });
            found.map(|(_, site)| site)
        });
        site.cloned()
    }

    /// Keeps the position of a call that gives a function the types `evidence`.
    pub(super) fn note_call(
        &self,
        evidence: &Rc<Evidence>,
        outer: Option<&Rc<Evidence>>,
        site: &Site,
    ) {
        if !self.has_lacking {
            return;
        }
        let site = self.origin(evidence, outer).unwrap_or_else(|| site.clone());
        self.calls
            .borrow_mut()
            .insert(Evidence::clone(evidence), site);
    }

    /// The diagnostic for the reference `method`, whose instance does not write it.
    pub(in super::super) fn lacking(
        &self,
        method: &MethodRef,
        outer: Option<&Rc<Evidence>>,
    ) -> Diagnostic {
        let (class, args) = match &method.subject {
            Subject::Method { class, args } => (class, args),
            // Every number class has one argument, the type of the numbers.
            Subject::Function(goals) => match goals.first() {
                Some((class, args)) => (class, args),
                None => unreachable!("a function without a constraint lacks nothing"),
            },
        };
        let mut types = self.types.borrow_mut();
        let closed: Vec<TypeId> = args
            .iter()
            .map(|&ty| outer.map_or(ty, |outer| types.substitute(ty, outer)))
            .collect();
        let shown = standard_classes::shown_types(&types, &closed);
        let var = args.iter().find_map(|&ty| types.variable(ty));
        let fixed = var.and_then(|var| Some((var.to_owned(), *outer?.get(var)?)));
        let fixed = fixed.map(|(var, ty)| (var, ty, standard_classes::shown_types(&types, &[ty])));
        drop(types);
        let diagnostic = Diagnostic::error(
            DiagnosticCode::from_static("E02114"),
            method.site.span(),
            match standard_classes::operator_of(&method.name) {
                Some(operator) => {
                    standard_classes::lacking_operator(&method.name, operator, &shown)
                }
                None => standard_classes::lacking_method(class, &shown, &method.name),
            },
        );
        let Some((var, ty, shown)) = fixed else {
            return diagnostic;
        };
        let evidence = Evidence::from([(var.clone(), ty)]);
        match self.origin(&evidence, outer) {
            Some(site) => diagnostic.with_related(RelatedSpan::new(
                site.span(),
                format!("required by this call, where `{var}` is `{shown}`"),
            )),
            None => diagnostic,
        }
    }
}
