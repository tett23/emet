//! The instances of the standard classes that a program writes, in the lowering to mCore
//! (Emet ADR 0156).
//!
//! A reference selects its instance before the lowering picks a builtin. A builtin method or
//! function that would need a written instance has no implementation here, so it becomes a
//! call that no target supports.

use std::collections::BTreeMap;

use crate::compiler::backend_support::{WRITTEN, is_supported};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, RelatedSpan};
use crate::instances::{Constraint, Evidence};
use crate::standard_classes::{self, CheckedModule, shown_types};
use crate::stdlib;
use crate::syntax::{Decl, Expr, FunEq, ImportTarget, Spanned};
use crate::type_table::TypeId;

use super::super::{
    FnLowerScope, LowerCtx, PackageModuleInput, PendingTopFn, StdReference, class_method_target,
    extract_type_constraints, standard_name, std_module_ctors,
};
use super::{BodyOrigin, Copies, Target};

const CODE_NO_INSTANCE: DiagnosticCode = DiagnosticCode::from_static("E02114");

/// A module and a position in it.
type Site = (String, Option<ByteRange>);

#[derive(Default)]
pub(super) struct StandardUses {
    /// Whether the bodies of the standard library were added.
    is_loaded: bool,
    /// The position, the method, and the type of the last builtin method that was referred to.
    used: Option<(Site, (String, String))>,
    /// The types of the copy that is being lowered, and the call that gave them.
    current: Option<(Evidence, Site)>,
}

impl StandardUses {
    pub(super) fn enter(&mut self, evidence: &Evidence, origin: &Site) {
        self.current = Some((evidence.clone(), origin.clone()));
    }

    pub(super) fn leave(&mut self) {
        self.current = None;
    }

    /// The call that gave the types `evidence` to the reference at `reference`.
    pub(super) fn origin(&self, evidence: &Evidence, reference: &Site) -> Site {
        match &self.current {
            Some((outer, origin))
                if standard_classes::is_module_key(&reference.0)
                    || evidence.values().any(|ty| outer.values().any(|o| o == ty)) =>
            {
                origin.clone()
            }
            _ => reference.clone(),
        }
    }
}

impl Copies {
    /// The method and the type of the reference at `range`, when it is to a builtin method of
    /// a standard class.
    pub(in super::super) fn used_method(
        &self,
        module: &str,
        range: Option<ByteRange>,
    ) -> Option<(String, String)> {
        let ((of, at), method) = self.standard.used.as_ref()?;
        (of == module && *at == range).then(|| method.clone())
    }
}

/// The name of the constrained function that has the body of `canonical`.
fn body_name(canonical: &str) -> String {
    format!("__std_{}", canonical.replace(['.', '\''], "_"))
}

impl LowerCtx {
    /// Adds the bodies of the standard library when the program writes an instance of a
    /// standard class.
    pub(in super::super) fn add_standard_bodies(&mut self) {
        if self.copies.instances.has_written_standard() {
            self.load_standard_bodies();
        }
    }

    /// Adds the default methods, the constrained functions, and the builtin instances of the
    /// standard library, which are copied for the references that need them.
    fn load_standard_bodies(&mut self) {
        if std::mem::replace(&mut self.copies.standard.is_loaded, true) {
            return;
        }
        let Copies {
            types, instances, ..
        } = &mut self.copies;
        instances.load_builtin(types);
        for checked in standard_classes::checked_modules() {
            self.add_standard_module(checked);
        }
        if let Some(checked) = standard_classes::checked_instances() {
            self.add_standard_module(checked);
        }
    }

    /// Whether the target of the reference `expr` to `name` has an implementation without
    /// the bodies of [`Self::load_standard_bodies`].
    fn is_implemented(
        &mut self,
        (name, arity): (&str, usize),
        expr: &Expr,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> bool {
        let target = class_method_target(self, expr, span, scope);
        let (target, arity) = target
            .as_ref()
            .map_or((name, arity), |(target, arity)| (target.as_str(), *arity));
        is_supported(target, arity)
            || (!standard_classes::has_body(target) && stdlib::has_definition(target))
    }

    fn add_standard_module(&mut self, checked: &CheckedModule) {
        let CheckedModule {
            name, key, module, ..
        } = checked;
        self.class_sites.insert(key.clone(), checked.sites.clone());
        let input = PackageModuleInput {
            module_id: key.clone(),
            is_entry: false,
            module,
            imported_symbols: BTreeMap::new(),
            qualified_aliases: BTreeMap::new(),
        };
        let mut renames = BTreeMap::new();
        let mut functions: BTreeMap<&str, Vec<FunEq>> = BTreeMap::new();
        let mut exports = stdlib::prelude_exports();
        exports.extend(standard_classes::imported_exports(module));
        for decl in &module.decls {
            match &decl.node {
                Decl::Import {
                    target: ImportTarget::ModulePath(segments),
                    empty: false,
                    ..
                } if segments.len() > 1 => {
                    for meta in std_module_ctors(&segments[1..].join(".")) {
                        self.std_ctors.entry(meta.ctor_name.clone()).or_insert(meta);
                    }
                }
                Decl::FunEq(eq) => functions.entry(&eq.name).or_default().push(eq.clone()),
                _ => {}
            }
        }
        for (function, eqs) in &functions {
            let canonical = format!("{name}.{function}");
            self.fn_arities
                .entry(canonical.clone())
                .or_insert(eqs[0].params.len());
            renames.insert((*function).to_owned(), canonical);
        }
        // The names of the module hide those that it imports.
        exports.extend(stdlib::module_exports(name));
        for export in exports {
            self.fn_arities
                .entry(export.canonical.to_owned())
                .or_insert(export.arity);
            renames.insert(export.name.to_owned(), export.canonical.to_owned());
        }
        let origin = BodyOrigin::new(&input, &renames);
        for decl in &module.decls {
            match &decl.node {
                Decl::Class {
                    params,
                    methods,
                    defaults,
                    ..
                } => self.add_default_bodies(decl.span, params, methods, defaults, &origin),
                Decl::Instance { methods, .. } => {
                    self.add_builtin_bodies(decl.span, methods, &origin);
                }
                Decl::TypeSig {
                    name: function, ty, ..
                } => {
                    let Some(export) = standard_classes::body_export(name, function) else {
                        continue;
                    };
                    let Some(eqs) = functions.get(function.as_str()) else {
                        continue;
                    };
                    if !standard_classes::has_body(export.canonical) {
                        continue;
                    }
                    let core_name = body_name(export.canonical);
                    let pending = PendingTopFn {
                        core_name: core_name.clone(),
                        source_name: function.clone(),
                        is_pub: false,
                        full_sig: Some(ty.node.clone()),
                        eqs: eqs.clone(),
                        constraints: extract_type_constraints(&ty.node),
                        module_id: key.clone(),
                        module_renames: renames.clone(),
                        qualified_aliases: BTreeMap::new(),
                    };
                    self.constrained_fns.insert(core_name, pending);
                }
                _ => {}
            }
        }
    }

    /// Adds the methods of the builtin instance at `declaration`.
    fn add_builtin_bodies(
        &mut self,
        declaration: ByteRange,
        methods: &[Spanned<FunEq>],
        origin: &BodyOrigin,
    ) {
        let instances = &self.copies.instances;
        let Some(id) = instances
            .bodies()
            .find(|decl| decl.declaration == declaration)
            .map(|decl| decl.id.clone())
        else {
            return;
        };
        let mut groups: BTreeMap<&str, Vec<FunEq>> = BTreeMap::new();
        for method in methods {
            let eqs = groups.entry(&method.node.name).or_default();
            eqs.push(method.node.clone());
        }
        for (method, eqs) in groups {
            let core_name = format!("__std_{}_{method}", id.class);
            self.copies
                .add_method(id.clone(), &core_name, method, &eqs, origin);
        }
    }

    /// The constraints of the standard classes at `span`, for the types of this copy.
    fn standard_goals(&mut self, span: ByteRange, scope: &FnLowerScope) -> Vec<Constraint<TypeId>> {
        let Some(classes) = self
            .class_sites
            .get(&scope.module_id)
            .and_then(|sites| sites.methods.get(&span))
        else {
            return Vec::new();
        };
        let types = &mut self.copies.types;
        classes
            .iter()
            .filter(|(class, _)| standard_classes::is_class(class))
            .map(|(class, args)| {
                let args = args.iter().map(|ty| {
                    let ty = types.intern(ty);
                    types.substitute(ty, &scope.evidence)
                });
                (class.clone(), args.collect())
            })
            .collect()
    }

    /// The constraint of a standard class at `span` whose type variable leaves open which
    /// written instance applies.
    pub(super) fn open_written_goal(
        &mut self,
        span: ByteRange,
        scope: &FnLowerScope,
    ) -> Option<Constraint<TypeId>> {
        if !self.copies.instances.has_written_standard() {
            return None;
        }
        let goals = self.standard_goals(span, scope);
        let Copies {
            types, instances, ..
        } = &self.copies;
        goals.into_iter().find(|(class, args)| {
            args.iter().any(|&arg| types.is_open(arg))
                && !instances.candidates(types, class, args).is_empty()
        })
    }

    /// The function and its number of parameters for the reference `expr` at `span` to a
    /// method or a function of the standard library, when it needs an instance that the
    /// program writes. `None` leaves the reference to the builtins.
    pub(in super::super) fn written_standard(
        &mut self,
        expr: &Expr,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<(String, usize)> {
        self.copies.standard.used = None;
        let range = span?;
        let goals = self.standard_goals(range, scope);
        if goals.is_empty() {
            return None;
        }
        let name = standard_name(self, expr, scope)?;
        let arity = stdlib::lookup_by_canonical(&name)?.arity;
        let method = standard_classes::method_of(&name)
            .and_then(|(class, method)| Some((goals.iter().find(|goal| goal.0 == class)?, method)));
        let is_written = self.copies.instances.has_written_standard();
        if let Some((goal, method)) = method {
            if is_written && let Some(target) = self.written_method(goal, method, range, scope) {
                let is_default = matches!(
                    &target,
                    Target::Copy {
                        source: super::CopySource::Default { .. },
                        ..
                    }
                );
                let function = self.use_target(target, method, span, scope, bag)?;
                if is_default {
                    self.refer(&function, range, scope, None);
                }
                let arity = self.fn_arities.get(&function).copied().unwrap_or(arity);
                return Some((function, arity));
            }
            let types = &self.copies.types;
            if !goal.1.iter().any(|&arg| types.is_open(arg)) {
                let site = (scope.module_id.clone(), span);
                let method = (method.to_owned(), shown_types(types, &goal.1));
                self.copies.standard.used = Some((site, method));
            }
        }
        // The functions of `Test` compare by ADR 0152 and show values without an instance.
        if name.starts_with("Test.") {
            return None;
        }
        if is_written
            && method.is_none()
            && let Some(goal) = self.open_written_goal(range, scope)
        {
            return Some((
                self.use_target(Target::Open(goal), &name, span, scope, bag)?,
                arity,
            ));
        }
        let types = &self.copies.types;
        if goals
            .iter()
            .any(|(_, args)| args.iter().any(|&arg| types.is_open(arg)))
        {
            return None;
        }
        let reached = goals.iter().find(|&goal| {
            let Copies {
                types,
                instances,
                plans,
                ..
            } = &mut self.copies;
            is_written && instances.reaches_written(types, plans, vec![goal.clone()])
        });
        if reached.is_none() && self.is_implemented((&name, arity), expr, span, scope) {
            return None;
        }
        // The body goes through `Rat`, which the targets lack and which has no NaN, infinity, or
        // negative zero. Emet ADR 0146 keeps these in the conversion of the builtin types.
        if reached.is_none() && name == "Fractional.realToFrac" {
            return None;
        }
        let function = if let Some(((class, _), method)) = method {
            self.load_standard_bodies();
            let target = self.instance_target((class, method), true, range, scope);
            target.and_then(|target| self.use_target(target, method, span, scope, bag))
        } else if standard_classes::has_body(&name) {
            self.load_standard_bodies();
            self.constrained_call(&body_name(&name), span, scope, bag)
        } else {
            None
        };
        if let Some(function) = function {
            let method = self.copies.used_method(&scope.module_id, span);
            self.refer(&function, range, scope, method);
            let arity = self.fn_arities.get(&function).copied().unwrap_or(arity);
            return Some((function, arity));
        }
        let reached = reached?;
        let shown_name = name.rsplit('.').next().unwrap_or(&name).to_owned();
        let shown_type = shown_types(&self.copies.types, &reached.1);
        let function = format!("{name}{WRITTEN}");
        self.refer(&function, range, scope, Some((shown_name, shown_type)));
        Some((function, arity))
    }

    /// The method that the program writes for `goal`, or the one that the standard library
    /// writes for its instance.
    fn written_method(
        &mut self,
        (class, args): &Constraint<TypeId>,
        method: &str,
        span: ByteRange,
        scope: &FnLowerScope,
    ) -> Option<Target> {
        let Copies {
            types, instances, ..
        } = &self.copies;
        if instances.candidates(types, class, args).is_empty() {
            return None;
        }
        self.class_target(class, method, span, scope)
    }

    /// Records that the user refers to `function`, which can use what a target lacks.
    fn refer(
        &mut self,
        function: &str,
        range: ByteRange,
        scope: &FnLowerScope,
        method: Option<(String, String)>,
    ) {
        if standard_classes::is_module_key(&scope.module_id) {
            return;
        }
        self.references.push(StdReference {
            caller: self.current_fn.clone(),
            callee: self.applied_function(function).to_owned(),
            module_id: scope.module_id.clone(),
            range,
            span: None,
            method,
        });
    }

    /// Reports the reference to `method`, which the instance for `goal` does not write. The
    /// type checker has reported the references whose types it knows.
    pub(in super::super) fn report_lacking(
        &mut self,
        (class, args): &Constraint<TypeId>,
        method: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) {
        let site = (scope.module_id.clone(), span);
        if !self.copies.reported.insert(site.clone()) {
            return;
        }
        let ty = shown_types(&self.copies.types, args);
        let message = standard_classes::lacking_method(class, &ty, method);
        let mut diagnostic =
            Diagnostic::error(CODE_NO_INSTANCE, self.span(&site.0, site.1), message);
        let var = span.and_then(|span| {
            let sites = self.class_sites.get(&scope.module_id)?;
            let written = sites.methods.get(&span)?.get(class)?.first()?;
            let written = self.copies.types.intern(written);
            self.copies.types.variable(written).map(str::to_owned)
        });
        if let Some(var) = var
            && let Some((evidence, origin)) = &self.copies.standard.current
            && let Some(&ty) = evidence.get(&var)
        {
            let ty = shown_types(&self.copies.types, &[ty]);
            diagnostic = diagnostic.with_related(RelatedSpan::new(
                self.span(&origin.0, origin.1),
                format!("required by this call, where `{var}` is `{ty}`"),
            ));
        }
        bag.push(diagnostic);
    }
}
