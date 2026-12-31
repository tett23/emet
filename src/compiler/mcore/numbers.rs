//! The representation of the numbers in `mCore` (Emet ADR 0144).
//!
//! The type checker records the type of each number operator. A function whose numbers have
//! the type of a type variable is lowered once for each representation that a reference to
//! it needs, together with the copies of the constrained functions.

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::diagnostic::{ByteRange, DiagnosticBag};
use crate::fixed_int::FixedTy;
use crate::floating::{self, Floating};
use crate::instances::Evidence;
use crate::numeric::BigInt;
use crate::syntax::{Expr, FloatWidth, FunEq, Spanned};
use crate::type_table::{TypeId, TypeTable};
use crate::typesys::Ty;
pub use crate::typesys::numbers::NatSide;
use crate::typesys::numbers::NumberSites;

use super::copies::{CopySource, Version};
use super::{CoreExpr, CoreFunc, CoreLit, FnLowerScope, LowerCtx, PrimOp, Purity, lower_function};

/// A type in [`super::Comparisons`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ComparedType(pub(crate) TypeId);

/// The representation of the operands of a primitive operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OperandRepr {
    /// `Int` and `Nat`.
    Exact,
    /// A fixed-width integer. The operand on the side `nat` is a `Nat`.
    Fixed {
        ty: FixedTy,
        nat: NatSide,
    },
    Rat,
    /// `Float` or `Double` (Emet ADR 0146).
    Float(FloatWidth),
    /// `Char`, `Bool`, `()`, and the operands of the operators that do not depend on a type.
    Other,
    /// Another type. A function for the type compares its values (Emet ADR 0147).
    Structural(ComparedType),
    /// The type is not known. The conversion to `mcore-ir` rejects it.
    Unresolved,
}

impl OperandRepr {
    /// A 64-bit integer that the compiler itself uses.
    pub(crate) const RAW: Self = Self::Fixed {
        ty: FixedTy::INT64,
        nat: NatSide::None,
    };

    /// The purity of `op` on these operands. Arithmetic stops when the result is too large.
    #[must_use]
    pub const fn purity(self, op: PrimOp) -> Purity {
        let stops = match op {
            PrimOp::Add | PrimOp::Sub | PrimOp::Mul => {
                !matches!(self, Self::Rat | Self::Float(_) | Self::Other)
            }
            PrimOp::Div => !matches!(self, Self::Float(_)),
            PrimOp::Neg => matches!(self, Self::Fixed { .. } | Self::Unresolved),
            // The comparison evaluates the values inside the operands.
            _ if op.compares() => matches!(self, Self::Structural(_)),
            _ => return op.purity(),
        };
        if stops {
            Purity::PartialPure
        } else {
            Purity::TotalPure
        }
    }
}

/// The builtin that converts an exact integer to `ty`, and stops when it does not fit.
const TO_FIXED: &str = "__to_fixed::";

/// The type of the result of a builtin that [`TO_FIXED`] starts.
pub(crate) fn to_fixed_target(name: &str) -> Option<FixedTy> {
    FixedTy::from_name(name.strip_prefix(TO_FIXED)?)
}

/// The method `canonical` for the integer type `ty`.
fn typed_name(canonical: &str, ty: &str) -> String {
    format!("{canonical}::{ty}")
}

/// The ending of the methods for `Rat`, which only the mSSA VM runs.
const FOR_RAT: &str = "::Rat";

/// The name of the function `name` in `mcore-ir` and in diagnostics.
pub(crate) fn without_rat(name: &str) -> &str {
    name.strip_suffix(FOR_RAT).unwrap_or(name)
}

/// The method and the fixed-width type that a call names. The type is `None` for `Int`.
pub(crate) fn split_typed_name(name: &str) -> Option<(&str, Option<FixedTy>)> {
    let (canonical, ty) = name.split_once("::")?;
    let ty = match ty {
        "Int" => None,
        _ => Some(FixedTy::from_name(ty)?),
    };
    Some((canonical, ty))
}

/// The local function that copies are made from.
pub(super) struct LocalBody {
    pub(super) eqs: Vec<FunEq>,
    pub(super) captures: Vec<String>,
    pub(super) scope: FnLowerScope,
}

/// The number that `expr` is, when it is a literal.
fn literal(expr: &Expr) -> Option<BigInt> {
    match expr {
        Expr::Nat(n) => Some(BigInt::from_nat(n.clone())),
        Expr::Neg(inner) => match &inner.node {
            Expr::Nat(n) => Some(BigInt::from_nat(n.clone()).negate()),
            _ => None,
        },
        _ => None,
    }
}

/// The value of the literal `expr` of a floating-point type. The sign of a negative number
/// belongs to it.
fn floating_literal(
    numbers: &NumberSites,
    expr: &Spanned<Expr>,
    repr: &dyn Fn(&Ty) -> OperandRepr,
) -> Option<Floating> {
    if let Some(ty) = numbers.literals.get(&expr.span) {
        return match repr(ty) {
            OperandRepr::Float(width) => floating::literal(width, &expr.node).ok(),
            _ => None,
        };
    }
    match &expr.node {
        Expr::Neg(inner) => floating_literal(numbers, inner, repr).map(Floating::negate),
        _ => None,
    }
}

impl LowerCtx {
    /// The representation of the numbers at `span`. Without the types of the type checker,
    /// as in the standard library, a number is an `Int`.
    pub(super) fn operand_repr(
        &self,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> OperandRepr {
        let Some(sites) = self.class_sites.get(&scope.module_id) else {
            return OperandRepr::Exact;
        };
        let Some(operand) = span.and_then(|span| sites.numbers.operands.get(&span)) else {
            return OperandRepr::Unresolved;
        };
        match self.ty_repr(&operand.ty, scope) {
            OperandRepr::Fixed { ty, .. } => OperandRepr::Fixed {
                ty,
                nat: operand.nat,
            },
            repr => repr,
        }
    }

    /// The base of the operator `**` at `span`, which is a `Rat` when its type is `Rat`,
    /// whatever the form of its value is (Emet ADR 0186). Only the mSSA VM runs the result.
    pub(super) fn power_base(
        &self,
        base: CoreExpr,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> CoreExpr {
        let is_rat = span
            .and_then(|span| {
                let sites = self.class_sites.get(&scope.module_id)?;
                sites.numbers.power_bases.get(&span)
            })
            .is_some_and(|ty| self.ty_repr(ty, scope) == OperandRepr::Rat);
        if !is_rat {
            return base;
        }
        CoreExpr::App {
            func: format!("Fractional.fromRational{FOR_RAT}"),
            args: vec![base],
            is_tail: false,
        }
    }

    /// The representation of the values that are compared at `span`.
    pub(super) fn comparison_repr(
        &mut self,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> OperandRepr {
        let repr = self.operand_repr(span, scope);
        let ty = span.and_then(|span| {
            let sites = self.class_sites.get(&scope.module_id)?;
            Some((span, sites.numbers.operands.get(&span)?.ty.clone()))
        });
        let (OperandRepr::Other, Some((span, ty))) = (repr, ty) else {
            return repr;
        };
        let types = self.copies.types_mut();
        let ty = types.intern(&ty);
        let ty = types.substitute(ty, &scope.evidence);
        self.structural_repr(ty, span, scope)
    }

    /// The representation of the values of the type `ty` for the comparison at `span`.
    pub(super) fn compared_repr(
        &mut self,
        ty: TypeId,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> OperandRepr {
        match (type_repr(self.copies.types(), ty), span) {
            (OperandRepr::Other, Some(span)) => self.structural_repr(ty, span, scope),
            (repr, _) => repr,
        }
    }

    fn structural_repr(
        &mut self,
        ty: TypeId,
        span: ByteRange,
        scope: &FnLowerScope,
    ) -> OperandRepr {
        let types = self.copies.types_mut();
        let ty = types.hide_variables(ty);
        if !is_structural(types, ty) {
            return OperandRepr::Other;
        }
        let at = (scope.module_id.clone(), span);
        self.compared.entry(ty).or_insert(at);
        OperandRepr::Structural(ComparedType(ty))
    }

    fn ty_repr(&self, ty: &Ty, scope: &FnLowerScope) -> OperandRepr {
        match ty.unlazy().strip_refined() {
            Ty::Nat | Ty::Int => OperandRepr::Exact,
            Ty::Rat => OperandRepr::Rat,
            Ty::Floating(width) => OperandRepr::Float(*width),
            Ty::Con(name) => named_repr(name),
            Ty::Var(name) | Ty::Skolem { name, .. } => scope
                .evidence
                .get(name)
                .map_or(OperandRepr::Unresolved, |&ty| {
                    type_repr(self.copies.types(), ty)
                }),
            Ty::Meta { .. } => OperandRepr::Unresolved,
            _ => OperandRepr::Other,
        }
    }

    /// The types of a reference, reduced to what the numbers depend on, so that types with
    /// one representation share a copy.
    pub(super) fn number_evidence<'t>(
        &mut self,
        (source, name): (&CopySource, &str),
        span: Option<ByteRange>,
        types: impl IntoIterator<Item = (&'t String, &'t Ty)>,
        scope: &FnLowerScope,
    ) -> Evidence {
        let mut evidence = Evidence::new();
        for (var, ty) in types {
            let ty = self.copies.types_mut().intern(ty);
            self.copies
                .add_number_flow(scope, (source, var), (name, span), ty);
            let ty = self.copies.types_mut().substitute(ty, &scope.evidence);
            evidence.insert(var.clone(), ty);
        }
        reduced(self.copies.types_mut(), &evidence)
    }

    /// The copy of the function `function` for the numbers of the reference at `span`.
    /// `None` when its numbers do not depend on the types of the reference.
    pub(super) fn number_copy(
        &mut self,
        function: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> Option<String> {
        let pending = self.open_fns.get(function)?;
        let arity = pending.eqs.first().map_or(0, |eq| eq.params.len());
        let name = pending.source_name.clone();
        let numbers = &self.class_sites.get(&pending.module_id)?.numbers;
        let types = span.and_then(|span| {
            let sites = self.class_sites.get(&scope.module_id)?;
            let mut types = sites.calls.get(&span)?.clone();
            types.retain(|var, _| numbers.depends_on(&name, var));
            Some(types)
        });
        let Some(types) = types else {
            // A function without a signature calls itself.
            return scope.current_copies.get(function).cloned();
        };
        let source = CopySource::Open(function.to_owned());
        let evidence = self.number_evidence((&source, &name), span, &types, scope);
        let at = (scope.module_id.clone(), span);
        let prefix = format!("{function}__at");
        Some(self.copy(source, &evidence, &prefix, arity, (at, scope)))
    }

    /// Adds the types of the type variables without a constraint that the numbers of the
    /// constrained function `function` depend on.
    pub(super) fn add_number_types(
        &mut self,
        function: &str,
        span: ByteRange,
        scope: &FnLowerScope,
        evidence: &mut Evidence,
    ) {
        let types = self.constrained_fns.get(function).and_then(|pending| {
            let sites = self.class_sites.get(&pending.module_id)?;
            let name = &pending.source_name;
            sites.numbers.is_open(name).then_some(())?;
            let calls = &self.class_sites.get(&scope.module_id)?.calls;
            let mut types = calls.get(&span)?.clone();
            types.retain(|var, _| {
                !evidence.contains_key(var) && sites.numbers.depends_on(name, var)
            });
            Some((name.clone(), types))
        });
        let Some((name, types)) = types else {
            return;
        };
        let source = CopySource::Function(function.to_owned());
        evidence.extend(self.number_evidence((&source, &name), Some(span), &types, scope));
    }

    /// The copy of the function `function` that the reference at `span` needs, with its
    /// number of parameters.
    pub(super) fn reference_copy(
        &mut self,
        function: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Option<(String, Option<usize>)> {
        let copy = self
            .constrained_call(function, span, scope, bag)
            .or_else(|| self.number_copy(function, span, scope))?;
        let arity = self.fn_arities.get(&copy).copied();
        Some((copy, arity))
    }

    /// The local function `lifted`, or its copy for the numbers of the reference at `span`.
    pub(super) fn local_function(
        &mut self,
        lifted: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> String {
        let types = span.and_then(|span| {
            let sites = self.class_sites.get(&scope.module_id)?;
            let mut types = sites.numbers.local_calls.get(&span)?.clone();
            types.retain(|var, _| sites.numbers.local_depends_on(var));
            Some(types)
        });
        let Some(types) = types else {
            return scope
                .current_copies
                .get(lifted)
                .map_or(lifted, String::as_str)
                .to_owned();
        };
        let source = CopySource::Local(lifted.to_owned());
        let name = types
            .keys()
            .find_map(|var| var.rsplit('.').nth(1))
            .unwrap_or(lifted);
        let evidence = self.number_evidence((&source, name), span, &types, scope);
        let arity = self.fn_arities.get(lifted).copied().unwrap_or(0);
        let at = (scope.module_id.clone(), span);
        self.copy(
            source,
            &evidence,
            &format!("{lifted}__at"),
            arity,
            (at, scope),
        )
    }

    /// Keeps the body of the local function `lifted` when a reference may need a copy.
    pub(super) fn add_local_body(
        &mut self,
        lifted: &str,
        eqs: &[FunEq],
        captures: &[String],
        scope: &FnLowerScope,
    ) {
        let has_copies = self
            .class_sites
            .get(&scope.module_id)
            .is_some_and(|sites| !sites.numbers.local_calls.is_empty());
        if has_copies {
            let body = LocalBody {
                eqs: eqs.to_vec(),
                captures: captures.to_vec(),
                scope: scope.clone(),
            };
            self.local_bodies.insert(lifted.to_owned(), Rc::new(body));
        }
    }

    pub(super) fn lower_local_copy(
        &mut self,
        lifted: &str,
        name: &str,
        version: Version,
        bag: &mut DiagnosticBag,
    ) -> Option<CoreFunc> {
        let body = self.local_bodies.get(lifted).cloned()?;
        let mut scope = body.scope.clone();
        scope.evidence.extend(version.evidence);
        scope.dicts.extend(version.dicts);
        scope.growth_of = None;
        scope
            .current_copies
            .insert(lifted.to_owned(), name.to_owned());
        let mut func = lower_function(self, name, false, None, &body.eqs, &scope, bag).ok()?;
        func.params.splice(0..0, body.captures.iter().cloned());
        Some(func)
    }

    /// The value of `expr` in the place of a fixed-width integer, when the type checker
    /// found it there.
    pub(super) fn lower_number(
        &mut self,
        expr: &Spanned<Expr>,
        scope: &FnLowerScope,
    ) -> Option<LoweredNumber> {
        let numbers = &self.class_sites.get(&scope.module_id)?.numbers;
        if let Some(ty) = numbers.literals.get(&expr.span)
            && !matches!(ty, Ty::Floating(_))
        {
            let ty = ty.clone();
            self.check_number_type("a number literal", &ty, Some(expr.span), scope);
        }
        let numbers = &self.class_sites.get(&scope.module_id)?.numbers;
        if let Some(literal) = floating_literal(numbers, expr, &|ty| self.ty_repr(ty, scope)) {
            return Some(LoweredNumber::Literal(CoreExpr::Lit(CoreLit::Floating(
                literal,
            ))));
        }
        let converted = numbers.nat_to_fixed.get(&expr.span).copied();
        let value = literal(&expr.node);
        let ty = match (converted, &value) {
            (Some(ty), _) => ty,
            // The sign belongs to the literal.
            (None, Some(_)) if matches!(expr.node, Expr::Neg(_)) => {
                let ty = &numbers.operands.get(&expr.span)?.ty;
                match self.ty_repr(ty, scope) {
                    OperandRepr::Fixed { ty, .. } => ty,
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(match value {
            Some(value) => LoweredNumber::Literal(CoreExpr::Lit(CoreLit::Fixed { ty, value })),
            None => LoweredNumber::Conversion(format!("{TO_FIXED}{ty}")),
        })
    }

    /// The function for `realToFrac` at `span` with a result of the type `width`, when the
    /// type of its argument needs no rational number.
    fn conversion_function(
        &self,
        width: FloatWidth,
        span: ByteRange,
        scope: &FnLowerScope,
    ) -> Option<String> {
        let numbers = &self.class_sites.get(&scope.module_id)?.numbers;
        match (self.ty_repr(numbers.converted.get(&span)?, scope), width) {
            (OperandRepr::Float(_), FloatWidth::F32) => Some("Float.double2Float".to_owned()),
            (OperandRepr::Float(_), FloatWidth::F64) => Some("Double.float2Double".to_owned()),
            (OperandRepr::Exact, _) => floating::method_name("Enum.toEnum", width),
            _ => None,
        }
    }

    /// The method of a number class at `span` for the type of the integers there.
    pub(super) fn typed_method(
        &mut self,
        canonical: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> Option<(String, usize)> {
        if canonical == "Fractional.realToFrac"
            && let Some(numbers) = self.class_sites.get(&scope.module_id).map(|s| &s.numbers)
            && let Some(ty) = numbers.converted.get(&span?).cloned()
        {
            // The conversion keeps NaN, which `toRational` in a dictionary does not have.
            self.check_number_type("`realToFrac`", &ty, span, scope);
        }
        let repr = self.operand_repr(span, scope);
        if let OperandRepr::Float(width) = repr
            && canonical == "Fractional.realToFrac"
            && let Some(name) = self.conversion_function(width, span?, scope)
        {
            return Some((name, 1));
        }
        if let Some(typed) = method_for(canonical, repr) {
            return Some(typed);
        }
        let is_division = matches!(
            canonical,
            "Integral.div" | "Integral.mod" | "Integral.quot" | "Integral.rem"
        );
        if !is_division || !self.class_sites.contains_key(&scope.module_id) {
            return None;
        }
        self.check_arithmetic(&format!("`{canonical}`"), span, scope);
        let ty = match self.operand_repr(span, scope) {
            OperandRepr::Exact => "Int".to_owned(),
            OperandRepr::Fixed { ty, .. } => ty.to_string(),
            _ => return None,
        };
        Some((typed_name(canonical, &ty), 2))
    }
}

/// The builtin for the method of a number class for the numbers `repr`, with its number of
/// parameters, when they have one of their own.
pub(super) fn method_for(canonical: &str, repr: OperandRepr) -> Option<(String, usize)> {
    match repr {
        OperandRepr::Float(width) => {
            let method = floating::method_name(canonical, width)?;
            let (_, op) = floating::function(&method)?;
            Some((method, op.arity()))
        }
        OperandRepr::Rat => matches!(
            canonical,
            "Fractional.recip" | "Fractional.fromRational" | "Fractional.realToFrac"
        )
        .then(|| (format!("{canonical}{FOR_RAT}"), 1)),
        _ => None,
    }
}

/// An expression in the place of a fixed-width integer.
pub(super) enum LoweredNumber {
    Literal(CoreExpr),
    /// The builtin that converts the value.
    Conversion(String),
}

pub(super) fn type_repr(types: &TypeTable, ty: TypeId) -> OperandRepr {
    match types.head_name(ty) {
        Some("Int" | "Nat") => OperandRepr::Exact,
        Some("Rat") => OperandRepr::Rat,
        Some(name) if let Some(width) = FloatWidth::from_name(name) => OperandRepr::Float(width),
        Some(name) => named_repr(name),
        None if types.is_open(ty) || types.has_given(ty) => OperandRepr::Unresolved,
        None => OperandRepr::Other,
    }
}

/// Whether the values of the type `ty`, which are no numbers, are compared by a function for
/// the type.
fn is_structural(types: &TypeTable, ty: TypeId) -> bool {
    !matches!(types.parts(ty), Some(("Char" | "Bool" | "Unit", _)))
}

/// The types `evidence`, each as one type of its representation.
pub(super) fn reduced(types: &mut TypeTable, evidence: &Evidence) -> Evidence {
    evidence
        .iter()
        .filter_map(|(var, &ty)| {
            if types.has_given(ty) {
                return Some((var.clone(), ty));
            }
            let ty = match type_repr(types, ty) {
                OperandRepr::Exact => Ty::Int,
                OperandRepr::Fixed { ty, .. } => Ty::Con(ty.to_string()),
                OperandRepr::Rat => Ty::Rat,
                OperandRepr::Other if is_structural(types, ty) => {
                    return Some((var.clone(), types.hide_variables(ty)));
                }
                OperandRepr::Other | OperandRepr::Structural(_) => Ty::Unit,
                OperandRepr::Float(width) => Ty::Floating(width),
                OperandRepr::Unresolved => return None,
            };
            Some((var.clone(), types.intern(&ty)))
        })
        .collect()
}

fn named_repr(name: &str) -> OperandRepr {
    FixedTy::from_name(name).map_or(OperandRepr::Other, |ty| OperandRepr::Fixed {
        ty,
        nat: NatSide::None,
    })
}

/// The functions without a class constraint whose numbers depend on their type variables.
pub(super) type OpenFns = BTreeMap<String, super::PendingTopFn>;
