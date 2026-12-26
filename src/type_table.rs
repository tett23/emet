//! Types that share their equal parts (Emet ADR 0155).
//!
//! Each structure exists once, so a type such as `(a, a)` nested `n` times takes
//! `n` entries, and two types are equal when their [`TypeId`]s are.

use std::collections::{BTreeMap, BTreeSet};

use crate::instances::Evidence;
use crate::syntax::Multiplicity;
use crate::typesys::{Ty, bare_name};

/// The most characters of a type in a diagnostic.
const MAX_SHOWN: usize = 200;

/// The constructor of pairs.
const PAIR: &str = "__Tuple2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TypeId(u32);

/// `List a`, `Maybe a`, pairs, and pure functions are applications of their
/// constructors, as in the matching of instance heads by the type checker.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum TypeNode {
    /// A type variable that the enclosing function does not fix.
    Var(String),
    /// A type that another function does not fix. It equals no type, not even
    /// another hole.
    Hole,
    /// The type of a type variable whose instances a function receives as dictionaries
    /// (Emet ADR 0154).
    Given(String),
    Con(String),
    App(TypeId, TypeId),
    /// A larger tuple, or a function with an effect or a multiplicity.
    Node(String, Vec<TypeId>),
    /// A type without parts to select an instance by, by its text.
    Opaque(String),
}

/// What a type contains.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Facts {
    /// The nesting of the type arguments.
    depth: u32,
    has_var: bool,
    has_hole: bool,
    has_given: bool,
    /// A type whose variables are not listed, such as `forall a. T`.
    unknown: bool,
}

/// Whether an instance head applies to a type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadMatch {
    Yes,
    No,
    /// It depends on a type variable.
    Open,
}

impl HeadMatch {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::No, _) | (_, Self::No) => Self::No,
            (Self::Open, _) | (_, Self::Open) => Self::Open,
            (Self::Yes, Self::Yes) => Self::Yes,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TypeTable {
    nodes: Vec<TypeNode>,
    facts: Vec<Facts>,
    index: BTreeMap<TypeNode, TypeId>,
}

impl TypeTable {
    fn add(&mut self, node: TypeNode) -> TypeId {
        if let Some(&id) = self.index.get(&node) {
            return id;
        }
        let facts = self.facts_of(&node);
        let id = TypeId(u32::try_from(self.nodes.len()).expect("fewer than 2^32 types"));
        self.nodes.push(node.clone());
        self.facts.push(facts);
        self.index.insert(node, id);
        id
    }

    fn facts_of(&self, node: &TypeNode) -> Facts {
        let join = |a: Facts, b: Facts| Facts {
            depth: a.depth.max(b.depth),
            has_var: a.has_var || b.has_var,
            has_hole: a.has_hole || b.has_hole,
            has_given: a.has_given || b.has_given,
            unknown: a.unknown || b.unknown,
        };
        let nested = |id: &TypeId| {
            let facts = self.fact(*id);
            Facts {
                depth: facts.depth + 1,
                ..facts
            }
        };
        match node {
            TypeNode::Var(_) => Facts {
                has_var: true,
                ..Facts::default()
            },
            TypeNode::Hole => Facts {
                has_hole: true,
                ..Facts::default()
            },
            TypeNode::Given(_) => Facts {
                has_given: true,
                ..Facts::default()
            },
            TypeNode::Con(_) | TypeNode::Opaque(_) => Facts::default(),
            TypeNode::App(f, a) => join(self.fact(*f), nested(a)),
            TypeNode::Node(_, parts) => parts.iter().map(nested).fold(Facts::default(), join),
        }
    }

    fn node(&self, id: TypeId) -> &TypeNode {
        &self.nodes[id.0 as usize]
    }

    fn fact(&self, id: TypeId) -> Facts {
        self.facts[id.0 as usize]
    }

    /// The nesting of the type arguments of `id`.
    pub(crate) fn depth(&self, id: TypeId) -> u32 {
        self.fact(id).depth
    }

    /// Whether `id` has a type variable.
    pub(crate) fn is_open(&self, id: TypeId) -> bool {
        let facts = self.fact(id);
        facts.has_var || facts.has_hole || facts.unknown
    }

    /// The type of the variable `var` of a function that receives its dictionaries.
    pub(crate) fn given(&mut self, var: &str) -> TypeId {
        self.add(TypeNode::Given(var.to_owned()))
    }

    /// Whether `id` has a type that [`TypeTable::given`] makes.
    pub(crate) fn has_given(&self, id: TypeId) -> bool {
        self.fact(id).has_given
    }

    /// Whether `part` is `id` or a part of it.
    pub(crate) fn contains(&self, id: TypeId, part: TypeId) -> bool {
        let mut rest = vec![id];
        while let Some(id) = rest.pop() {
            if id == part {
                return true;
            }
            match self.node(id) {
                TypeNode::App(f, a) => rest.extend([*f, *a]),
                TypeNode::Node(_, parts) => rest.extend(parts),
                _ => {}
            }
        }
        false
    }

    pub(crate) fn var(&mut self, name: &str) -> TypeId {
        self.add(TypeNode::Var(name.to_owned()))
    }

    /// Replaces the variables by the types that [`TypeTable::given`] makes.
    pub(crate) fn give_variables(&mut self, id: TypeId) -> TypeId {
        self.rebuild(id, &mut |table, name| table.given(name))
    }

    /// The type of the constructor of `id` with a given type for each argument, and the
    /// arguments of `id`.
    pub(crate) fn generic(&mut self, id: TypeId) -> (TypeId, Vec<TypeId>) {
        match self.node(id).clone() {
            TypeNode::App(f, a) => {
                let (f, mut args) = self.generic(f);
                let arg = self.given(&args.len().to_string());
                args.push(a);
                (self.add(TypeNode::App(f, arg)), args)
            }
            TypeNode::Node(label, args) => {
                let given = (0..args.len()).map(|i| self.given(&i.to_string()));
                let given = given.collect();
                (self.add(TypeNode::Node(label, given)), args)
            }
            _ => (id, Vec::new()),
        }
    }

    fn con(&mut self, name: &str) -> TypeId {
        self.add(TypeNode::Con(name.to_owned()))
    }

    fn apply(&mut self, head: &str, args: &[&Ty]) -> TypeId {
        let mut id = self.con(head);
        for arg in args {
            let arg = self.intern(arg);
            id = self.add(TypeNode::App(id, arg));
        }
        id
    }

    pub(crate) fn intern(&mut self, ty: &Ty) -> TypeId {
        match ty.unlazy().strip_refined() {
            Ty::Nat => self.con("Nat"),
            Ty::Int => self.con("Int"),
            Ty::Rat => self.con("Rat"),
            Ty::Floating(width) => self.con(width.name()),
            Ty::Bool => self.con("Bool"),
            Ty::Unit => self.con("Unit"),
            Ty::Char => self.con("Char"),
            Ty::String => self.con("String"),
            Ty::Symbol => self.con("Symbol"),
            Ty::Con(name) => self.con(name),
            Ty::List(a) => self.apply("List", &[a]),
            Ty::Maybe(a) => self.apply("Maybe", &[a]),
            Ty::Tuple(xs) => match xs.as_slice() {
                [a, b] => self.apply(PAIR, &[a, b]),
                _ => {
                    let parts = xs.iter().map(|x| self.intern(x)).collect();
                    self.add(TypeNode::Node(format!("__Tuple{}", xs.len()), parts))
                }
            },
            Ty::Fun {
                multiplicity,
                param,
                effect,
                ret,
                ..
            } => {
                if effect.is_pure() && *multiplicity == Multiplicity::Many {
                    return self.apply("__Fun", &[param, ret]);
                }
                let arrow = match multiplicity {
                    Multiplicity::Zero => "%0 ->",
                    Multiplicity::One => "%1 ->",
                    Multiplicity::Many => "->",
                };
                let parts = vec![self.intern(param), self.intern(ret)];
                self.add(TypeNode::Node(format!("{arrow} {effect}"), parts))
            }
            Ty::App(f, a) => {
                let f = self.intern(f);
                let a = self.intern(a);
                self.add(TypeNode::App(f, a))
            }
            Ty::Var(name) | Ty::Skolem { name, .. } => self.add(TypeNode::Var(name.clone())),
            Ty::Meta { .. } => self.add(TypeNode::Hole),
            other => {
                let id = self.add(TypeNode::Opaque(other.to_string()));
                self.facts[id.0 as usize].unknown = matches!(
                    other,
                    Ty::Forall { .. } | Ty::SynApp { .. } | Ty::Lam { .. }
                );
                id
            }
        }
    }

    /// Rebuilds `id` with `leaf` for its variables. Only the parts with a
    /// variable are visited: those come from the source, so their depth is small
    /// even when the evidence is deep.
    fn rebuild(&mut self, id: TypeId, leaf: &mut dyn FnMut(&mut Self, &str) -> TypeId) -> TypeId {
        if !self.fact(id).has_var {
            return id;
        }
        match self.node(id).clone() {
            TypeNode::Var(name) => leaf(self, &name),
            TypeNode::App(f, a) => {
                let f = self.rebuild(f, leaf);
                let a = self.rebuild(a, leaf);
                self.add(TypeNode::App(f, a))
            }
            TypeNode::Node(label, parts) => {
                let parts = parts.into_iter().map(|p| self.rebuild(p, leaf)).collect();
                self.add(TypeNode::Node(label, parts))
            }
            TypeNode::Hole | TypeNode::Given(_) | TypeNode::Con(_) | TypeNode::Opaque(_) => id,
        }
    }

    /// A type that nothing here decides.
    pub(crate) fn unknown(&mut self) -> TypeId {
        self.add(TypeNode::Hole)
    }

    /// Replaces the variables that `evidence` names.
    pub(crate) fn substitute(&mut self, id: TypeId, evidence: &Evidence) -> TypeId {
        self.rebuild(id, &mut |table, name| match evidence.get(name) {
            Some(&ty) => ty,
            None => table.add(TypeNode::Var(name.to_owned())),
        })
    }

    /// Replaces the variables by holes, for use in the body of another function.
    pub(crate) fn detach(&mut self, id: TypeId) -> TypeId {
        self.rebuild(id, &mut |table, _| table.add(TypeNode::Hole))
    }

    /// Replaces the variables by a type that is not known, whose values cannot be compared.
    pub(crate) fn hide_variables(&mut self, id: TypeId) -> TypeId {
        self.rebuild(id, &mut |table, _| {
            let unknown = table.add(TypeNode::Opaque("_".to_owned()));
            table.facts[unknown.0 as usize].unknown = true;
            unknown
        })
    }

    /// Matches the instance head `pattern` with `ty` and binds its variables.
    pub(crate) fn match_head(
        &self,
        pattern: TypeId,
        ty: TypeId,
        bound: &mut Evidence,
    ) -> HeadMatch {
        let depends = |open: bool| if open { HeadMatch::Open } else { HeadMatch::No };
        if let TypeNode::Var(name) = self.node(pattern) {
            let Some(&previous) = bound.get(name) else {
                bound.insert(name.clone(), ty);
                return HeadMatch::Yes;
            };
            return if previous == ty && !self.fact(ty).has_hole {
                HeadMatch::Yes
            } else {
                let open = |ty| self.is_open(ty) || self.has_given(ty);
                depends(open(previous) || open(ty))
            };
        }
        if matches!(
            self.node(ty),
            TypeNode::Var(_) | TypeNode::Hole | TypeNode::Given(_)
        ) {
            return HeadMatch::Open;
        }
        match (self.node(pattern), self.node(ty)) {
            (&TypeNode::App(f, a), &TypeNode::App(g, b)) => {
                let head = self.match_head(f, g, bound);
                head.and(self.match_head(a, b, bound))
            }
            (TypeNode::Node(p, xs), TypeNode::Node(q, ys)) if p == q && xs.len() == ys.len() => {
                xs.iter().zip(ys).fold(HeadMatch::Yes, |acc, (x, y)| {
                    acc.and(self.match_head(*x, *y, bound))
                })
            }
            _ if pattern == ty => HeadMatch::Yes,
            _ => depends(self.fact(pattern).unknown || self.fact(ty).unknown),
        }
    }

    /// The name of the outermost constructor of `id`, as in the source.
    pub(crate) fn head_name(&self, id: TypeId) -> Option<&str> {
        let mut id = id;
        loop {
            match self.node(id) {
                TypeNode::Con(name) => return Some(bare_name(name)),
                TypeNode::App(f, _) => id = *f,
                TypeNode::Node(label, _) if label.starts_with("__Tuple") => return Some(label),
                _ => return None,
            }
        }
    }

    /// The constructor of `id` and its arguments. A tuple has the constructor `__Tuple<n>`.
    /// `None` for a type variable and for a type without a constructor.
    pub(crate) fn parts(&self, id: TypeId) -> Option<(&str, Vec<TypeId>)> {
        let mut args = Vec::new();
        let mut head = id;
        loop {
            match self.node(head) {
                TypeNode::App(f, a) => {
                    args.push(*a);
                    head = *f;
                }
                TypeNode::Con(name) => {
                    args.reverse();
                    return Some((name, args));
                }
                TypeNode::Node(label, parts) if args.is_empty() => {
                    return Some((label, parts.clone()));
                }
                _ => return None,
            }
        }
    }

    /// The names of the type constructors in `id`.
    pub(crate) fn constructors(&self, id: TypeId) -> BTreeSet<&str> {
        let mut found = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut rest = vec![id];
        while let Some(id) = rest.pop() {
            if !seen.insert(id) {
                continue;
            }
            match self.node(id) {
                TypeNode::Con(name) => {
                    found.insert(name.as_str());
                }
                TypeNode::App(f, a) => rest.extend([*f, *a]),
                TypeNode::Node(_, parts) => rest.extend(parts),
                TypeNode::Var(_) | TypeNode::Hole | TypeNode::Given(_) | TypeNode::Opaque(_) => {}
            }
        }
        found
    }

    /// Whether another function leaves `id` open, so no value of this type is known.
    pub(crate) fn is_hole(&self, id: TypeId) -> bool {
        matches!(self.node(id), TypeNode::Hole)
    }

    /// The last argument of the application `id`.
    pub(crate) fn last_arg(&self, id: TypeId) -> Option<TypeId> {
        match self.node(id) {
            TypeNode::App(_, a) => Some(*a),
            _ => None,
        }
    }

    /// The type variables of `id` that have a name.
    pub(crate) fn variables(&self, id: TypeId) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut rest = vec![id];
        while let Some(id) = rest.pop() {
            if !self.fact(id).has_var {
                continue;
            }
            match self.node(id) {
                TypeNode::Var(name) => {
                    found.insert(name.clone());
                }
                TypeNode::App(f, a) => rest.extend([*f, *a]),
                TypeNode::Node(_, parts) => rest.extend(parts),
                TypeNode::Hole | TypeNode::Given(_) | TypeNode::Con(_) | TypeNode::Opaque(_) => {}
            }
        }
        found
    }

    /// Whether `id` is a type variable, and not a larger type.
    pub(crate) fn is_variable(&self, id: TypeId) -> bool {
        matches!(self.node(id), TypeNode::Var(_))
    }

    /// The first type variable of `id` that has a name.
    pub(crate) fn variable(&self, id: TypeId) -> Option<&str> {
        if !self.fact(id).has_var {
            return None;
        }
        match self.node(id) {
            TypeNode::Var(name) => Some(name),
            TypeNode::App(f, a) => self.variable(*f).or_else(|| self.variable(*a)),
            TypeNode::Node(_, parts) => parts.iter().find_map(|p| self.variable(*p)),
            _ => None,
        }
    }

    /// The text of `id` in a diagnostic, cut to [`MAX_SHOWN`] characters.
    pub(crate) fn show(&self, id: TypeId) -> String {
        let mut out = String::new();
        self.show_into(id, &mut out);
        if out.chars().count() > MAX_SHOWN {
            out = out.chars().take(MAX_SHOWN).collect();
            out.push('…');
        }
        out
    }

    /// Each level of a type writes at least one character before its parts, so
    /// the visit stops within [`MAX_SHOWN`] levels.
    fn show_into(&self, id: TypeId, out: &mut String) {
        if out.len() > 4 * MAX_SHOWN {
            return;
        }
        match self.node(id) {
            // A type variable of a local function has the names of the functions around it.
            // The argument `n` of a type constructor has the letter of its place.
            TypeNode::Given(name) => match name.parse::<u8>() {
                Ok(n @ 0..26) => out.push(char::from(b'a' + n)),
                _ => out.push_str(name.rsplit('.').next().unwrap_or(name)),
            },
            TypeNode::Var(name) | TypeNode::Opaque(name) => out.push_str(name),
            TypeNode::Hole => out.push('_'),
            TypeNode::Con(name) => out.push_str(match bare_name(name) {
                "Unit" => "()",
                bare => bare,
            }),
            TypeNode::App(f, a) => {
                if let &TypeNode::App(g, b) = self.node(*f)
                    && let TypeNode::Con(name) = self.node(g)
                    && let Some(between) = match name.as_str() {
                        "__Fun" => Some(" -> "),
                        PAIR => Some(", "),
                        _ => None,
                    }
                {
                    self.show_group(&[b, *a], between, out);
                } else {
                    self.show_group(&[*f, *a], " ", out);
                }
            }
            TypeNode::Node(label, parts) if label.starts_with("__Tuple") => {
                self.show_group(parts, ", ", out);
            }
            TypeNode::Node(label, parts) => self.show_group(parts, &format!(" {label} "), out),
        }
    }

    fn show_group(&self, parts: &[TypeId], between: &str, out: &mut String) {
        out.push('(');
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                out.push_str(between);
            }
            self.show_into(*part, out);
        }
        out.push(')');
    }
}
