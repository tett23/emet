//! Selects the lowering of `++` from the operand types that the type checker recorded
//! (Emet ADR 0157).
//!
//! `++` on a type variable occurs only in a `where` function without a signature. Lowering
//! writes such a `++` as a call of [`UNDECIDED`], and a reference to such a function with the
//! number of its instantiation. [`specialize`] then copies the function for each type its
//! callers instantiate it with, and removes these names from the program.

use std::collections::{BTreeMap, BTreeSet};

use super::{CoreExpr, CoreFunc, OperandRepr, PrimOp, StdReference, visit_core_expr_mut};
use crate::typesys::{LocalInstance, Ty};

/// The name of a `++` whose operand type is not decided, both in diagnostics and as the
/// function that lowering calls.
pub(crate) const UNDECIDED: &str = "++";

/// Separates a function name from the number of the operand type or of the instantiation.
/// No Emet name contains it.
const MARK: char = '#';

/// The operand types and instantiations that the names in the lowered program refer to.
#[derive(Debug, Default)]
pub(super) struct AppendSites {
    operands: Vec<String>,
    instances: Vec<LocalInstance>,
}

/// The operand kind of `++`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Operand {
    String,
    List,
    Var(String),
    Unknown,
}

impl Operand {
    fn of(ty: &Ty) -> Self {
        match ty {
            Ty::String => Self::String,
            Ty::List(_) => Self::List,
            Ty::Var(name) => Self::Var(name.clone()),
            Ty::Refined { base, .. } => Self::of(base),
            _ => Self::Unknown,
        }
    }

    fn op(&self) -> PrimOp {
        match self {
            Self::String => PrimOp::Concat,
            Self::List => PrimOp::ListAppend,
            Self::Var(_) | Self::Unknown => PrimOp::UndecidedAppend,
        }
    }
}

type Substitution = BTreeMap<String, Operand>;

fn apply(operand: Operand, subst: &Substitution) -> Operand {
    match &operand {
        Operand::Var(name) => subst.get(name).cloned().unwrap_or(operand),
        _ => operand,
    }
}

impl AppendSites {
    /// The lowering of `lhs ++ rhs` with the recorded operand type `ty`. Without a record,
    /// as in the bodies of the standard library, the operands are strings.
    pub(super) fn lower(&mut self, ty: Option<&Ty>, args: Vec<CoreExpr>) -> CoreExpr {
        let operand = ty.map_or(Operand::String, Operand::of);
        if let Operand::Var(name) = operand {
            self.operands.push(name);
            return CoreExpr::App {
                func: format!("{UNDECIDED}{MARK}{}", self.operands.len() - 1),
                args,
                is_tail: false,
            };
        }
        CoreExpr::Prim {
            op: operand.op(),
            repr: OperandRepr::Other,
            args,
        }
    }

    /// The name of a reference to the lifted `where` function `lifted` with `instance`.
    pub(super) fn instance_name(
        &mut self,
        lifted: &str,
        instance: Option<&LocalInstance>,
    ) -> String {
        let Some(instance) = instance else {
            return lifted.to_owned();
        };
        self.instances.push(instance.clone());
        format!("{lifted}{MARK}{}", self.instances.len() - 1)
    }

    /// The variable of the undecided `++` that `func` names.
    fn undecided_var(&self, func: &str) -> Option<&String> {
        let index = func.strip_prefix(UNDECIDED)?.strip_prefix(MARK)?;
        self.operands.get(index.parse::<usize>().ok()?)
    }

    /// The function that `func` names, and its instantiation.
    fn target<'a>(&self, func: &'a str) -> (&'a str, Option<&LocalInstance>) {
        match func.rsplit_once(MARK) {
            Some((name, index)) => (
                name,
                index
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| self.instances.get(i)),
            ),
            None => (func, None),
        }
    }
}

fn instantiate(var: &str, instance: Option<&LocalInstance>) -> Operand {
    instance
        .and_then(|vars| vars.get(var))
        .map_or_else(|| Operand::Var(var.to_owned()), Operand::of)
}

/// The type variables that decide the `++` of each function, its own or those of the
/// functions it refers to.
fn deciding_vars(
    funcs: &mut [CoreFunc],
    sites: &AppendSites,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut vars: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut references: Vec<(String, String)> = Vec::new();
    for func in funcs {
        let caller = func.name.clone();
        let own = vars.entry(caller.clone()).or_default();
        visit_core_expr_mut(&mut func.body, &mut |node| {
            if let CoreExpr::App { func, .. } | CoreExpr::Closure { func, .. } = node {
                if let Some(var) = sites.undecided_var(func) {
                    own.insert(var.clone());
                } else {
                    references.push((caller.clone(), func.clone()));
                }
            }
        });
    }
    loop {
        let mut changed = false;
        for (caller, reference) in &references {
            let (callee, instance) = sites.target(reference);
            let added: Vec<String> = vars
                .get(callee)
                .into_iter()
                .flatten()
                .filter_map(|var| match instantiate(var, instance) {
                    Operand::Var(name) => Some(name),
                    _ => None,
                })
                .collect();
            let own = vars.entry(caller.clone()).or_default();
            for var in added {
                changed |= own.insert(var);
            }
        }
        if !changed {
            vars.retain(|_, v| !v.is_empty());
            return vars;
        }
    }
}

/// Replaces the undecided `++` of `funcs` and the references to instantiated functions,
/// copying each function that decides a `++` by its type variables.
pub(super) fn specialize(
    funcs: &mut Vec<CoreFunc>,
    sites: &AppendSites,
    references: &mut Vec<StdReference>,
) {
    if sites.operands.is_empty() && sites.instances.is_empty() {
        return;
    }
    let vars = deciding_vars(funcs, sites);
    let generic: BTreeMap<String, CoreFunc> = funcs
        .iter()
        .filter(|f| vars.contains_key(&f.name))
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    let mut copies: BTreeMap<(String, Substitution), String> = BTreeMap::new();
    let mut pending: Vec<(CoreFunc, Substitution)> = Vec::new();
    let mut done: Vec<CoreFunc> = Vec::new();
    // A generic function that is an entry, or a top-level one, keeps its name.
    for func in std::mem::take(funcs) {
        if !vars.contains_key(&func.name) || !func.name.contains("__where_") {
            pending.push((func, Substitution::new()));
        }
    }
    pending.reverse();
    while let Some((mut func, subst)) = pending.pop() {
        visit_core_expr_mut(&mut func.body, &mut |node| {
            if let CoreExpr::App { func, args, .. } = node
                && let Some(var) = sites.undecided_var(func)
            {
                let operand = apply(Operand::Var(var.clone()), &subst);
                *node = CoreExpr::Prim {
                    op: operand.op(),
                    repr: OperandRepr::Other,
                    args: std::mem::take(args),
                };
                return;
            }
            if let CoreExpr::App { func, .. } | CoreExpr::Closure { func, .. } = node {
                let (callee, instance) = sites.target(func);
                let Some(needed) = vars.get(callee) else {
                    *func = callee.to_owned();
                    return;
                };
                let inner: Substitution = needed
                    .iter()
                    .map(|var| (var.clone(), apply(instantiate(var, instance), &subst)))
                    .collect();
                let key = (callee.to_owned(), inner);
                if let Some(name) = copies.get(&key) {
                    *func = name.clone();
                    return;
                }
                let name = format!("{callee}__append_{}", copies.len());
                let mut copy = generic[callee].clone();
                copy.name.clone_from(&name);
                copy.is_pub = false;
                let copied: Vec<StdReference> = references
                    .iter()
                    .filter(|r| r.caller == key.0)
                    .map(|r| StdReference {
                        caller: name.clone(),
                        ..r.clone()
                    })
                    .collect();
                references.extend(copied);
                pending.push((copy, key.1.clone()));
                copies.insert(key, name.clone());
                *func = name;
            }
        });
        done.push(func);
    }
    *funcs = done;
}
