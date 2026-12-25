//! The methods of `Eq` and `Ord`, and the types that a program compares (Emet ADR 0147).

use std::collections::BTreeMap;

use crate::comparison::CompareKind;
use crate::diagnostic::{ByteRange, DiagnosticBag, Span};
use crate::numeric::{BigInt, BigNat};
use crate::syntax::Expr;
use crate::type_table::{TypeId, TypeTable};
use crate::typesys::bare_name;

use super::planned::Comparer;
use super::{
    CoreAlt, CoreAltTag, CoreExpr, CoreFunc, CoreLit, CtorMeta, FnLowerScope, LowerCtx,
    OperandRepr, PrimOp, standard_name,
};

/// The types of the values that a program compares by their structure.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comparisons {
    pub(crate) types: TypeTable,
    /// The constructors of each `data` type in the order of the declaration, by the name in
    /// `types`.
    pub(crate) data: BTreeMap<String, Vec<ComparedCtor>>,
    /// The first comparison of each type.
    pub(crate) sites: BTreeMap<TypeId, Span>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ComparedCtor {
    pub(crate) meta: CtorMeta,
    pub(crate) fields: Vec<TypeId>,
    /// The type of the value, whose variables the types of the fields use.
    pub(crate) result: TypeId,
}

/// A method of `Eq` or `Ord`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Method {
    Eq,
    Neq,
    Compare,
    Ordering,
    Min(Tie),
    Max(Tie),
    /// `>` and `>=`, which only the dictionaries have (see [`super::dictionaries::OPERATORS`]).
    Greater,
    GreaterEqual,
}

/// The argument that `min` or `max` returns when the two are equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Tie {
    First,
    Second,
}

impl Method {
    fn from_canonical(name: &str) -> Option<Self> {
        Some(match name {
            "eq" => Self::Eq,
            "Eq.neq" => Self::Neq,
            "compare" => Self::Compare,
            "Ord.ordering" => Self::Ordering,
            "Ord.min" => Self::Min(Tie::First),
            "Ord.max" => Self::Max(Tie::First),
            _ => return None,
        })
    }

    /// The method that has the name `name` in its class.
    pub(super) fn from_name(name: &str) -> Option<Self> {
        let all = [
            Self::Eq,
            Self::Neq,
            Self::Compare,
            Self::Ordering,
            Self::Min(Tie::First),
            Self::Max(Tie::First),
            Self::Greater,
            Self::GreaterEqual,
        ];
        all.into_iter().find(|method| method.names().1 == name)
    }

    /// Whether the other methods of the class follow from this one.
    pub(super) const fn is_primary(self) -> bool {
        matches!(self, Self::Eq | Self::Compare)
    }

    /// The class and the name in it.
    const fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Eq => ("Eq", "eq"),
            Self::Neq => ("Eq", "neq"),
            Self::Compare => ("Ord", "compare"),
            Self::Ordering => ("Ord", "ordering"),
            Self::Min(_) => ("Ord", "min"),
            Self::Max(_) => ("Ord", "max"),
            Self::Greater => ("Ord", ">"),
            Self::GreaterEqual => ("Ord", ">="),
        }
    }

    /// This method, where `max` or `min` returns the second one of two equal arguments when
    /// `is_second` holds.
    pub(super) fn returning(self, is_second: bool) -> Self {
        self.choosing(&mut |_| is_second)
    }

    /// This method, where `takes_second` tells for `max` or `min` which one of two equal
    /// arguments it returns.
    fn choosing(self, takes_second: &mut dyn FnMut(bool) -> bool) -> Self {
        let mut tie = |is_max| {
            if takes_second(is_max) {
                Tie::Second
            } else {
                Tie::First
            }
        };
        match self {
            Self::Min(_) => Self::Min(tie(false)),
            Self::Max(_) => Self::Max(tie(true)),
            method => method,
        }
    }

    pub(super) const fn kind(self) -> CompareKind {
        match self {
            Self::Eq | Self::Neq => CompareKind::Eq,
            Self::Compare
            | Self::Ordering
            | Self::Min(_)
            | Self::Max(_)
            | Self::Greater
            | Self::GreaterEqual => CompareKind::Ord,
        }
    }
}

/// What a reference to a method of `Eq` or `Ord` calls.
pub(super) enum Comparison {
    /// The method that an instance of the program writes.
    Written(String),
    /// The meaning of the method for the comparison of the type.
    Default(Method, Comparer),
}

pub(super) fn var(name: &str) -> CoreExpr {
    CoreExpr::Var(name.to_owned())
}

pub(super) fn prim(op: PrimOp, repr: OperandRepr, x: CoreExpr, y: CoreExpr) -> CoreExpr {
    CoreExpr::Prim {
        op,
        repr,
        args: vec![x, y],
    }
}

pub(super) fn if_(cond: CoreExpr, then_br: CoreExpr, else_br: CoreExpr) -> CoreExpr {
    CoreExpr::If {
        cond: Box::new(cond),
        then_br: Box::new(then_br),
        else_br: Box::new(else_br),
    }
}

pub(super) fn let_(name: String, value: CoreExpr, body: CoreExpr) -> CoreExpr {
    CoreExpr::Let {
        name,
        purity: value.purity(),
        value: Box::new(value),
        body: Box::new(body),
    }
}

pub(super) fn case(scrutinee: CoreExpr, alts: Vec<CoreAlt>, default: Option<CoreExpr>) -> CoreExpr {
    CoreExpr::Case {
        scrutinee: Box::new(scrutinee),
        alts,
        default: default.map(Box::new),
    }
}

pub(super) const fn alt(pat: CoreAltTag, bindings: Vec<String>, body: CoreExpr) -> CoreAlt {
    CoreAlt {
        pat,
        bindings,
        body,
    }
}

pub(super) const fn bool_lit(value: bool) -> CoreExpr {
    CoreExpr::Lit(CoreLit::Bool(value))
}

impl LowerCtx {
    /// The comparison that the reference `expr` to a method of `Eq` or `Ord` means. `None`
    /// for another name, and in the standard library, which has no types from the type
    /// checker.
    pub(super) fn comparison_method(
        &mut self,
        expr: &Expr,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<Comparison> {
        let is_standard = self.class_sites.get(&scope.module_id)?.is_standard;
        let method = Method::from_canonical(&standard_name(self, expr, scope)?)?;
        if let Some(written) = self.written_comparison(method.names(), span, scope, bag) {
            return Some(Comparison::Written(written));
        }
        if let Some(comparer) = self.planned_comparer(method.kind(), span, scope, bag) {
            let method = method
                .choosing(&mut |is_max| self.takes_second(is_max, method.kind(), span, scope));
            return Some(Comparison::Default(method, comparer));
        }
        let repr = self.comparison_repr(span, scope);
        // Two equal values of the other types do not differ, except in the zeros in them.
        let is_exact = matches!(
            repr,
            OperandRepr::Exact | OperandRepr::Fixed { .. } | OperandRepr::Rat
        );
        let method = method.choosing(&mut |is_max| is_max && !is_exact);
        // The callers of a function of the standard library decide the type, so the reference
        // stays a builtin.
        if is_standard && repr == OperandRepr::Unresolved {
            return None;
        }
        Some(Comparison::Default(method, Comparer::Repr(repr)))
    }

    pub(super) fn apply_comparison(
        &mut self,
        comparison: Comparison,
        mut args: Vec<CoreExpr>,
        is_tail: bool,
    ) -> CoreExpr {
        let (function, arity) = match comparison {
            Comparison::Written(function) => {
                let arity = self.fn_arities.get(&function).copied().unwrap_or(2);
                (function, arity)
            }
            Comparison::Default(method, comparer) if args.len() == 2 => {
                let y = args.remove(1);
                let x = args.remove(0);
                return self.comparison(method, &comparer, x, y, false);
            }
            Comparison::Default(method, comparer) => {
                (self.comparison_function(method, &comparer), 2)
            }
        };
        self.saturated(function, args, arity, is_tail)
    }

    /// The function for `method` on values of one type, for the places that need a function.
    fn comparison_function(&mut self, method: Method, comparer: &Comparer) -> String {
        let key = (method, comparer.clone());
        if let Some(name) = self.comparison_functions.get(&key) {
            return name.clone();
        }
        let name = self.fresh(&format!("compare_{}", method.names().1));
        self.comparison_functions.insert(key, name.clone());
        self.fn_arities.insert(name.clone(), 2);
        let body = self.comparison(method, comparer, var("x"), var("y"), false);
        self.extra_funcs.push(CoreFunc {
            name: name.clone(),
            is_pub: false,
            params: vec!["x".to_owned(), "y".to_owned()],
            return_type: None,
            purity: body.purity(),
            body,
        });
        name
    }

    pub(super) fn comparison(
        &mut self,
        method: Method,
        comparer: &Comparer,
        x: CoreExpr,
        y: CoreExpr,
        is_tail: bool,
    ) -> CoreExpr {
        let zero = || CoreExpr::Lit(CoreLit::Nat(BigNat::zero()));
        match method {
            Method::Eq => self.planned_operator(PrimOp::Eq, comparer, x, y, is_tail),
            Method::Neq => self.planned_operator(PrimOp::Ne, comparer, x, y, false),
            Method::Compare => self.planned_order(comparer, x, y, is_tail),
            Method::Greater => self.ordered(PrimOp::Gt, comparer, x, y),
            Method::GreaterEqual => self.ordered(PrimOp::Ge, comparer, x, y),
            Method::Ordering => {
                let order = self.fresh("order");
                let is = |op| prim(op, OperandRepr::Exact, var(&order), zero());
                let body = if_(
                    is(PrimOp::Lt),
                    self.ordering_ctor("LT"),
                    if_(
                        is(PrimOp::Eq),
                        self.ordering_ctor("EQ"),
                        self.ordering_ctor("GT"),
                    ),
                );
                let value = self.planned_order(comparer, x, y, false);
                let_(order, value, body)
            }
            Method::Min(tie) | Method::Max(tie) => {
                let (a, b) = (self.fresh("a"), self.fresh("b"));
                let order = self.planned_order(comparer, var(&a), var(&b), false);
                let is_min = matches!(method, Method::Min(_));
                // The order for which the result is the argument that equal ones give.
                let (op, chosen, other) = match (is_min, tie) {
                    (true, Tie::First) => (PrimOp::Le, &a, &b),
                    (true, Tie::Second) => (PrimOp::Ge, &b, &a),
                    (false, Tie::First) => (PrimOp::Ge, &a, &b),
                    (false, Tie::Second) => (PrimOp::Le, &b, &a),
                };
                let body = if_(
                    prim(op, OperandRepr::Exact, order, zero()),
                    var(chosen),
                    var(other),
                );
                let_(a, x, let_(b, y, body))
            }
        }
    }

    fn ordering_ctor(&self, name: &str) -> CoreExpr {
        let meta = &self.base_ctors[name];
        CoreExpr::MakeCon {
            type_name: meta.type_name.clone(),
            type_module: meta.type_module.clone(),
            tag: meta.tag,
            ctor_name: meta.ctor_name.clone(),
            field_names: None,
            fields: Vec::new(),
        }
    }

    /// The types that the program compares, once every function is lowered.
    pub(super) fn take_comparisons(&mut self) -> Comparisons {
        if self.compared.is_empty() {
            return Comparisons::default();
        }
        let mut data = BTreeMap::new();
        for (module_id, sites) in &self.class_sites {
            for (name, ty) in &sites.declared.data {
                let is_elsewhere = ty.module.as_ref().is_some_and(|m| m != module_id);
                if is_elsewhere || data.contains_key(name) {
                    continue;
                }
                let types = self.copies.types_mut();
                let ctors: Option<Vec<ComparedCtor>> = ty
                    .ctors
                    .iter()
                    .map(|ctor| {
                        let key = (module_id.clone(), ctor.name.clone());
                        let meta = self
                            .module_ctors
                            .get(&key)
                            .or_else(|| self.base_ctors.get(&ctor.name))
                            .or_else(|| self.std_ctors.get(&ctor.name))
                            .filter(|meta| {
                                meta.type_name == bare_name(name) && meta.arity == ctor.fields.len()
                            })?;
                        Some(ComparedCtor {
                            meta: meta.clone(),
                            fields: ctor.fields.iter().map(|ty| types.intern(ty)).collect(),
                            result: types.intern(&ctor.result),
                        })
                    })
                    .collect();
                if let Some(mut ctors) = ctors {
                    ctors.sort_by_key(|ctor| ctor.meta.order);
                    data.insert(name.clone(), ctors);
                }
            }
        }
        let sites = self
            .compared
            .iter()
            .map(|(&ty, (module, range))| (ty, self.span(module, Some(*range))))
            .collect();
        Comparisons {
            types: std::mem::take(self.copies.types_mut()),
            data,
            sites,
        }
    }
}

/// `-1`, `0`, or `1` as an `Int`.
pub(crate) fn order_lit(n: i64) -> CoreExpr {
    CoreExpr::Lit(CoreLit::Int(BigInt::from_i64(n)))
}
