//! The functions that compare the values of one type (Emet ADR 0147).
//!
//! Native and Wasm values do not carry their type, so each type that a program compares
//! gets a function for equality and a function for the order, which call the functions of the
//! types inside it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::mcore::{
    ComparedCtor, ComparedType, Comparisons, CoreAlt, CoreAltTag, CoreExpr, CoreFunc, CoreLit,
    OperandRepr, PrimOp, Purity, force_demanded_values, order_lit,
};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticCode, Span};
use crate::fixed_int::FixedTy;
use crate::instances::Evidence;
use crate::numeric::BigInt;
use crate::syntax::FloatWidth;
use crate::type_table::{HeadMatch, TypeId, TypeTable};

/// The most types whose functions one comparison needs.
const MAX_TYPES: usize = 256;

const CODE: DiagnosticCode = DiagnosticCode::from_static("E09008");
const CODE_RAT: DiagnosticCode = DiagnosticCode::from_static("E09002");

/// The order that the operators `op` on values with the representation `repr` give, as one of
/// the numbers that `order` makes.
fn with_order(
    repr: OperandRepr,
    op: &dyn Fn(PrimOp) -> CoreExpr,
    order: fn(i64) -> CoreExpr,
) -> CoreExpr {
    let rest = if matches!(repr, OperandRepr::Float(_)) {
        // The order is 1 when one of the numbers is NaN (Emet ADR 0146).
        if_(op(PrimOp::Eq), order(0), order(1))
    } else {
        if_(op(PrimOp::Gt), order(1), order(0))
    };
    if_(op(PrimOp::Lt), order(-1), rest)
}

/// A comparison of the values in it, whose types are not known, calls this function.
pub(super) const UNKNOWN: &str = "__unresolved_number_type";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CompareKind {
    /// The result is a `Bool`.
    Eq,
    /// The result is the 64-bit integer `-1`, `0`, or `1`.
    Ord,
    /// The position of the constructor of one value.
    Index,
}

/// How the values of a type are compared.
#[derive(Clone)]
enum Shape {
    /// By an operator on the values.
    Scalar(OperandRepr),
    /// By the bytes of a `String`, which is also the value of a `Symbol`.
    Text,
    /// By the builtin of this name.
    Builtin(&'static str),
    List(TypeId),
    Tuple(Vec<TypeId>),
    Data(Vec<Constructor>),
    /// No value of this type exists.
    Empty,
    /// The type is not known here. The program must not run this comparison.
    Unknown,
}

#[derive(Clone)]
struct Constructor {
    name: String,
    tag: u32,
    fields: Vec<TypeId>,
    /// Whether the order of the fields is reversed.
    is_down: bool,
}

/// Why a type cannot be compared.
enum Problem {
    Part(TypeId),
    TooMany,
}

pub(super) struct CompareFns {
    types: TypeTable,
    data: BTreeMap<String, Vec<ComparedCtor>>,
    names: BTreeMap<(TypeId, CompareKind), String>,
    pending: VecDeque<(TypeId, CompareKind)>,
    checked: BTreeSet<TypeId>,
    sites: BTreeMap<TypeId, Span>,
    next_id: usize,
    /// Whether a value inside another can be a thunk.
    has_thunks: bool,
}

fn var(name: &str) -> CoreExpr {
    CoreExpr::Var(name.to_owned())
}

fn bool_lit(b: bool) -> CoreExpr {
    CoreExpr::Lit(CoreLit::Bool(b))
}

fn raw(n: i64) -> CoreExpr {
    CoreExpr::Lit(CoreLit::Fixed {
        ty: FixedTy::INT64,
        value: BigInt::from_i64(n),
    })
}

fn prim(op: PrimOp, repr: OperandRepr, x: CoreExpr, y: CoreExpr) -> CoreExpr {
    CoreExpr::Prim {
        op,
        repr,
        args: vec![x, y],
    }
}

fn if_(cond: CoreExpr, then_br: CoreExpr, else_br: CoreExpr) -> CoreExpr {
    CoreExpr::If {
        cond: Box::new(cond),
        then_br: Box::new(then_br),
        else_br: Box::new(else_br),
    }
}

fn let_(name: String, value: CoreExpr, body: CoreExpr) -> CoreExpr {
    CoreExpr::Let {
        name,
        value: Box::new(value),
        body: Box::new(body),
        purity: Purity::TotalPure,
    }
}

fn call(func: &str, args: Vec<CoreExpr>, is_tail: bool) -> CoreExpr {
    CoreExpr::App {
        func: func.to_owned(),
        args,
        is_tail,
    }
}

fn case(scrutinee: &str, alts: Vec<CoreAlt>, default: Option<CoreExpr>) -> CoreExpr {
    CoreExpr::Case {
        scrutinee: Box::new(var(scrutinee)),
        alts,
        default: default.map(Box::new),
    }
}

const fn alt(pat: CoreAltTag, bindings: Vec<String>, body: CoreExpr) -> CoreAlt {
    CoreAlt {
        pat,
        bindings,
        body,
    }
}

impl Constructor {
    fn tag(&self) -> CoreAltTag {
        CoreAltTag::Ctor {
            ctor_name: self.name.clone(),
            tag: self.tag,
        }
    }
}

impl CompareFns {
    pub(super) fn new(comparisons: &Comparisons, has_thunks: bool) -> Self {
        Self {
            types: comparisons.types.clone(),
            data: comparisons.data.clone(),
            names: BTreeMap::new(),
            pending: VecDeque::new(),
            checked: BTreeSet::new(),
            sites: comparisons.sites.clone(),
            next_id: 0,
            has_thunks,
        }
    }

    /// The operator `op` on the values `x` and `y` of the type `ty`. The error says that a
    /// type in it cannot be compared.
    pub(super) fn operator(
        &mut self,
        op: PrimOp,
        ty: ComparedType,
        x: CoreExpr,
        y: CoreExpr,
    ) -> Result<CoreExpr, Box<Diagnostic>> {
        let ty = ty.0;
        self.check(ty)?;
        let (a, b) = (self.fresh("a"), self.fresh("b"));
        let body = match op {
            PrimOp::Eq => self.compare(CompareKind::Eq, ty, &a, &b, false),
            PrimOp::Ne => if_(
                self.compare(CompareKind::Eq, ty, &a, &b, false),
                bool_lit(false),
                bool_lit(true),
            ),
            PrimOp::Compare => {
                let order = self.fresh("order");
                let value = self.compare(CompareKind::Ord, ty, &a, &b, false);
                let_(order.clone(), value, int_order(&order))
            }
            _ => {
                let order = self.compare(CompareKind::Ord, ty, &a, &b, false);
                prim(op, OperandRepr::RAW, order, raw(0))
            }
        };
        Ok(let_(a, x, let_(b, y, body)))
    }

    /// `compare` on the values `x` and `y`, which the operators compare with `repr`.
    pub(super) fn scalar(&mut self, repr: OperandRepr, x: CoreExpr, y: CoreExpr) -> CoreExpr {
        let (a, b) = (self.fresh("a"), self.fresh("b"));
        let op = |op| prim(op, repr, var(&a), var(&b));
        let order = with_order(repr, &op, order_lit);
        let_(a.clone(), x, let_(b.clone(), y, order))
    }

    /// The functions that the comparisons so far need and that are not returned yet.
    pub(super) fn take_functions(&mut self) -> Vec<CoreFunc> {
        let mut funcs = Vec::new();
        while let Some((ty, kind)) = self.pending.pop_front() {
            let name = self.names[&(ty, kind)].clone();
            let body = self.body(ty, kind);
            let body = if self.has_thunks {
                force_demanded_values(body)
            } else {
                body
            };
            let mut params = vec!["x".to_owned()];
            if kind != CompareKind::Index {
                params.push("y".to_owned());
            }
            funcs.push(CoreFunc {
                name,
                is_pub: false,
                params,
                return_type: None,
                purity: Purity::PartialPure,
                body,
            });
        }
        funcs
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("_cmp_{prefix}_{}", self.next_id)
    }

    fn function(&mut self, ty: TypeId, kind: CompareKind) -> String {
        if let Some(name) = self.names.get(&(ty, kind)) {
            return name.clone();
        }
        let label = match kind {
            CompareKind::Eq => "eq",
            CompareKind::Ord => "ord",
            CompareKind::Index => "index",
        };
        let name = format!("__compare_{label}_{}", self.names.len());
        self.names.insert((ty, kind), name.clone());
        self.pending.push_back((ty, kind));
        name
    }

    /// Checks the types whose functions a comparison of `ty` needs.
    fn check(&mut self, ty: TypeId) -> Result<(), Box<Diagnostic>> {
        if self.checked.contains(&ty) {
            return Ok(());
        }
        let mut seen = BTreeSet::from([ty]);
        let mut queue = vec![ty];
        let mut functions = 0;
        while let Some(part) = queue.pop() {
            let fields = match self.shape(part) {
                None => return Err(self.problem(ty, &Problem::Part(part))),
                Some(Shape::List(elem)) => vec![elem],
                Some(Shape::Tuple(parts)) => parts,
                Some(Shape::Data(ctors)) => ctors.into_iter().flat_map(|c| c.fields).collect(),
                Some(_) => continue,
            };
            functions += 1;
            if functions > MAX_TYPES {
                return Err(self.problem(ty, &Problem::TooMany));
            }
            queue.extend(fields.into_iter().filter(|&field| seen.insert(field)));
        }
        self.checked.extend(seen);
        Ok(())
    }

    fn problem(&self, ty: TypeId, problem: &Problem) -> Box<Diagnostic> {
        let shown = self.types.show(ty);
        let span = self
            .sites
            .get(&ty)
            .cloned()
            .unwrap_or_else(|| Span::new("<mcore-ir>", 1, 1, ByteRange::new(0, 0)));
        Box::new(match problem {
            Problem::Part(part) if self.types.head_name(*part) == Some("Rat") => Diagnostic::error(
                CODE_RAT,
                span,
                format!("comparison of `{shown}` with rational numbers is not supported"),
            ),
            Problem::Part(part) => {
                let diagnostic = Diagnostic::error(
                    CODE,
                    span,
                    format!("cannot compare values of type `{shown}`"),
                );
                if *part == ty {
                    diagnostic
                } else {
                    let part = self.types.show(*part);
                    diagnostic.with_help(format!("it contains `{part}`, which has no comparison"))
                }
            }
            Problem::TooMany => Diagnostic::error(
                CODE,
                span,
                format!("cannot compare values of type `{shown}`"),
            )
            .with_help(format!(
                "the comparison needs functions for more than {MAX_TYPES} types"
            )),
        })
    }

    /// How the values of `ty` are compared. `None` when they cannot be.
    fn shape(&mut self, ty: TypeId) -> Option<Shape> {
        if self.types.is_hole(ty) {
            return Some(Shape::Empty);
        }
        let Some((name, args)) = self.types.parts(ty) else {
            return self.types.is_open(ty).then_some(Shape::Unknown);
        };
        let shape = match (name, args.as_slice()) {
            ("Int" | "Nat", []) => Shape::Scalar(OperandRepr::Exact),
            ("Char" | "Bool" | "Unit", []) => Shape::Scalar(OperandRepr::Other),
            ("String" | "Symbol", []) => Shape::Text,
            ("Text", []) => Shape::Builtin(TEXT_ORDER),
            ("ByteString" | "Bytes", []) => Shape::Builtin(BYTES_ORDER),
            ("List", &[elem]) => Shape::List(elem),
            (name, _) if name.starts_with("__Tuple") => Shape::Tuple(args),
            ("Float", []) if !self.data.contains_key(name) => {
                Shape::Scalar(OperandRepr::Float(FloatWidth::F32))
            }
            ("Double", []) if !self.data.contains_key(name) => {
                Shape::Scalar(OperandRepr::Float(FloatWidth::F64))
            }
            (name, _) => match FixedTy::from_name(name) {
                Some(ty) => Shape::Scalar(OperandRepr::Fixed {
                    ty,
                    nat: super::mcore::NatSide::None,
                }),
                None => {
                    let name = name.to_owned();
                    return self.data_shape(&name, ty);
                }
            },
        };
        Some(shape)
    }

    fn data_shape(&mut self, name: &str, ty: TypeId) -> Option<Shape> {
        let ctors = self.data.get(name)?;
        // The constructor `Down` of the standard library.
        let is_down = name == "Down" && ctors.iter().all(|ctor| ctor.meta.type_module.is_none());
        let mut constructors = Vec::with_capacity(ctors.len());
        for ctor in ctors {
            let mut types = Evidence::new();
            // No value of this type has the constructor of a GADT for another type.
            if self.types.match_head(ctor.result, ty, &mut types) == HeadMatch::No {
                continue;
            }
            let fields = ctor
                .fields
                .iter()
                .map(|&field| {
                    let field = self.types.substitute(field, &types);
                    self.types.hide_variables(field)
                })
                .collect();
            constructors.push(Constructor {
                name: ctor.meta.ctor_name.clone(),
                tag: ctor.meta.tag,
                fields,
                is_down,
            });
        }
        Some(Shape::Data(constructors))
    }

    /// A value that a builtin receives.
    fn value(&self, name: &str) -> CoreExpr {
        if self.has_thunks {
            CoreExpr::Force(Box::new(var(name)))
        } else {
            var(name)
        }
    }

    /// Compares the variables `x` and `y` of the checked type `ty`.
    fn compare(
        &mut self,
        kind: CompareKind,
        ty: TypeId,
        x: &str,
        y: &str,
        is_tail: bool,
    ) -> CoreExpr {
        let is_eq = kind == CompareKind::Eq;
        let with_zero = |order: CoreExpr| {
            if is_eq {
                prim(PrimOp::Eq, OperandRepr::RAW, order, raw(0))
            } else {
                order
            }
        };
        match self.shape(ty).unwrap_or(Shape::Unknown) {
            Shape::Scalar(repr) if is_eq => prim(PrimOp::Eq, repr, self.value(x), self.value(y)),
            Shape::Scalar(repr) => {
                let op = |op| prim(op, repr, self.value(x), self.value(y));
                with_order(repr, &op, raw)
            }
            Shape::Text if is_eq => call(STRING_EQ, vec![self.value(x), self.value(y)], false),
            Shape::Text => call(TEXT_ORDER, vec![self.value(x), self.value(y)], false),
            Shape::Builtin(name) => {
                with_zero(call(name, vec![self.value(x), self.value(y)], false))
            }
            Shape::Empty => CoreExpr::MatchFail,
            Shape::Unknown => call(UNKNOWN, vec![var(x), var(y)], false),
            Shape::List(_) | Shape::Tuple(_) | Shape::Data(_) => {
                let function = self.function(ty, kind);
                call(&function, vec![var(x), var(y)], is_tail)
            }
        }
    }

    fn body(&mut self, ty: TypeId, kind: CompareKind) -> CoreExpr {
        match self.shape(ty) {
            Some(Shape::List(elem)) => self.list(ty, elem, kind),
            Some(Shape::Tuple(parts)) => {
                let tag = || CoreAltTag::Tuple { arity: parts.len() };
                self.same_constructor(&tag, &parts, false, kind, None)
            }
            Some(Shape::Data(ctors)) => self.data(ty, &ctors, kind),
            _ => CoreExpr::MatchFail,
        }
    }

    fn list(&mut self, ty: TypeId, elem: TypeId, kind: CompareKind) -> CoreExpr {
        let is_eq = kind == CompareKind::Eq;
        let result = |eq: bool, order: i64| if is_eq { bool_lit(eq) } else { raw(order) };
        let tail = [(elem, false), (ty, false)];
        let xs = [self.fresh("x"), self.fresh("xs")];
        let ys = [self.fresh("y"), self.fresh("ys")];
        let both = self.fields(&tail, &xs, &ys, kind);
        case(
            "x",
            vec![
                alt(
                    CoreAltTag::ListNil,
                    Vec::new(),
                    case(
                        "y",
                        vec![
                            alt(CoreAltTag::ListNil, Vec::new(), result(true, 0)),
                            alt(
                                CoreAltTag::ListCons,
                                vec![self.fresh("y"), self.fresh("ys")],
                                result(false, -1),
                            ),
                        ],
                        None,
                    ),
                ),
                alt(
                    CoreAltTag::ListCons,
                    xs.to_vec(),
                    case(
                        "y",
                        vec![
                            alt(CoreAltTag::ListNil, Vec::new(), result(false, 1)),
                            alt(CoreAltTag::ListCons, ys.to_vec(), both),
                        ],
                        None,
                    ),
                ),
            ],
            None,
        )
    }

    fn data(&mut self, ty: TypeId, ctors: &[Constructor], kind: CompareKind) -> CoreExpr {
        if kind == CompareKind::Index {
            let alts = ctors
                .iter()
                .zip(0..)
                .map(|(ctor, i)| {
                    let bindings = ctor.fields.iter().map(|_| self.fresh("f")).collect();
                    alt(ctor.tag(), bindings, raw(i))
                })
                .collect();
            return case("x", alts, None);
        }
        if let [ctor] = ctors {
            return self.same_constructor(&|| ctor.tag(), &ctor.fields, ctor.is_down, kind, None);
        }
        if ctors.is_empty() {
            return CoreExpr::MatchFail;
        }
        let index = self.function(ty, CompareKind::Index);
        let index = |name: &str| call(&index, vec![var(name)], false);
        let less = |x: CoreExpr, y: CoreExpr| prim(PrimOp::Lt, OperandRepr::RAW, x, y);
        if ctors.iter().all(|ctor| ctor.fields.is_empty()) {
            let (i, j) = (self.fresh("i"), self.fresh("j"));
            let body = if kind == CompareKind::Eq {
                prim(PrimOp::Eq, OperandRepr::RAW, var(&i), var(&j))
            } else {
                if_(
                    less(var(&i), var(&j)),
                    raw(-1),
                    if_(less(var(&j), var(&i)), raw(1), raw(0)),
                )
            };
            return let_(i, index("x"), let_(j, index("y"), body));
        }
        let mut alts = Vec::with_capacity(ctors.len());
        for (ctor, i) in ctors.iter().zip(0..) {
            let other = if kind == CompareKind::Eq {
                bool_lit(false)
            } else {
                if_(less(raw(i), index("y")), raw(-1), raw(1))
            };
            let CoreExpr::Case { alts: inner, .. } = self.same_constructor(
                &|| ctor.tag(),
                &ctor.fields,
                ctor.is_down,
                kind,
                Some(other),
            ) else {
                continue;
            };
            alts.extend(inner);
        }
        case("x", alts, None)
    }

    /// Compares `x` and `y` when both have the constructor `tag`. `other` is the result when
    /// only `x` has it.
    fn same_constructor(
        &mut self,
        tag: &dyn Fn() -> CoreAltTag,
        fields: &[TypeId],
        is_down: bool,
        kind: CompareKind,
        other: Option<CoreExpr>,
    ) -> CoreExpr {
        let mut names =
            |prefix| -> Vec<String> { fields.iter().map(|_| self.fresh(prefix)).collect() };
        let (xs, ys) = (names("x"), names("y"));
        let swapped = is_down && kind == CompareKind::Ord;
        let fields: Vec<_> = fields.iter().map(|&ty| (ty, swapped)).collect();
        let body = self.fields(&fields, &xs, &ys, kind);
        let inner = case("y", vec![alt(tag(), ys, body)], other);
        case("x", vec![alt(tag(), xs, inner)], None)
    }

    /// Compares the fields from the first. The last comparison is in the tail position.
    fn fields(
        &mut self,
        fields: &[(TypeId, bool)],
        xs: &[String],
        ys: &[String],
        kind: CompareKind,
    ) -> CoreExpr {
        let is_eq = kind == CompareKind::Eq;
        let mut result: Option<CoreExpr> = None;
        for ((&(ty, swapped), x), y) in fields.iter().zip(xs).zip(ys).rev() {
            let (x, y) = if swapped { (y, x) } else { (x, y) };
            let order = self.compare(kind, ty, x, y, result.is_none());
            result = Some(match result {
                None => order,
                Some(rest) if is_eq => if_(order, rest, bool_lit(false)),
                Some(rest) => {
                    let name = self.fresh("order");
                    let is_equal = prim(PrimOp::Eq, OperandRepr::RAW, var(&name), raw(0));
                    let_(name.clone(), order, if_(is_equal, rest, var(&name)))
                }
            });
        }
        result.unwrap_or_else(|| if is_eq { bool_lit(true) } else { raw(0) })
    }
}

/// The equality of two `String`s. The conversion to `mcore-ir` replaces the call.
pub(super) const STRING_EQ: &str = "__compare_string_eq";
/// The order of two texts and of two byte strings, as raw integers. The methods of these
/// types return exact integers.
pub(super) const TEXT_ORDER: &str = "__compare_text_order";
pub(super) const BYTES_ORDER: &str = "__compare_bytes_order";

/// The `Int` for the 64-bit integer `order`.
fn int_order(order: &str) -> CoreExpr {
    let is = |op| prim(op, OperandRepr::RAW, var(order), raw(0));
    if_(
        is(PrimOp::Lt),
        order_lit(-1),
        if_(is(PrimOp::Gt), order_lit(1), order_lit(0)),
    )
}
