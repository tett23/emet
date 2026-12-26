//! The instances of the standard classes that a program writes, in the lowering to mCore
//! (Emet ADR 0156).
//!
//! A reference selects its instance before the lowering picks a builtin. A builtin method or
//! function that would need a written instance has no implementation here, so it becomes a
//! call that no target supports.

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::compiler::backend_support::{WRITTEN, is_supported};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, RelatedSpan};
use crate::floating;
use crate::instances::{Constraint, Evidence, InstanceId};
use crate::standard_classes::{self, CheckedModule, shown_types};
use crate::stdlib;
use crate::syntax::{Decl, Expr, FunEq, ImportTarget, Spanned};
use crate::type_table::TypeId;
use crate::typesys::bare_name;

use super::super::{
    CoreAlt, CoreAltTag, CoreExpr, CoreFunc, CoreLit, CtorMeta, FnLowerScope, LowerCtx,
    OperandRepr, PackageModuleInput, PendingTopFn, PrimOp, StdReference, class_method_target,
    extract_type_constraints, standard_name, std_module_ctors,
};
use super::{BodyOrigin, Copies, Target};

/// The function that the compiler implements for each type.
pub(in super::super) const ENCLOSE: &str = "builtin.enclose";

const CODE_NO_INSTANCE: DiagnosticCode = DiagnosticCode::from_static("E02114");

/// A module and a position in it.
type Site = (String, Option<ByteRange>);

#[derive(Default)]
pub(super) struct StandardUses {
    /// For each type constructor, the function that [`LowerCtx::enclose`] made.
    enclosing: BTreeMap<String, String>,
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
    pub(in super::super) fn load_standard_bodies(&mut self) {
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
            || floating::function(target).is_some()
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
        let renames = Rc::new(renames);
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
                        module_renames: Rc::clone(&renames),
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
            .find(|decl| {
                decl.declaration == declaration && standard_classes::is_module_key(&decl.id.module)
            })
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
        if name == ENCLOSE {
            let [ty] = goals[0].1[..] else { return None };
            let types = self.copies.types();
            if types.has_given(ty) && types.parts(ty).is_none() {
                let own = Evidence::new();
                let function = self.dictionary_method(("Show", ENCLOSE), &[ty], &own, scope)?;
                return Some((function, arity));
            }
            return Some((self.enclose(ty)?, arity));
        }
        let is_written = self.copies.instances.has_written_standard();
        if let Some((goal, method)) = method {
            if is_written && let Some(target) = self.written_method(goal, method, range, scope) {
                // A target that lacks what a generated body uses reports this reference.
                let used = match &target {
                    Target::Copy {
                        source: super::CopySource::Default { .. },
                        ..
                    } => Some(None),
                    Target::Copy {
                        source: super::CopySource::Method { instance, .. },
                        ..
                    } if self.is_generated_instance(instance) => {
                        let ty = shown_types(&self.copies.types, &goal.1);
                        Some(Some((method.to_owned(), ty)))
                    }
                    _ => None,
                };
                let function = self.use_target(target, method, span, scope, bag)?;
                if let Some(method) = used {
                    self.refer(&function, range, scope, method);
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
        if let Some(goal) = &reached
            && let Some(operator) = standard_classes::operator_of(&name)
        {
            let ty = shown_types(&self.copies.types, &goal.1);
            let message = standard_classes::lacking_operator(&name, operator, &ty);
            self.report_lacking(goal, message, span, scope, bag);
            return Some((format!("{name}{WRITTEN}"), arity));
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
        } else if standard_classes::has_body(&name) && !standard_classes::is_evaluated_only(&name) {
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

    /// Whether `range` is in the code that `deriving` writes, which is after the end of the
    /// source of `module`.
    pub(in super::super) fn is_generated(&self, module: &str, range: ByteRange) -> bool {
        let sites = self.class_sites.get(module);
        let source = sites.and_then(|sites| sites.declared.source.as_ref());
        source.is_some_and(|(_, text)| range.start > text.len())
    }

    pub(super) fn is_generated_instance(&self, id: &InstanceId) -> bool {
        let declared = self.copies.instances.declaration(id);
        declared.is_some_and(|decl| self.is_generated(&id.module, decl.declaration))
    }

    /// The function that puts the text of a value of type `ty` in parentheses when the value has
    /// a constructor with fields. `None` when the constructors are not known.
    pub(in super::super) fn enclose(&mut self, ty: TypeId) -> Option<String> {
        let (name, _) = self.copies.types.parts(ty)?;
        let name = name.to_owned();
        if let Some(function) = self.copies.standard.enclosing.get(&name) {
            return Some(function.clone());
        }
        let ctors = self.shown_ctors(&name)?;
        let var = |name: &str| CoreExpr::Var(name.to_owned());
        let text = |text: &str| CoreExpr::Lit(CoreLit::String(text.to_owned()));
        let concat = |x, y| CoreExpr::Prim {
            op: PrimOp::Concat,
            repr: OperandRepr::Other,
            args: vec![x, y],
        };
        let enclosed = concat(text("("), concat(var("shown"), text(")")));
        let body = if matches!(name.as_str(), "Bytes" | "ByteString") {
            enclosed
        } else {
            let alts: Vec<CoreAlt> = ctors
                .iter()
                .filter(|ctor| ctor.arity > 0)
                .map(|ctor| CoreAlt {
                    pat: CoreAltTag::Ctor {
                        ctor_name: ctor.ctor_name.clone(),
                        tag: ctor.tag,
                    },
                    bindings: (0..ctor.arity).map(|i| format!("field{i}")).collect(),
                    body: enclosed.clone(),
                })
                .collect();
            if alts.is_empty() {
                var("shown")
            } else {
                let is_total = alts.len() == ctors.len();
                CoreExpr::Case {
                    scrutinee: Box::new(var("value")),
                    alts,
                    default: (!is_total).then(|| Box::new(var("shown"))),
                }
            }
        };
        let function = self.fresh("enclose");
        self.fn_arities.insert(function.clone(), 2);
        self.extra_funcs.push(CoreFunc {
            name: function.clone(),
            is_pub: false,
            params: vec!["value".to_owned(), "shown".to_owned()],
            return_type: None,
            purity: body.purity(),
            body,
        });
        let enclosing = &mut self.copies.standard.enclosing;
        enclosing.insert(name, function.clone());
        Some(function)
    }

    /// The constructors of the type `name`, none for a type that has no constructor in Emet.
    fn shown_ctors(&self, name: &str) -> Option<Vec<CtorMeta>> {
        for (module, sites) in &self.class_sites {
            let Some(data) = sites.declared.data.get(name) else {
                continue;
            };
            if data.module.as_ref().is_some_and(|of| of != module) {
                continue;
            }
            let ctors = data.ctors.iter().map(|ctor| {
                self.module_ctors
                    .get(&(module.clone(), ctor.name.clone()))
                    .or_else(|| self.base_ctors.get(&ctor.name))
                    .or_else(|| self.std_ctors.get(&ctor.name))
                    .filter(|meta| meta.type_name == bare_name(name))
                    .cloned()
            });
            return ctors.collect();
        }
        if name != bare_name(name) {
            return None;
        }
        let mut found = BTreeMap::new();
        for meta in self.base_ctors.values().chain(self.std_ctors.values()) {
            if meta.type_name == name {
                found.entry(meta.order).or_insert_with(|| meta.clone());
            }
        }
        Some(found.into_values().collect())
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
        if standard_classes::is_module_key(&scope.module_id)
            || self.is_generated(&scope.module_id, range)
        {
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

    /// Reports a reference that needs what the instance for `class` does not have. The
    /// type checker has reported the references whose types it knows.
    pub(in super::super) fn report_lacking(
        &mut self,
        (class, _): &Constraint<TypeId>,
        message: String,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) {
        let site = (scope.module_id.clone(), span);
        if !self.copies.reported.insert(site.clone()) {
            return;
        }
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
