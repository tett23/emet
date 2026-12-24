//! The comparison of values (Emet ADR 0147). The pairs still to compare are kept in a list,
//! so that a comparison can stop at a thunk, and continue after the thunk is evaluated. The
//! depth of the values does not use the stack.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::diagnostic::ByteRange;
use crate::numeric::BigInt;
use crate::syntax::BinOp;

use super::{
    Control, EvalRes, Fields, Frame, ListCell, Machine, ResolvedThunk, RuntimeVal, ValueOrder,
    bytes_runtime_data, list_uncons_step, note_pending_lazy_list, to_numeric, unit,
};

/// What the program does with the order of two values.
#[derive(Debug, Clone, Copy)]
pub(super) enum CompareOp {
    Operator(BinOp),
    Compare,
    Ordering,
    Min,
    Max,
}

impl CompareOp {
    pub(super) fn operator(op: BinOp) -> Option<Self> {
        matches!(
            op,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        )
        .then_some(Self::Operator(op))
    }

    /// The method of `Eq` or `Ord` with the canonical name `name`.
    pub(super) fn method(name: &str) -> Option<Self> {
        Some(match name {
            "eq" => Self::Operator(BinOp::Eq),
            "Eq.neq" => Self::Operator(BinOp::Ne),
            "compare" => Self::Compare,
            "Ord.ordering" => Self::Ordering,
            "Ord.min" => Self::Min,
            "Ord.max" => Self::Max,
            _ => return None,
        })
    }

    pub(super) fn result(self, ord: Ordering, lhs: RuntimeVal, rhs: RuntimeVal) -> RuntimeVal {
        match self {
            Self::Operator(op) => RuntimeVal::Bool(match op {
                BinOp::Eq => ord.is_eq(),
                BinOp::Ne => ord.is_ne(),
                BinOp::Lt => ord.is_lt(),
                BinOp::Le => ord.is_le(),
                BinOp::Gt => ord.is_gt(),
                BinOp::Ge => ord.is_ge(),
                _ => unreachable!("not a comparison"),
            }),
            Self::Compare => RuntimeVal::Int(BigInt::from_i64(ord as i64)),
            Self::Ordering => RuntimeVal::Data {
                type_name: "Ordering".to_owned(),
                ctor_name: match ord {
                    Ordering::Less => "LT",
                    Ordering::Equal => "EQ",
                    Ordering::Greater => "GT",
                }
                .to_owned(),
                type_module: None,
                fields: Fields::default(),
                field_names: None,
                test_registration: None,
            },
            Self::Min => {
                if ord.is_gt() {
                    rhs
                } else {
                    lhs
                }
            }
            Self::Max => {
                if ord.is_lt() {
                    rhs
                } else {
                    lhs
                }
            }
        }
    }
}

/// The parts of two values, compared from the first one.
#[derive(Debug, Clone)]
enum Parts {
    /// The elements from `next` on, then the numbers of elements.
    Fields {
        lhs: Fields,
        rhs: Fields,
        next: usize,
    },
    Lists(Rc<ListCell>, Rc<ListCell>),
}

/// What the outermost constructors of two values tell.
enum Heads {
    Order(Ordering),
    Same(Parts),
}

impl Heads {
    fn fields(lhs: Fields, rhs: Fields) -> Self {
        Self::Same(Parts::Fields { lhs, rhs, next: 0 })
    }
}

/// The pairs of values that are not compared yet.
#[derive(Debug, Clone, Default)]
struct Comparison {
    /// The pair to compare next.
    current: Option<(RuntimeVal, RuntimeVal)>,
    /// What follows it, the innermost values last.
    pending: Vec<Parts>,
}

enum Compared {
    Order(Ordering),
    /// The comparison needs the value of this thunk to continue.
    Demands(ResolvedThunk),
}

impl Comparison {
    fn run(&mut self, order: &ValueOrder<'_>) -> EvalRes<Compared> {
        loop {
            if let Some((lhs, rhs)) = &self.current {
                if let RuntimeVal::Thunk(thunk) = lhs {
                    return Ok(Compared::Demands(thunk.clone()));
                }
                if let RuntimeVal::Thunk(thunk) = rhs {
                    return Ok(Compared::Demands(thunk.clone()));
                }
                match compare_heads(lhs, rhs, order)? {
                    Heads::Order(Ordering::Equal) => {}
                    Heads::Order(ord) => return Ok(Compared::Order(ord)),
                    Heads::Same(parts) => self.pending.push(parts),
                }
                self.current = None;
            }
            let Some(parts) = self.pending.last_mut() else {
                return Ok(Compared::Order(Ordering::Equal));
            };
            let pair = match parts {
                Parts::Fields { lhs, rhs, next } => {
                    if let (Some(x), Some(y)) = (lhs.get(*next), rhs.get(*next)) {
                        let pair = (x.clone(), y.clone());
                        *next += 1;
                        // The last field of a value does not wait for its comparison.
                        if *next == lhs.len() && *next == rhs.len() {
                            self.pending.pop();
                        }
                        pair
                    } else {
                        let ord = lhs.len().cmp(&rhs.len());
                        if ord.is_ne() {
                            return Ok(Compared::Order(ord));
                        }
                        self.pending.pop();
                        continue;
                    }
                }
                Parts::Lists(lhs, rhs) => {
                    let (x, y) = match (list_uncons_step(lhs), list_uncons_step(rhs)) {
                        (Err(thunk), _) | (_, Err(thunk)) => return Ok(Compared::Demands(thunk)),
                        (Ok(x), Ok(y)) => (x, y),
                    };
                    match (x, y) {
                        (None, None) => {
                            self.pending.pop();
                            continue;
                        }
                        (None, Some(_)) => return Ok(Compared::Order(Ordering::Less)),
                        (Some(_), None) => return Ok(Compared::Order(Ordering::Greater)),
                        (Some((x, xs)), Some((y, ys))) => {
                            (*lhs, *rhs) = (xs, ys);
                            (x, y)
                        }
                    }
                }
            };
            order.meter.tick_pair()?;
            self.current = Some(pair);
        }
    }

    /// Takes the value of the thunk that the comparison demanded. The tail of a list keeps
    /// its own value.
    fn resume(&mut self, val: RuntimeVal) {
        if let Some((lhs, rhs)) = &mut self.current {
            if matches!(lhs, RuntimeVal::Thunk(_)) {
                *lhs = val;
            } else {
                *rhs = val;
            }
        }
    }
}

/// A comparison of the program, which evaluates the thunks that it reaches.
#[derive(Debug, Clone)]
pub(super) struct ProgramComparison {
    op: CompareOp,
    lhs: RuntimeVal,
    rhs: RuntimeVal,
    rest: Comparison,
    tail: bool,
    /// The range of the call in a test.
    range: Option<ByteRange>,
}

impl Machine<'_> {
    /// Compares two values with an operator or with a method of `Eq` or `Ord`.
    pub(super) fn compare(
        &mut self,
        op: CompareOp,
        lhs: RuntimeVal,
        rhs: RuntimeVal,
        tail: bool,
        range: Option<ByteRange>,
    ) -> EvalRes<Control> {
        let rest = Comparison {
            current: Some((lhs.clone(), rhs.clone())),
            pending: Vec::new(),
        };
        self.continue_comparison(Box::new(ProgramComparison {
            op,
            lhs,
            rhs,
            rest,
            tail,
            range,
        }))
    }

    pub(super) fn resume_comparison(
        &mut self,
        mut comparison: Box<ProgramComparison>,
        val: RuntimeVal,
    ) -> EvalRes<Control> {
        comparison.rest.resume(val);
        self.continue_comparison(comparison)
    }

    fn continue_comparison(&mut self, mut comparison: Box<ProgramComparison>) -> EvalRes<Control> {
        let compared = comparison.rest.run(&self.order).map_err(|mut diagnostic| {
            if let Some(range) = comparison.range {
                diagnostic.add_test_range(range);
            }
            diagnostic
        })?;
        match compared {
            Compared::Order(ord) => {
                let ProgramComparison {
                    op, lhs, rhs, tail, ..
                } = *comparison;
                Ok(Control::ApplyVal {
                    val: op.result(ord, lhs, rhs),
                    tail,
                })
            }
            Compared::Demands(thunk) => {
                self.kont.push(Frame::Compare(comparison));
                self.force_or_continue(RuntimeVal::Thunk(thunk), false)
            }
        }
    }
}

/// Compares two values inside a builtin, which does not evaluate thunks. The tail of a list
/// that is not evaluated yet is noted for the machine, which runs the builtin again.
pub(super) fn compare_vals(
    a: &RuntimeVal,
    b: &RuntimeVal,
    order: &ValueOrder<'_>,
) -> EvalRes<Ordering> {
    let parts = match compare_heads(a, b, order)? {
        Heads::Order(ord) => return Ok(ord),
        Heads::Same(parts) => parts,
    };
    let mut comparison = Comparison {
        current: None,
        pending: vec![parts],
    };
    match comparison.run(order)? {
        Compared::Order(ord) => Ok(ord),
        Compared::Demands(thunk) => {
            if comparison.current.is_none() {
                note_pending_lazy_list(thunk);
            }
            Err(not_comparable())
        }
    }
}

fn not_comparable() -> Box<crate::diagnostic::Diagnostic> {
    Machine::err("E02101", "values are not comparable")
}

/// The position of the constructor `ctor` in its type. A name that two modules give
/// different positions is only listed with the module (see [`unit`]).
fn ctor_rank(order: &BTreeMap<String, usize>, module: Option<&str>, ctor: &str) -> usize {
    order
        .get(ctor)
        .or_else(|| order.get(&unit::module_ctor_key(module, ctor)))
        .copied()
        .unwrap_or(0)
}

fn compare_heads(a: &RuntimeVal, b: &RuntimeVal, order: &ValueOrder<'_>) -> EvalRes<Heads> {
    if let (Some(na), Some(nb)) = (to_numeric(a), to_numeric(b)) {
        return Ok(Heads::Order(na.cmp(&nb)));
    }
    let ord = match (a, b) {
        (RuntimeVal::Unit, RuntimeVal::Unit) => Ordering::Equal,
        (RuntimeVal::Bool(x), RuntimeVal::Bool(y)) => x.cmp(y),
        (RuntimeVal::Char(x), RuntimeVal::Char(y)) => x.cmp(y),
        (RuntimeVal::String(x), RuntimeVal::String(y))
        | (RuntimeVal::Symbol(x), RuntimeVal::Symbol(y)) => x.cmp(y),
        (RuntimeVal::Bytes(x), RuntimeVal::Bytes(y))
        | (RuntimeVal::ByteString(x), RuntimeVal::ByteString(y)) => x.as_slice().cmp(y.as_slice()),
        (RuntimeVal::Text(x), RuntimeVal::Text(y)) => x.as_str().cmp(y.as_str()),
        (RuntimeVal::IntSetTree(x), RuntimeVal::IntSetTree(y)) => x.to_vec().cmp(&y.to_vec()),
        (RuntimeVal::GraphVal(x), RuntimeVal::GraphVal(y)) => {
            (x.bounds, &x.edge_list).cmp(&(y.bounds, &y.edge_list))
        }
        (
            RuntimeVal::HostOpaque {
                type_tag: t1,
                handle: h1,
            },
            RuntimeVal::HostOpaque {
                type_tag: t2,
                handle: h2,
            },
        ) if t1 == t2 => h1.cmp(h2),
        (RuntimeVal::MapTree(x), RuntimeVal::MapTree(y)) => {
            let entries = |tree: Vec<(RuntimeVal, RuntimeVal)>| {
                tree.into_iter().flat_map(|(k, v)| [k, v]).collect()
            };
            return Ok(Heads::fields(entries(x.to_vec()), entries(y.to_vec())));
        }
        (RuntimeVal::IntMapTree(x), RuntimeVal::IntMapTree(y)) => {
            let entries = |tree: Vec<(i64, RuntimeVal)>| {
                tree.into_iter()
                    .flat_map(|(k, v)| [RuntimeVal::Int(BigInt::from_i64(k)), v])
                    .collect()
            };
            return Ok(Heads::fields(entries(x.to_vec()), entries(y.to_vec())));
        }
        (RuntimeVal::SetTree(x), RuntimeVal::SetTree(y)) => {
            return Ok(Heads::fields(x.to_vec().into(), y.to_vec().into()));
        }
        (RuntimeVal::SeqTree(x), RuntimeVal::SeqTree(y)) => {
            return Ok(Heads::fields(x.to_vec().into(), y.to_vec().into()));
        }
        (RuntimeVal::ArrayVal(x), RuntimeVal::ArrayVal(y)) => {
            let parts = |array: &super::ArrayData| {
                [&array.lo, &array.hi]
                    .into_iter()
                    .chain(array.elems.iter())
                    .cloned()
                    .collect()
            };
            return Ok(Heads::fields(parts(x), parts(y)));
        }
        (RuntimeVal::DenseArrayVal(x), RuntimeVal::DenseArrayVal(y)) => {
            return Ok(Heads::fields(x.to_vec().into(), y.to_vec().into()));
        }
        (RuntimeVal::Tuple(x), RuntimeVal::Tuple(y)) if x.len() == y.len() => {
            return Ok(Heads::fields(x.clone(), y.clone()));
        }
        (RuntimeVal::List(x), RuntimeVal::List(y)) => {
            return Ok(Heads::Same(Parts::Lists(Rc::clone(x), Rc::clone(y))));
        }
        (RuntimeVal::Bytes(x), RuntimeVal::Data { type_name, .. }) if type_name == "Bytes" => {
            return compare_heads(&bytes_runtime_data(x), b, order);
        }
        (RuntimeVal::Data { type_name, .. }, RuntimeVal::Bytes(y)) if type_name == "Bytes" => {
            return compare_heads(a, &bytes_runtime_data(y), order);
        }
        (
            RuntimeVal::Data {
                type_name: t1,
                ctor_name: c1,
                type_module: m1,
                fields: f1,
                ..
            },
            RuntimeVal::Data {
                type_name: t2,
                ctor_name: c2,
                type_module: m2,
                fields: f2,
                ..
            },
        ) if t1 == t2 => {
            // `Down` of the standard library reverses the order.
            if t1 == "Down" && m1.is_none() && f1.len() == 1 && f2.len() == 1 {
                return Ok(Heads::fields(f2.clone(), f1.clone()));
            }
            let ord = if c1 == c2 {
                Ordering::Equal
            } else {
                ctor_rank(order.ctor_order, m1.as_deref(), c1).cmp(&ctor_rank(
                    order.ctor_order,
                    m2.as_deref(),
                    c2,
                ))
            };
            if ord.is_eq() {
                return Ok(Heads::fields(f1.clone(), f2.clone()));
            }
            ord
        }
        _ => return Err(not_comparable()),
    };
    Ok(Heads::Order(ord))
}
