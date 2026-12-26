//! The comparison that the types and the instances of `Eq` and `Ord` select (Emet ADR 0152).
//! Every way to run a program compares by these plans.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::fixed_int::FixedTy;
use crate::instances::{DeclaredClasses, Evidence, InstanceId, InstanceTable, Selection};
use crate::type_table::{HeadMatch, TypeId, TypeTable};
use crate::typesys::bare_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CompareKind {
    /// With `eq`.
    Eq,
    /// With `compare`.
    Ord,
}

impl CompareKind {
    pub(crate) const fn class(self) -> &'static str {
        match self {
            Self::Eq => "Eq",
            Self::Ord => "Ord",
        }
    }

    /// The method that compares two values.
    pub(crate) const fn method(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Ord => "compare",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PlanId(u32);

impl PlanId {
    pub(crate) const fn number(self) -> u32 {
        self.0
    }

    pub(crate) const fn from_number(number: u32) -> Self {
        Self(number)
    }
}

/// How the values of a type are compared.
#[derive(Debug, Clone)]
pub(crate) enum CompareNode {
    /// No written instance is reached, so the structure decides (Emet ADR 0147).
    Structural,
    /// A function that receives the dictionaries of the type compares by them (Emet ADR 0154).
    Given,
    /// The type is not known, so the types of the values select the instances.
    ByValue,
    /// The method of a written instance, with the types of the variables of its head.
    Method {
        instance: InstanceId,
        evidence: Evidence,
    },
    /// The values as values of the type that `deriving via` names.
    Via {
        from: TypeId,
        to: TypeId,
        target: PlanId,
    },
    /// The elements of a list or of another sequence.
    Elements(PlanId),
    /// The keys and the values of a map, in the order of the keys.
    Entries {
        key: PlanId,
        value: PlanId,
    },
    /// The bounds of an array, then its elements.
    Array {
        index: PlanId,
        elem: PlanId,
    },
    Tuple(Rc<[PlanId]>),
    /// The fields of each constructor.
    Fields(Rc<BTreeMap<String, Vec<PlanId>>>),
    /// The value in `Down`, whose order is reversed.
    Down(PlanId),
}

#[derive(Debug)]
struct DataCtor {
    name: String,
    fields: Vec<TypeId>,
    result: TypeId,
}

/// A `data` type of the program or of the standard library.
#[derive(Debug, Default)]
pub(crate) struct DataType {
    /// The module that the type checker has the type from.
    pub(crate) origin: String,
    pub(crate) module: Option<String>,
    ctors: Vec<DataCtor>,
    pub(crate) is_newtype: bool,
    via: BTreeMap<String, TypeId>,
}

impl DataType {
    /// The constructor of a newtype.
    pub(crate) fn newtype_ctor(&self) -> Option<&str> {
        match self.ctors.as_slice() {
            [ctor] if self.is_newtype => Some(&ctor.name),
            _ => None,
        }
    }
}

/// The comparisons that the types select. A plan is made when values of its type are compared
/// for the first time, since a type can have parts that grow without an end.
#[derive(Debug, Default)]
pub(crate) struct ComparePlans {
    nodes: Vec<Option<CompareNode>>,
    types: Vec<(TypeId, CompareKind)>,
    index: BTreeMap<(TypeId, CompareKind), PlanId>,
    data: BTreeMap<String, DataType>,
    /// The type constructors whose values reach a written instance.
    reaching: BTreeMap<CompareKind, BTreeSet<String>>,
    /// The type constructors whose values have floating-point numbers in them.
    floating: BTreeSet<String>,
    /// The type constructors that lead to `Sum` or `Product`, and to a fixed-width integer.
    totals: BTreeSet<String>,
    fixed: BTreeSet<String>,
}

impl ComparePlans {
    pub(crate) fn new<'a>(
        modules: impl Iterator<Item = (&'a String, &'a DeclaredClasses)>,
        instances: &InstanceTable,
        types: &mut TypeTable,
    ) -> Self {
        let mut data: BTreeMap<String, DataType> = BTreeMap::new();
        for (module, declared) in modules {
            for (name, ty) in &declared.data {
                let is_elsewhere = ty.module.as_ref().is_some_and(|m| m != module);
                if is_elsewhere || data.contains_key(name) {
                    continue;
                }
                let ctors = ty
                    .ctors
                    .iter()
                    .map(|ctor| DataCtor {
                        name: ctor.name.clone(),
                        fields: ctor.fields.iter().map(|ty| types.intern(ty)).collect(),
                        result: types.intern(&ctor.result),
                    })
                    .collect();
                let via = ty
                    .via
                    .iter()
                    .map(|(class, ty)| (class.clone(), types.intern(ty)))
                    .collect();
                data.insert(
                    name.clone(),
                    DataType {
                        origin: module.clone(),
                        module: ty.module.clone(),
                        ctors,
                        is_newtype: ty.is_newtype,
                        via,
                    },
                );
            }
        }
        let reaching = [CompareKind::Eq, CompareKind::Ord]
            .into_iter()
            .map(|kind| (kind, reaching(kind, &data, instances, types)))
            .collect();
        let is_builtin = |name: &&str| !data.contains_key(*name);
        let numbers = ["Float", "Double"].into_iter().filter(is_builtin);
        let floating = users(None, numbers.map(str::to_owned).collect(), &data, types);
        let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
        let totals = users(Some("Semigroup"), names(&["Sum", "Product"]), &data, types);
        let fixed = users(Some("Semigroup"), names(&FixedTy::NAMES), &data, types);
        Self {
            data,
            reaching,
            floating,
            totals,
            fixed,
            ..Self::default()
        }
    }

    /// Whether the program has an instance of `Eq` or `Ord` that is written.
    pub(crate) fn has_written(&self) -> bool {
        self.reaching.values().any(|names| !names.is_empty())
    }

    pub(crate) fn data(&self, name: &str) -> Option<&DataType> {
        self.data.get(name)
    }

    /// Whether a comparison of `ty` may call a written method.
    pub(crate) fn reaches(&self, types: &TypeTable, ty: TypeId, kind: CompareKind) -> bool {
        let Some(reaching) = self.reaching.get(&kind) else {
            return false;
        };
        types.has_given(ty)
            || !reaching.is_empty()
                && types
                    .constructors(ty)
                    .iter()
                    .any(|name| reaching.contains(*name))
    }

    /// Whether the values of `ty` have floating-point numbers in them.
    pub(crate) fn has_floating(&self, types: &TypeTable, ty: TypeId) -> bool {
        let names = types.constructors(ty);
        names.iter().any(|name| self.floating.contains(*name))
    }

    /// Whether `max`, or `min`, of two values of the type of `plan` that `compare` finds equal
    /// is the second one. `Down` takes the other method of the value in it with the arguments
    /// exchanged, so its second value is the first one there.
    pub(crate) fn takes_second(
        &mut self,
        mut plan: PlanId,
        mut is_max: bool,
        types: &mut TypeTable,
        instances: &InstanceTable,
    ) -> bool {
        let mut is_down = false;
        loop {
            plan = match self.node(plan, types, instances) {
                CompareNode::Method { .. } => return is_down,
                CompareNode::Via { target, .. } => target,
                CompareNode::Down(value) => {
                    is_max = !is_max;
                    is_down = !is_down;
                    value
                }
                _ => {
                    let ty = self.compared_type(plan);
                    return is_down != (is_max && self.has_floating(types, ty));
                }
            };
        }
    }

    /// Whether `append` on `ty` may calculate a fixed-width integer, whose range it checks.
    pub(crate) fn joins_fixed(&self, types: &TypeTable, ty: TypeId) -> bool {
        let names = types.constructors(ty);
        let leads_to = |found: &BTreeSet<String>| names.iter().any(|&name| found.contains(name));
        leads_to(&self.totals) && leads_to(&self.fixed)
    }

    /// The number of the plan for `ty`, without a look at the types of its elements.
    pub(crate) fn plan(&mut self, ty: TypeId, kind: CompareKind) -> PlanId {
        if let Some(&id) = self.index.get(&(ty, kind)) {
            return id;
        }
        let id = PlanId(u32::try_from(self.types.len()).expect("fewer than 2^32 plans"));
        self.nodes.push(None);
        self.types.push((ty, kind));
        self.index.insert((ty, kind), id);
        id
    }

    pub(crate) fn compared_type(&self, id: PlanId) -> TypeId {
        self.types[id.0 as usize].0
    }

    pub(crate) fn kind(&self, id: PlanId) -> CompareKind {
        self.types[id.0 as usize].1
    }

    pub(crate) fn node(
        &mut self,
        id: PlanId,
        types: &mut TypeTable,
        instances: &InstanceTable,
    ) -> CompareNode {
        if let Some(node) = &self.nodes[id.0 as usize] {
            return node.clone();
        }
        let (ty, kind) = self.types[id.0 as usize];
        let node = self.make_node(ty, kind, types, instances);
        self.nodes[id.0 as usize] = Some(node.clone());
        node
    }

    fn make_node(
        &mut self,
        ty: TypeId,
        kind: CompareKind,
        types: &mut TypeTable,
        instances: &InstanceTable,
    ) -> CompareNode {
        if !self.reaches(types, ty, kind) {
            return if self.has_written() && types.is_open(ty) {
                CompareNode::ByValue
            } else {
                CompareNode::Structural
            };
        }
        self.expand(ty, kind, types, instances)
    }

    /// How the values of `ty` are compared by the types inside it, whether or not they reach a
    /// written instance.
    pub(crate) fn expand(
        &mut self,
        ty: TypeId,
        kind: CompareKind,
        types: &mut TypeTable,
        instances: &InstanceTable,
    ) -> CompareNode {
        if types.has_given(ty) && types.parts(ty).is_none() {
            return CompareNode::Given;
        }
        let class = kind.class();
        match instances.select(types, class, &[ty]) {
            Selection::Found(instance, evidence) => {
                return CompareNode::Method {
                    instance: instance.id.clone(),
                    evidence,
                };
            }
            Selection::Undetermined(_) => return CompareNode::ByValue,
            Selection::Missing => {}
        }
        let Some((name, args)) = types.parts(ty).map(|(name, args)| (name.to_owned(), args)) else {
            return CompareNode::Structural;
        };
        if let Some(to) = self.via_type(&name, ty, class, types) {
            return CompareNode::Via {
                from: ty,
                to,
                target: self.plan(to, kind),
            };
        }
        let is_standard = |data: &BTreeMap<String, DataType>| {
            data.get(&name).is_none_or(|data| data.module.is_none())
        };
        match (name.as_str(), args.as_slice()) {
            ("List" | "Set" | "Seq" | "DenseArray", &[elem]) if is_standard(&self.data) => {
                CompareNode::Elements(self.plan(elem, kind))
            }
            ("Map", &[key, value]) if is_standard(&self.data) => CompareNode::Entries {
                key: self.plan(key, kind),
                value: self.plan(value, kind),
            },
            ("IntMap", &[value]) if is_standard(&self.data) => {
                let key = types.intern(&crate::typesys::Ty::Int);
                CompareNode::Entries {
                    key: self.plan(key, kind),
                    value: self.plan(value, kind),
                }
            }
            ("Array", &[index, elem]) if is_standard(&self.data) => CompareNode::Array {
                index: self.plan(index, kind),
                elem: self.plan(elem, kind),
            },
            ("Down", &[value]) if is_standard(&self.data) => {
                CompareNode::Down(self.plan(value, kind))
            }
            (name, _) if name.starts_with("__Tuple") => {
                CompareNode::Tuple(args.iter().map(|&arg| self.plan(arg, kind)).collect())
            }
            _ => match self.fields(&name, ty, types) {
                Some(ctors) => CompareNode::Fields(Rc::new(
                    ctors
                        .into_iter()
                        .map(|(ctor, fields)| {
                            let plans = fields.into_iter().map(|field| self.plan(field, kind));
                            (ctor, plans.collect())
                        })
                        .collect(),
                )),
                None => CompareNode::ByValue,
            },
        }
    }

    /// The type that the instance of `class` for `ty`, a type of the constructor `name`,
    /// is derived via.
    pub(crate) fn via_type(
        &self,
        name: &str,
        ty: TypeId,
        class: &str,
        types: &mut TypeTable,
    ) -> Option<TypeId> {
        let data = self.data.get(name)?;
        let via = *data.via.get(class)?;
        let head = data.ctors.first()?.result;
        let mut vars = Evidence::new();
        let _ = types.match_head(head, ty, &mut vars);
        Some(types.substitute(via, &vars))
    }

    /// The types of the fields of each constructor that `ty` can have.
    pub(crate) fn fields(
        &self,
        name: &str,
        ty: TypeId,
        types: &mut TypeTable,
    ) -> Option<Vec<(String, Vec<TypeId>)>> {
        let ctors = &self.data.get(name)?.ctors;
        let mut out = Vec::with_capacity(ctors.len());
        for ctor in ctors {
            let mut vars = Evidence::new();
            if types.match_head(ctor.result, ty, &mut vars) == HeadMatch::No {
                continue;
            }
            let fields = ctor
                .fields
                .iter()
                .map(|&field| {
                    let field = types.substitute(field, &vars);
                    types.detach(field)
                })
                .collect();
            out.push((ctor.name.clone(), fields));
        }
        Some(out)
    }

    /// The type `name` when it has no parameters.
    pub(crate) fn closed_type(&self, name: &str, types: &TypeTable) -> Option<TypeId> {
        let ty = self.data.get(name)?.ctors.first()?.result;
        types
            .parts(ty)
            .is_some_and(|(_, args)| args.is_empty())
            .then_some(ty)
    }

    /// The written instances for the values of the type constructor `name`.
    pub(crate) fn written_for<'t>(
        name: &str,
        kind: CompareKind,
        types: &TypeTable,
        instances: &'t InstanceTable,
    ) -> Vec<&'t InstanceId> {
        instances
            .of_class(kind.class())
            .iter()
            .filter(|instance| {
                let head = instance.id.head.first().and_then(|&ty| types.parts(ty));
                head.is_some_and(|(head, _)| head == name)
            })
            .map(|instance| &instance.id)
            .collect()
    }
}

/// The type constructors from which the types of the fields lead to a written instance of
/// the class of `kind` or to one that `deriving via` takes from another type.
fn reaching(
    kind: CompareKind,
    data: &BTreeMap<String, DataType>,
    instances: &InstanceTable,
    types: &TypeTable,
) -> BTreeSet<String> {
    let class = kind.class();
    let found = instances
        .of_class(class)
        .iter()
        .filter_map(|instance| types.parts(*instance.id.head.first()?))
        .map(|(name, _)| name.to_owned())
        .chain(
            data.iter()
                .filter(|(_, ty)| ty.via.contains_key(class))
                .map(|(name, _)| name.clone()),
        )
        .collect();
    users(Some(class), found, data, types)
}

/// The type constructors `found` and those from which the types of the fields and of
/// `deriving via` for `class` lead to one of them.
fn users(
    class: Option<&str>,
    mut found: BTreeSet<String>,
    data: &BTreeMap<String, DataType>,
    types: &TypeTable,
) -> BTreeSet<String> {
    let mut users: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (name, ty) in data {
        let fields = ty.ctors.iter().flat_map(|ctor| &ctor.fields);
        for &field in fields.chain(class.and_then(|class| ty.via.get(class))) {
            for part in types.constructors(field) {
                users.entry(part).or_default().insert(name);
            }
        }
    }
    let mut queue: Vec<String> = found.iter().cloned().collect();
    while let Some(name) = queue.pop() {
        for user in users.get(name.as_str()).into_iter().flatten() {
            if found.insert((*user).to_owned()) {
                queue.push((*user).to_owned());
            }
        }
    }
    found
}

/// The name in the source of the type constructor `name`, and the module that declares it.
pub(crate) fn split_name(name: &str) -> (&str, Option<&str>) {
    (
        bare_name(name),
        name.split_once('@').map(|(_, module)| module),
    )
}
