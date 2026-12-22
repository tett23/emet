//! The copies of functions that depend on class evidence (Emet ADR 0054, ADR 0155).
//!
//! A function with a class constraint, a method of an instance with a context, and a
//! default method are lowered once for each evidence that a reference to them needs. The
//! bodies are lowered from a queue, so a long chain of calls does not use the stack.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::instances::{Constraint, Evidence, InstanceId, InstanceTable, Selection};
use crate::syntax::{ClassMethodSig, FunEq, Spanned, TypeExpr, TypeParam};
use crate::type_table::{TypeId, TypeTable};
use crate::typesys::{ResolvedClassSites, bare_name, ty_has_meta};

use super::{
    FnLowerScope, LowerCtx, PackageModuleInput, PendingTopFn, collect_param_type_heads,
    constraint_vars, extract_type_constraints, lower_function, return_type_after_arity,
};

/// The deepest nesting of a type in the evidence of a copy.
const MAX_TYPE_DEPTH: u32 = 1024;

/// The most copies in one program.
const MAX_COPIES: usize = 65_536;

const CODE: DiagnosticCode = DiagnosticCode::from_static("E09008");

/// The function that a copy is made from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum CopySource {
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
}

/// Where the body of a method is written.
#[derive(Debug, Clone)]
pub(super) struct BodyOrigin {
    module_id: String,
    module_renames: BTreeMap<String, String>,
    qualified_aliases: BTreeMap<String, String>,
}

impl BodyOrigin {
    pub(super) fn new(
        module: &PackageModuleInput<'_>,
        module_renames: &BTreeMap<String, String>,
    ) -> Self {
        Self {
            module_id: module.module_id.clone(),
            module_renames: module_renames.clone(),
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
    pub(super) has_context: bool,
}

pub(super) struct Copies {
    types: TypeTable,
    instances: InstanceTable,
    methods: BTreeMap<(InstanceId, String), MethodBody>,
    /// The default methods by class and name, with the type variables of their class and
    /// constraints.
    defaults: BTreeMap<(String, String), (MethodBody, BTreeSet<String>)>,
    names: BTreeMap<(CopySource, Evidence), String>,
    pending: VecDeque<(CopySource, Evidence, String)>,
    /// The references already reported, since every copy of a body has them.
    reported: BTreeSet<(String, Option<ByteRange>)>,
}

impl Copies {
    pub(super) fn new(class_sites: &BTreeMap<String, ResolvedClassSites>) -> Self {
        let mut types = TypeTable::default();
        let modules = class_sites
            .iter()
            .map(|(module, sites)| (module, &sites.declared));
        let instances = InstanceTable::new(modules, &mut types);
        Self {
            types,
            instances,
            methods: BTreeMap::new(),
            defaults: BTreeMap::new(),
            names: BTreeMap::new(),
            pending: VecDeque::new(),
            reported: BTreeSet::new(),
        }
    }

    pub(super) fn types_mut(&mut self) -> &mut TypeTable {
        &mut self.types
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
    /// A type variable leaves this constraint open.
    Open(Constraint<TypeId>),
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
            has_context: !instance.context.is_empty(),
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
        else {
            return;
        };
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
            let body = MethodBody {
                core_name: format!("__default_{}_{name}", bare_name(class)),
                eqs,
                origin: origin.clone(),
            };
            self.copies
                .defaults
                .insert((class.clone(), name.clone()), (body, vars));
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
        let class = sites.declared.methods.get(name)?;
        let args = sites.methods.get(&span)?.get(class)?;
        let Copies {
            types,
            instances,
            methods,
            defaults,
            ..
        } = &mut self.copies;
        let args: Vec<_> = args
            .iter()
            .map(|ty| {
                let ty = types.intern(ty);
                types.substitute(ty, &scope.evidence)
            })
            .collect();
        let (instance, evidence) = match instances.select(types, class, &args) {
            Selection::Found(instance, evidence) => (instance, evidence),
            Selection::Undetermined(goal) => return Some(Target::Open(goal)),
            Selection::Missing => return Some(Target::Open((class.clone(), args))),
        };
        let copy = |source, evidence, body: &MethodBody| Target::Copy {
            source,
            evidence,
            core_name: body.core_name.clone(),
            arity: body.arity(),
            class: class.clone(),
            name: name.to_owned(),
        };
        if let Some(body) = methods.get(&(instance.id.clone(), name.to_owned())) {
            if instance.context.is_empty() {
                return Some(Target::Function(body.core_name.clone()));
            }
            let source = CopySource::Method {
                instance: instance.id.clone(),
                method: name.to_owned(),
            };
            return Some(copy(source, evidence, body));
        }
        let (body, vars) = defaults.get(&(class.clone(), name.to_owned()))?;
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
                return Some(Target::Open((class.clone(), vec![ty])));
            }
            evidence.insert(var.clone(), types.detach(ty));
        }
        let source = CopySource::Default {
            class: class.clone(),
            method: name.to_owned(),
        };
        Some(copy(source, evidence, body))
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
        let target = self.function_target(function, span?, scope)?;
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
        let Copies {
            types, instances, ..
        } = &mut self.copies;
        let constrained = constraint_vars(&pending.constraints);
        let mut evidence = Evidence::new();
        for (var, ty) in vars {
            if constrained.contains(var.as_str()) && (declared.is_some() || !ty_has_meta(ty)) {
                let ty = types.intern(ty);
                evidence.insert(var.clone(), types.substitute(ty, &scope.evidence));
            }
        }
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
            return None;
        }
        Some(Target::Copy {
            source: CopySource::Function(function.to_owned()),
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
            Target::Function(name) => Some(name),
            Target::Open((class, args)) => {
                // The version of a constrained function without evidence is never called
                // for these classes: each call is a copy or an error.
                if scope.without_evidence {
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
                self.report(message, Some(help), span, scope, bag);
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
                let copies = &self.copies;
                if let Some(&ty) = evidence
                    .values()
                    .find(|&&ty| copies.types.depth(ty) > MAX_TYPE_DEPTH)
                {
                    let message = format!(
                        "type for `{}` grows too deep while compiling `{name}`: {}",
                        bare_name(&class),
                        copies.types.show(ty)
                    );
                    self.report(message, None, span, scope, bag);
                    return Some(reference.to_owned());
                }
                if copies.names.len() >= MAX_COPIES
                    && !copies
                        .names
                        .contains_key(&(source.clone(), evidence.clone()))
                {
                    let message = format!(
                        "more than {MAX_COPIES} copies of constrained functions while compiling `{name}`"
                    );
                    self.report(message, None, span, scope, bag);
                    self.copies.pending.clear();
                    return Some(reference.to_owned());
                }
                Some(self.copy(source, evidence, &format!("{core_name}__ev"), arity))
            }
        }
    }

    fn report(
        &mut self,
        message: String,
        help: Option<String>,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) {
        if !self.copies.reported.insert((scope.module_id.clone(), span)) {
            return;
        }
        let at = self
            .class_sites
            .get(&scope.module_id)
            .zip(span)
            .map_or_else(
                || Span::new("", 1, 1, ByteRange::new(0, 0)),
                |(sites, range)| sites.declared.span(range),
            );
        let diagnostic = Diagnostic::error(CODE, at, message);
        bag.push(match help {
            Some(help) => diagnostic.with_help(help),
            None => diagnostic,
        });
    }

    /// The name of the copy of `source` for `evidence`, which the queue lowers.
    fn copy(
        &mut self,
        source: CopySource,
        evidence: Evidence,
        prefix: &str,
        arity: usize,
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
        self.copies.names.insert(key, name.clone());
        self.copies
            .pending
            .push_back((source, evidence, name.clone()));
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
        Some(self.copy(source, Evidence::new(), &name, arity))
    }

    /// Lowers the copies that the functions lowered so far need, and those that these need.
    pub(super) fn lower_copies(&mut self, bag: &mut DiagnosticBag) {
        while let Some((source, evidence, name)) = self.copies.pending.pop_front() {
            let function = match &source {
                CopySource::Function(function) | CopySource::Head { function, .. } => {
                    let Some(pending) = self.constrained_fns.get(function).cloned() else {
                        continue;
                    };
                    let head = match &source {
                        CopySource::Head { head, .. } => Some(head.as_str()),
                        _ => None,
                    };
                    self.lower_function_copy(&pending, &name, head, evidence, bag)
                }
                CopySource::Method { instance, method } => {
                    let key = (instance.clone(), method.clone());
                    let body = self.copies.methods.get(&key).cloned();
                    self.lower_method_copy(body, &name, evidence, bag)
                }
                CopySource::Default { class, method } => {
                    let key = (class.clone(), method.clone());
                    let body = self.copies.defaults.get(&key).map(|(body, _)| body.clone());
                    self.lower_method_copy(body, &name, evidence, bag)
                }
            };
            self.extra_funcs.extend(function);
        }
    }

    fn lower_method_copy(
        &mut self,
        body: Option<MethodBody>,
        name: &str,
        evidence: Evidence,
        bag: &mut DiagnosticBag,
    ) -> Option<super::CoreFunc> {
        let MethodBody { eqs, origin, .. } = body?;
        let scope = origin.scope(evidence);
        lower_function(self, name, false, None, &eqs, &scope, bag).ok()
    }

    fn lower_function_copy(
        &mut self,
        pending: &PendingTopFn,
        name: &str,
        head: Option<&str>,
        evidence: Evidence,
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
            module_renames: pending.module_renames.clone(),
            qualified_aliases: pending.qualified_aliases.clone(),
            var_types,
            spec_type_map,
            evidence,
            without_evidence,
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
