//! The selection of the instances of the classes that a program declares, by the
//! types that the type checker resolved (Emet ADR 0155).
//!
//! The names of these classes and of the types that a package declares carry the
//! module that declares them (see [`crate::typesys::declared_name`]), so two
//! modules can declare the same name.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::comparison::ComparePlans;
use crate::diagnostic::{ByteRange, Span};
use crate::standard_classes;
use crate::syntax::{Decl, Spanned};
use crate::type_table::{HeadMatch, TypeId, TypeTable};
use crate::typesys::{Ty, is_declared_class};

/// The types of the type variables of a class, an instance, or a function.
pub(crate) type Evidence = BTreeMap<String, TypeId>;

/// A class and its arguments.
pub(crate) type Constraint<T> = (String, Vec<T>);

/// The most contexts that a selection follows, as in the type checker.
const MAX_CONTEXTS: usize = 16;

/// The most constraints that a search for a written instance follows.
const MAX_GOALS: usize = 1024;

/// An instance that the type checker accepted.
#[derive(Debug, Clone, Default)]
pub(crate) struct CheckedInstance {
    pub(crate) class: String,
    pub(crate) head: Vec<Ty>,
    pub(crate) context: Vec<Constraint<Ty>>,
    /// The methods that the instance writes.
    pub(crate) methods: BTreeSet<String>,
    /// `deriving` writes the instance, and the compiler implements it too (Emet ADR 0156).
    pub(crate) is_implemented: bool,
    /// For each method with a constraint of its own, the type variables of these constraints
    /// and their names in the body (Emet ADR 0156).
    pub(crate) own_vars: BTreeMap<String, OwnVars>,
}

/// The type variables of the constraints of a method, and their names in its body.
pub(crate) type OwnVars = BTreeMap<String, String>;

/// A `data` type, for the comparison of its values (Emet ADR 0147).
#[derive(Debug, Clone)]
pub(crate) struct CheckedData {
    /// The module that declares the type. `None` for the standard library.
    pub(crate) module: Option<String>,
    pub(crate) ctors: Vec<CheckedCtor>,
    pub(crate) is_newtype: bool,
    /// The types that `deriving via` takes the instances of `Eq` and `Ord` from, by the class
    /// (Emet ADR 0152).
    pub(crate) via: BTreeMap<String, Ty>,
}

#[derive(Debug, Clone)]
pub(crate) struct CheckedCtor {
    pub(crate) name: String,
    pub(crate) fields: Vec<Ty>,
    /// The type of the value, whose arguments the types of the fields use.
    pub(crate) result: Ty,
}

/// What the lowerings need to know about the classes that a module declares or
/// uses. `data` and `class` declarations of the standard library are not here.
#[derive(Debug, Clone, Default)]
pub(crate) struct DeclaredClasses {
    /// The instances that `deriving` writes, which are not in the module (Emet ADR 0156).
    pub(crate) derived: Vec<Spanned<Decl>>,
    /// From the name of a method in the scope of the module to its class.
    pub(crate) methods: BTreeMap<String, String>,
    /// The classes that the module declares, by the position of the declaration.
    pub(crate) classes: BTreeMap<ByteRange, String>,
    /// The instances that the module declares, by the position of the declaration.
    pub(crate) instances: BTreeMap<ByteRange, CheckedInstance>,
    /// The type variables of each class that the module declares, and its upper classes.
    pub(crate) uppers: BTreeMap<String, (Vec<String>, Vec<Constraint<Ty>>)>,
    /// The constraints that the methods of these classes have themselves, by class and method.
    pub(crate) own: BTreeMap<String, BTreeMap<String, Vec<Constraint<Ty>>>>,
    /// The constraints of the functions of the module that name a declared class.
    pub(crate) functions: BTreeMap<String, Vec<Constraint<Ty>>>,
    /// The `data` types that the module declares, and those of the standard library that it
    /// can name, by name.
    pub(crate) data: BTreeMap<String, CheckedData>,
    /// The file and the text of the module, for the diagnostics of the lowering.
    pub(crate) source: Option<(String, Arc<str>)>,
}

impl DeclaredClasses {
    pub(crate) fn is_empty(&self) -> bool {
        self.methods.is_empty()
            && self.classes.is_empty()
            && self.instances.is_empty()
            && self.functions.is_empty()
    }

    pub(crate) fn span(&self, range: ByteRange) -> Span {
        match &self.source {
            Some((file, text)) => Span::from_source(file.clone(), text, range.start, range.end),
            None => Span::new("", 1, 1, range),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct InstanceId {
    /// The module that declares the instance.
    pub(crate) module: String,
    /// The name of the class, with the module that declares it.
    pub(crate) class: String,
    /// The types that the instance is for, with its type variables.
    pub(crate) head: Vec<TypeId>,
}

#[derive(Debug)]
pub(crate) struct InstanceDecl {
    pub(crate) id: InstanceId,
    pub(crate) declaration: ByteRange,
    pub(crate) context: Vec<Constraint<TypeId>>,
    pub(crate) body: InstanceBody,
    own_vars: BTreeMap<String, OwnVars>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InstanceBody {
    /// A program writes these methods.
    Written(BTreeSet<String>),
    /// The compiler implements the methods. The standard library has bodies for these ones.
    Builtin { source: BTreeSet<String> },
    /// `deriving (Show)` writes these methods. They give what the compiler gives, unless a
    /// field uses an instance of the program.
    Derived { source: BTreeSet<String> },
}

impl InstanceDecl {
    fn new(
        module: &str,
        declaration: ByteRange,
        instance: &CheckedInstance,
        body: InstanceBody,
        types: &mut TypeTable,
    ) -> Self {
        let mut intern = |tys: &[Ty]| tys.iter().map(|t| types.intern(t)).collect();
        Self {
            id: InstanceId {
                module: module.to_owned(),
                class: instance.class.clone(),
                head: intern(&instance.head),
            },
            declaration,
            context: instance
                .context
                .iter()
                .map(|(class, args)| (class.clone(), intern(args)))
                .collect(),
            body,
            own_vars: instance.own_vars.clone(),
        }
    }

    /// The type variables of the constraints of `method` itself, and their names in its body.
    pub(crate) fn own_vars(&self, method: &str) -> impl Iterator<Item = (&String, &String)> {
        self.own_vars.get(method).into_iter().flatten()
    }

    pub(crate) fn is_builtin(&self) -> bool {
        !matches!(self.body, InstanceBody::Written(_))
    }

    /// Whether a use of `method`, which the instance does not write, has no body to run.
    pub(crate) fn lacks(&self, method: &str) -> bool {
        match &self.body {
            InstanceBody::Written(methods) => {
                standard_classes::is_class(&self.id.class)
                    && !methods.contains(method)
                    && !standard_classes::has_default(&self.id.class, method)
            }
            InstanceBody::Builtin { .. } | InstanceBody::Derived { .. } => false,
        }
    }

    /// Matches the head with `args` and binds its variables.
    fn matches(&self, types: &TypeTable, args: &[TypeId], bound: &mut Evidence) -> HeadMatch {
        self.id
            .head
            .iter()
            .zip(args)
            .fold(HeadMatch::Yes, |acc, (&pattern, &arg)| {
                match types.match_head(pattern, arg, bound) {
                    HeadMatch::No => HeadMatch::No,
                    found if acc == HeadMatch::Yes => found,
                    _ => acc,
                }
            })
    }

    /// The variables of the context, whose types a copy of a method depends on.
    pub(crate) fn context_vars(&self, types: &TypeTable) -> BTreeSet<String> {
        self.context
            .iter()
            .flat_map(|(_, args)| args)
            .flat_map(|&arg| types.variables(arg))
            .collect()
    }
}

#[derive(Debug, Default)]
pub(crate) struct InstanceTable {
    by_class: BTreeMap<String, Vec<InstanceDecl>>,
    /// The derived instances that the compiler implements, and the builtin instances of the
    /// standard classes, when the program writes an instance of one of these classes or a
    /// target needs their bodies.
    builtin: BTreeMap<String, Vec<InstanceDecl>>,
    is_loaded: bool,
}

#[derive(Debug)]
pub(crate) enum Selection<'a> {
    /// The instance, and the types of the variables of its head.
    Found(&'a InstanceDecl, Evidence),
    /// A type variable leaves open which instance applies, for this constraint.
    Undetermined(Constraint<TypeId>),
    Missing,
}

impl InstanceTable {
    /// The instances of the modules, by the names that the lowering gives them.
    pub(crate) fn new<'a>(
        modules: impl Iterator<Item = (&'a String, &'a DeclaredClasses)>,
        types: &mut TypeTable,
    ) -> Self {
        let mut table = Self::default();
        for (module, declared) in modules {
            for (&declaration, instance) in &declared.instances {
                let source = instance.methods.clone();
                let (into, body) = if instance.is_implemented {
                    (&mut table.builtin, InstanceBody::Derived { source })
                } else {
                    (&mut table.by_class, InstanceBody::Written(source))
                };
                let decl = InstanceDecl::new(module, declaration, instance, body, types);
                into.entry(instance.class.clone()).or_default().push(decl);
            }
        }
        if table.has_written_standard() {
            table.load_builtin(types);
        }
        table
    }

    /// Adds the builtin instances of the standard classes, those with a body first.
    pub(crate) fn load_builtin(&mut self, types: &mut TypeTable) {
        if std::mem::replace(&mut self.is_loaded, true) {
            return;
        }
        let mut add = |decl: InstanceDecl| {
            self.builtin
                .entry(decl.id.class.clone())
                .or_default()
                .push(decl);
        };
        if let Some(checked) = standard_classes::checked_instances() {
            for (&at, instance) in &checked.sites.declared.instances {
                let source = instance.methods.clone();
                let body = InstanceBody::Builtin { source };
                add(InstanceDecl::new(&checked.key, at, instance, body, types));
            }
        }
        for instance in crate::typesys::builtin_instances() {
            let at = ByteRange::new(0, 0);
            let body = InstanceBody::Builtin {
                source: BTreeSet::new(),
            };
            add(InstanceDecl::new("", at, &instance, body, types));
        }
    }

    /// The builtin instance for `args` whose methods the standard library writes, and the
    /// types of its variables.
    pub(crate) fn select_body(
        &self,
        types: &TypeTable,
        class: &str,
        args: &[TypeId],
    ) -> Option<(&InstanceDecl, Evidence)> {
        self.bodies()
            .filter(|decl| decl.id.class == class)
            .find_map(|decl| {
                let mut bound = Evidence::new();
                (decl.matches(types, args, &mut bound) == HeadMatch::Yes).then_some((decl, bound))
            })
    }

    /// The builtin instances whose methods the standard library writes.
    pub(crate) fn bodies(&self) -> impl Iterator<Item = &InstanceDecl> {
        let has_source = |body: &InstanceBody| match body {
            InstanceBody::Builtin { source } | InstanceBody::Derived { source } => {
                !source.is_empty()
            }
            InstanceBody::Written(_) => false,
        };
        let all = self.builtin.values().flatten();
        all.filter(move |decl| has_source(&decl.body))
    }

    /// The declaration of the instance `id`.
    pub(crate) fn declaration(&self, id: &InstanceId) -> Option<&InstanceDecl> {
        self.of_class(&id.class)
            .iter()
            .chain(self.builtin.get(&id.class).into_iter().flatten())
            .find(|decl| decl.id == *id)
    }

    /// Whether the program writes an instance of a standard class other than `Eq` and `Ord`.
    pub(crate) fn has_written_standard(&self) -> bool {
        self.by_class
            .keys()
            .any(|class| standard_classes::is_class(class))
    }

    /// Whether an instance of a standard class lacks a method that has no default.
    pub(crate) fn has_lacking(&self) -> bool {
        self.by_class
            .values()
            .flatten()
            .any(|decl| standard_classes::methods_of(&decl.id.class).any(|name| decl.lacks(name)))
    }

    /// Whether one of `goals`, constraints of standard classes, uses an instance that the
    /// program writes, also through the contexts of other instances and the fields of a type
    /// that derives `Show`. Type variables reach none (Emet ADR 0156).
    pub(crate) fn reaches_written(
        &self,
        types: &mut TypeTable,
        plans: &ComparePlans,
        goals: Vec<Constraint<TypeId>>,
    ) -> bool {
        let mut seen = BTreeSet::new();
        let mut rest = goals;
        while let Some(goal) = rest.pop() {
            if !standard_classes::is_class(&goal.0) || !seen.insert(goal.clone()) {
                continue;
            }
            // Fields whose types grow give new goals without end.
            if seen.len() > MAX_GOALS {
                return true;
            }
            let (class, args) = goal;
            if !self.candidates(types, &class, &args).is_empty()
                && !args
                    .iter()
                    .any(|&arg| types.is_variable(arg) || types.is_hole(arg))
            {
                return true;
            }
            let mut found = false;
            for decl in self.builtin.get(&class).into_iter().flatten() {
                let mut bound = Evidence::new();
                // The fields decide what a derived instance reaches.
                if matches!(decl.body, InstanceBody::Derived { .. })
                    || decl.matches(types, &args, &mut bound) != HeadMatch::Yes
                {
                    continue;
                }
                found = true;
                for (class, args) in &decl.context {
                    let args = args.iter().map(|&arg| types.substitute(arg, &bound));
                    rest.push((class.clone(), args.collect()));
                }
            }
            let [ty] = args.as_slice() else {
                continue;
            };
            let Some((name, parts)) = types.parts(*ty) else {
                continue;
            };
            let name = name.to_owned();
            let parts = match plans.fields(&name, *ty, types) {
                _ if found => continue,
                Some(ctors) if class == "Show" => {
                    ctors.into_iter().flat_map(|(_, fields)| fields).collect()
                }
                _ => parts,
            };
            rest.extend(parts.into_iter().map(|part| (class.clone(), vec![part])));
        }
        false
    }

    /// The instance that `module` declares at `declaration`.
    pub(crate) fn declared_at(
        &self,
        module: &str,
        class: &str,
        declaration: ByteRange,
    ) -> Option<&InstanceDecl> {
        self.of_class(class)
            .iter()
            .chain(self.builtin.get(class).into_iter().flatten())
            .find(|decl| decl.id.module == module && decl.declaration == declaration)
    }

    /// The declaration of the instance `id`.
    pub(crate) fn declared(&self, id: &InstanceId) -> Option<&InstanceDecl> {
        let instances = self.by_class.get(&id.class)?;
        instances.iter().find(|decl| decl.id == *id)
    }

    /// The instances of `class`.
    pub(crate) fn of_class(&self, class: &str) -> &[InstanceDecl] {
        self.by_class.get(class).map_or(&[], Vec::as_slice)
    }

    /// The instances of `class` that can apply to `args`, whatever their contexts need. One
    /// whose head surely applies comes alone, with the types of its variables.
    pub(crate) fn candidates(
        &self,
        types: &TypeTable,
        class: &str,
        args: &[TypeId],
    ) -> Vec<(&InstanceDecl, Option<Evidence>)> {
        let mut open = Vec::new();
        for decl in self.by_class.get(class).into_iter().flatten() {
            let mut bound = Evidence::new();
            match decl.matches(types, args, &mut bound) {
                HeadMatch::No => {}
                HeadMatch::Open => open.push((decl, None)),
                HeadMatch::Yes => return vec![(decl, Some(bound))],
            }
        }
        open
    }

    /// The instance of `class` whose head applies to `args`.
    pub(crate) fn select(
        &self,
        types: &mut TypeTable,
        class: &str,
        args: &[TypeId],
    ) -> Selection<'_> {
        self.select_within(types, class, args, 0)
    }

    fn select_within(
        &self,
        types: &mut TypeTable,
        class: &str,
        args: &[TypeId],
        contexts: usize,
    ) -> Selection<'_> {
        let goal = || (class.to_owned(), args.to_vec());
        let mut open = false;
        for decl in self.by_class.get(class).into_iter().flatten() {
            let mut bound = Evidence::new();
            match decl.matches(types, args, &mut bound) {
                HeadMatch::No => {}
                HeadMatch::Open => open = true,
                HeadMatch::Yes => {
                    if let Err(goal) = self.solve(types, &decl.context, &bound, contexts) {
                        return Selection::Undetermined(goal);
                    }
                    for ty in bound.values_mut() {
                        *ty = types.detach(*ty);
                    }
                    return Selection::Found(decl, bound);
                }
            }
        }
        if open {
            Selection::Undetermined(goal())
        } else {
            Selection::Missing
        }
    }

    /// Checks that `constraints` select instances under `evidence`. The type
    /// checker has solved those without a type variable. An error is the
    /// constraint that a type variable leaves open.
    pub(crate) fn solve(
        &self,
        types: &mut TypeTable,
        constraints: &[Constraint<TypeId>],
        evidence: &Evidence,
        contexts: usize,
    ) -> Result<(), Constraint<TypeId>> {
        for (class, args) in constraints {
            let args: Vec<TypeId> = args
                .iter()
                .map(|&arg| types.substitute(arg, evidence))
                .collect();
            if !args.iter().any(|&arg| types.is_open(arg)) {
                continue;
            }
            if !is_declared_class(class) || contexts >= MAX_CONTEXTS {
                return Err((class.clone(), args));
            }
            match self.select_within(types, class, &args, contexts + 1) {
                Selection::Found(..) => {}
                Selection::Undetermined(goal) => return Err(goal),
                Selection::Missing => return Err((class.clone(), args)),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn con(name: &str) -> Ty {
        Ty::Con(name.to_owned())
    }

    fn var(name: &str) -> Ty {
        Ty::Var(name.to_owned())
    }

    fn boxed(ty: Ty) -> Ty {
        Ty::App(Box::new(con("Box@")), Box::new(ty))
    }

    fn list(ty: Ty) -> Ty {
        Ty::List(Box::new(ty))
    }

    /// `Size Int`, `Size (List a)`, `Size a => Size (Box a)`, and `Size (a, a)`.
    fn table(types: &mut TypeTable) -> InstanceTable {
        let size_of_a = vec![("Size@".to_owned(), vec![var("a")])];
        let heads = [
            (Ty::Int, vec![]),
            (list(var("a")), vec![]),
            (boxed(var("a")), size_of_a),
            (Ty::Tuple(vec![var("a"), var("a")]), vec![]),
        ];
        let instances = heads
            .into_iter()
            .enumerate()
            .map(|(i, (head, context))| {
                let instance = CheckedInstance {
                    class: "Size@".to_owned(),
                    head: vec![head],
                    context,
                    ..CheckedInstance::default()
                };
                (ByteRange::new(i, i + 1), instance)
            })
            .collect();
        let declared = DeclaredClasses {
            instances,
            ..DeclaredClasses::default()
        };
        let module = String::new();
        InstanceTable::new(std::iter::once((&module, &declared)), types)
    }

    /// The position of the selected instance and its evidence, or the open constraint.
    fn select(ty: &Ty) -> Result<(usize, String), String> {
        let mut types = TypeTable::default();
        let table = table(&mut types);
        let arg = types.intern(ty);
        match table.select(&mut types, "Size@", &[arg]) {
            Selection::Found(decl, evidence) => {
                let at = decl.declaration.start;
                let shown: Vec<String> = evidence
                    .iter()
                    .map(|(var, &ty)| format!("{var} = {}", types.show(ty)))
                    .collect();
                Ok((at, shown.join(", ")))
            }
            Selection::Undetermined((_, args)) => Err(types.show(args[0])),
            Selection::Missing => Err("missing".to_owned()),
        }
    }

    #[test]
    fn adr0155_i4_select_with_type_variables() {
        assert_eq!(select(&boxed(Ty::Int)), Ok((2, "a = Int".to_owned())));
        assert_eq!(select(&list(var("b"))), Ok((1, "a = _".to_owned())));
        // The context of `Box` has an instance whatever `b` is.
        assert_eq!(
            select(&boxed(list(var("b")))),
            Ok((2, "a = (List _)".to_owned()))
        );
        assert_eq!(select(&boxed(var("b"))), Err("b".to_owned()));
        assert_eq!(select(&var("b")), Err("b".to_owned()));
        assert_eq!(select(&Ty::Bool), Err("missing".to_owned()));
    }

    #[test]
    fn adr0155_i4_repeated_variable_needs_equal_types() {
        let pair = |a: Ty, b: Ty| Ty::Tuple(vec![a, b]);
        assert_eq!(
            select(&pair(var("b"), var("b"))),
            Ok((3, "a = _".to_owned()))
        );
        assert_eq!(select(&pair(var("b"), var("c"))), Err("(b, c)".to_owned()));
        assert_eq!(select(&pair(Ty::Int, Ty::Bool)), Err("missing".to_owned()));
    }
}
