//! The dictionaries of the class instances (Emet ADR 0154).
//!
//! A function whose type variable takes more types than copies can be made for receives a
//! dictionary for each constraint, in front of its parameters. A dictionary is a value of the
//! constructor `__Dict_<class>` with the dictionaries of the upper classes and a closure for
//! each method. One function makes the dictionaries of an instance from those of its context.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use crate::comparison::{CompareKind, CompareNode};
use crate::compiler::backend_support::{WRITTEN, check_backend_support};
use crate::compiler::mcore_ir::lower_core_to_mcore_ir_with_constraints;
use crate::diagnostic::{ByteRange, DiagnosticBag};
use crate::eval::CtorFields;
use crate::instances::{Constraint, Evidence, InstanceId, OwnVars, Selection};
use crate::standard_classes::{self, is_module_key, shown_types};
use crate::syntax::{ClassMethodSig, Decl, Spanned, TypeExpr, TypeParam};
use crate::type_table::{TypeId, TypeTable};
use crate::typesys::{concretize_head, concretize_type};

use super::comparisons::{Method, alt, bool_lit, case, if_, prim, var};
use super::copies::{CopySource, ENCLOSE};
use super::numbers::{method_for, type_repr};
use super::planned::{Comparer, Site};
use super::{
    Comparisons, CoreAltTag, CoreExpr, CoreFunc, CoreLit, CoreProgram, CtorMeta, FnLowerScope,
    LowerCtx, OperandRepr, PrimOp, Purity, StdReference, build_saturated_call,
    collect_unresolved_func_refs, count_type_arrows, extract_type_constraints,
    resolve_reachable_stdlib_funcs, standard_target,
};

/// The most types whose functions one comparison needs without a dictionary.
const MAX_TYPES: usize = 256;

/// The operators in a dictionary of `Ord` whose results do not follow from `compare`, which
/// returns `1` for NaN.
const OPERATORS: [&str; 2] = [">", ">="];

/// The values in a dictionary of `Ord` that tell whether `min` and `max` of two equal values
/// return the second one.
const SECOND: [&str; 2] = ["min is second", "max is second"];

/// The value in a dictionary of `Ord` that tells whether the values have floating-point
/// numbers in them. It is also the class of the parameter that only tells this, for an
/// argument of a type without a value in it.
const FLOATING: &str = "has floating";

/// The types for which [`standard_target`] has functions of its own.
const STANDARD_HEADS: [&str; 11] = [
    "ByteString",
    "Identity",
    "Int",
    "Kleisli",
    "List",
    "Maybe",
    "Nat",
    "Op",
    "Rat",
    "Text",
    "__Fun",
];

/// Whether the name of the type that has the instance of `class` selects the implementation of
/// the standard function `name`, which is no method of `class`.
fn is_selected_by_type(name: &str, class: &str) -> bool {
    matches!(name, "Effect.runWriter" | "Foldable.foldMap")
        || STANDARD_HEADS.iter().any(|head| {
            let sites = concretize_head(class, head, None).into_iter().collect();
            standard_target(name, &sites).is_some()
        })
}

/// A dictionary that the function being lowered receives.
#[derive(Debug, Clone)]
pub(super) struct GivenDict {
    pub(super) class: String,
    pub(super) args: Vec<TypeId>,
    pub(super) var: String,
}

/// What a dictionary of a class has.
#[derive(Debug)]
pub(super) struct ClassShape {
    params: Vec<String>,
    uppers: Vec<Constraint<TypeId>>,
    methods: Vec<MethodShape>,
}

#[derive(Debug)]
struct MethodShape {
    name: String,
    /// The number of the arrows in its type.
    arity: usize,
    /// The constraints of the method itself. Its function receives their dictionaries first
    /// (Emet ADR 0156).
    own: Vec<Constraint<TypeId>>,
}

impl ClassShape {
    pub(super) fn new(params: &[TypeParam], methods: &[Spanned<ClassMethodSig>]) -> Self {
        let methods = methods.iter().map(|m| &m.node);
        Self {
            params: params.iter().map(|p| p.name.clone()).collect(),
            uppers: Vec::new(),
            methods: methods
                .map(|m| MethodShape {
                    name: m.name.clone(),
                    arity: count_type_arrows(&m.ty.node),
                    own: Vec::new(),
                })
                .collect(),
        }
    }

    /// Adds what the dictionaries of `Ord` have besides its methods.
    fn add_order(&mut self) {
        let operators = OPERATORS.map(|name| (name, 2));
        let values = [SECOND[0], SECOND[1], FLOATING].map(|name| (name, 0));
        for (name, arity) in operators.into_iter().chain(values) {
            self.methods.push(MethodShape {
                name: name.to_owned(),
                arity,
                own: Vec::new(),
            });
        }
    }

    /// Adds the function that puts a field in parentheses, which the bodies of `Show` use and
    /// which depends on the constructors of the type (Emet ADR 0156).
    fn add_enclose(&mut self) {
        self.methods.push(MethodShape {
            name: ENCLOSE.to_owned(),
            arity: 2,
            own: Vec::new(),
        });
    }

    fn method(&self, name: &str) -> Option<usize> {
        let at = self.methods.iter().position(|method| method.name == name)?;
        Some(self.uppers.len() + at)
    }

    /// The types `args` of the class and the types `own` for the constraints of a method.
    fn evidence(&self, args: &[TypeId], own: &Evidence) -> Evidence {
        let params = self.params.iter().cloned().zip(args.iter().copied());
        let own = own.iter().map(|(var, &ty)| (var.clone(), ty));
        own.chain(params).collect()
    }

    /// The type variables of the constraints of `method` itself.
    fn own_vars(&self, method: &MethodShape, types: &TypeTable) -> BTreeSet<String> {
        let args = method.own.iter().flat_map(|(_, args)| args);
        let vars = args.flat_map(|&arg| types.variables(arg));
        vars.filter(|var| !self.params.contains(var)).collect()
    }

    fn len(&self) -> usize {
        self.uppers.len() + self.methods.len()
    }
}

/// What a dictionary is made from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum DictSource {
    Instance(String, InstanceId),
    /// The comparison of a type by its structure. The arguments of the type are given.
    Structure(CompareKind, TypeId),
    /// The builtins of a class of the standard library for a type, and whether they would use
    /// an instance that the program writes.
    Standard(String, TypeId, bool),
}

impl DictSource {
    fn class(&self) -> &str {
        match self {
            Self::Instance(class, _) | Self::Standard(class, ..) => class,
            Self::Structure(kind, _) => kind.class(),
        }
    }
}

/// A function that makes the dictionaries of one instance.
#[derive(Debug, Clone)]
struct Builder {
    name: String,
    dicts: Vec<GivenDict>,
    evidence: Evidence,
    /// The reference that needs it first.
    at: (String, Option<ByteRange>),
}

/// What an alias in the place of the name of a function stands for.
#[derive(Debug, Clone)]
enum Applied {
    /// The function with its dictionaries.
    Version(String, Vec<CoreExpr>),
    /// The field of the dictionary of the class, and the dictionaries for the constraints of
    /// the method itself.
    Method(CoreExpr, String, usize, Vec<CoreExpr>),
}

#[derive(Debug, Default)]
pub(super) struct Dictionaries {
    shapes: BTreeMap<String, Rc<ClassShape>>,
    applied: BTreeMap<String, Applied>,
    builders: BTreeMap<DictSource, Builder>,
    /// The fields that a function reads, by class. The others are empty.
    needed: BTreeSet<(String, usize)>,
    fields: BTreeMap<(DictSource, usize), CoreExpr>,
    /// The dictionaries of the types without a given type.
    closed: BTreeMap<Constraint<TypeId>, String>,
    /// Whether a comparison needs functions for more than [`MAX_TYPES`] types.
    large: BTreeMap<(TypeId, CompareKind), bool>,
    /// The reference being lowered.
    at: (String, Option<ByteRange>),
    /// The dictionaries that a caller does not have, and those that a function reads.
    missing: BTreeSet<String>,
    read: BTreeSet<String>,
    /// Whether every target has the builtin.
    supported: BTreeMap<String, bool>,
}

/// The parameter for the dictionary `index` of the function `function`.
pub(super) fn dict_var(function: &str, index: usize) -> String {
    format!("__dict_{function}_{index}")
}

fn dict_ctor(class: &str) -> String {
    let at = if class.contains('@') { "" } else { "@" };
    format!("__Dict_{class}{at}")
}

const fn unit() -> CoreExpr {
    CoreExpr::Lit(CoreLit::Unit)
}

/// `first || rest`.
fn either(first: CoreExpr, rest: CoreExpr) -> CoreExpr {
    match (first, rest) {
        (CoreExpr::Lit(CoreLit::Bool(false)), other)
        | (other, CoreExpr::Lit(CoreLit::Bool(false))) => other,
        (first, rest) => if_(first, bool_lit(true), rest),
    }
}

fn call_closure(callee: CoreExpr, args: Vec<CoreExpr>, is_tail: bool) -> CoreExpr {
    CoreExpr::CallClosure {
        callee: Box::new(callee),
        args,
        is_tail,
    }
}

/// A type in a constraint: a type variable, or one that is applied to others.
pub(super) fn constraint_type(ty: &TypeExpr, types: &mut TypeTable) -> TypeId {
    match ty {
        TypeExpr::Var(name) => types.var(name),
        _ => types.unknown(),
    }
}

fn substitute(
    types: &mut TypeTable,
    (class, args): &Constraint<TypeId>,
    evidence: &Evidence,
) -> Constraint<TypeId> {
    let args = args.iter().map(|&arg| types.substitute(arg, evidence));
    (class.clone(), args.collect())
}

impl LowerCtx {
    pub(super) fn add_shape(&mut self, class: &str, mut shape: ClassShape) {
        let uppers = self
            .class_sites
            .values()
            .find_map(|sites| sites.declared.uppers.get(class));
        // The checker has its own names for the type variables of the class.
        if let Some((params, uppers)) = uppers {
            shape.params.clone_from(params);
            let types = self.copies.types_mut();
            for (upper, args) in uppers {
                let args = args.iter().map(|arg| types.intern(arg)).collect();
                shape.uppers.push((upper.clone(), args));
            }
        }
        let own = self
            .class_sites
            .values()
            .find_map(|sites| sites.declared.own.get(class));
        for method in &mut shape.methods {
            let types = self.copies.types_mut();
            let own = own.and_then(|own| own.get(&method.name));
            for (class, args) in own.into_iter().flatten() {
                let args = args.iter().map(|arg| types.intern(arg)).collect();
                method.own.push((class.clone(), args));
            }
        }
        if class == CompareKind::Ord.class() {
            shape.add_order();
        }
        if class == "Show" {
            shape.add_enclose();
        }
        self.dictionaries
            .shapes
            .insert(class.to_owned(), Rc::new(shape));
    }

    fn shape(&mut self, class: &str) -> Option<Rc<ClassShape>> {
        if let Some(shape) = self.dictionaries.shapes.get(class) {
            return Some(Rc::clone(shape));
        }
        let module = crate::stdlib::parsed_stdlib_module(class)?;
        let shape = module.decls.iter().find_map(|decl| match &decl.node {
            Decl::Class {
                name,
                params,
                supers,
                methods,
                ..
            } if name == class => {
                let types = self.copies.types_mut();
                let mut shape = ClassShape::new(params, methods);
                shape.uppers = supers
                    .iter()
                    .map(|upper| {
                        let args = upper.node.args.iter();
                        let args = args.map(|arg| constraint_type(&arg.node, types));
                        (upper.node.class_name.clone(), args.collect())
                    })
                    .collect();
                for (method, sig) in shape.methods.iter_mut().zip(methods) {
                    let constraints = extract_type_constraints(&sig.node.ty.node);
                    let own = constraints.iter().map(|own| {
                        let args = own.args.iter();
                        let args = args.map(|arg| constraint_type(&arg.node, types));
                        (own.class_name.clone(), args.collect())
                    });
                    method.own = own.collect();
                }
                if class == CompareKind::Ord.class() {
                    shape.add_order();
                }
                if class == "Show" {
                    shape.add_enclose();
                }
                Some(Rc::new(shape))
            }
            _ => None,
        })?;
        let shapes = &mut self.dictionaries.shapes;
        shapes.insert(class.to_owned(), Rc::clone(&shape));
        Some(shape)
    }

    /// Sets the reference that the next dictionaries are for.
    pub(super) fn set_dictionary_site(&mut self, at: (String, Option<ByteRange>)) {
        self.dictionaries.at = at;
    }

    /// A name for `function` with `dicts` in front of its arguments. [`Self::saturated`]
    /// replaces it.
    pub(super) fn with_dictionaries(
        &mut self,
        function: String,
        dicts: Vec<CoreExpr>,
        arity: usize,
    ) -> String {
        self.alias(Applied::Version(function, dicts), arity)
    }

    fn alias(&mut self, applied: Applied, arity: usize) -> String {
        let name = self.fresh("__applied");
        self.fn_arities.insert(name.clone(), arity);
        self.dictionaries.applied.insert(name.clone(), applied);
        name
    }

    pub(super) fn is_applied(&self, name: &str) -> bool {
        self.dictionaries.applied.contains_key(name)
    }

    /// The function that `name` stands for.
    pub(super) fn applied_function<'a>(&'a self, name: &'a str) -> &'a str {
        match self.dictionaries.applied.get(name) {
            Some(Applied::Version(function, _)) => function,
            _ => name,
        }
    }

    /// Changes the name of the function that `name` stands for.
    pub(super) fn rename_function(
        &mut self,
        name: String,
        rename: impl FnOnce(&mut Self, &str) -> String,
    ) -> String {
        let Some(Applied::Version(function, dicts)) = self.dictionaries.applied.get(&name).cloned()
        else {
            return rename(self, &name);
        };
        let function = rename(self, &function);
        let applied = Applied::Version(function, dicts);
        self.dictionaries.applied.insert(name.clone(), applied);
        name
    }

    /// The call of `func`, which has `arity` parameters after its dictionaries, or a closure
    /// when arguments are missing.
    pub(super) fn saturated(
        &mut self,
        func: String,
        args: Vec<CoreExpr>,
        arity: usize,
        is_tail: bool,
    ) -> CoreExpr {
        match self.dictionaries.applied.get(&func).cloned() {
            None => build_saturated_call(func, args, arity, is_tail),
            Some(Applied::Version(func, mut dicts)) => {
                let arity = arity + dicts.len();
                dicts.extend(args);
                build_saturated_call(func, dicts, arity, is_tail)
            }
            Some(Applied::Method(dict, class, index, own)) => {
                self.with_field(dict, &class, index, |field| {
                    let field = if own.is_empty() {
                        field
                    } else {
                        call_closure(field, own, false)
                    };
                    match args.as_slice() {
                        [] if arity > 0 => field,
                        [] => call_closure(field, vec![unit()], is_tail),
                        _ if arity > 0 => call_closure(field, args, is_tail),
                        _ => call_closure(call_closure(field, vec![unit()], false), args, is_tail),
                    }
                })
            }
        }
    }

    /// `body` with the field `index` of the dictionary `dict` of the class.
    fn with_field(
        &mut self,
        dict: CoreExpr,
        class: &str,
        index: usize,
        body: impl FnOnce(CoreExpr) -> CoreExpr,
    ) -> CoreExpr {
        let key = (class.to_owned(), index);
        self.dictionaries.needed.insert(key);
        let count = self.shape(class).map_or(index + 1, |shape| shape.len());
        let bindings: Vec<String> = (0..count).map(|_| self.fresh("_dm")).collect();
        let body = body(var(&bindings[index]));
        let tag = CoreAltTag::Ctor {
            ctor_name: dict_ctor(class),
            tag: 0,
        };
        case(dict, vec![alt(tag, bindings, body)], None)
    }

    /// The dictionary for `class` at `args`, or `None` when nothing in `scope` gives it.
    pub(super) fn dictionary(
        &mut self,
        class: &str,
        args: &[TypeId],
        scope: &FnLowerScope,
    ) -> Option<CoreExpr> {
        if let Some(dict) = self.given_dictionary(class, args, scope) {
            return Some(dict);
        }
        let types = self.copies.types();
        if args.iter().any(|&arg| types.has_given(arg)) {
            return self.made_dictionary(class, args, scope);
        }
        // Equal parts of a type share one dictionary, since the type can be large as a tree.
        let key = (class.to_owned(), args.to_vec());
        let name = match self.dictionaries.closed.get(&key) {
            Some(name) => name.clone(),
            None => {
                let name = self.fresh("__dict_of");
                self.dictionaries.closed.insert(key.clone(), name.clone());
                let Some(body) = self.made_dictionary(class, args, scope) else {
                    self.dictionaries.closed.remove(&key);
                    return None;
                };
                let origin = self.push_origin(&scope.module_id, None);
                self.cafs.insert(name.clone(), origin);
                self.fn_arities.insert(name.clone(), 0);
                self.extra_funcs.push(function(&name, Vec::new(), body));
                name
            }
        };
        Some(build_saturated_call(name, Vec::new(), 0, false))
    }

    /// The dictionary that the function in `scope` receives, or one of an upper class in it.
    fn given_dictionary(
        &mut self,
        class: &str,
        args: &[TypeId],
        scope: &FnLowerScope,
    ) -> Option<CoreExpr> {
        let mut queue: VecDeque<(String, Vec<TypeId>, CoreExpr, String)> = scope
            .dicts
            .iter()
            .map(|d| (d.class.clone(), d.args.clone(), var(&d.var), d.var.clone()))
            .collect();
        let mut seen = BTreeSet::new();
        while let Some((given, types, dict, root)) = queue.pop_front() {
            if given == class && types == args {
                self.dictionaries.read.insert(root);
                return Some(dict);
            }
            if !seen.insert((given.clone(), types.clone())) {
                continue;
            }
            let Some(shape) = self.shape(&given) else {
                continue;
            };
            let evidence: Evidence = shape.params.iter().cloned().zip(types).collect();
            for (index, upper) in shape.uppers.iter().enumerate() {
                let (upper, args) = substitute(self.copies.types_mut(), upper, &evidence);
                let dict = self.with_field(dict.clone(), &given, index, |field| field);
                queue.push_back((upper, args, dict, root.clone()));
            }
        }
        None
    }

    fn made_dictionary(
        &mut self,
        class: &str,
        args: &[TypeId],
        scope: &FnLowerScope,
    ) -> Option<CoreExpr> {
        let (types, instances) = self.copies.types_and_instances();
        let found = match instances.select(types, class, args) {
            Selection::Found(instance, bound) => {
                Some((instance.id.clone(), instance.context.clone(), bound))
            }
            Selection::Undetermined(_) => return None,
            Selection::Missing => self.standard_body(class, args),
        };
        let (types, _) = self.copies.types_and_instances();
        // An argument without a use needs no dictionary. `max` of two equal values still
        // depends on whether it has floating-point numbers.
        let context: Vec<Result<Constraint<TypeId>, TypeId>>;
        let source;
        if let Some((id, goals, bound)) = found {
            let goals = goals.iter().map(|goal| Ok(substitute(types, goal, &bound)));
            context = goals.collect();
            source = DictSource::Instance(class.to_owned(), id);
        } else {
            let &[ty] = args else {
                return None;
            };
            if types.parts(ty).is_none() && !types.is_hole(ty) {
                return None;
            }
            let (generic, args) = types.generic(ty);
            let kinds = [CompareKind::Eq, CompareKind::Ord];
            if let Some(kind) = kinds.into_iter().find(|kind| kind.class() == class) {
                let used = self.copies.used_params(generic);
                let goals = args.into_iter().enumerate().map(|(i, arg)| {
                    let used = used.as_ref();
                    if used.is_none_or(|used| used.contains(&i.to_string())) {
                        Ok((class.to_owned(), vec![arg]))
                    } else {
                        Err(arg)
                    }
                });
                context = goals.collect();
                source = DictSource::Structure(kind, generic);
            } else {
                self.shape(class)?;
                context = Vec::new();
                let is_written = self.copies.reaches_written((class.to_owned(), vec![ty]));
                let ty = if is_written { ty } else { generic };
                source = DictSource::Standard(class.to_owned(), ty, is_written);
            }
        }
        let mut dicts = Vec::with_capacity(context.len());
        for goal in context {
            dicts.push(match goal {
                Ok((class, args)) => self.dictionary(&class, &args, scope)?,
                Err(arg) if class == CompareKind::Ord.class() => self.has_floating(arg, scope),
                Err(_) => unit(),
            });
        }
        let arity = dicts.len();
        let name = self.builder(source);
        Some(build_saturated_call(name, dicts, arity, false))
    }

    /// The builtin instance for `args` whose methods the standard library or `deriving`
    /// writes, with its context and the types of its variables. `None` when the builtins do
    /// without its bodies (Emet ADR 0156).
    fn standard_body(
        &mut self,
        class: &str,
        args: &[TypeId],
    ) -> Option<(InstanceId, Vec<Constraint<TypeId>>, Evidence)> {
        let &[ty] = args else {
            return None;
        };
        if matches!(class, "Eq" | "Ord") || !standard_classes::is_class(class) {
            return None;
        }
        if !self.copies.reaches_written((class.to_owned(), vec![ty])) {
            let (generic, _) = self.copies.types_mut().generic(ty);
            let shape = self.shape(class)?;
            let is_supported = shape.methods.iter().all(|method| {
                if method.name == ENCLOSE {
                    return true;
                }
                let function = self.standard_method(class, &method.name, (generic, false));
                function.is_none_or(|function| self.is_supported(&function))
            });
            if is_supported {
                return None;
            }
        }
        self.load_standard_bodies();
        let (types, instances) = self.copies.types_and_instances();
        let (instance, bound) = instances.select_body(types, class, args)?;
        Some((instance.id.clone(), instance.context.clone(), bound))
    }

    /// The function that makes the dictionaries of `source`.
    fn builder(&mut self, source: DictSource) -> String {
        if let Some(builder) = self.dictionaries.builders.get(&source) {
            return builder.name.clone();
        }
        let name = self.fresh("__dict_from");
        let used = match &source {
            DictSource::Structure(CompareKind::Ord, generic) => self.copies.used_params(*generic),
            _ => None,
        };
        let (types, instances) = self.copies.types_and_instances();
        let mut evidence = Evidence::new();
        let goals: Vec<Constraint<TypeId>> = match &source {
            DictSource::Instance(_, id) => {
                for &head in &id.head {
                    for var in types.variables(head) {
                        let given = types.given(&var);
                        evidence.insert(var, given);
                    }
                }
                let context = instances
                    .declaration(id)
                    .into_iter()
                    .flat_map(|i| &i.context);
                context
                    .map(|goal| substitute(types, goal, &evidence))
                    .collect()
            }
            DictSource::Structure(kind, generic) => {
                let (_, args) = types.generic(*generic);
                let goal = |(i, arg): (usize, _)| {
                    let used = used.as_ref();
                    let is_used = used.is_none_or(|used| used.contains(&i.to_string()));
                    let class = if is_used { kind.class() } else { FLOATING };
                    (class.to_owned(), vec![arg])
                };
                args.into_iter().enumerate().map(goal).collect()
            }
            DictSource::Standard(..) => Vec::new(),
        };
        let owner = match &source {
            // The comparisons of the types with given arguments are shared.
            DictSource::Structure(kind, _) => kind.class(),
            _ => &name,
        };
        let dicts: Vec<GivenDict> = goals
            .into_iter()
            .enumerate()
            .map(|(i, (class, args))| GivenDict {
                class,
                args,
                var: dict_var(owner, i),
            })
            .collect();
        self.fn_arities.insert(name.clone(), dicts.len());
        let builder = Builder {
            name: name.clone(),
            dicts,
            evidence,
            at: self.dictionaries.at.clone(),
        };
        self.dictionaries.builders.insert(source, builder);
        name
    }

    /// The function for the method `name` of `class` at `args`, from a dictionary. `own` has the
    /// types for the constraints of the method itself.
    pub(super) fn dictionary_method(
        &mut self,
        (class, name): (&str, &str),
        args: &[TypeId],
        own: &Evidence,
        scope: &FnLowerScope,
    ) -> Option<String> {
        let shape = self.shape(class)?;
        let index = shape.method(name)?;
        let dict = self.dictionary(class, args, scope)?;
        let method = &shape.methods[index - shape.uppers.len()];
        let evidence = shape.evidence(args, own);
        let mut own_dicts = Vec::with_capacity(method.own.len());
        for goal in &method.own {
            let (class, args) = substitute(self.copies.types_mut(), goal, &evidence);
            own_dicts.push(self.dictionary(&class, &args, scope)?);
        }
        let applied = Applied::Method(dict, class.to_owned(), index, own_dicts);
        Some(self.alias(applied, method.arity))
    }

    /// The function for the operator `op` in the dictionary whose `compare` is `compare`.
    /// `None` for the operators that follow from it.
    pub(super) fn dictionary_operator(&mut self, compare: &str, op: PrimOp) -> Option<String> {
        let name = match op {
            PrimOp::Gt => OPERATORS[0],
            PrimOp::Ge => OPERATORS[1],
            _ => return None,
        };
        let Some(Applied::Method(dict, class, ..)) = self.dictionaries.applied.get(compare) else {
            return None;
        };
        let (dict, class) = (dict.clone(), class.clone());
        let index = self.shape(&class)?.method(name)?;
        Some(self.alias(Applied::Method(dict, class, index, Vec::new()), 2))
    }

    /// The value `name` of the dictionary of `Ord` for `ty`, or false without one.
    fn order_value(&mut self, name: &str, ty: TypeId, scope: &FnLowerScope) -> CoreExpr {
        let method = (CompareKind::Ord.class(), name);
        match self.dictionary_method(method, &[ty], &Evidence::new(), scope) {
            Some(value) => self.saturated(value, Vec::new(), 0, false),
            None => bool_lit(false),
        }
    }

    /// Whether the values of `ty` have floating-point numbers in them, as an expression.
    fn has_floating(&mut self, ty: TypeId, scope: &FnLowerScope) -> CoreExpr {
        if self.copies.has_floating_head(ty) {
            return bool_lit(true);
        }
        let Some((_, args)) = self.copies.types().parts(ty) else {
            let known = |dict: &&GivenDict| dict.class == FLOATING && dict.args == [ty];
            if let Some(dict) = scope.dicts.iter().find(known) {
                return var(&dict.var);
            }
            return if self.copies.types().has_given(ty) {
                self.order_value(FLOATING, ty, scope)
            } else {
                bool_lit(false)
            };
        };
        args.into_iter().rev().fold(bool_lit(false), |rest, arg| {
            let first = self.has_floating(arg, scope);
            either(first, rest)
        })
    }

    /// Whether `max`, or `min`, of two equal values of `ty` returns the second one, as an
    /// expression. `ComparePlans::takes_second` tells it for a type without a given one.
    fn takes_second_of(&mut self, ty: TypeId, is_max: bool, scope: &FnLowerScope) -> CoreExpr {
        match self.copies.expanded_node(ty, CompareKind::Ord) {
            CompareNode::Given => self.order_value(SECOND[usize::from(is_max)], ty, scope),
            CompareNode::Method { .. } => bool_lit(false),
            CompareNode::Via { to, .. } => self.takes_second_of(to, is_max, scope),
            CompareNode::Down(value) => {
                let value = self.copies.plans_type(value);
                match self.takes_second_of(value, !is_max, scope) {
                    CoreExpr::Lit(CoreLit::Bool(second)) => bool_lit(!second),
                    second => if_(second, bool_lit(false), bool_lit(true)),
                }
            }
            _ if is_max => self.has_floating(ty, scope),
            _ => bool_lit(false),
        }
    }

    /// The method for the reference at `span` to `canonical` of a class of the standard
    /// library, when its type is given.
    pub(super) fn given_standard_method(
        &mut self,
        canonical: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> Option<String> {
        if scope.growth_of.is_none() && scope.dicts.is_empty() {
            return None;
        }
        let sites = self.class_sites.get(&scope.module_id)?;
        let params = sites.standard_params(span?);
        let params: Vec<_> = params
            .filter(|(class, _)| !matches!(class.as_str(), "Eq" | "Ord"))
            .map(|(class, ty)| (class.clone(), ty.clone()))
            .collect();
        let (module, method) = canonical.rsplit_once('.').unwrap_or(("", canonical));
        for (class, ty) in params {
            let is_method = (module.is_empty() || module == class)
                && self
                    .shape(&class)
                    .is_some_and(|s| s.method(method).is_some());
            if !is_method && is_selected_by_type(canonical, &class) {
                self.note_type_use(&ty, scope);
            }
            let types = self.copies.types_mut();
            let ty = types.intern(&ty);
            let ty = types.substitute(ty, &scope.evidence);
            if types.has_given(ty)
                && types.parts(ty).is_none()
                && is_method
                && let own = self.own_types(span?, scope)
                && let Some(method) = self.dictionary_method((&class, method), &[ty], &own, scope)
            {
                return Some(method);
            }
        }
        None
    }

    /// Whether values of `ty` are compared by a dictionary: its instances are given, or it
    /// needs functions for too many types.
    pub(super) fn compares_by_dictionary(&mut self, ty: TypeId, kind: CompareKind) -> bool {
        if self.copies.types().has_given(ty) {
            return true;
        }
        if let Some(&large) = self.dictionaries.large.get(&(ty, kind)) {
            return large;
        }
        let mut seen = BTreeSet::from([ty]);
        let mut queue = vec![ty];
        let mut functions = 0;
        while let Some(part) = queue.pop()
            && functions <= MAX_TYPES
        {
            let (types, instances) = self.copies.types_and_instances();
            let Some((name, args)) = types.parts(part) else {
                continue;
            };
            let name = name.to_owned();
            if let Selection::Found(..) = instances.select(types, kind.class(), &[part]) {
                continue;
            }
            let parts = if name == "List" || name.starts_with("__Tuple") {
                args
            } else {
                let fields = self.copies.data_fields(&name, part).unwrap_or_default();
                fields.into_iter().flat_map(|(_, fields)| fields).collect()
            };
            functions += usize::from(!parts.is_empty());
            queue.extend(parts.into_iter().filter(|&part| seen.insert(part)));
        }
        let large = functions > MAX_TYPES;
        self.dictionaries.large.insert((ty, kind), large);
        large
    }

    /// Makes the fields that are read so far. `false` when there is no new one.
    pub(super) fn make_dictionary_fields(&mut self, bag: &mut DiagnosticBag) -> bool {
        let dictionaries = &self.dictionaries;
        let new: Vec<(DictSource, usize)> = dictionaries
            .builders
            .keys()
            .flat_map(|source| {
                let needed = dictionaries.needed.iter();
                needed
                    .filter(|(class, _)| class == source.class())
                    .map(|&(_, index)| (source.clone(), index))
            })
            .filter(|key| !dictionaries.fields.contains_key(key))
            .collect();
        let is_new = !new.is_empty();
        for (source, index) in new {
            let builder = self.dictionaries.builders[&source].clone();
            let field = self.dictionary_field(&source, &builder, index, bag);
            let field = field.unwrap_or_else(unit);
            self.dictionaries.fields.insert((source, index), field);
        }
        is_new
    }

    fn dictionary_field(
        &mut self,
        source: &DictSource,
        builder: &Builder,
        index: usize,
        bag: &mut DiagnosticBag,
    ) -> Option<CoreExpr> {
        self.dictionaries.at = builder.at.clone();
        let mut scope = FnLowerScope {
            module_id: builder.at.0.clone(),
            evidence: builder.evidence.clone(),
            dicts: builder.dicts.clone(),
            ..FnLowerScope::default()
        };
        let class = source.class();
        let shape = self.shape(class)?;
        let args = match source {
            DictSource::Instance(_, id) => {
                let types = self.copies.types_mut();
                let head = id.head.iter();
                head.map(|&ty| types.give_variables(ty)).collect()
            }
            DictSource::Structure(_, ty) | DictSource::Standard(_, ty, _) => vec![*ty],
        };
        if let Some(upper) = shape.uppers.get(index) {
            let evidence = shape.params.iter().cloned().zip(args).collect();
            let (upper, args) = substitute(self.copies.types_mut(), upper, &evidence);
            return self.dictionary(&upper, &args, &scope);
        }
        let shape_of = &shape.methods[index - shape.uppers.len()];
        let (method, arity) = (&shape_of.name, shape_of.arity);
        let at = builder.at.1;
        let name = self.fresh(&format!("__dict_{method}"));
        // The function receives the dictionaries for the constraints of the method itself.
        let mut own = Evidence::new();
        for var in shape.own_vars(shape_of, self.copies.types()) {
            let given = self.copies.types_mut().given(&format!("own.{var}"));
            own.insert(var, given);
        }
        let evidence = shape.evidence(&args, &own);
        let mut own_dicts = Vec::with_capacity(shape_of.own.len());
        for (i, goal) in shape_of.own.iter().enumerate() {
            let (class, args) = substitute(self.copies.types_mut(), goal, &evidence);
            let var = dict_var(&format!("{name}_own"), i);
            own_dicts.push(GivenDict { class, args, var });
        }
        scope.dicts.extend(own_dicts.iter().cloned());
        let is_method = !OPERATORS.contains(&method.as_str()) && arity > 0;
        let function = match source {
            _ if class == CompareKind::Ord.class() && !is_method => None,
            _ if method == ENCLOSE => self.enclose(*args.first()?),
            DictSource::Standard(_, ty, is_written) => self.standard_field(
                (class, shape_of),
                (*ty, *is_written),
                &args,
                (&name, builder),
            ),
            DictSource::Instance(_, id) => {
                let (_, instances) = self.copies.types_and_instances();
                if instances.declaration(id).is_some_and(|i| i.lacks(method)) {
                    let ty = shown_types(self.copies.types(), &args);
                    let message = standard_classes::lacking_method(class, &ty, method);
                    self.report_lacking(&(class.to_owned(), args), message, at, &scope, bag);
                    return None;
                }
                let is_builtin = instances.declaration(id)?.is_builtin();
                let written =
                    self.instance_method((class, method), id, (&args, &own), (at, &scope), bag);
                if written.is_none() && is_builtin {
                    let ty = *args.first()?;
                    let is_written = self.copies.reaches_written((class.to_owned(), vec![ty]));
                    self.standard_field(
                        (class, shape_of),
                        (ty, is_written),
                        &args,
                        (&name, builder),
                    )
                } else {
                    written
                }
            }
            DictSource::Structure(..) => None,
        };
        let params: Vec<String> = (0..arity).map(|i| format!("_arg_{i}")).collect();
        let values: Vec<CoreExpr> = params.iter().map(|p| var(p)).collect();
        let body = if let Some(function) = function {
            let arity = self.fn_arities.get(&function).copied().unwrap_or(arity);
            self.saturated(function, values, arity, true)
        } else if class == CompareKind::Ord.class() && arity == 0 {
            let ty = args[0];
            match SECOND.iter().position(|name| name == method) {
                Some(is_max) => match source {
                    DictSource::Instance(..) => bool_lit(false),
                    _ => self.takes_second_of(ty, is_max == 1, &scope),
                },
                None => self.has_floating(ty, &scope),
            }
        } else if let (Some(method), Ok([x, y])) =
            (Method::from_name(method), <[CoreExpr; 2]>::try_from(values))
        {
            let kind = method.kind();
            let primary = match source {
                DictSource::Structure(_, ty) => {
                    let site = Site {
                        span: at,
                        scope: &scope,
                    };
                    self.structure_comparer(*ty, kind, &builder.dicts, site, bag)
                }
                _ if method.is_primary() => return None,
                _ => {
                    let primary = (class, kind.method());
                    let own = Evidence::new();
                    Comparer::Method(self.dictionary_method(primary, &args, &own, &scope)?)
                }
            };
            // A nested value takes one call for each level, as in a function without
            // dictionaries.
            let second = match (method, source) {
                (Method::Min(_) | Method::Max(_), DictSource::Structure(_, ty)) => {
                    self.takes_second_of(*ty, matches!(method, Method::Max(_)), &scope)
                }
                _ => bool_lit(false),
            };
            match second {
                CoreExpr::Lit(CoreLit::Bool(second)) => {
                    let method = method.returning(second);
                    self.comparison(method, &primary, x, y, true)
                }
                second => {
                    let first = method.returning(false);
                    let first = self.comparison(first, &primary, x.clone(), y.clone(), true);
                    let method = method.returning(true);
                    let last = self.comparison(method, &primary, x, y, true);
                    if_(second, last, first)
                }
            }
        } else {
            CoreExpr::MatchFail
        };
        // A method without a parameter waits for a value, since the dictionary is made before
        // its use.
        let params = if params.is_empty() {
            vec!["_unit".to_owned()]
        } else {
            params
        };
        let dicts = || builder.dicts.iter().map(|dict| dict.var.clone());
        let all_dicts = || scope.dicts.iter().map(|dict| dict.var.clone());
        self.extra_funcs
            .push(function_with(&name, all_dicts().chain(params), body));
        let closure = |func, captures: Vec<String>| CoreExpr::Closure {
            func,
            captures: captures.into_iter().map(CoreExpr::Var).collect(),
        };
        let method = closure(name, all_dicts().collect());
        if own_dicts.is_empty() {
            return Some(method);
        }
        let outer = self.fresh("__dict_own");
        self.extra_funcs
            .push(function_with(&outer, all_dicts(), method));
        Some(closure(outer, dicts().collect()))
    }

    /// The builtin in the function `caller`, which is a method of a dictionary of `builder`.
    fn standard_field(
        &mut self,
        (class, shape): (&str, &MethodShape),
        (ty, is_written): (TypeId, bool),
        args: &[TypeId],
        (caller, builder): (&str, &Builder),
    ) -> Option<String> {
        let (_, instances) = self.copies.types_and_instances();
        // The builtin does not receive the instances for its own constraints.
        let is_written = is_written
            || shape
                .own
                .iter()
                .any(|(class, _)| !instances.of_class(class).is_empty());
        let function = self.standard_method(class, &shape.name, (ty, is_written));
        if self.gives_crowded()
            && let Some(function) = &function
            && (is_written || !self.is_supported(function))
        {
            let (generic, _) = self.copies.types_mut().generic(ty);
            self.bar_dictionaries(generic);
        }
        if let Some(range) = builder.at.1
            && let Some(function) = &function
            && !is_module_key(&builder.at.0)
        {
            let shown = shown_types(self.copies.types(), args);
            self.references.push(StdReference {
                caller: caller.to_owned(),
                callee: function.clone(),
                module_id: builder.at.0.clone(),
                range,
                span: None,
                method: Some((shape.name.clone(), shown)),
            });
        }
        function
    }

    /// The method that `instance` writes, or the default method of the class. `own` has the
    /// types for the constraints of the method itself.
    fn instance_method(
        &mut self,
        (class, name): (&str, &str),
        instance: &InstanceId,
        (args, own): (&[TypeId], &Evidence),
        (span, scope): (Option<ByteRange>, &FnLowerScope),
        bag: &mut DiagnosticBag,
    ) -> Option<String> {
        let (_, instances) = self.copies.types_and_instances();
        let mut evidence = scope.evidence.clone();
        for (var, inner) in instances.declaration(instance)?.own_vars(name) {
            evidence.insert(inner.clone(), *own.get(var)?);
        }
        self.written_copy((class, name), (instance, evidence), span, scope, bag)
            .or_else(|| self.default_copy((class, name), (args, own), span, scope))
    }

    /// The builtin that a copy for `ty` calls for the method. No target has the one that would
    /// use an instance that the program writes.
    fn standard_method(
        &mut self,
        class: &str,
        method: &str,
        (ty, is_written): (TypeId, bool),
    ) -> Option<String> {
        let mut classes = vec![class.to_owned()];
        let mut sites = BTreeMap::new();
        while let Some(class) = classes.pop() {
            sites.extend(concretize_type(&class, ty, self.copies.types()));
            let shape = self.shape(&class)?;
            classes.extend(shape.uppers.iter().map(|(upper, _)| upper.clone()));
        }
        let segments = [class.to_owned(), method.to_owned()];
        let export = crate::stdlib::lookup_qualified_segs(&segments)?;
        if is_written {
            let function = format!("{}{WRITTEN}", export.canonical);
            self.fn_arities.insert(function.clone(), export.arity);
            return Some(function);
        }
        let repr = type_repr(self.copies.types(), ty);
        let (function, arity) = method_for(export.canonical, repr)
            .or_else(|| standard_target(export.canonical, &sites))
            .unwrap_or_else(|| (export.canonical.to_owned(), export.arity));
        self.ensure_typeclass_builtin(&function);
        self.fn_arities.insert(function.clone(), arity);
        Some(function)
    }

    /// Whether every target has the builtin `name`: it compiles a function that calls it.
    fn is_supported(&mut self, name: &str) -> bool {
        if let Some(&supported) = self.dictionaries.supported.get(name) {
            return supported;
        }
        let arity = self.fn_arities.get(name).copied().unwrap_or(0);
        let params: Vec<String> = (0..arity).map(|i| format!("_arg_{i}")).collect();
        let args = params.iter().map(|p| var(p)).collect();
        let call = CoreExpr::App {
            func: name.to_owned(),
            args,
            is_tail: true,
        };
        let mut funcs = vec![function("main", params, call)];
        let mut defined = BTreeSet::from(["main".to_owned()]);
        let mut at = 0;
        while let Some(function) = funcs.get_mut(at) {
            let mut used = Vec::new();
            collect_unresolved_func_refs(&mut function.body, &defined, &mut used);
            for name in used {
                let generated = self.extra_funcs.iter().find(|f| f.name == name);
                if let Some(generated) = generated
                    && defined.insert(name)
                {
                    funcs.push(generated.clone());
                }
            }
            at += 1;
        }
        let mut ctors = self.base_ctors.clone();
        let mut constraints = BTreeMap::new();
        resolve_reachable_stdlib_funcs(&mut funcs, &mut ctors, &mut constraints);
        let program = CoreProgram {
            funcs,
            ctors,
            origins: Vec::new(),
            cafs: BTreeMap::new(),
            comparisons: Comparisons::default(),
        };
        let supported = lower_core_to_mcore_ir_with_constraints(&program, &constraints)
            .and_then(|mut module| check_backend_support(&mut module, &[]))
            .is_ok();
        let supports = &mut self.dictionaries.supported;
        supports.insert(name.to_owned(), supported);
        supported
    }

    /// Adds the functions that make the dictionaries. A function that reads a dictionary which
    /// its caller does not have is an error.
    pub(super) fn finish_dictionaries(&mut self, bag: &mut DiagnosticBag) {
        let missing = &self.dictionaries.missing;
        if let Some(dict) = missing.intersection(&self.dictionaries.read).next() {
            let message = format!("the dictionary `{dict}` has no instance");
            let at = self.dictionaries.at.clone();
            self.report(message, None, ("", Vec::new()), at, bag);
        }
        for (source, builder) in std::mem::take(&mut self.dictionaries.builders) {
            let Some(shape) = self.shape(source.class()) else {
                continue;
            };
            let ctor = dict_ctor(source.class());
            let meta = CtorMeta {
                type_name: ctor.clone(),
                type_module: None,
                ctor_name: ctor.clone(),
                tag: 0,
                order: 0,
                arity: shape.len(),
                field_names: None,
                fields: CtorFields::default(),
            };
            self.ctors.insert(ctor.clone(), meta);
            let fields = (0..shape.len()).map(|index| {
                let key = (source.clone(), index);
                self.dictionaries
                    .fields
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(unit)
            });
            let body = CoreExpr::MakeCon {
                type_name: ctor.clone(),
                type_module: None,
                tag: 0,
                ctor_name: ctor,
                field_names: None,
                fields: fields.collect(),
            };
            let params = builder.dicts.into_iter().map(|dict| dict.var);
            let builder = function_with(&builder.name, params, body);
            self.extra_funcs.push(builder);
        }
    }

    /// The dictionaries for the constraints `goals` of the function `name`.
    pub(super) fn dictionaries_for(
        &mut self,
        name: &str,
        goals: &[Constraint<TypeId>],
        evidence: &Evidence,
        scope: &FnLowerScope,
    ) -> Vec<CoreExpr> {
        let mut dicts = Vec::with_capacity(goals.len());
        for (i, goal) in goals.iter().enumerate() {
            let (class, args) = substitute(self.copies.types_mut(), goal, evidence);
            let dict = self.dictionary(&class, &args, scope);
            dicts.push(dict.unwrap_or_else(|| {
                self.dictionaries.missing.insert(dict_var(name, i));
                unit()
            }));
        }
        dicts
    }

    /// `List.elem` or `List.nub` that compares with the function `eq` from a dictionary.
    pub(super) fn elements_by(&mut self, name: &str, eq: String) -> String {
        let is_nub = name == "List.nub";
        let function = if is_nub { "__nub_by" } else { "__elem_by" };
        if self.generated_typeclass_funcs.insert(function.to_owned()) {
            self.add_elements_by(function, is_nub);
        }
        let eq = self.saturated(eq, Vec::new(), 2, false);
        self.with_dictionaries(function.to_owned(), vec![eq], if is_nub { 1 } else { 2 })
    }

    fn add_elements_by(&mut self, name: &str, is_nub: bool) {
        let app = |func: &str, args: &[&str], is_tail| CoreExpr::App {
            func: func.to_owned(),
            args: args.iter().map(|arg| var(arg)).collect(),
            is_tail,
        };
        let cons = |rest| prim(PrimOp::Cons, OperandRepr::Other, var("y"), rest);
        let list = |nil, cons| {
            let bindings = vec!["y".to_owned(), "ys".to_owned()];
            let alts = vec![
                alt(CoreAltTag::ListNil, Vec::new(), nil),
                alt(CoreAltTag::ListCons, bindings, cons),
            ];
            case(var("xs"), alts, None)
        };
        let same = || call_closure(var("eq"), vec![var("x"), var("y")], false);
        let params = |names: &[&str]| names.iter().map(|&n| n.to_owned()).collect::<Vec<_>>();
        if !is_nub {
            let body = if_(same(), bool_lit(true), app(name, &["eq", "x", "ys"], true));
            let body = list(bool_lit(false), body);
            self.extra_funcs
                .push(function(name, params(&["eq", "x", "xs"]), body));
            return;
        }
        let others = "__nub_others";
        let empty = || CoreExpr::MakeList(Vec::new());
        let rest = CoreExpr::App {
            func: name.to_owned(),
            args: vec![var("eq"), app(others, &["eq", "y", "ys"], false)],
            is_tail: false,
        };
        let body = list(empty(), cons(rest));
        self.extra_funcs
            .push(function(name, params(&["eq", "xs"]), body));
        let kept = cons(app(others, &["eq", "x", "ys"], false));
        let body = if_(same(), app(others, &["eq", "x", "ys"], true), kept);
        self.extra_funcs.push(function(
            others,
            params(&["eq", "x", "xs"]),
            list(empty(), body),
        ));
    }

    /// The constraints whose dictionaries the version `key` of `source` receives, with the
    /// type variables of `source`.
    pub(super) fn dictionary_goals(
        &mut self,
        source: &CopySource,
        key: &Evidence,
    ) -> Vec<Constraint<TypeId>> {
        let types = self.copies.types();
        if !key.values().any(|&ty| types.has_given(ty)) {
            return Vec::new();
        }
        let own = self.own_goals(source);
        let (types, instances) = self.copies.types_and_instances();
        let mut goals: Vec<Constraint<TypeId>> = match source {
            CopySource::Function(name) => {
                let Some(pending) = self.constrained_fns.get(name) else {
                    return Vec::new();
                };
                let declared = self
                    .class_sites
                    .get(&pending.module_id)
                    .and_then(|sites| sites.declared.functions.get(&pending.source_name));
                if let Some(declared) = declared {
                    let goal = |(class, args): &Constraint<_>| {
                        let args = args.iter().map(|ty| types.intern(ty)).collect();
                        (class.clone(), args)
                    };
                    declared.iter().map(goal).collect()
                } else {
                    let mut goals = Vec::with_capacity(pending.constraints.len());
                    for constraint in &pending.constraints {
                        let args = constraint.args.iter();
                        let args = args.map(|arg| constraint_type(&arg.node, types));
                        goals.push((constraint.class_name.clone(), args.collect()));
                    }
                    goals
                }
            }
            CopySource::Method { instance, .. } => instances
                .declaration(instance)
                .map(|instance| instance.context.clone())
                .unwrap_or_default(),
            CopySource::Default { class, .. } => {
                let params = self.copies.default_params(source);
                let types = self.copies.types_mut();
                let args = params.iter().map(|param| types.var(param)).collect();
                vec![(class.clone(), args)]
            }
            // The checker does not say which of the two a local function uses.
            CopySource::Local(_) | CopySource::Open(_) => key
                .keys()
                .flat_map(|var| {
                    let ty = types.var(var);
                    ["Eq", "Ord"].map(|class| (class.to_owned(), vec![ty]))
                })
                .collect(),
            CopySource::Head { .. } => Vec::new(),
        };
        goals.extend(own);
        let types = self.copies.types_mut();
        goals.retain(|goal| {
            let (_, args) = substitute(types, goal, key);
            args.iter().any(|&arg| types.has_given(arg))
        });
        goals
    }

    /// The constraints of the method `source` itself, with the type variables of its body.
    fn own_goals(&mut self, source: &CopySource) -> Vec<Constraint<TypeId>> {
        let params = self.copies.default_params(source);
        let (types, instances) = self.copies.types_and_instances();
        let (class, method, args, names): (_, _, Vec<_>, OwnVars) = match source {
            CopySource::Method { instance, method } => {
                let own = instances.declaration(instance).into_iter();
                let own = own.flat_map(|decl| decl.own_vars(method));
                let names = own.map(|(var, inner)| (var.clone(), inner.clone()));
                (
                    &instance.class,
                    method,
                    instance.head.clone(),
                    names.collect(),
                )
            }
            CopySource::Default { class, method } => {
                let args = params.iter().map(|param| types.var(param)).collect();
                (class, method, args, OwnVars::new())
            }
            _ => return Vec::new(),
        };
        let Some(shape) = self.shape(class) else {
            return Vec::new();
        };
        let Some(method) = shape.methods.iter().find(|m| m.name == *method) else {
            return Vec::new();
        };
        let types = self.copies.types_mut();
        let own = shape.own_vars(method, types).into_iter().map(|var| {
            let ty = types.var(names.get(&var).unwrap_or(&var));
            (var, ty)
        });
        let evidence = shape.evidence(&args, &own.collect());
        let goals = method.own.iter();
        goals
            .map(|goal| substitute(types, goal, &evidence))
            .collect()
    }

    /// The dictionaries `goals` as the parameters of the function `name`.
    pub(super) fn given_dicts(
        &mut self,
        name: &str,
        goals: &[Constraint<TypeId>],
        key: &Evidence,
    ) -> Vec<GivenDict> {
        let types = self.copies.types_mut();
        goals
            .iter()
            .enumerate()
            .map(|(i, goal)| {
                let (class, args) = substitute(types, goal, key);
                let var = dict_var(name, i);
                GivenDict { class, args, var }
            })
            .collect()
    }
}

pub(super) fn function(name: &str, params: Vec<String>, body: CoreExpr) -> CoreFunc {
    CoreFunc {
        name: name.to_owned(),
        is_pub: false,
        params,
        return_type: None,
        purity: Purity::PartialPure,
        body,
    }
}

fn function_with(name: &str, params: impl Iterator<Item = String>, body: CoreExpr) -> CoreFunc {
    function(name, params.collect(), body)
}
