//! High-level pure intermediate representation (`mCore`) for Emet.
//!
//! Represents typed A-Normal Form (ANF) with explicit `Join`/`Jump`
//! control-flow points, `TailApp` (`is_tail = true`), `LetThunk` for lazy
//! `where` bindings with cycle detection, and the 4-tier purity lattice
//! (`TotalPure` < `PartialPure` < `ReadOnlyEffect` < `MutOrHostEffect`).

pub(crate) mod appends;
mod comparisons;
mod copies;
mod dictionaries;
pub(crate) mod lazy;
mod numbers;
mod planned;
mod typeclassopedia;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::rc::Rc;

pub use self::comparisons::Comparisons;
pub(crate) use self::comparisons::{ComparedCtor, order_lit};
use self::copies::{BodyOrigin, Copies, CopySource, GivenVars};
use self::dictionaries::{Dictionaries, GivenDict};
pub(crate) use self::lazy::{force_demanded_values, has_lazy_thunks};
pub use self::numbers::{ComparedType, NatSide, OperandRepr};
use self::numbers::{LocalBody, LoweredNumber, OpenFns};
pub(crate) use self::numbers::{split_typed_name, to_fixed_target, without_rat};
use crate::comparison::{CompareKind, PlanId};
use crate::compiler::mcore_ir::{
    EffectKeyArgExpr, EffectKeyExpr, EffectKeyMatchExpr, LiteralIdentity, LiteralKind,
};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
pub use crate::effects::HandlerKind;
use crate::effects::{BUILTIN_HOST_OPS, BUILTIN_TEST_OPS, classify_handler_clause};
use crate::eval::CtorFields;
use crate::fixed_int::FixedTy;
use crate::floating::{self, Floating};
use crate::haskell_import::CompiledHaskellBundle;
use crate::instances::Evidence;
use crate::numeric::{BigInt, BigNat, BigRat};
use crate::syntax::TypeLit;
use crate::syntax::{
    BinOp, CtorKind, Decl, EqBody, Expr, FunEq, GuardCond, ImportTarget, Module, Multiplicity,
    Pattern, Spanned, TypeConstraint, TypeExpr, VisibilitySpec, WhereItem, declared_lazy_params,
};
use crate::type_table::TypeId;
use crate::typesys::Ty;
use crate::typesys::numbers::Signature;
use crate::typesys::{RecordSite, RecordTarget, ResolvedClassSites, bare_name};

/// Four-tier purity lattice governing DCE, speculation, and CSE safety.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Purity {
    TotalPure,
    PartialPure,
    ReadOnlyEffect,
    MutOrHostEffect,
}

impl Purity {
    /// Joins two purity levels using lattice least upper bound.
    #[must_use]
    pub const fn join(self, other: Self) -> Self {
        if (self as u8) >= (other as u8) {
            self
        } else {
            other
        }
    }

    /// Returns the display label for dumps.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TotalPure => "TotalPure",
            Self::PartialPure => "PartialPure",
            Self::ReadOnlyEffect => "ReadOnlyEffect",
            Self::MutOrHostEffect => "MutOrHostEffect",
        }
    }
}

/// Cycle detection mode for lazy `LetThunk` bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CycleMode {
    StrictCycleError,
    Blackhole,
    /// A `Blackhole` thunk whose cycle is reported with the text of the
    /// origin at this index of [`CoreProgram::origins`] (mimoid root ADR 0161,
    /// Emet ADR 0135).
    BlackholeAt(u32),
}

impl CycleMode {
    /// Whether the thunk detects a cycle at run time (`Blackhole` or
    /// `BlackholeAt`).
    #[must_use]
    pub const fn is_blackhole(self) -> bool {
        matches!(self, Self::Blackhole | Self::BlackholeAt(_))
    }
}

/// The binding a run-time cycle is reported for (Emet ADR 0135). `site` is the
/// binding's name and the source range of its right-hand side in the module
/// `module_id`; an origin without a site is an explicit `lazy` thunk outside
/// any 0-arity binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreOrigin {
    pub module_id: String,
    pub site: Option<(String, ByteRange)>,
    /// The text a compiled program writes to standard error when the cycle is
    /// detected. It names the binding, and holds its file and position once
    /// [`render_cyclic_origins`] has seen the source.
    pub message: String,
}

impl CoreOrigin {
    fn new(module_id: &str, site: Option<(String, ByteRange)>) -> Self {
        let message = format!("error[E04102]: {}\n", cyclic_origin_message(site.as_ref()));
        Self {
            module_id: module_id.to_owned(),
            site,
            message,
        }
    }
}

/// The message of the tree evaluator's `E04102` for the binding `site`.
fn cyclic_origin_message(site: Option<&(String, ByteRange)>) -> String {
    site.map_or_else(
        || "cyclic evaluation detected in `where` or `lazy` thunk".to_owned(),
        |(name, _)| {
            format!("cyclic evaluation detected: `{name}` is demanded while it is being evaluated")
        },
    )
}

/// Renders each origin of `program` as the `E04102` diagnostic of the tree
/// evaluator, with the file and position that `locate` gives for the
/// origin's module (Emet ADR 0135). `locate` returns the file label and the
/// source text; an origin it cannot locate keeps the message without a
/// position.
pub fn render_cyclic_origins(
    program: &mut CoreProgram,
    locate: &dyn Fn(&str) -> Option<(String, String)>,
) {
    for origin in &mut program.origins {
        let Some((_, range)) = &origin.site else {
            continue;
        };
        let Some((file, source)) = locate(&origin.module_id) else {
            continue;
        };
        if range.end > source.len() || range.start > range.end {
            continue;
        }
        let diag = Diagnostic::error(
            DiagnosticCode::from_static("E04102"),
            Span::from_source(&file, &source, range.start, range.end),
            cyclic_origin_message(origin.site.as_ref()),
        );
        let sources = crate::diagnostic::SourceMap::new().with(file, source);
        origin.message = crate::diagnostic::format_human(&[diag], &sources, false);
    }
}

/// Primitive operations in `mCore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Neg,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// `compare`. The result is the `Int` `-1`, `0`, or `1` (Emet ADR 0147).
    Compare,
    /// `++` on strings, or on operands whose type lowering does not know.
    Concat,
    /// `++` on lists (Emet ADR 0157).
    ListAppend,
    /// `++` on operands whose type is a type variable. A compiled program cannot run it
    /// (Emet ADR 0157).
    UndecidedAppend,
    Cons,
}

impl PrimOp {
    /// Returns the intrinsic purity of the primitive operator.
    #[must_use]
    pub const fn purity(self) -> Purity {
        match self {
            Self::Div | Self::Mod | Self::Pow => Purity::PartialPure,
            Self::Add
            | Self::Sub
            | Self::Mul
            | Self::Neg
            | Self::Eq
            | Self::Ne
            | Self::Lt
            | Self::Le
            | Self::Gt
            | Self::Ge
            | Self::Compare
            | Self::Concat
            | Self::ListAppend
            | Self::UndecidedAppend
            | Self::Cons => Purity::TotalPure,
        }
    }

    /// Whether the operator compares its operands.
    #[must_use]
    pub const fn compares(self) -> bool {
        matches!(
            self,
            Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge | Self::Compare
        )
    }

    /// Returns the textual symbol for IR dumps.
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Mod => "%",
            Self::Pow => "**",
            Self::Neg => "neg",
            Self::Eq => "==",
            Self::Ne => "/=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::Compare => "compare",
            Self::Concat | Self::ListAppend | Self::UndecidedAppend => "++",
            Self::Cons => ":",
        }
    }
}

impl fmt::Display for PrimOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.symbol())
    }
}

/// Literal values carried in `mCore`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CoreLit {
    Unit,
    Bool(bool),
    Nat(BigNat),
    Int(BigInt),
    Rat(BigRat),
    Floating(Floating),
    /// A value of the fixed-width type `ty`, in its range.
    Fixed {
        ty: FixedTy,
        value: BigInt,
    },
    Char(char),
    String(String),
    Symbol(String),
}

/// Pattern tag discriminant used in `mCore` `Case` alternatives.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CoreAltTag {
    Ctor { ctor_name: String, tag: u32 },
    Lit(CoreLit),
    Tuple { arity: usize },
    ListNil,
    ListCons,
}

/// One branch of a `CoreExpr::Case`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreAlt {
    pub pat: CoreAltTag,
    pub bindings: Vec<String>,
    pub body: CoreExpr,
}

/// One algebraic effect operation handler clause in `mCore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreHandler {
    pub effect: Option<String>,
    pub effect_match: Option<CoreEffectMatch>,
    pub op: String,
    pub params: Vec<String>,
    pub kind: HandlerKind,
    pub body: CoreExpr,
}

pub type CoreEffectKey = EffectKeyExpr<CoreExpr>;
pub type CoreEffectKeyArg = EffectKeyArgExpr<CoreExpr>;
pub type CoreEffectMatch = EffectKeyMatchExpr<CoreExpr>;

/// One recursive binding inside [`CoreExpr::LetRec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreRecBinding {
    pub name: String,
    pub cycle_mode: CycleMode,
    pub value: CoreExpr,
}

/// `mCore` expression AST (ANF + Join/Jump + TailApp + Purity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreExpr {
    Var(String),
    Lit(CoreLit),
    Erased,
    Let {
        name: String,
        value: Box<CoreExpr>,
        body: Box<CoreExpr>,
        purity: Purity,
    },
    LetThunk {
        name: String,
        cycle_mode: CycleMode,
        value: Box<CoreExpr>,
        body: Box<CoreExpr>,
    },
    LetRec {
        bindings: Vec<CoreRecBinding>,
        body: Box<CoreExpr>,
    },
    Force(Box<CoreExpr>),
    /// A structural record (Emet ADR 0149).
    RecordMake {
        /// The labels and the values, sorted by the label.
        fields: Vec<(String, CoreExpr)>,
    },
    RecordGet {
        record: Box<CoreExpr>,
        label: String,
    },
    /// A copy of the record in which `label` has a new value, or is added.
    RecordSet {
        record: Box<CoreExpr>,
        label: String,
        value: Box<CoreExpr>,
    },
    /// The record that `| rest` of a pattern binds.
    RecordRest {
        record: Box<CoreExpr>,
        /// The labels that the pattern matched, which the rest does not have.
        removed: Vec<String>,
    },
    Join {
        name: String,
        params: Vec<String>,
        body: Box<CoreExpr>,
        cont: Box<CoreExpr>,
    },
    Jump {
        name: String,
        args: Vec<CoreExpr>,
    },
    Prim {
        op: PrimOp,
        repr: OperandRepr,
        args: Vec<CoreExpr>,
    },
    MakeCon {
        type_name: String,
        type_module: Option<String>,
        tag: u32,
        ctor_name: String,
        field_names: Option<Vec<String>>,
        fields: Vec<CoreExpr>,
    },
    MakeTuple(Vec<CoreExpr>),
    MakeList(Vec<CoreExpr>),
    FieldGet {
        target: Box<CoreExpr>,
        field: String,
        /// The type whose constructors have the field, by its declared name, when the type
        /// checker recorded it (Emet ADR 0149).
        type_name: Option<String>,
    },
    Case {
        scrutinee: Box<CoreExpr>,
        alts: Vec<CoreAlt>,
        default: Option<Box<CoreExpr>>,
    },
    If {
        cond: Box<CoreExpr>,
        then_br: Box<CoreExpr>,
        else_br: Box<CoreExpr>,
    },
    App {
        func: String,
        args: Vec<CoreExpr>,
        is_tail: bool,
    },
    Closure {
        func: String,
        captures: Vec<CoreExpr>,
    },
    CallClosure {
        callee: Box<CoreExpr>,
        args: Vec<CoreExpr>,
        is_tail: bool,
    },
    Perform {
        effect: Option<String>,
        op: String,
        effect_key: Option<CoreEffectKey>,
        args: Vec<CoreExpr>,
    },
    MakeEffectWitness {
        arg: CoreEffectKeyArg,
    },
    Handle {
        body: Box<CoreExpr>,
        handlers: Vec<CoreHandler>,
        ret: Option<(String, Box<CoreExpr>)>,
    },
    Resume(Box<CoreExpr>),
    Assume {
        cond: Box<CoreExpr>,
        body: Box<CoreExpr>,
    },
    MatchFail,
}

impl CoreExpr {
    /// Computes the purity upper bound of this expression.
    #[must_use]
    pub fn purity(&self) -> Purity {
        match self {
            Self::Var(_) | Self::Lit(_) | Self::Erased => Purity::TotalPure,
            Self::MakeEffectWitness { arg } => {
                let mut purity = Purity::TotalPure;
                arg.visit_values(&mut |value| purity = purity.join(value.purity()));
                purity
            }
            Self::Let {
                value,
                body,
                purity,
                ..
            } => purity.join(value.purity()).join(body.purity()),
            Self::LetThunk { value, body, .. } => value.purity().join(body.purity()),
            Self::LetRec { bindings, body } => bindings
                .iter()
                .fold(body.purity(), |acc, b| acc.join(b.value.purity())),
            Self::Force(inner) => Purity::PartialPure.join(inner.purity()),
            Self::Join { body, cont, .. } => body.purity().join(cont.purity()),
            Self::Jump { args, .. } => args
                .iter()
                .fold(Purity::TotalPure, |acc, a| acc.join(a.purity())),
            Self::Prim { op, repr, args } => args
                .iter()
                .fold(repr.purity(*op), |acc, a| acc.join(a.purity())),
            Self::MakeCon { fields, .. } | Self::MakeTuple(fields) | Self::MakeList(fields) => {
                fields
                    .iter()
                    .fold(Purity::TotalPure, |acc, f| acc.join(f.purity()))
            }
            Self::FieldGet { target, .. } => Purity::PartialPure.join(target.purity()),
            Self::RecordMake { fields } => fields
                .iter()
                .fold(Purity::TotalPure, |acc, (_, f)| acc.join(f.purity())),
            Self::RecordGet { record, .. } => Purity::PartialPure.join(record.purity()),
            Self::RecordSet { record, value, .. } => Purity::PartialPure
                .join(record.purity())
                .join(value.purity()),
            Self::RecordRest { record, .. } => Purity::PartialPure.join(record.purity()),
            Self::Case {
                scrutinee,
                alts,
                default,
            } => {
                let mut p = scrutinee.purity();
                for alt in alts {
                    p = p.join(alt.body.purity());
                }
                if let Some(d) = default {
                    p = p.join(d.purity());
                }
                p
            }
            Self::If {
                cond,
                then_br,
                else_br,
            } => cond.purity().join(then_br.purity()).join(else_br.purity()),
            Self::App { args, .. } => args
                .iter()
                .fold(Purity::PartialPure, |acc, a| acc.join(a.purity())),
            Self::Closure { captures, .. } => captures
                .iter()
                .fold(Purity::TotalPure, |acc, c| acc.join(c.purity())),
            Self::CallClosure { callee, args, .. } => args
                .iter()
                .fold(Purity::PartialPure.join(callee.purity()), |acc, a| {
                    acc.join(a.purity())
                }),
            Self::Perform { args, .. } => args
                .iter()
                .fold(Purity::MutOrHostEffect, |acc, a| acc.join(a.purity())),
            Self::Handle {
                body,
                handlers,
                ret,
            } => {
                let mut p = Purity::ReadOnlyEffect.join(body.purity());
                for h in handlers {
                    p = p.join(h.body.purity());
                }
                if let Some((_, rb)) = ret {
                    p = p.join(rb.purity());
                }
                p
            }
            Self::Resume(inner) => Purity::MutOrHostEffect.join(inner.purity()),
            Self::Assume { cond, body } => {
                Purity::PartialPure.join(cond.purity()).join(body.purity())
            }
            Self::MatchFail => Purity::PartialPure,
        }
    }

    /// Structural node count used as a decreasing termination measure in formal proofs.
    #[must_use]
    pub fn size(&self) -> usize {
        match self {
            Self::Var(_) | Self::Lit(_) | Self::Erased | Self::MatchFail => 1,
            Self::MakeEffectWitness { arg } => {
                let mut size = 1;
                arg.visit_values(&mut |value| size += value.size());
                size
            }
            Self::Force(e)
            | Self::Resume(e)
            | Self::FieldGet { target: e, .. }
            | Self::RecordGet { record: e, .. }
            | Self::RecordRest { record: e, .. } => 1 + e.size(),
            Self::RecordMake { fields } => {
                1 + fields.iter().map(|(_, field)| field.size()).sum::<usize>()
            }
            Self::RecordSet { record, value, .. } => 1 + record.size() + value.size(),
            Self::Let { value, body, .. }
            | Self::LetThunk { value, body, .. }
            | Self::Assume { cond: value, body } => 1 + value.size() + body.size(),
            Self::LetRec { bindings, body } => {
                1 + bindings.iter().map(|b| b.value.size()).sum::<usize>() + body.size()
            }
            Self::Join { body, cont, .. } => 1 + body.size() + cont.size(),
            Self::Jump { args, .. }
            | Self::Prim { args, .. }
            | Self::MakeCon { fields: args, .. }
            | Self::MakeTuple(args)
            | Self::MakeList(args)
            | Self::App { args, .. }
            | Self::Closure { captures: args, .. }
            | Self::Perform { args, .. } => 1 + args.iter().map(Self::size).sum::<usize>(),
            Self::CallClosure { callee, args, .. } => {
                1 + callee.size() + args.iter().map(Self::size).sum::<usize>()
            }
            Self::If {
                cond,
                then_br,
                else_br,
            } => 1 + cond.size() + then_br.size() + else_br.size(),
            Self::Case {
                scrutinee,
                alts,
                default,
            } => {
                1 + scrutinee.size()
                    + alts.iter().map(|a| a.body.size()).sum::<usize>()
                    + default.as_ref().map_or(0, |d| d.size())
            }
            Self::Handle {
                body,
                handlers,
                ret,
            } => {
                1 + body.size()
                    + handlers.iter().map(|h| h.body.size()).sum::<usize>()
                    + ret.as_ref().map_or(0, |(_, r)| r.size())
            }
        }
    }
}

/// Constructor metadata registered in `mCore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtorMeta {
    pub type_name: String,
    pub type_module: Option<String>,
    pub ctor_name: String,
    pub tag: u32,
    pub order: usize,
    pub arity: usize,
    pub field_names: Option<Vec<String>>,
    pub fields: CtorFields,
}

/// Compiled top-level function in `mCore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreFunc {
    pub name: String,
    pub is_pub: bool,
    pub params: Vec<String>,
    pub return_type: Option<TypeExpr>,
    pub purity: Purity,
    pub body: CoreExpr,
}

/// Complete `mCore` program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreProgram {
    pub funcs: Vec<CoreFunc>,
    pub ctors: BTreeMap<String, CtorMeta>,
    /// Origins of the `BlackholeAt` thunks and of the CAFs (Emet ADR 0135).
    pub origins: Vec<CoreOrigin>,
    /// Top-level 0-arity bindings that are CAFs (Emet ADR 0134), by function
    /// name, with the index of their origin in `origins`.
    pub cafs: BTreeMap<String, u32>,
    /// The types of the operands of [`OperandRepr::Structural`].
    pub comparisons: Comparisons,
}

/// Optimization pass telemetry reported by `--stats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OptimizationStats {
    pub passes_run: usize,
    pub eliminated_dead_lets: usize,
    pub promoted_thunks: usize,
    pub folded_constants: usize,
    pub tail_calls_marked: usize,
}

const MAX_OPT_PASSES: usize = 4;

/// Result of lowering one or more Emet modules to `mCore`, including
/// type-class constraint metadata per function (`FrontendFunc.constraints`).
#[derive(Debug, Clone)]
pub struct LoweredPackage {
    pub program: CoreProgram,
    pub func_constraints: BTreeMap<String, Vec<String>>,
    pub compiled_haskell: CompiledHaskellBundle,
    /// The references to standard library functions in the user's modules
    /// (Emet ADR 0157).
    pub references: Vec<StdReference>,
    /// The types of the public functions with an integer in their type.
    pub(crate) exports: BTreeMap<String, Signature>,
}

/// A reference to a standard library function that the user wrote. The diagnostic of a
/// function that the target does not support points at it (Emet ADR 0157).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdReference {
    /// The lowered function that holds the reference.
    pub caller: String,
    /// The lowered name of the referenced function.
    pub callee: String,
    pub module_id: String,
    pub range: ByteRange,
    /// The file and position, once [`locate_std_references`] has seen the source.
    pub span: Option<Span>,
    /// The method of a standard class that the user wrote and the type whose instance it
    /// needs (Emet ADR 0156).
    pub method: Option<(String, String)>,
}

/// Gives each reference its file and position. `locate` returns the file label and the
/// source text of a module.
pub fn locate_std_references(
    references: &mut [StdReference],
    locate: &dyn Fn(&str) -> Option<(String, String)>,
) {
    let mut sources: BTreeMap<String, Option<(String, String)>> = BTreeMap::new();
    for reference in references {
        let source = sources
            .entry(reference.module_id.clone())
            .or_insert_with(|| locate(&reference.module_id));
        if let Some((file, text)) = source
            && reference.range.start <= reference.range.end
            && reference.range.end <= text.len()
        {
            reference.span = Some(Span::from_source(
                file.as_str(),
                text,
                reference.range.start,
                reference.range.end,
            ));
        }
    }
}

/// One module input passed to [`lower_modules_to_mcore`] in topological order.
#[derive(Debug, Clone)]
pub struct PackageModuleInput<'a> {
    pub module_id: String,
    pub is_entry: bool,
    pub module: &'a Module,
    pub imported_symbols: BTreeMap<String, String>,
    pub qualified_aliases: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
struct ClassMeta {
    method_order: Vec<String>,
    defaults: BTreeMap<String, Vec<FunEq>>,
}

#[derive(Debug, Clone)]
struct ClassMethodMeta {
    class_name: String,
    arity: usize,
    dispatch_arg_pos: Option<usize>,
}

#[derive(Debug, Clone)]
struct WhereFnInfo {
    lifted_name: String,
    own_arity: usize,
    captures: Vec<String>,
    /// The parameters declared `lazy` by a pattern (Emet ADR 0137).
    lazy_params: Vec<bool>,
}

#[derive(Debug, Clone)]
struct PendingInstance {
    inst_fn_name: String,
    type_key: String,
    eqs: Vec<FunEq>,
    module_id: String,
    module_renames: Rc<BTreeMap<String, String>>,
    qualified_aliases: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
struct PendingTopFn {
    core_name: String,
    source_name: String,
    is_pub: bool,
    full_sig: Option<TypeExpr>,
    eqs: Vec<FunEq>,
    constraints: Vec<TypeConstraint>,
    module_id: String,
    module_renames: Rc<BTreeMap<String, String>>,
    qualified_aliases: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
struct FnLowerScope {
    module_id: String,
    module_renames: Rc<BTreeMap<String, String>>,
    qualified_aliases: BTreeMap<String, String>,
    where_fns: BTreeMap<String, WhereFnInfo>,
    /// The variables in scope, which hide the functions of the same name.
    locals: BTreeSet<String>,
    var_types: BTreeMap<String, String>,
    var_type_exprs: BTreeMap<String, TypeExpr>,
    spec_type_map: BTreeMap<String, String>,
    dict_params: BTreeMap<String, String>,
    /// The dictionaries that this version receives (Emet ADR 0154).
    dicts: Vec<GivenDict>,
    /// Types instantiated for the constrained function's type variables in
    /// this specialisation (Emet ADR 0054).
    evidence: Evidence,
    /// The function has constraints but no evidence for them.
    without_evidence: bool,
    /// The function whose calls tell how its types grow, in the first version of its body
    /// that is lowered (Emet ADR 0154).
    growth_of: Option<Rc<CopySource>>,
    /// The functions whose copies are being lowered, with the names of these copies.
    current_copies: BTreeMap<String, String>,
    effect_witnesses: BTreeMap<String, u32>,
}

fn effect_arg(ty: &Ty, scope: &FnLowerScope) -> CoreEffectKeyArg {
    fn nominal(name: &str, args: Vec<CoreEffectKeyArg>) -> CoreEffectKeyArg {
        let (name, origin) = name.split_once('@').unwrap_or((name, "std"));
        let origin = if origin.is_empty() { "package" } else { origin };
        CoreEffectKeyArg::Type {
            origin: origin.to_owned(),
            name: name.to_owned(),
            args,
        }
    }
    fn literal(ty: &Ty) -> Option<LiteralIdentity> {
        match ty {
            Ty::IntLit(n) => Some(LiteralIdentity::Int(n.to_string())),
            Ty::Lit(TypeLit::Str(s)) => Some(LiteralIdentity::String(s.clone())),
            Ty::Lit(TypeLit::Char(c)) => Some(LiteralIdentity::Char(*c)),
            Ty::Lit(TypeLit::Symbol(s)) => Some(LiteralIdentity::Symbol(s.clone())),
            Ty::Lit(TypeLit::Rat(r)) => Some(r.to_integer().map_or_else(
                || LiteralIdentity::Rational(r.to_string()),
                |n| LiteralIdentity::Int(n.to_string()),
            )),
            _ => None,
        }
    }
    match ty {
        Ty::Var(name) => {
            if let Some(index) = scope.effect_witnesses.get(name) {
                CoreEffectKeyArg::EvidenceParam(*index)
            } else if scope.locals.contains(name) {
                let kind = match scope.var_types.get(name).map(String::as_str) {
                    Some("Int" | "Nat") => LiteralKind::Int,
                    Some("Rat") => LiteralKind::Rational,
                    Some("Char") => LiteralKind::Char,
                    Some("Symbol") => LiteralKind::Symbol,
                    _ => LiteralKind::String,
                };
                CoreEffectKeyArg::FromValue {
                    value: Box::new(CoreExpr::Var(name.clone())),
                    kind,
                }
            } else {
                CoreEffectKeyArg::Type {
                    origin: String::new(),
                    name: name.clone(),
                    args: vec![],
                }
            }
        }
        Ty::Skolem { name, .. } => scope.effect_witnesses.get(name).copied().map_or_else(
            || CoreEffectKeyArg::Type {
                origin: String::new(),
                name: name.clone(),
                args: vec![],
            },
            CoreEffectKeyArg::EvidenceParam,
        ),
        Ty::IntLit(n) => CoreEffectKeyArg::Literal(LiteralIdentity::Int(n.to_string())),
        Ty::Lit(TypeLit::Str(s)) => CoreEffectKeyArg::Literal(LiteralIdentity::String(s.clone())),
        Ty::Lit(TypeLit::Char(c)) => CoreEffectKeyArg::Literal(LiteralIdentity::Char(*c)),
        Ty::Lit(TypeLit::Rat(r)) => r.to_integer().map_or_else(
            || CoreEffectKeyArg::Literal(LiteralIdentity::Rational(r.to_string())),
            |integer| CoreEffectKeyArg::Literal(LiteralIdentity::Int(integer.to_string())),
        ),
        Ty::Lit(TypeLit::Symbol(s)) => {
            CoreEffectKeyArg::Literal(LiteralIdentity::Symbol(s.clone()))
        }
        Ty::App(_, _) => {
            let mut args = Vec::new();
            let mut head = ty;
            while let Ty::App(f, a) = head {
                args.push(effect_arg(a, scope));
                head = f;
            }
            args.reverse();
            nominal(&head.to_string(), args)
        }
        Ty::List(a) => CoreEffectKeyArg::Type {
            origin: "std".into(),
            name: "List".into(),
            args: vec![effect_arg(a, scope)],
        },
        Ty::Maybe(a) => CoreEffectKeyArg::Type {
            origin: "std".into(),
            name: "Maybe".into(),
            args: vec![effect_arg(a, scope)],
        },
        Ty::Tuple(xs) => xs
            .iter()
            .map(literal)
            .collect::<Option<Vec<_>>>()
            .map_or_else(
                || CoreEffectKeyArg::Type {
                    origin: "std".into(),
                    name: format!("Tuple{}", xs.len()),
                    args: xs.iter().map(|x| effect_arg(x, scope)).collect(),
                },
                |values| CoreEffectKeyArg::Literal(LiteralIdentity::Tuple(values)),
            ),
        _ => nominal(&ty.to_string(), vec![]),
    }
}

fn unresolved_effect_arg(ty: &Ty, scope: &FnLowerScope) -> bool {
    match ty {
        Ty::Var(name) => !scope.effect_witnesses.contains_key(name) && !scope.locals.contains(name),
        Ty::Skolem { name, .. } => !scope.effect_witnesses.contains_key(name),
        Ty::Meta { .. } => true,
        Ty::App(f, a) => unresolved_effect_arg(f, scope) || unresolved_effect_arg(a, scope),
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => {
            unresolved_effect_arg(a, scope)
        }
        Ty::Tuple(xs) => xs.iter().any(|x| unresolved_effect_arg(x, scope)),
        _ => false,
    }
}

fn effect_arg_vars(ty: &Ty, out: &mut BTreeSet<String>) {
    match ty {
        Ty::Var(name) | Ty::Skolem { name, .. } => {
            out.insert(name.clone());
        }
        Ty::App(f, a) => {
            effect_arg_vars(f, out);
            effect_arg_vars(a, out);
        }
        Ty::List(a) | Ty::Maybe(a) | Ty::Lazy(a) | Ty::Refined { base: a, .. } => {
            effect_arg_vars(a, out);
        }
        Ty::Tuple(xs) => {
            for x in xs {
                effect_arg_vars(x, out);
            }
        }
        _ => {}
    }
}

fn unresolved_effect_key(ty: &Ty, scope: &FnLowerScope) -> bool {
    match ty {
        Ty::App(f, a) => unresolved_effect_key(f, scope) || unresolved_effect_arg(a, scope),
        Ty::Con(_) => false,
        _ => true,
    }
}

fn effect_key_diagnostic(module: &str, span: ByteRange, ty: &Ty) -> Diagnostic {
    Diagnostic::error(
        DiagnosticCode::from_static("E09008"),
        Span::new(module, 1, 1, span),
        format!("effect type `{ty}` has an unresolved argument at the compilation boundary"),
    )
}

fn effect_key(ty: &Ty, scope: &FnLowerScope) -> Option<CoreEffectKey> {
    let mut args = Vec::new();
    let mut head = ty;
    while let Ty::App(f, a) = head {
        args.push(effect_arg(a, scope));
        head = f;
    }
    args.reverse();
    let Ty::Con(effect) = head else { return None };
    Some(CoreEffectKey {
        effect: bare_name(effect).to_owned(),
        args,
    })
}

fn effect_type_vars(ty: &TypeExpr) -> Vec<String> {
    fn collect_vars(ty: &TypeExpr, out: &mut BTreeSet<String>) {
        match ty {
            TypeExpr::Var(name) => {
                out.insert(name.clone());
            }
            TypeExpr::App(f, a) | TypeExpr::Arith { lhs: f, rhs: a, .. } => {
                collect_vars(&f.node, out);
                collect_vars(&a.node, out);
            }
            TypeExpr::Tuple(xs) => {
                for x in xs {
                    collect_vars(&x.node, out);
                }
            }
            _ => {}
        }
    }
    fn walk(ty: &TypeExpr, out: &mut BTreeSet<String>) {
        let row = match ty {
            TypeExpr::Fun {
                param, effect, ret, ..
            }
            | TypeExpr::DepFun {
                param, effect, ret, ..
            } => {
                walk(&param.node, out);
                walk(&ret.node, out);
                effect.as_ref()
            }
            TypeExpr::EffectAnnotated { effect, ty } => {
                walk(&ty.node, out);
                Some(effect)
            }
            TypeExpr::App(f, a) | TypeExpr::Arith { lhs: f, rhs: a, .. } => {
                walk(&f.node, out);
                walk(&a.node, out);
                None
            }
            TypeExpr::Tuple(xs) => {
                for x in xs {
                    walk(&x.node, out);
                }
                None
            }
            TypeExpr::Constrained { ty, .. }
            | TypeExpr::Forall { ty, .. }
            | TypeExpr::Refined { base: ty, .. }
            | TypeExpr::Lazy(ty) => {
                walk(&ty.node, out);
                None
            }
            _ => None,
        };
        if let Some(row) = row {
            for eff in &row.effects {
                collect_vars(&eff.node, out);
            }
        }
    }
    let mut vars = BTreeSet::new();
    walk(ty, &mut vars);
    vars.into_iter().collect()
}

impl FnLowerScope {
    /// Brings the variable `name` into scope, and hides what had this name.
    fn bind(&mut self, name: &str) {
        self.where_fns.remove(name);
        self.var_types.remove(name);
        self.var_type_exprs.remove(name);
        self.locals.insert(name.to_owned());
    }

    fn bind_pattern(&mut self, pat: &Pattern) {
        let mut vars = BTreeSet::new();
        collect_pat_vars_syntax(pat, &mut vars);
        for v in &vars {
            self.bind(v);
        }
    }

    /// Whether `name` is a variable or a `where` function, not a top-level name.
    fn is_local(&self, name: &str) -> bool {
        self.locals.contains(name) || self.where_fns.contains_key(name)
    }

    /// The function that the unqualified `name` refers to outside the local scope.
    fn global(&self, name: &str) -> String {
        self.module_renames
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_owned())
    }
}

struct LowerCtx {
    class_sites: BTreeMap<String, ResolvedClassSites>,
    base_ctors: &'static BTreeMap<String, CtorMeta>,
    ctors: BTreeMap<String, CtorMeta>,
    module_ctors: BTreeMap<(String, String), CtorMeta>,
    fn_arities: BTreeMap<String, usize>,
    fn_effect_vars: BTreeMap<String, Vec<String>>,
    fn_erased_params: BTreeMap<String, Vec<bool>>,
    /// The parameters of each top-level function declared `lazy`, by source
    /// position; only functions with at least one are listed (Emet ADR 0137).
    fn_lazy_params: BTreeMap<String, Vec<bool>>,
    fn_ret_types: BTreeMap<String, String>,
    base_op_to_effects: &'static BTreeMap<String, Vec<String>>,
    op_to_effects: BTreeMap<String, Vec<String>>,
    classes: BTreeMap<String, ClassMeta>,
    method_to_class: BTreeMap<String, ClassMethodMeta>,
    instance_methods: BTreeMap<(String, String, String), String>,
    constrained_fns: BTreeMap<String, PendingTopFn>,
    open_fns: OpenFns,
    /// The local functions, by the name of the function that each becomes.
    local_bodies: BTreeMap<String, Rc<LocalBody>>,
    copies: Copies,
    dictionaries: Dictionaries,
    func_constraints: BTreeMap<String, Vec<String>>,
    next_id: usize,
    extra_funcs: Vec<CoreFunc>,
    generated_typeclass_funcs: BTreeSet<String>,
    constructor_funcs: BTreeMap<(Option<String>, String), String>,
    /// The symbols of the Haskell functions, whose arguments are deferred (Emet ADR 0142).
    haskell_functions: BTreeSet<String>,
    /// The constructors of Haskell that each module imports, by module and name.
    haskell_ctors: BTreeMap<(String, String), CtorMeta>,
    /// Whether each field is strict, by `CtorMeta::ctor_name`.
    haskell_strict_fields: BTreeMap<String, Vec<bool>>,
    /// The module of the function being lowered.
    current_module: String,
    haskell_qualified_symbols: BTreeMap<(String, String), String>,
    haskell_ineligible_symbols: BTreeMap<(String, String), String>,
    /// The function being lowered, which names the lambdas it lifts (Emet ADR 0079).
    current_fn: String,
    /// Whether the program writes `lazy e`, whose thunk can then be any value
    /// that an operation demands (Emet ADR 0134).
    keeps_lazy_thunks: bool,
    /// Origins recorded while lowering (Emet ADR 0135).
    origins: Vec<CoreOrigin>,
    /// The CAFs found so far, by function name, with their origin.
    cafs: BTreeMap<String, u32>,
    /// The origin of the 0-arity binding whose right-hand side is being
    /// lowered, which an explicit `lazy` thunk in it reports.
    current_origin: Option<u32>,
    /// The origin without a site, shared by the other `lazy` thunks.
    generic_origin: Option<u32>,
    /// The constructors of the standard modules that the modules import, which a
    /// constructor of the user hides (Emet ADR 0157).
    std_ctors: BTreeMap<String, CtorMeta>,
    /// The types that the program compares by their structure, with the first position.
    compared: BTreeMap<TypeId, (String, ByteRange)>,
    /// The functions for the methods of `Eq` and `Ord` that are values, by method and type.
    comparison_functions: BTreeMap<(comparisons::Method, planned::Comparer), String>,
    /// What compares the values of each type that reaches a written instance.
    comparers: BTreeMap<PlanId, planned::Comparer>,
    /// The functions that change the newtypes in a value for `deriving via`.
    conversions: BTreeMap<(TypeId, TypeId), String>,
    append_sites: appends::AppendSites,
    references: Vec<StdReference>,
}

/// The constructors that the standard module `module` declares (Emet ADR 0157).
fn std_module_ctors(module: &str) -> Vec<CtorMeta> {
    let module = crate::stdlib::normalize_module_name(module);
    let mut out = Vec::new();
    for decl in crate::stdlib::parsed_stdlib_module(module)
        .into_iter()
        .flat_map(|m| &m.decls)
    {
        if let Decl::Data {
            name,
            params,
            ctors,
            ..
        } = &decl.node
        {
            for (order, ctor) in ctors.iter().enumerate() {
                let (arity, field_names) = ctor_arity_and_fields(&ctor.node.kind);
                out.push(CtorMeta {
                    type_name: name.clone(),
                    type_module: None,
                    ctor_name: ctor.node.name.clone(),
                    tag: u32::try_from(order).unwrap_or(u32::MAX),
                    order,
                    arity,
                    field_names,
                    fields: CtorFields::new(params, &ctor.node.kind),
                });
            }
        }
    }
    out
}

fn ctor_arity_and_fields(kind: &CtorKind) -> (usize, Option<Vec<String>>) {
    match kind {
        CtorKind::Positional(tys) => (tys.len(), None),
        CtorKind::Record(fields) => (
            fields.len(),
            Some(fields.iter().map(|f| f.node.name.clone()).collect()),
        ),
        CtorKind::Gadt(ty) => (count_gadt_arity(&ty.node), None),
    }
}

impl LowerCtx {
    fn effect_witness_args(
        &self,
        name: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
        bag: &mut DiagnosticBag,
    ) -> Vec<CoreExpr> {
        let Some(vars) = self.fn_effect_vars.get(name) else {
            return Vec::new();
        };
        let call_types = span.and_then(|site| {
            let sites = self.class_sites.get(&scope.module_id)?;
            sites
                .local_instances
                .get(&site)
                .or_else(|| sites.calls.get(&site))
        });
        vars.iter()
            .map(|var| {
                let ty = call_types
                    .and_then(|types| types.get(var))
                    .cloned()
                    .unwrap_or_else(|| Ty::Var(var.clone()));
                if unresolved_effect_arg(&ty, scope) {
                    bag.push(effect_key_diagnostic(
                        &scope.module_id,
                        span.unwrap_or(ByteRange::new(0, 0)),
                        &ty,
                    ));
                }
                CoreExpr::MakeEffectWitness {
                    arg: effect_arg(&ty, scope),
                }
            })
            .collect()
    }
    /// Records that the user refers to the function `callee` at `range`
    /// (Emet ADR 0157).
    fn record_reference(&mut self, callee: &str, range: Option<ByteRange>, scope: &FnLowerScope) {
        let method = self.copies.used_method(&scope.module_id, range);
        // The user's own functions hold their references themselves.
        let is_std = method.is_some()
            || callee == appends::UNDECIDED
            || callee.starts_with("__typeclass")
            || (callee.contains('.') && !callee.starts_with("__"));
        if is_std
            && !crate::standard_classes::is_module_key(&scope.module_id)
            && let Some(range) = range
            && !self.is_generated(&scope.module_id, range)
        {
            self.references.push(StdReference {
                caller: self.current_fn.clone(),
                callee: without_rat(callee).to_owned(),
                module_id: scope.module_id.clone(),
                range,
                span: None,
                method,
            });
        }
    }

    /// The constructor that `segs` names through its standard module, unless the name is
    /// an alias of another module (Emet ADR 0157).
    fn qualified_std_ctor(&self, segs: &[String], scope: &FnLowerScope) -> Option<CtorMeta> {
        let (name, module) = segs.split_last()?;
        if module.is_empty()
            || !name.starts_with(char::is_uppercase)
            || !crate::stdlib::is_std_module(module)
            || scope.qualified_aliases.contains_key(&module.join("::"))
        {
            return None;
        }
        let module = match module {
            [first, rest @ ..] if first == "std" && !rest.is_empty() => rest,
            _ => module,
        };
        std_module_ctors(&module.join("."))
            .into_iter()
            .find(|meta| meta.ctor_name == *name)
    }

    fn where_fn_name(
        &mut self,
        lifted: &str,
        span: Option<ByteRange>,
        scope: &FnLowerScope,
    ) -> String {
        let local = self.local_function(lifted, span, scope);
        let instance = span.and_then(|sp| {
            self.class_sites
                .get(&scope.module_id)?
                .local_instances
                .get(&sp)
        });
        let instance = instance.cloned();
        self.rename_function(local, |ctx, name| {
            ctx.append_sites.instance_name(name, instance.as_ref())
        })
    }

    fn push_origin(&mut self, module_id: &str, site: Option<(String, ByteRange)>) -> u32 {
        let id = u32::try_from(self.origins.len()).unwrap_or(u32::MAX);
        self.origins.push(CoreOrigin::new(module_id, site));
        id
    }

    /// The origin an explicit `lazy` thunk reports.
    fn lazy_origin(&mut self) -> u32 {
        if let Some(id) = self.current_origin {
            return id;
        }
        if let Some(id) = self.generic_origin {
            return id;
        }
        let id = self.push_origin("", None);
        self.generic_origin = Some(id);
        id
    }

    fn lower_ctor_application(
        &mut self,
        module_id: &str,
        name: &str,
        fields: Vec<CoreExpr>,
    ) -> CoreExpr {
        let Some(meta) = self.lookup_ctor(module_id, name).cloned() else {
            return CoreExpr::MakeCon {
                type_name: name.to_owned(),
                type_module: None,
                tag: 0,
                ctor_name: name.to_owned(),
                field_names: None,
                fields,
            };
        };
        self.apply_ctor(&meta, fields)
    }

    fn apply_ctor(&mut self, meta: &CtorMeta, fields: Vec<CoreExpr>) -> CoreExpr {
        let make_con = |fields| CoreExpr::MakeCon {
            type_name: meta.type_name.clone(),
            type_module: meta.type_module.clone(),
            tag: meta.tag,
            ctor_name: meta.ctor_name.clone(),
            field_names: meta.field_names.clone(),
            fields,
        };
        if fields.len() >= meta.arity {
            return make_con(fields);
        }
        let key = (meta.type_module.clone(), meta.ctor_name.clone());
        let func = if let Some(func) = self.constructor_funcs.get(&key) {
            func.clone()
        } else {
            let func = self.fresh("constructor");
            let params: Vec<String> = (0..meta.arity)
                .map(|index| format!("field{index}"))
                .collect();
            self.extra_funcs.push(CoreFunc {
                name: func.clone(),
                is_pub: false,
                body: make_con(params.iter().cloned().map(CoreExpr::Var).collect()),
                params,
                return_type: Some(TypeExpr::Con(meta.type_name.clone())),
                purity: Purity::TotalPure,
            });
            self.constructor_funcs.insert(key, func.clone());
            func
        };
        CoreExpr::Closure {
            func,
            captures: fields,
        }
    }

    /// What the type checker recorded for the operation on a record at `span` of the module
    /// being lowered (Emet ADR 0149).
    fn record_site(&self, span: Option<ByteRange>) -> Option<RecordSite> {
        self.class_sites
            .get(&self.current_module)?
            .records
            .get(&span?)
            .cloned()
    }

    fn get_ctor(&self, ctor_name: &str) -> Option<&CtorMeta> {
        self.ctors
            .get(ctor_name)
            .or_else(|| self.base_ctors.get(ctor_name))
            .or_else(|| self.std_ctors.get(ctor_name))
    }

    /// The constructor that a pattern of the function being lowered names.
    fn pattern_ctor(&self, ctor_name: &str) -> Option<&CtorMeta> {
        self.haskell_ctors
            .get(&(self.current_module.clone(), ctor_name.to_owned()))
            .or_else(|| self.get_ctor(ctor_name))
    }

    fn lookup_ctor(&self, module_id: &str, ctor_name: &str) -> Option<&CtorMeta> {
        let key = (module_id.to_owned(), ctor_name.to_owned());
        self.haskell_ctors
            .get(&key)
            .or_else(|| self.module_ctors.get(&key))
            .or_else(|| self.get_ctor(ctor_name))
    }

    fn get_op_effects(&self, op: &str) -> Option<&Vec<String>> {
        self.op_to_effects
            .get(op)
            .or_else(|| self.base_op_to_effects.get(op))
    }

    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!("_{prefix}_{id}")
    }
}

/// Type variables that the class constraints of a signature mention.
fn constraint_vars(constraints: &[TypeConstraint]) -> BTreeSet<&str> {
    fn collect<'a>(ty: &'a TypeExpr, out: &mut BTreeSet<&'a str>) {
        match ty {
            TypeExpr::Var(v) => {
                out.insert(v.as_str());
            }
            TypeExpr::App(f, a) => {
                collect(&f.node, out);
                collect(&a.node, out);
            }
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    for c in constraints {
        for a in &c.args {
            collect(&a.node, &mut out);
        }
    }
    out
}

/// Lowers a parsed and type-checked Emet [`Module`] into `mCore`.
pub fn lower_module_to_mcore(module: &Module) -> Result<CoreProgram, DiagnosticBag> {
    lower_module_to_mcore_with_meta(module).map(|p| p.program)
}

/// Lowers a single Emet [`Module`] into `mCore` along with constraint metadata.
pub fn lower_module_to_mcore_with_meta(module: &Module) -> Result<LoweredPackage, DiagnosticBag> {
    lower_module_to_mcore_for_lowering(module, None)
}

pub(crate) fn lower_module_to_mcore_for_lowering(
    module: &Module,
    class_sites: Option<ResolvedClassSites>,
) -> Result<LoweredPackage, DiagnosticBag> {
    let input = PackageModuleInput {
        module_id: String::new(),
        is_entry: true,
        module,
        imported_symbols: BTreeMap::new(),
        qualified_aliases: BTreeMap::new(),
    };
    lower_modules_to_mcore_for_lowering(
        &[input],
        class_sites.map(|sites| BTreeMap::from([(String::new(), sites)])),
    )
}

/// Lowers a topologically ordered slice of Emet modules into a single [`CoreProgram`].
///
/// Entry module `pub` functions (and `main`) preserve their original names,
/// while symbols in non-entry modules are prefixed with `__mod_<id>__<name>`
/// to prevent collisions across modules.
pub fn lower_modules_to_mcore(
    modules: &[PackageModuleInput<'_>],
) -> Result<LoweredPackage, DiagnosticBag> {
    lower_modules_to_mcore_for_lowering(modules, None)
}

pub(crate) fn lower_modules_to_mcore_for_lowering(
    modules: &[PackageModuleInput<'_>],
    class_sites: Option<BTreeMap<String, ResolvedClassSites>>,
) -> Result<LoweredPackage, DiagnosticBag> {
    lower_modules_to_mcore_internal(modules, class_sites, true, None)
}

pub(crate) fn lower_modules_to_mcore_with_haskell(
    modules: &[PackageModuleInput<'_>],
    class_sites: Option<BTreeMap<String, ResolvedClassSites>>,
    haskell_bundle: Option<&CompiledHaskellBundle>,
) -> Result<LoweredPackage, DiagnosticBag> {
    lower_modules_to_mcore_internal(modules, class_sites, true, haskell_bundle)
}

fn lower_modules_to_mcore_internal(
    modules: &[PackageModuleInput<'_>],
    class_sites: Option<BTreeMap<String, ResolvedClassSites>>,
    resolve_stdlib_refs: bool,
    haskell_bundle: Option<&CompiledHaskellBundle>,
) -> Result<LoweredPackage, DiagnosticBag> {
    let mut class_sites = class_sites.unwrap_or_default();
    let mut given = GivenVars::default();
    // Each attempt gives more type variables than the one before it, or bars more functions from
    // dictionaries (Emet ADR 0154).
    loop {
        match lower_modules_with(
            modules,
            (class_sites, given),
            resolve_stdlib_refs,
            haskell_bundle,
        )? {
            Lowered::Package(package) => return Ok(*package),
            Lowered::Again(sites, vars) => (class_sites, given) = (sites, vars),
        }
    }
}

/// The result of one attempt to lower a program.
enum Lowered {
    Package(Box<LoweredPackage>),
    /// Some type variables need dictionaries.
    Again(BTreeMap<String, ResolvedClassSites>, GivenVars),
}

fn lower_modules_with(
    modules: &[PackageModuleInput<'_>],
    (class_sites, given): (BTreeMap<String, ResolvedClassSites>, GivenVars),
    resolve_stdlib_refs: bool,
    haskell_bundle: Option<&CompiledHaskellBundle>,
) -> Result<Lowered, DiagnosticBag> {
    let copies = Copies::new(&class_sites, given);
    let mut ctx = LowerCtx {
        class_sites,
        base_ctors: default_ctors(),
        ctors: BTreeMap::new(),
        module_ctors: BTreeMap::new(),
        fn_arities: BTreeMap::new(),
        fn_effect_vars: BTreeMap::new(),
        fn_erased_params: BTreeMap::new(),
        fn_lazy_params: BTreeMap::new(),
        fn_ret_types: BTreeMap::new(),
        base_op_to_effects: default_op_to_effects(),
        op_to_effects: BTreeMap::new(),
        classes: BTreeMap::new(),
        method_to_class: BTreeMap::new(),
        instance_methods: BTreeMap::new(),
        constrained_fns: BTreeMap::new(),
        open_fns: BTreeMap::new(),
        local_bodies: BTreeMap::new(),
        copies,
        dictionaries: Dictionaries::default(),
        func_constraints: BTreeMap::new(),
        next_id: 0,
        extra_funcs: Vec::new(),
        generated_typeclass_funcs: BTreeSet::new(),
        constructor_funcs: BTreeMap::new(),
        haskell_functions: BTreeSet::new(),
        haskell_ctors: BTreeMap::new(),
        haskell_strict_fields: BTreeMap::new(),
        current_module: String::new(),
        haskell_qualified_symbols: BTreeMap::new(),
        haskell_ineligible_symbols: BTreeMap::new(),
        current_fn: String::new(),
        keeps_lazy_thunks: false,
        origins: Vec::new(),
        cafs: BTreeMap::new(),
        current_origin: None,
        generic_origin: None,
        std_ctors: BTreeMap::new(),
        compared: BTreeMap::new(),
        comparison_functions: BTreeMap::new(),
        comparers: BTreeMap::new(),
        conversions: BTreeMap::new(),
        append_sites: appends::AppendSites::default(),
        references: Vec::new(),
    };

    if let Some(bundle) = haskell_bundle {
        for dep in bundle.all_deps() {
            let dep_name = &dep.dep_name;
            for data in &dep.data_types {
                for ctor in &data.constructors {
                    ctx.haskell_strict_fields
                        .insert(ctor.hs_ctor_name.clone(), ctor.strict_fields.clone());
                    // The names of Haskell are qualified, so they do not collide with the
                    // constructors of Emet.
                    ctx.ctors
                        .entry(ctor.hs_ctor_name.clone())
                        .or_insert_with(|| CtorMeta {
                            type_name: data.qualified_name.clone(),
                            type_module: Some(dep_name.clone()),
                            ctor_name: ctor.hs_ctor_name.clone(),
                            tag: ctor.tag,
                            order: ctor.tag as usize,
                            arity: ctor.arity,
                            field_names: (!ctor.fields.is_empty()).then(|| ctor.fields.clone()),
                            fields: CtorFields::default(),
                        });
                }
            }
            for exp in &dep.exports {
                ctx.fn_arities
                    .entry(exp.wrapper_symbol.clone())
                    .or_insert(exp.arity);
                ctx.haskell_functions.insert(exp.wrapper_symbol.clone());
                ctx.haskell_qualified_symbols.insert(
                    (dep_name.clone(), exp.name.clone()),
                    exp.wrapper_symbol.clone(),
                );
            }
            for (sym, reason) in &dep.ineligible_exports {
                ctx.haskell_ineligible_symbols
                    .insert((dep_name.clone(), sym.clone()), reason.to_string());
            }
        }
    }

    ctx.add_standard_bodies();
    let mut bag = DiagnosticBag::new();
    let mut exports = BTreeMap::new();
    let mut pending_fns: Vec<PendingTopFn> = Vec::new();
    let mut pending_instances: Vec<PendingInstance> = Vec::new();

    for m_in in modules {
        let mut local_sigs: BTreeMap<String, (bool, TypeExpr)> = BTreeMap::new();
        let mut local_eqs: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
        let mut local_order: Vec<String> = Vec::new();
        let mut mod_renames = m_in.imported_symbols.clone();
        for (name, symbol) in &m_in.imported_symbols {
            if ctx.haskell_strict_fields.contains_key(symbol)
                && let Some(meta) = ctx.ctors.get(symbol)
            {
                ctx.haskell_ctors
                    .insert((m_in.module_id.clone(), name.clone()), meta.clone());
            }
        }
        for exp in crate::stdlib::prelude_exports() {
            mod_renames
                .entry(exp.name.to_owned())
                .or_insert_with(|| exp.canonical.to_owned());
            ctx.fn_arities
                .entry(exp.canonical.to_owned())
                .or_insert(exp.arity);
        }

        for decl in &m_in.module.decls {
            match &decl.node {
                Decl::Import {
                    target: ImportTarget::ModulePath(segs),
                    empty: false,
                    ..
                } => {
                    if segs.first().is_some_and(|s| s == "std") && segs.len() > 1 {
                        let mod_name = segs[1..].join(".");
                        let norm = crate::stdlib::normalize_module_name(&mod_name);
                        if norm == "Effect" {
                            for (op, eff) in [
                                ("ask", "Reader"),
                                ("get", "State"),
                                ("put", "State"),
                                ("tell", "Writer"),
                                ("throwError", "Except"),
                            ] {
                                let entry = ctx.op_to_effects.entry(op.to_owned()).or_default();
                                if !entry.iter().any(|e| e == eff) {
                                    entry.push(eff.to_owned());
                                }
                            }
                        }
                        for meta in std_module_ctors(&mod_name) {
                            ctx.std_ctors.entry(meta.ctor_name.clone()).or_insert(meta);
                        }
                        for exp in crate::stdlib::module_exports(&mod_name) {
                            mod_renames
                                .entry(exp.name.to_owned())
                                .or_insert_with(|| exp.canonical.to_owned());
                            ctx.fn_arities
                                .entry(exp.canonical.to_owned())
                                .or_insert(exp.arity);
                        }
                    }
                }
                Decl::Data {
                    name,
                    params,
                    ctors,
                    ..
                } => {
                    let type_module = if m_in.module_id.is_empty() {
                        Some("package".to_owned())
                    } else {
                        Some(m_in.module_id.clone())
                    };
                    for (tag_idx, ctor) in ctors.iter().enumerate() {
                        let (arity, field_names) = ctor_arity_and_fields(&ctor.node.kind);
                        let meta = CtorMeta {
                            type_name: name.clone(),
                            type_module: type_module.clone(),
                            ctor_name: ctor.node.name.clone(),
                            tag: u32::try_from(tag_idx).unwrap_or(u32::MAX),
                            order: tag_idx,
                            arity,
                            field_names,
                            fields: CtorFields::new(params, &ctor.node.kind),
                        };
                        ctx.module_ctors.insert(
                            (m_in.module_id.clone(), ctor.node.name.clone()),
                            meta.clone(),
                        );
                        ctx.ctors.insert(ctor.node.name.clone(), meta);
                    }
                }
                Decl::Effect { name, ops, .. } => {
                    for op_sig in ops {
                        if !ctx.op_to_effects.contains_key(&op_sig.node.name)
                            && let Some(base_effs) = ctx.base_op_to_effects.get(&op_sig.node.name)
                        {
                            ctx.op_to_effects
                                .insert(op_sig.node.name.clone(), base_effs.clone());
                        }
                        let entry = ctx
                            .op_to_effects
                            .entry(op_sig.node.name.clone())
                            .or_default();
                        if !entry.contains(name) {
                            entry.push(name.clone());
                        }
                    }
                }
                Decl::Class {
                    name,
                    params,
                    methods,
                    defaults,
                    ..
                } => {
                    let class_param_names: Vec<String> =
                        params.iter().map(|p| p.name.clone()).collect();
                    let mut method_order = Vec::with_capacity(methods.len());
                    for m in methods {
                        let arity = count_type_arrows(&m.node.ty.node);
                        let dispatch_arg_pos =
                            find_class_param_arg_pos(&m.node.ty.node, &class_param_names);
                        method_order.push(m.node.name.clone());
                        ctx.method_to_class.insert(
                            m.node.name.clone(),
                            ClassMethodMeta {
                                class_name: name.clone(),
                                arity,
                                dispatch_arg_pos,
                            },
                        );
                    }
                    let mut default_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
                    for d in defaults {
                        default_groups
                            .entry(d.node.name.clone())
                            .or_default()
                            .push(d.node.clone());
                    }
                    let dict_ctor = format!("__Dict_{name}");
                    ctx.ctors.insert(
                        dict_ctor.clone(),
                        CtorMeta {
                            type_name: dict_ctor.clone(),
                            type_module: None,
                            ctor_name: dict_ctor,
                            tag: 0,
                            order: 0,
                            arity: method_order.len(),
                            field_names: Some(method_order.clone()),
                            fields: CtorFields::default(),
                        },
                    );
                    ctx.classes.insert(
                        name.clone(),
                        ClassMeta {
                            method_order,
                            defaults: default_groups,
                        },
                    );
                }
                Decl::TypeSig { name, ty, vis, .. } => {
                    let is_pub = !matches!(vis, VisibilitySpec::Private);
                    local_sigs.insert(name.clone(), (is_pub, ty.node.clone()));
                }
                Decl::FunEq(eq) => {
                    if !local_eqs.contains_key(&eq.name) {
                        local_order.push(eq.name.clone());
                    }
                    local_eqs
                        .entry(eq.name.clone())
                        .or_default()
                        .push(eq.clone());
                }
                _ => {}
            }
        }

        // Compute mangled names for local functions in this module. A local
        // definition takes precedence over a Prelude or imported name of the
        // same name, even when its mangled name equals the source name
        // (Emet ADR 0136).
        for name in &local_order {
            let core_name = mangle_module_symbol(&m_in.module_id, m_in.is_entry, name);
            mod_renames.insert(name.clone(), core_name.clone());
            if let Some(eqs) = local_eqs.get(name)
                && let Some(first) = eqs.first()
            {
                ctx.fn_arities.insert(core_name.clone(), first.params.len());
                let lazy = declared_lazy_params(eqs, local_sigs.get(name).map(|(_, ty)| ty));
                if lazy.contains(&true) {
                    ctx.fn_lazy_params.insert(core_name.clone(), lazy);
                }
            }
            if let Some((_, sig)) = local_sigs.get(name) {
                let arity = local_eqs
                    .get(name)
                    .and_then(|eqs| eqs.first())
                    .map_or(0, |e| e.params.len());
                let erased = extract_erased_params(sig);
                if erased.iter().any(|&e| e) {
                    let runtime_arity = (0..arity)
                        .filter(|i| !erased.get(*i).copied().unwrap_or(false))
                        .count();
                    ctx.fn_arities.insert(core_name.clone(), runtime_arity);
                    ctx.fn_erased_params.insert(core_name.clone(), erased);
                }
                let ret = return_type_after_arity(sig, arity);
                if let Some(head) = type_expr_head_name(&ret) {
                    ctx.fn_ret_types.insert(core_name, head);
                }
            }
        }
        // Each function keeps these names, so they are shared.
        let mod_renames = Rc::new(mod_renames);

        // Collect instances using this module's renames.
        let derived = ctx
            .class_sites
            .get(&m_in.module_id)
            .map(|sites| sites.declared.derived.clone())
            .unwrap_or_default();
        for decl in m_in.module.decls.iter().chain(&derived) {
            if let Decl::Class {
                params,
                methods,
                defaults,
                ..
            } = &decl.node
            {
                ctx.add_default_bodies(
                    decl.span,
                    params,
                    methods,
                    defaults,
                    &BodyOrigin::new(m_in, &mod_renames),
                );
            }
            if let Decl::Instance {
                constraints,
                class_name,
                args,
                methods,
                ..
            } = &decl.node
            {
                let type_key = args
                    .first()
                    .and_then(|a| type_expr_head_name(&a.node))
                    .unwrap_or_else(|| "Unknown".to_owned());
                let mut inst_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
                for m in methods {
                    inst_groups
                        .entry(m.node.name.clone())
                        .or_default()
                        .push(m.node.clone());
                }
                let declared = ctx.declared_instance(&m_in.module_id, decl.span);
                // The methods of an instance with a context are copied where they are used
                // (Emet ADR 0155).
                let copied = declared.as_ref().is_some_and(|instance| instance.is_copied)
                    || (declared.is_none()
                        && !ctx.class_sites.is_empty()
                        && !constraints.is_empty()
                        && !ctx.classes.contains_key(class_name));
                for (mname, meqs) in inst_groups {
                    let mut inst_fn_name = format!("__inst_{class_name}_{type_key}_{mname}");
                    if ctx.fn_arities.contains_key(&inst_fn_name) {
                        inst_fn_name = ctx.fresh(&inst_fn_name);
                    }
                    if let Some(instance) = &declared {
                        ctx.copies.add_method(
                            instance.id.clone(),
                            &inst_fn_name,
                            &mname,
                            &meqs,
                            &BodyOrigin::new(m_in, &mod_renames),
                        );
                    }
                    if copied
                        || declared
                            .as_ref()
                            .is_some_and(|instance| instance.with_own_vars.contains(&mname))
                    {
                        continue;
                    }
                    let arity = meqs.first().map_or(0, |e| e.params.len());
                    ctx.fn_arities.insert(inst_fn_name.clone(), arity);
                    ctx.instance_methods.insert(
                        (class_name.clone(), type_key.clone(), mname),
                        inst_fn_name.clone(),
                    );
                    pending_instances.push(PendingInstance {
                        inst_fn_name,
                        type_key: type_key.clone(),
                        eqs: meqs,
                        module_id: m_in.module_id.clone(),
                        module_renames: Rc::clone(&mod_renames),
                        qualified_aliases: m_in.qualified_aliases.clone(),
                    });
                }
                // Fill defaults for unimplemented methods in this instance.
                if declared.is_none()
                    && let Some(cmeta) = ctx.classes.get(class_name).cloned()
                {
                    for mname in &cmeta.method_order {
                        if !ctx.instance_methods.contains_key(&(
                            class_name.clone(),
                            type_key.clone(),
                            mname.clone(),
                        )) && let Some(def_eqs) = cmeta.defaults.get(mname)
                        {
                            let inst_fn_name = format!("__inst_{class_name}_{type_key}_{mname}");
                            let arity = def_eqs.first().map_or(0, |e| e.params.len());
                            ctx.fn_arities.insert(inst_fn_name.clone(), arity);
                            ctx.instance_methods.insert(
                                (class_name.clone(), type_key.clone(), mname.clone()),
                                inst_fn_name.clone(),
                            );
                            pending_instances.push(PendingInstance {
                                inst_fn_name,
                                type_key: type_key.clone(),
                                eqs: def_eqs.clone(),
                                module_id: m_in.module_id.clone(),
                                module_renames: Rc::clone(&mod_renames),
                                qualified_aliases: m_in.qualified_aliases.clone(),
                            });
                        }
                    }
                }
            }
        }

        for name in local_order {
            let Some(eqs) = local_eqs.get(&name) else {
                continue;
            };
            let (sig_pub, full_sig) = local_sigs
                .get(&name)
                .map_or((false, None), |(p, t)| (*p, Some(t.clone())));
            let is_pub = m_in.is_entry && (sig_pub || name == "main");
            let core_name = mangle_module_symbol(&m_in.module_id, m_in.is_entry, &name);
            let constraints = full_sig
                .as_ref()
                .map(extract_type_constraints)
                .unwrap_or_default();
            let vars = ctx
                .class_sites
                .get(&m_in.module_id)
                .and_then(|sites| sites.function_effect_vars.get(&name))
                .cloned()
                .or_else(|| full_sig.as_ref().map(effect_type_vars))
                .unwrap_or_default();
            if !vars.is_empty() {
                ctx.fn_effect_vars.insert(core_name.clone(), vars);
            }

            let pfn = PendingTopFn {
                core_name: core_name.clone(),
                source_name: name,
                is_pub,
                full_sig,
                eqs: eqs.clone(),
                constraints: constraints.clone(),
                module_id: m_in.module_id.clone(),
                module_renames: Rc::clone(&mod_renames),
                qualified_aliases: m_in.qualified_aliases.clone(),
            };
            if !constraints.is_empty() {
                ctx.constrained_fns.insert(core_name.clone(), pfn.clone());
                let labels: Vec<String> = constraints.iter().map(format_constraint_label).collect();
                ctx.func_constraints.insert(core_name, labels);
            } else if ctx
                .class_sites
                .get(&pfn.module_id)
                .is_some_and(|sites| sites.numbers.is_open(&pfn.source_name))
            {
                ctx.open_fns.insert(core_name, pfn.clone());
            }
            if pfn.is_pub
                && let Some(sites) = ctx.class_sites.get(&pfn.module_id)
                && let Some(signature) = sites.numbers.signatures.get(&pfn.source_name)
            {
                exports.insert(pfn.core_name.clone(), signature.clone());
            }
            pending_fns.push(pfn);
        }
    }

    let mut funcs = Vec::new();
    for inst in pending_instances {
        let mut spec_type_map = BTreeMap::new();
        spec_type_map.insert("a".to_owned(), inst.type_key);
        let scope = FnLowerScope {
            module_id: inst.module_id,
            module_renames: inst.module_renames,
            qualified_aliases: inst.qualified_aliases,
            where_fns: BTreeMap::new(),
            locals: BTreeSet::new(),
            var_types: BTreeMap::new(),
            var_type_exprs: BTreeMap::new(),
            spec_type_map,
            dict_params: BTreeMap::new(),
            dicts: Vec::new(),
            evidence: Evidence::new(),
            without_evidence: false,
            growth_of: None,
            current_copies: BTreeMap::new(),
            effect_witnesses: BTreeMap::new(),
        };
        let func = lower_function(
            &mut ctx,
            &inst.inst_fn_name,
            false,
            None,
            &inst.eqs,
            &scope,
            &mut bag,
        )?;
        funcs.push(func);
    }

    for pfn in pending_fns {
        ctx.current_origin = None;
        let arity = pfn.eqs.first().map_or(0, |e| e.params.len());
        let return_type = pfn
            .full_sig
            .as_ref()
            .map(|t| return_type_after_arity(t, arity));
        let mut var_types = BTreeMap::new();
        let mut var_type_exprs = BTreeMap::new();
        if let Some(sig) = &pfn.full_sig {
            let empty_map = BTreeMap::new();
            for (idx, ty_opt) in collect_param_type_heads(sig, arity, &empty_map)
                .into_iter()
                .enumerate()
            {
                if let Some(t) = ty_opt {
                    var_types.insert(format!("_arg_{idx}"), t);
                }
            }
            for (idx, ty_opt) in collect_param_type_exprs(sig, arity).into_iter().enumerate() {
                if let Some(t) = ty_opt {
                    var_type_exprs.insert(format!("_arg_{idx}"), t);
                }
            }
        }

        if pfn.constraints.is_empty() {
            // A polymorphic effect witness belongs to Emet's internal calling convention.
            // The source-level `pub` scheme remains available to Emet importers.
            let runtime_pub = pfn.is_pub && !ctx.fn_effect_vars.contains_key(&pfn.core_name);
            // A top-level 0-arity binding of a plain value type is a CAF
            // (Emet ADR 0134); its cycle reports its name (Emet ADR 0135).
            let caf_origin = (arity == 0
                && return_type
                    .as_ref()
                    .is_some_and(TypeExpr::is_caf_value_type))
            .then(|| pfn.eqs.first().and_then(|eq| eq_body_range(&eq.body)))
            .flatten()
            .map(|range| ctx.push_origin(&pfn.module_id, Some((pfn.source_name.clone(), range))));
            if let Some(origin) = caf_origin {
                ctx.cafs.insert(pfn.core_name.clone(), origin);
            }
            ctx.current_origin = caf_origin;
            let is_open = ctx.open_fns.contains_key(&pfn.core_name);
            let growth_of = ctx.copies.first_open_version(&pfn.core_name, is_open);
            let effect_witnesses = ctx
                .fn_effect_vars
                .get(&pfn.core_name)
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, name)| (name.clone(), i as u32))
                .collect();
            let scope = FnLowerScope {
                module_id: pfn.module_id,
                module_renames: pfn.module_renames,
                qualified_aliases: pfn.qualified_aliases,
                where_fns: BTreeMap::new(),
                locals: BTreeSet::new(),
                var_types,
                var_type_exprs,
                spec_type_map: BTreeMap::new(),
                dict_params: BTreeMap::new(),
                dicts: Vec::new(),
                evidence: Evidence::new(),
                without_evidence: false,
                growth_of,
                current_copies: BTreeMap::new(),
                effect_witnesses,
            };
            let func = lower_function(
                &mut ctx,
                &pfn.core_name,
                runtime_pub,
                return_type,
                &pfn.eqs,
                &scope,
                &mut bag,
            )?;
            funcs.push(func);
        } else {
            let runtime_pub = pfn.is_pub && !ctx.fn_effect_vars.contains_key(&pfn.core_name);
            let growth_of = ctx.copies.first_version(&pfn.core_name);
            let mut dict_param_names = Vec::new();
            let mut dict_params = BTreeMap::new();
            for (idx, c) in pfn.constraints.iter().enumerate() {
                let dname = format!("__dict_{}_{idx}", c.class_name);
                dict_params
                    .entry(c.class_name.clone())
                    .or_insert_with(|| dname.clone());
                dict_param_names.push(dname);
            }
            let effect_witnesses = ctx
                .fn_effect_vars
                .get(&pfn.core_name)
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, name)| (name.clone(), i as u32))
                .collect();
            let scope = FnLowerScope {
                module_id: pfn.module_id,
                module_renames: pfn.module_renames,
                qualified_aliases: pfn.qualified_aliases,
                where_fns: BTreeMap::new(),
                locals: BTreeSet::new(),
                var_types,
                var_type_exprs,
                spec_type_map: BTreeMap::new(),
                dict_params,
                dicts: Vec::new(),
                evidence: Evidence::new(),
                without_evidence: true,
                growth_of,
                current_copies: BTreeMap::new(),
                effect_witnesses,
            };
            let mut func = lower_function(
                &mut ctx,
                &pfn.core_name,
                runtime_pub,
                return_type,
                &pfn.eqs,
                &scope,
                &mut bag,
            )?;
            let witness_count = ctx.fn_effect_vars.get(&pfn.core_name).map_or(0, Vec::len);
            let mut source_params = func.params.split_off(witness_count);
            let mut new_params = func.params;
            new_params.extend(dict_param_names);
            new_params.append(&mut source_params);
            func.params = new_params;
            let _ = &pfn.source_name;
            funcs.push(func);
        }
    }
    ctx.current_origin = None;
    ctx.lower_copies(&mut bag);
    if let Some(given) = ctx.copies.next_attempt() {
        return Ok(Lowered::Again(ctx.class_sites, given));
    }
    let comparisons = ctx.take_comparisons();
    funcs.extend(ctx.extra_funcs);
    let mut references = ctx.references;
    appends::specialize(&mut funcs, &ctx.append_sites, &mut references);

    if bag.has_errors(false) {
        Err(bag)
    } else {
        let mut ctors = if ctx.ctors.is_empty() {
            ctx.base_ctors.clone()
        } else {
            let mut merged = ctx.base_ctors.clone();
            merged.extend(ctx.ctors);
            merged
        };
        for (name, meta) in ctx.std_ctors {
            ctors.entry(name).or_insert(meta);
        }
        let mut func_constraints = ctx.func_constraints;
        if resolve_stdlib_refs {
            resolve_reachable_stdlib_funcs(&mut funcs, &mut ctors, &mut func_constraints);
        }
        if haskell_bundle.is_some_and(|b| b.all_deps().next().is_some()) {
            // A value of Haskell can be a thunk in every function (Emet ADR 0142).
            lazy::force_haskell_values_in(&mut funcs, &ctx.haskell_functions);
        } else if ctx.keeps_lazy_thunks {
            lazy::force_demanded_values_in(&mut funcs);
        }
        Ok(Lowered::Package(Box::new(LoweredPackage {
            program: CoreProgram {
                funcs,
                ctors,
                origins: ctx.origins,
                cafs: ctx.cafs,
                comparisons,
            },
            func_constraints,
            exports,
            compiled_haskell: haskell_bundle.cloned().unwrap_or_default(),
            references,
        })))
    }
}

/// Adds the operations that a handler in `expr` handles, with their effect when it is known.
pub(crate) fn handled_ops(expr: &CoreExpr, out: &mut BTreeSet<(Option<String>, String)>) {
    visit_core_expr_mut(&mut expr.clone(), &mut |expr| {
        if let CoreExpr::Handle { handlers, .. } = expr {
            out.extend((handlers.iter()).map(|h| (h.effect.clone(), h.op.clone())));
        }
    });
}

pub(super) fn visit_core_expr_mut(expr: &mut CoreExpr, f: &mut impl FnMut(&mut CoreExpr)) {
    f(expr);
    match expr {
        CoreExpr::Var(_) | CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => {}
        CoreExpr::MakeEffectWitness { arg } => {
            arg.visit_values_mut(&mut |value| visit_core_expr_mut(value, f))
        }
        CoreExpr::Let { value, body, .. } | CoreExpr::LetThunk { value, body, .. } => {
            visit_core_expr_mut(value, f);
            visit_core_expr_mut(body, f);
        }
        CoreExpr::LetRec { bindings, body } => {
            for b in bindings {
                visit_core_expr_mut(&mut b.value, f);
            }
            visit_core_expr_mut(body, f);
        }
        CoreExpr::Force(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::Resume(e)
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => {
            visit_core_expr_mut(e, f);
        }
        CoreExpr::RecordMake { fields } => {
            for (_, field) in fields {
                visit_core_expr_mut(field, f);
            }
        }
        CoreExpr::RecordSet { record, value, .. } => {
            visit_core_expr_mut(record, f);
            visit_core_expr_mut(value, f);
        }
        CoreExpr::Join { body, cont, .. } => {
            visit_core_expr_mut(body, f);
            visit_core_expr_mut(cont, f);
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::App { args, .. }
        | CoreExpr::Perform { args, .. } => {
            for a in args {
                visit_core_expr_mut(a, f);
            }
        }
        CoreExpr::MakeCon { fields, .. }
        | CoreExpr::MakeTuple(fields)
        | CoreExpr::MakeList(fields) => {
            for field in fields {
                visit_core_expr_mut(field, f);
            }
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            visit_core_expr_mut(scrutinee, f);
            for alt in alts {
                visit_core_expr_mut(&mut alt.body, f);
            }
            if let Some(d) = default {
                visit_core_expr_mut(d, f);
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            visit_core_expr_mut(cond, f);
            visit_core_expr_mut(then_br, f);
            visit_core_expr_mut(else_br, f);
        }
        CoreExpr::Closure { captures, .. } => {
            for c in captures {
                visit_core_expr_mut(c, f);
            }
        }
        CoreExpr::CallClosure { callee, args, .. } => {
            visit_core_expr_mut(callee, f);
            for a in args {
                visit_core_expr_mut(a, f);
            }
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            visit_core_expr_mut(body, f);
            for h in handlers {
                visit_core_expr_mut(&mut h.body, f);
            }
            if let Some((_, rb)) = ret {
                visit_core_expr_mut(rb, f);
            }
        }
        CoreExpr::Assume { cond, body } => {
            visit_core_expr_mut(cond, f);
            visit_core_expr_mut(body, f);
        }
    }
}

fn collect_unresolved_func_refs(
    expr: &mut CoreExpr,
    defined: &BTreeSet<String>,
    worklist: &mut Vec<String>,
) {
    visit_core_expr_mut(expr, &mut |node| {
        let func = match node {
            CoreExpr::Closure { func, .. } | CoreExpr::App { func, .. } => func.as_str(),
            CoreExpr::Prim {
                op: PrimOp::ListAppend,
                ..
            } => LIST_APPEND,
            _ => return,
        };
        if !defined.contains(func) {
            worklist.push(func.to_owned());
        }
    });
}

/// The function that compiled programs call for `++` on lists (Emet ADR 0157).
pub(crate) const LIST_APPEND: &str = "List.append";

fn resolve_reachable_stdlib_funcs(
    funcs: &mut Vec<CoreFunc>,
    ctors: &mut BTreeMap<String, CtorMeta>,
    func_constraints: &mut BTreeMap<String, Vec<String>>,
) {
    let mut defined: BTreeSet<String> = funcs.iter().map(|f| f.name.clone()).collect();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut worklist: Vec<String> = Vec::new();
    for f in funcs.iter_mut() {
        collect_unresolved_func_refs(&mut f.body, &defined, &mut worklist);
    }

    let mut std_cache: BTreeMap<String, LoweredPackage> = BTreeMap::new();

    while let Some(target) = worklist.pop() {
        if defined.contains(&target)
            || crate::compiler::mssa::is_vm_intrinsic(&target)
            || !visited.insert(target.clone())
        {
            continue;
        }
        let (source, comparer) = match target.split_once(planned::BY) {
            Some((source, comparer)) => (source, Some(comparer)),
            None => (target.as_str(), None),
        };
        if crate::standard_classes::is_evaluated_only(source) {
            continue;
        }
        let Some((mod_part, fn_name)) = source.rsplit_once('.') else {
            continue;
        };
        let norm_mod = crate::stdlib::normalize_module_name(mod_part).to_owned();
        if !std_cache.contains_key(&norm_mod)
            && let Some(std_ast) = crate::stdlib::parsed_stdlib_module(&norm_mod)
        {
            let input = PackageModuleInput {
                module_id: String::new(),
                is_entry: true,
                module: std_ast,
                imported_symbols: BTreeMap::new(),
                qualified_aliases: BTreeMap::new(),
            };
            if let Ok(lowered) = lower_modules_to_mcore_internal(&[input], None, false, None) {
                std_cache.insert(norm_mod.clone(), lowered);
            }
        }
        let Some(lowered) = std_cache.get(&norm_mod) else {
            continue;
        };
        let local_fn_names: BTreeSet<&str> = lowered
            .program
            .funcs
            .iter()
            .map(|f| f.name.as_str())
            .filter(|name| !name.contains('.'))
            .collect();
        let Some(src_fn) = lowered
            .program
            .funcs
            .iter()
            .find(|f| f.name == fn_name || f.name == source)
        else {
            continue;
        };

        let mut imported_fn = src_fn.clone();
        imported_fn.name = target.clone();
        imported_fn.is_pub = false;
        visit_core_expr_mut(&mut imported_fn.body, &mut |node| {
            if let CoreExpr::Closure { func, .. } | CoreExpr::App { func, .. } = node {
                if local_fn_names.contains(func.as_str()) {
                    let by = comparer.map(|name| format!("{}{name}", planned::BY));
                    *func = format!("{norm_mod}.{func}{}", by.unwrap_or_default());
                } else if let ("eq", Some(comparer)) = (func.as_str(), comparer) {
                    comparer.clone_into(func);
                }
            }
        });
        if comparer.is_some() {
            // The comparison takes the place of the dictionary.
            imported_fn
                .params
                .retain(|name| !name.starts_with("__dict_"));
        } else if let Some(constraints) = lowered.func_constraints.get(fn_name) {
            func_constraints
                .entry(target.clone())
                .or_insert_with(|| constraints.clone());
        }
        for (cname, cmeta) in &lowered.program.ctors {
            ctors.entry(cname.clone()).or_insert_with(|| cmeta.clone());
        }
        collect_unresolved_func_refs(&mut imported_fn.body, &defined, &mut worklist);
        defined.insert(target);
        funcs.push(imported_fn);
    }
}

/// Formats a module-scoped non-colliding function symbol name.
#[must_use]
pub fn mangle_module_symbol(module_id: &str, is_entry: bool, name: &str) -> String {
    if is_entry || module_id.is_empty() {
        name.to_owned()
    } else {
        let sanitized: String = module_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        format!("__mod_{sanitized}__{name}")
    }
}

fn default_op_to_effects() -> &'static BTreeMap<String, Vec<String>> {
    static MAP: std::sync::OnceLock<BTreeMap<String, Vec<String>>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for spec in BUILTIN_HOST_OPS.iter().chain(BUILTIN_TEST_OPS.iter()) {
            let entry = map.entry(spec.op.to_owned()).or_default();
            let eff = spec.effect.to_owned();
            if !entry.contains(&eff) {
                entry.push(eff);
            }
        }
        map
    })
}

fn default_ctors() -> &'static BTreeMap<String, CtorMeta> {
    static MAP: std::sync::OnceLock<BTreeMap<String, CtorMeta>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        let mut map = BTreeMap::new();
        for (name, ty, tag, order, arity) in [
            ("False", "Bool", 0, 0, 0),
            ("True", "Bool", 1, 1, 0),
            ("Nothing", "Maybe", 0, 0, 0),
            ("Just", "Maybe", 1, 1, 1),
            ("LT", "Ordering", 0, 0, 0),
            ("EQ", "Ordering", 1, 1, 0),
            ("GT", "Ordering", 2, 2, 0),
            ("Left", "Either", 0, 0, 1),
            ("Right", "Either", 1, 1, 1),
            ("NonEmpty", "NonEmpty", 0, 0, 2),
            ("Down", "Down", 0, 0, 1),
            ("Sum", "Sum", 0, 0, 1),
            ("Product", "Product", 0, 0, 1),
            ("Generically", "Generically", 0, 0, 1),
            ("FZ", "Fin", 0, 0, 0),
            ("FS", "Fin", 1, 1, 1),
            ("SZ", "SNat", 0, 0, 0),
            ("SS", "SNat", 1, 1, 1),
            ("Nil", "Vec", 0, 0, 0),
            ("Cons", "Vec", 1, 1, 2),
        ] {
            map.insert(
                name.to_owned(),
                CtorMeta {
                    type_name: ty.to_owned(),
                    type_module: None,
                    ctor_name: name.to_owned(),
                    tag,
                    order,
                    arity,
                    field_names: None,
                    fields: CtorFields::builtin(name),
                },
            );
        }
        for module in crate::stdlib::TYPECLASSOPEDIA_MODULES {
            let Some(module) = crate::stdlib::parsed_stdlib_module(module) else {
                continue;
            };
            for decl in &module.decls {
                if let Decl::Data {
                    name,
                    params,
                    ctors,
                    ..
                } = &decl.node
                {
                    for (order, ctor) in ctors.iter().enumerate() {
                        let CtorKind::Positional(fields) = &ctor.node.kind else {
                            continue;
                        };
                        map.insert(
                            ctor.node.name.clone(),
                            CtorMeta {
                                type_name: name.clone(),
                                type_module: None,
                                ctor_name: ctor.node.name.clone(),
                                tag: order as u32,
                                order,
                                arity: fields.len(),
                                field_names: None,
                                fields: CtorFields::new(params, &ctor.node.kind),
                            },
                        );
                    }
                }
            }
        }
        map
    })
}

fn count_gadt_arity(ty: &TypeExpr) -> usize {
    let mut cur = ty;
    while let TypeExpr::Constrained { ty: inner, .. }
    | TypeExpr::EffectAnnotated { ty: inner, .. } = cur
    {
        cur = &inner.node;
    }
    match cur {
        TypeExpr::Fun { ret, .. } | TypeExpr::DepFun { ret, .. } => 1 + count_gadt_arity(&ret.node),
        _ => 0,
    }
}

fn count_type_arrows(ty: &TypeExpr) -> usize {
    let mut cur = ty;
    let mut count = 0usize;
    loop {
        while let TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Lazy(inner) = cur
        {
            cur = &inner.node;
        }
        match cur {
            TypeExpr::Fun { ret, .. } | TypeExpr::DepFun { ret, .. } => {
                count += 1;
                cur = &ret.node;
            }
            _ => return count,
        }
    }
}

fn find_class_param_arg_pos(ty: &TypeExpr, class_params: &[String]) -> Option<usize> {
    let mut cur = ty;
    let mut idx = 0usize;
    loop {
        while let TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Lazy(inner) = cur
        {
            cur = &inner.node;
        }
        match cur {
            TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
                if type_expr_mentions_any(&param.node, class_params) {
                    return Some(idx);
                }
                idx += 1;
                cur = &ret.node;
            }
            _ => return None,
        }
    }
}

fn type_expr_mentions_any(ty: &TypeExpr, vars: &[String]) -> bool {
    match ty {
        TypeExpr::Var(v) => vars.iter().any(|p| p == v),
        TypeExpr::App(f, a) => {
            type_expr_mentions_any(&f.node, vars) || type_expr_mentions_any(&a.node, vars)
        }
        TypeExpr::Tuple(xs) => xs.iter().any(|x| type_expr_mentions_any(&x.node, vars)),
        TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
            type_expr_mentions_any(&param.node, vars) || type_expr_mentions_any(&ret.node, vars)
        }
        TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::Refined { base: inner, .. }
        | TypeExpr::Lazy(inner) => type_expr_mentions_any(&inner.node, vars),
        _ => false,
    }
}

fn type_expr_head_name(ty: &TypeExpr) -> Option<String> {
    match ty {
        TypeExpr::Unit => Some("Unit".to_owned()),
        TypeExpr::Con(c) => Some(c.clone()),
        TypeExpr::QualifiedCon(segs) => segs.last().cloned(),
        TypeExpr::App(f, _) => type_expr_head_name(&f.node),
        TypeExpr::Tuple(xs) => Some(format!("__Tuple{}", xs.len())),
        TypeExpr::Fun { .. } | TypeExpr::DepFun { .. } => Some("__Fun".to_owned()),
        TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::Refined { base: inner, .. }
        | TypeExpr::Lazy(inner) => type_expr_head_name(&inner.node),
        _ => None,
    }
}

fn collect_param_type_heads(
    ty: &TypeExpr,
    arity: usize,
    subst: &BTreeMap<String, String>,
) -> Vec<Option<String>> {
    let mut out = Vec::with_capacity(arity);
    let mut cur = ty;
    for _ in 0..arity {
        while let TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Lazy(inner) = cur
        {
            cur = &inner.node;
        }
        match cur {
            TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
                let head = match &param.node {
                    TypeExpr::Var(v) => subst.get(v).cloned(),
                    other => type_expr_head_name(other),
                };
                out.push(head);
                cur = &ret.node;
            }
            _ => {
                out.push(None);
            }
        }
    }
    out
}

fn extract_type_constraints(ty: &TypeExpr) -> Vec<TypeConstraint> {
    let mut out = Vec::new();
    let mut cur = ty;
    loop {
        match cur {
            TypeExpr::Constrained { constraints, ty } => {
                for c in constraints {
                    out.push(c.node.clone());
                }
                cur = &ty.node;
            }
            TypeExpr::EffectAnnotated { ty, .. } | TypeExpr::Lazy(ty) => {
                cur = &ty.node;
            }
            _ => return out,
        }
    }
}

fn format_constraint_label(c: &TypeConstraint) -> String {
    if c.args.is_empty() {
        c.class_name.clone()
    } else {
        let arg_strs: Vec<String> = c
            .args
            .iter()
            .map(|a| match &a.node {
                TypeExpr::Var(v) => v.clone(),
                other => type_expr_head_name(other).unwrap_or_else(|| "_".to_owned()),
            })
            .collect();
        format!("{}({})", c.class_name, arg_strs.join(","))
    }
}

fn return_type_after_arity(ty: &TypeExpr, mut arity: usize) -> TypeExpr {
    let mut cur = ty;
    loop {
        while let TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Lazy(inner) = cur
        {
            cur = &inner.node;
        }
        if arity == 0 {
            return cur.clone();
        }
        match cur {
            TypeExpr::Fun { ret, .. } | TypeExpr::DepFun { ret, .. } => {
                arity -= 1;
                cur = &ret.node;
            }
            _ => return cur.clone(),
        }
    }
}

fn collect_free_vars_expr(expr: &Expr, bound: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    match expr {
        Expr::Var(v) => {
            if !bound.contains(v) {
                out.insert(v.clone());
            }
        }
        Expr::Qualified(_)
        | Expr::Con(_)
        | Expr::Unit
        | Expr::Nat(_)
        | Expr::Rat(_)
        | Expr::Char(_)
        | Expr::String(_)
        | Expr::Symbol(_)
        | Expr::Resume => {}
        Expr::Neg(e) | Expr::Lazy(e) | Expr::FieldAccess { target: e, .. } => {
            collect_free_vars_expr(&e.node, bound, out);
        }
        Expr::App(f, a) => {
            collect_free_vars_expr(&f.node, bound, out);
            collect_free_vars_expr(&a.node, bound, out);
        }
        Expr::BinOp { lhs, rhs, .. }
        | Expr::Assume {
            cond: lhs,
            body: rhs,
        } => {
            collect_free_vars_expr(&lhs.node, bound, out);
            collect_free_vars_expr(&rhs.node, bound, out);
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            collect_free_vars_expr(&cond.node, bound, out);
            collect_free_vars_expr(&then_br.node, bound, out);
            collect_free_vars_expr(&else_br.node, bound, out);
        }
        Expr::Tuple(xs) | Expr::List(xs) => {
            for x in xs {
                collect_free_vars_expr(&x.node, bound, out);
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, e) in fields {
                collect_free_vars_expr(&e.node, bound, out);
            }
        }
        Expr::RecordUpdate { base, ops } => {
            collect_free_vars_expr(&base.node, bound, out);
            for op in ops {
                collect_free_vars_expr(&op.value.node, bound, out);
            }
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            collect_free_vars_expr(&scrutinee.node, bound, out);
            for br in branches {
                let mut sub = bound.clone();
                collect_pat_vars_syntax(&br.node.pat.node, &mut sub);
                collect_free_vars_eq_body(&br.node.body, &sub, out);
            }
        }
        Expr::Perform { args, .. } => {
            for a in args {
                collect_free_vars_expr(&a.node, bound, out);
            }
        }
        Expr::Lambda { params, body } => {
            let mut sub = bound.clone();
            for p in params {
                collect_pat_vars_syntax(&p.node, &mut sub);
            }
            collect_free_vars_expr(&body.node, &sub, out);
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            collect_free_vars_expr(&body.node, bound, out);
            for r in return_clauses {
                let mut sub = bound.clone();
                collect_pat_vars_syntax(&r.node.pat.node, &mut sub);
                collect_free_vars_expr(&r.node.body.node, &sub, out);
            }
            for o in op_clauses {
                let mut sub = bound.clone();
                for p in &o.node.params {
                    collect_pat_vars_syntax(&p.node, &mut sub);
                }
                collect_free_vars_expr(&o.node.body.node, &sub, out);
            }
        }
    }
}

fn collect_free_vars_eq_body(body: &EqBody, bound: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    match body {
        EqBody::Simple(e) => collect_free_vars_expr(&e.node, bound, out),
        EqBody::With {
            scrutinee,
            branches,
        } => {
            collect_free_vars_expr(&scrutinee.node, bound, out);
            for b in branches {
                let mut inner_bound = bound.clone();
                collect_pat_vars_syntax(&b.node.pat.node, &mut inner_bound);
                collect_free_vars_eq_body(&b.node.body, &inner_bound, out);
            }
        }
        EqBody::Guarded(gs) => {
            for g in gs {
                if let GuardCond::Expr(ce) = &g.node.cond.node {
                    collect_free_vars_expr(&ce.node, bound, out);
                }
                collect_free_vars_expr(&g.node.body.node, bound, out);
            }
        }
    }
}

fn collect_pat_vars_syntax(pat: &Pattern, out: &mut BTreeSet<String>) {
    match pat {
        Pattern::Var(v) => {
            out.insert(v.clone());
        }
        Pattern::Lazy(inner) => collect_pat_vars_syntax(&inner.node, out),
        Pattern::Tuple(xs) | Pattern::List(xs) | Pattern::Or(xs) => {
            for x in xs {
                collect_pat_vars_syntax(&x.node, out);
            }
        }
        Pattern::Cons(h, t) => {
            collect_pat_vars_syntax(&h.node, out);
            collect_pat_vars_syntax(&t.node, out);
        }
        Pattern::Con { args, .. } => {
            for a in args {
                collect_pat_vars_syntax(&a.node, out);
            }
        }
        Pattern::Record { fields, .. } => {
            for (_, p) in fields {
                collect_pat_vars_syntax(&p.node, out);
            }
        }
        Pattern::AnonRecord { fields, rest } => {
            for (_, p) in fields {
                collect_pat_vars_syntax(&p.node, out);
            }
            if let Some(r) = rest {
                out.insert(r.clone());
            }
        }
        Pattern::Wildcard
        | Pattern::Unit
        | Pattern::Bool(_)
        | Pattern::Nat(_)
        | Pattern::NegNat(_)
        | Pattern::Rat(_)
        | Pattern::NegRat(_)
        | Pattern::Char(_)
        | Pattern::String(_)
        | Pattern::Symbol(_) => {}
    }
}

fn collect_free_vars_fun_eqs(eqs: &[FunEq]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for eq in eqs {
        let mut bound = BTreeSet::new();
        for p in &eq.params {
            collect_pat_vars_syntax(&p.node, &mut bound);
        }
        collect_free_vars_eq_body(&eq.body, &bound, &mut out);
    }
    out
}

fn lower_function(
    ctx: &mut LowerCtx,
    name: &str,
    is_pub: bool,
    return_type: Option<TypeExpr>,
    eqs: &[FunEq],
    parent_scope: &FnLowerScope,
    bag: &mut DiagnosticBag,
) -> Result<CoreFunc, DiagnosticBag> {
    let arity = eqs.first().map_or(0, |e| e.params.len());
    let erased = ctx.fn_erased_params.get(name).cloned().unwrap_or_default();
    let mut params: Vec<String> = ctx
        .fn_effect_vars
        .get(name)
        .into_iter()
        .flatten()
        .map(|name| format!("$effect_witness:{name}"))
        .collect();
    params.extend(
        (0..arity)
            .filter(|i| !erased.get(*i).copied().unwrap_or(false))
            .map(|i| format!("_arg_{i}"))
            .collect::<Vec<_>>(),
    );
    let outer_fn = std::mem::replace(&mut ctx.current_fn, name.to_owned());
    let outer_module = std::mem::replace(&mut ctx.current_module, parent_scope.module_id.clone());
    // A `lazy` thunk in a function with parameters belongs to no 0-arity
    // binding (Emet ADR 0135).
    let outer_origin = ctx.current_origin;
    if arity > 0 {
        ctx.current_origin = None;
    }
    let lowered = lower_function_body(
        ctx,
        name,
        is_pub,
        return_type,
        eqs,
        params,
        parent_scope,
        bag,
    );
    ctx.current_fn = outer_fn;
    ctx.current_module = outer_module;
    ctx.current_origin = outer_origin;
    lowered
}

/// The source range of the right-hand side of an equation, which the tree
/// evaluator's `E04102` points at (Emet ADR 0135).
fn eq_body_range(body: &EqBody) -> Option<ByteRange> {
    match body {
        EqBody::Simple(expr) => Some(expr.span),
        EqBody::Guarded(branches) => branches.first().map(|b| b.span),
        EqBody::With { scrutinee, .. } => Some(scrutinee.span),
    }
}

#[allow(clippy::too_many_arguments)]
fn lower_function_body(
    ctx: &mut LowerCtx,
    name: &str,
    is_pub: bool,
    return_type: Option<TypeExpr>,
    eqs: &[FunEq],
    params: Vec<String>,
    parent_scope: &FnLowerScope,
    bag: &mut DiagnosticBag,
) -> Result<CoreFunc, DiagnosticBag> {
    // Collect where bindings from the last equation (visible across all equations).
    let mut where_thunks: Vec<(String, CoreExpr)> = Vec::new();
    let mut where_origins: BTreeMap<String, u32> = BTreeMap::new();
    let mut fn_scope = parent_scope.clone();

    if let Some(last_eq) = eqs.last() {
        let mut thunk_names: BTreeSet<String> = BTreeSet::new();
        let mut local_eqs: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
        let mut local_spans: BTreeMap<String, Vec<ByteRange>> = BTreeMap::new();
        let mut local_order: Vec<String> = Vec::new();
        for block in &last_eq.where_clauses {
            for item in &block.node {
                if let WhereItem::Eq(weq) = &item.node {
                    local_spans
                        .entry(weq.name.clone())
                        .or_default()
                        .push(item.span);
                    if !local_eqs.contains_key(&weq.name) {
                        local_order.push(weq.name.clone());
                    }
                    local_eqs
                        .entry(weq.name.clone())
                        .or_default()
                        .push(weq.clone());
                }
            }
        }

        // First pass: register local thunks and lifted local function signatures.
        let mut pending_local_fns: Vec<(String, Vec<FunEq>, Vec<String>)> = Vec::new();
        for wname in &local_order {
            let Some(weqs) = local_eqs.get(wname) else {
                continue;
            };
            let warity = weqs.first().map_or(0, |e| e.params.len());
            if warity == 0 && weqs.len() == 1 {
                thunk_names.insert(wname.clone());
                fn_scope.bind(wname);
            } else {
                let lifted_name = format!("{name}__where_{wname}_{}", ctx.next_id);
                ctx.next_id += 1;
                let prefix = format!("{}:{wname}/", local_spans[wname][0].start);
                let mut used_effect_vars = BTreeSet::new();
                if let Some(sites) = ctx.class_sites.get(&fn_scope.module_id) {
                    for (site_span, label) in &sites.effect_labels {
                        if local_spans[wname].iter().any(|range| {
                            range.start <= site_span.start && site_span.end <= range.end
                        }) {
                            effect_arg_vars(label, &mut used_effect_vars);
                        }
                    }
                }
                let local_effect_vars: BTreeSet<String> = ctx
                    .class_sites
                    .get(&fn_scope.module_id)
                    .into_iter()
                    .flat_map(|sites| sites.local_instances.values())
                    .flat_map(|instance| instance.keys())
                    .filter(|var| var.starts_with(&prefix) && used_effect_vars.contains(*var))
                    .cloned()
                    .collect();
                if !local_effect_vars.is_empty() {
                    ctx.fn_effect_vars
                        .insert(lifted_name.clone(), local_effect_vars.into_iter().collect());
                }
                let fv = collect_free_vars_fun_eqs(weqs);
                let mut witness_names: Vec<_> = parent_scope.effect_witnesses.iter().collect();
                witness_names.sort_by_key(|(_, index)| **index);
                let mut captures: Vec<String> = witness_names
                    .into_iter()
                    .map(|(name, _)| format!("$effect_witness:{name}"))
                    .collect();
                captures.extend(
                    fv.into_iter()
                        .filter(|v| {
                            thunk_names.contains(v) || parent_scope.var_types.contains_key(v)
                        })
                        .chain(parent_scope.dicts.iter().map(|dict| dict.var.clone())),
                );
                captures.sort();
                captures.dedup();
                captures.sort_by_key(|name| {
                    parent_scope
                        .effect_witnesses
                        .get(name.strip_prefix("$effect_witness:").unwrap_or(""))
                        .copied()
                        .unwrap_or(u32::MAX)
                });
                let witness_count = ctx.fn_effect_vars.get(&lifted_name).map_or(0, Vec::len);
                ctx.fn_arities
                    .insert(lifted_name.clone(), warity + captures.len() + witness_count);
                fn_scope.locals.remove(wname);
                fn_scope.where_fns.insert(
                    wname.clone(),
                    WhereFnInfo {
                        lifted_name: lifted_name.clone(),
                        own_arity: warity,
                        captures: captures.clone(),
                        lazy_params: declared_lazy_params(weqs, None),
                    },
                );
                pending_local_fns.push((lifted_name, weqs.clone(), captures));
            }
        }

        // Second pass: lower 0-arg where thunks.
        for wname in &local_order {
            let Some(weqs) = local_eqs.get(wname) else {
                continue;
            };
            let warity = weqs.first().map_or(0, |e| e.params.len());
            if warity == 0 && weqs.len() == 1 {
                if let EqBody::Simple(e) = &weqs[0].body
                    && let Some(ty) = infer_expr_type_head(ctx, &e.node, &fn_scope)
                {
                    fn_scope.var_types.insert(wname.clone(), ty);
                }
                let origin = eq_body_range(&weqs[0].body).map(|range| {
                    ctx.push_origin(&fn_scope.module_id, Some((wname.clone(), range)))
                });
                let outer_origin = std::mem::replace(&mut ctx.current_origin, origin);
                let val = lower_eq_body(
                    ctx,
                    &weqs[0].body,
                    &fn_scope,
                    true,
                    &CoreExpr::MatchFail,
                    bag,
                );
                ctx.current_origin = outer_origin;
                if let Some(origin) = origin {
                    where_origins.insert(wname.clone(), origin);
                }
                where_thunks.push((wname.clone(), val?));
            }
        }

        // Third pass: lower lifted local functions with captured prefix params.
        for (lifted_name, weqs, captures) in pending_local_fns {
            let mut sub_scope = fn_scope.clone();
            if let Some(vars) = ctx.fn_effect_vars.get(&lifted_name) {
                for (index, var) in vars.iter().enumerate() {
                    sub_scope.effect_witnesses.insert(
                        var.clone(),
                        u32::try_from(captures.len() + index).unwrap_or(u32::MAX),
                    );
                }
            }
            sub_scope.var_types.clear();
            sub_scope.var_type_exprs.clear();
            ctx.add_local_body(&lifted_name, &weqs, &captures, &sub_scope);
            let mut lifted =
                lower_function(ctx, &lifted_name, false, None, &weqs, &sub_scope, bag)?;
            if !captures.is_empty() {
                let mut cap_params = captures;
                cap_params.extend(lifted.params);
                lifted.params = cap_params;
            }
            ctx.extra_funcs.push(lifted);
        }
    }

    let mut body = CoreExpr::MatchFail;
    for (rev_idx, eq) in eqs.iter().rev().enumerate() {
        let mut eq_scope = fn_scope.clone();
        for (p_idx, pat) in eq.params.iter().enumerate() {
            eq_scope.bind_pattern(&pat.node);
            let arg_name = format!("_arg_{p_idx}");
            if let Some(arg_ty) = fn_scope.var_types.get(&arg_name).cloned() {
                bind_pattern_var_types(&pat.node, &arg_ty, &mut eq_scope.var_types);
            }
            if let Some(arg_te) = fn_scope.var_type_exprs.get(&arg_name).cloned() {
                bind_pattern_type_exprs(&pat.node, &arg_te, &mut eq_scope);
            }
        }
        // The failure continuation of this equation: the next equation, or
        // the match failure after the last one. A guard that fails takes
        // the same continuation as a pattern that fails (Emet ADR 0136).
        let fail_join = (rev_idx > 0).then(|| ctx.fresh("eq_next"));
        let on_fail = fail_continuation(fail_join.as_deref());
        let on_match = lower_eq_body(ctx, &eq.body, &eq_scope, true, &on_fail, bag)?;
        let erased = ctx.fn_erased_params.get(name).cloned().unwrap_or_default();
        let param_pairs: Vec<(CoreExpr, &Spanned<Pattern>)> = eq
            .params
            .iter()
            .enumerate()
            .filter(|(i, _)| !erased.get(*i).copied().unwrap_or(false))
            .map(|(i, pat)| (CoreExpr::Var(format!("_arg_{i}")), pat))
            .collect();
        let matched =
            compile_pattern_sequence(ctx, &param_pairs, &fn_scope, on_match, on_fail, bag)?;
        body = join_next(fail_join, body, matched);
    }

    let mut cyclic_where = lazy::cyclic_where_names(&where_thunks);
    if !ctx.haskell_functions.is_empty() {
        cyclic_where.extend(lazy::deferred_where_names(&where_thunks, &body));
    }
    let has_forward_or_mutual_where = where_thunks.len() >= 2
        && where_thunks.iter().enumerate().any(|(i, (_, val))| {
            where_thunks[i + 1..]
                .iter()
                .any(|(later_name, _)| expr_mentions_var(val, later_name))
        });
    if !cyclic_where.is_empty() {
        // A binding that requests itself is a thunk whose references are
        // forced, so that a cycle is `E04102` (Emet ADR 0134). So is one that
        // an argument of Haskell mentions (Emet ADR 0142).
        body = lazy::cyclic_where_letrec(where_thunks, &cyclic_where, &where_origins, body);
    } else if has_forward_or_mutual_where {
        let bindings = where_thunks
            .into_iter()
            .map(|(wname, wval)| CoreRecBinding {
                name: wname,
                cycle_mode: CycleMode::StrictCycleError,
                value: wval,
            })
            .collect();
        body = CoreExpr::LetRec {
            bindings,
            body: Box::new(body),
        };
    } else {
        for (wname, wval) in where_thunks.into_iter().rev() {
            body = CoreExpr::LetThunk {
                name: wname,
                cycle_mode: CycleMode::StrictCycleError,
                value: Box::new(wval),
                body: Box::new(body),
            };
        }
    }

    let purity = body.purity();
    Ok(CoreFunc {
        name: name.to_owned(),
        is_pub,
        params,
        return_type,
        purity,
        body,
    })
}

fn bind_pattern_var_types(pat: &Pattern, ty: &str, out: &mut BTreeMap<String, String>) {
    match pat {
        Pattern::Var(v) => {
            out.insert(v.clone(), ty.to_owned());
        }
        Pattern::Lazy(inner) => bind_pattern_var_types(&inner.node, ty, out),
        _ => {}
    }
}

fn collect_param_type_exprs(ty: &TypeExpr, arity: usize) -> Vec<Option<TypeExpr>> {
    let mut out = Vec::with_capacity(arity);
    let mut cur = ty;
    for _ in 0..arity {
        while let TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Lazy(inner) = cur
        {
            cur = &inner.node;
        }
        match cur {
            TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
                out.push(Some(param.node.clone()));
                cur = &ret.node;
            }
            _ => out.push(None),
        }
    }
    out
}

fn bind_pattern_type_exprs(pat: &Pattern, ty: &TypeExpr, scope: &mut FnLowerScope) {
    let inner_ty = match ty {
        TypeExpr::Lazy(inner) | TypeExpr::EffectAnnotated { ty: inner, .. } => &inner.node,
        other => other,
    };
    match pat {
        Pattern::Var(v) => {
            scope.var_type_exprs.insert(v.clone(), inner_ty.clone());
            if let Some(head) = type_expr_head_name(inner_ty) {
                scope.var_types.insert(v.clone(), head);
            }
        }
        Pattern::Lazy(inner) => bind_pattern_type_exprs(&inner.node, inner_ty, scope),
        Pattern::Cons(h, t) => {
            let elem = match inner_ty {
                TypeExpr::App(f, e) if matches!(&f.node, TypeExpr::Con(c) if c == "List") => {
                    Some(&e.node)
                }
                _ => None,
            };
            if let Some(elem_ty) = elem {
                bind_pattern_type_exprs(&h.node, elem_ty, scope);
                bind_pattern_type_exprs(&t.node, inner_ty, scope);
            }
        }
        Pattern::List(elems) => {
            let elem = match inner_ty {
                TypeExpr::App(f, e) if matches!(&f.node, TypeExpr::Con(c) if c == "List") => {
                    Some(&e.node)
                }
                _ => None,
            };
            if let Some(elem_ty) = elem {
                for el in elems {
                    bind_pattern_type_exprs(&el.node, elem_ty, scope);
                }
            }
        }
        Pattern::Tuple(elems) => {
            if let TypeExpr::Tuple(tys) = inner_ty
                && tys.len() == elems.len()
            {
                for (el, el_ty) in elems.iter().zip(tys.iter()) {
                    bind_pattern_type_exprs(&el.node, &el_ty.node, scope);
                }
            }
        }
        Pattern::Con { name, args } if name == "Just" && args.len() == 1 => {
            if let TypeExpr::App(f, inner) = inner_ty
                && matches!(&f.node, TypeExpr::Con(c) if c == "Maybe")
            {
                bind_pattern_type_exprs(&args[0].node, &inner.node, scope);
            }
        }
        Pattern::Con { name, args } if (name == "Left" || name == "Right") && args.len() == 1 => {
            if let TypeExpr::App(f, r) = inner_ty
                && let TypeExpr::App(e, l) = &f.node
                && matches!(&e.node, TypeExpr::Con(c) if c == "Either")
            {
                let chosen = if name == "Left" { &l.node } else { &r.node };
                bind_pattern_type_exprs(&args[0].node, chosen, scope);
            }
        }
        _ => {}
    }
}

/// The continuation taken when an equation or a `case` arm does not match:
/// a jump to the join point of the next one, or the match failure after the
/// last one (Emet ADR 0136).
fn fail_continuation(next_join: Option<&str>) -> CoreExpr {
    next_join.map_or(CoreExpr::MatchFail, |name| CoreExpr::Jump {
        name: name.to_owned(),
        args: Vec::new(),
    })
}

/// Binds `next` as the join point `next_join`, which `matched` jumps to when
/// it does not match. Without a join point, `matched` is the whole result.
fn join_next(next_join: Option<String>, next: CoreExpr, matched: CoreExpr) -> CoreExpr {
    match next_join {
        Some(name) => CoreExpr::Join {
            name,
            params: Vec::new(),
            body: Box::new(next),
            cont: Box::new(matched),
        },
        None => matched,
    }
}

/// Lowers the body of an equation or a `case` arm. When every guard of a
/// guarded body fails, the body continues with `on_fail`, the same
/// continuation as a failed pattern (Emet ADR 0136).
fn lower_eq_body(
    ctx: &mut LowerCtx,
    body: &EqBody,
    scope: &FnLowerScope,
    tail_pos: bool,
    on_fail: &CoreExpr,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    match body {
        EqBody::Simple(expr) => lower_spanned_expr(ctx, expr, scope, tail_pos, bag),
        EqBody::With {
            scrutinee,
            branches,
        } => {
            let fake_case = Expr::Case {
                scrutinee: scrutinee.clone(),
                branches: branches.clone(),
            };
            lower_expr(ctx, &fake_case, Some(scrutinee.span), scope, tail_pos, bag)
        }
        EqBody::Guarded(branches) => {
            let mut acc = on_fail.clone();
            for br in branches.iter().rev() {
                let rhs = lower_spanned_expr(ctx, &br.node.body, scope, tail_pos, bag)?;
                match &br.node.cond.node {
                    GuardCond::Otherwise => {
                        acc = rhs;
                    }
                    GuardCond::Expr(cond) => {
                        let c = lower_spanned_expr(ctx, cond, scope, false, bag)?;
                        acc = CoreExpr::If {
                            cond: Box::new(c),
                            then_br: Box::new(rhs),
                            else_br: Box::new(acc),
                        };
                    }
                }
            }
            Ok(acc)
        }
    }
}

fn compile_pattern_sequence(
    ctx: &mut LowerCtx,
    pairs: &[(CoreExpr, &Spanned<Pattern>)],
    scope: &FnLowerScope,
    on_match: CoreExpr,
    on_fail: CoreExpr,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    if pairs.is_empty() {
        return Ok(on_match);
    }
    let (scrut, pat) = (&pairs[0].0, pairs[0].1);
    let rest = &pairs[1..];
    let inner = compile_pattern_sequence(ctx, rest, scope, on_match, on_fail.clone(), bag)?;
    compile_single_pattern(ctx, scrut.clone(), pat, scope, inner, on_fail, bag)
}

/// The exact number of the numeric literal `pattern`.
fn pattern_number(pattern: &Pattern) -> BigRat {
    match pattern {
        Pattern::Nat(n) => BigRat::from_nat(n.clone()),
        Pattern::NegNat(n) => BigRat::from_nat(n.clone()).negate(),
        Pattern::Rat(r) => r.clone(),
        Pattern::NegRat(r) => r.negate(),
        _ => unreachable!("the pattern is a number"),
    }
}

fn compile_single_pattern(
    ctx: &mut LowerCtx,
    scrut: CoreExpr,
    pat: &Spanned<Pattern>,
    scope: &FnLowerScope,
    on_match: CoreExpr,
    on_fail: CoreExpr,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    let lit_match = |lit: CoreLit, repr, on_match, on_fail| CoreExpr::If {
        cond: Box::new(CoreExpr::Prim {
            op: PrimOp::Eq,
            repr,
            args: vec![scrut.clone(), CoreExpr::Lit(lit)],
        }),
        then_br: Box::new(on_match),
        else_br: Box::new(on_fail),
    };
    match &pat.node {
        Pattern::Wildcard => Ok(on_match),
        Pattern::Var(name) => Ok(CoreExpr::Let {
            name: name.clone(),
            value: Box::new(scrut),
            body: Box::new(on_match),
            purity: Purity::TotalPure,
        }),
        Pattern::Lazy(inner) => {
            compile_single_pattern(ctx, scrut, inner, scope, on_match, on_fail, bag)
        }
        Pattern::Or(pats) => {
            let mut acc = on_fail;
            for p in pats.iter().rev() {
                acc = compile_single_pattern(
                    ctx,
                    scrut.clone(),
                    p,
                    scope,
                    on_match.clone(),
                    acc,
                    bag,
                )?;
            }
            Ok(acc)
        }
        Pattern::Unit => Ok(on_match),
        // A `Bool` is a raw `0` or `1`, not a constructor (Emet ADR 0148).
        Pattern::Bool(b) => {
            let (then_br, else_br) = if *b {
                (on_match, on_fail)
            } else {
                (on_fail, on_match)
            };
            Ok(CoreExpr::If {
                cond: Box::new(scrut),
                then_br: Box::new(then_br),
                else_br: Box::new(else_br),
            })
        }
        Pattern::Nat(_) | Pattern::NegNat(_) | Pattern::Rat(_) | Pattern::NegRat(_) => {
            ctx.check_arithmetic("a number pattern", Some(pat.span), scope);
            let is_integer = matches!(&pat.node, Pattern::Nat(_) | Pattern::NegNat(_));
            let repr = match ctx.operand_repr(Some(pat.span), scope) {
                repr @ OperandRepr::Float(_) => repr,
                repr if is_integer => repr,
                _ => OperandRepr::Rat,
            };
            let lit = match (&pat.node, repr) {
                (pattern, OperandRepr::Float(width)) => {
                    let Ok(number) = floating::pattern(width, &pattern_number(pattern)) else {
                        return Ok(on_fail);
                    };
                    CoreLit::Floating(number)
                }
                (Pattern::NegNat(n), OperandRepr::Fixed { ty, .. }) => CoreLit::Fixed {
                    ty,
                    value: BigInt::from_nat(n.clone()).negate(),
                },
                (Pattern::NegNat(n), _) => CoreLit::Int(BigInt::from_nat(n.clone()).negate()),
                (Pattern::Nat(n), OperandRepr::Fixed { ty, .. }) => CoreLit::Fixed {
                    ty,
                    value: BigInt::from_nat(n.clone()),
                },
                (Pattern::Nat(n), _) => CoreLit::Nat(n.clone()),
                (pattern, _) => CoreLit::Rat(pattern_number(pattern)),
            };
            Ok(lit_match(lit, repr, on_match, on_fail))
        }
        Pattern::Char(c) => {
            let lit = CoreLit::Char(*c);
            Ok(lit_match(lit, OperandRepr::Other, on_match, on_fail))
        }
        Pattern::String(s) => {
            let lit = CoreLit::String(s.clone());
            Ok(lit_match(lit, OperandRepr::Other, on_match, on_fail))
        }
        Pattern::Symbol(s) => {
            let lit = CoreLit::Symbol(s.clone());
            Ok(lit_match(lit, OperandRepr::Other, on_match, on_fail))
        }
        Pattern::Tuple(elems) => {
            let vars: Vec<String> = (0..elems.len()).map(|_| ctx.fresh("tup")).collect();
            let sub_pairs: Vec<(CoreExpr, &Spanned<Pattern>)> = vars
                .iter()
                .zip(elems.iter())
                .map(|(v, p)| (CoreExpr::Var(v.clone()), p))
                .collect();
            let sub_body =
                compile_pattern_sequence(ctx, &sub_pairs, scope, on_match, on_fail.clone(), bag)?;
            Ok(CoreExpr::Case {
                scrutinee: Box::new(scrut),
                alts: vec![CoreAlt {
                    pat: CoreAltTag::Tuple { arity: elems.len() },
                    bindings: vars,
                    body: sub_body,
                }],
                default: Some(Box::new(on_fail)),
            })
        }
        Pattern::List(elems) => {
            if elems.is_empty() {
                Ok(CoreExpr::Case {
                    scrutinee: Box::new(scrut),
                    alts: vec![CoreAlt {
                        pat: CoreAltTag::ListNil,
                        bindings: Vec::new(),
                        body: on_match,
                    }],
                    default: Some(Box::new(on_fail)),
                })
            } else {
                let head_var = ctx.fresh("hd");
                let tail_var = ctx.fresh("tl");
                let tail_pat = Spanned::new(Pattern::List(elems[1..].to_vec()), pat.span);
                let tail_body = compile_single_pattern(
                    ctx,
                    CoreExpr::Var(tail_var.clone()),
                    &tail_pat,
                    scope,
                    on_match,
                    on_fail.clone(),
                    bag,
                )?;
                let full_body = compile_single_pattern(
                    ctx,
                    CoreExpr::Var(head_var.clone()),
                    &elems[0],
                    scope,
                    tail_body,
                    on_fail.clone(),
                    bag,
                )?;
                Ok(CoreExpr::Case {
                    scrutinee: Box::new(scrut),
                    alts: vec![CoreAlt {
                        pat: CoreAltTag::ListCons,
                        bindings: vec![head_var, tail_var],
                        body: full_body,
                    }],
                    default: Some(Box::new(on_fail)),
                })
            }
        }
        Pattern::Cons(hd, tl) => {
            let head_var = ctx.fresh("hd");
            let tail_var = ctx.fresh("tl");
            let tail_body = compile_single_pattern(
                ctx,
                CoreExpr::Var(tail_var.clone()),
                tl,
                scope,
                on_match,
                on_fail.clone(),
                bag,
            )?;
            let full_body = compile_single_pattern(
                ctx,
                CoreExpr::Var(head_var.clone()),
                hd,
                scope,
                tail_body,
                on_fail.clone(),
                bag,
            )?;
            Ok(CoreExpr::Case {
                scrutinee: Box::new(scrut),
                alts: vec![CoreAlt {
                    pat: CoreAltTag::ListCons,
                    bindings: vec![head_var, tail_var],
                    body: full_body,
                }],
                default: Some(Box::new(on_fail)),
            })
        }
        Pattern::Con { name, args } => {
            let (tag, ctor_name) = pattern_tag(ctx.pattern_ctor(name), name);
            let vars: Vec<String> = (0..args.len()).map(|_| ctx.fresh("fld")).collect();
            let sub_pairs: Vec<(CoreExpr, &Spanned<Pattern>)> = vars
                .iter()
                .zip(args.iter())
                .map(|(v, p)| (CoreExpr::Var(v.clone()), p))
                .collect();
            let sub_body =
                compile_pattern_sequence(ctx, &sub_pairs, scope, on_match, on_fail.clone(), bag)?;
            Ok(CoreExpr::Case {
                scrutinee: Box::new(scrut),
                alts: vec![CoreAlt {
                    pat: CoreAltTag::Ctor { ctor_name, tag },
                    bindings: vars,
                    body: sub_body,
                }],
                default: Some(Box::new(on_fail)),
            })
        }
        Pattern::AnonRecord { fields, rest } => {
            let lazy = ctx
                .record_site(Some(pat.span))
                .is_some_and(|site| site.lazy);
            let record = ctx.fresh("rec");
            let target = CoreExpr::Var(record.clone());
            let mut matched = on_match;
            if let Some(rest) = rest {
                matched = bind(
                    rest.clone(),
                    CoreExpr::RecordRest {
                        record: Box::new(target.clone()),
                        removed: fields.iter().map(|(label, _)| label.clone()).collect(),
                    },
                    matched,
                );
            }
            // A field that does not match continues with `on_fail` before the fields written
            // after it (Emet ADR 0149).
            for (label, field_pat) in fields.iter().rev() {
                let var = ctx.fresh("rfld");
                let inner = compile_single_pattern(
                    ctx,
                    CoreExpr::Var(var.clone()),
                    field_pat,
                    scope,
                    matched,
                    on_fail.clone(),
                    bag,
                )?;
                matched = bind(
                    var,
                    CoreExpr::RecordGet {
                        record: Box::new(target.clone()),
                        label: label.clone(),
                    },
                    inner,
                );
            }
            Ok(bind(record, forced_if(lazy, scrut), matched))
        }
        Pattern::Record { name, fields } => {
            let meta = ctx.pattern_ctor(name).cloned();
            let (tag, ctor_name) = pattern_tag(meta.as_ref(), name);
            let field_order: Vec<String> = meta
                .and_then(|m| m.field_names)
                .unwrap_or_else(|| fields.iter().map(|(f, _)| f.clone()).collect());
            let vars: Vec<String> = (0..field_order.len()).map(|_| ctx.fresh("rfld")).collect();
            let mut sub_pairs: Vec<(CoreExpr, &Spanned<Pattern>)> = Vec::new();
            for (var, fname) in vars.iter().zip(field_order.iter()) {
                if let Some((_, pat)) = fields.iter().find(|(k, _)| k == fname) {
                    sub_pairs.push((CoreExpr::Var(var.clone()), pat));
                }
            }
            let sub_body =
                compile_pattern_sequence(ctx, &sub_pairs, scope, on_match, on_fail.clone(), bag)?;
            Ok(CoreExpr::Case {
                scrutinee: Box::new(scrut),
                alts: vec![CoreAlt {
                    pat: CoreAltTag::Ctor { ctor_name, tag },
                    bindings: vars,
                    body: sub_body,
                }],
                default: Some(Box::new(on_fail)),
            })
        }
    }
}

/// `value` bound to `name` in `body`.
fn bind(name: String, value: CoreExpr, body: CoreExpr) -> CoreExpr {
    CoreExpr::Let {
        name,
        purity: value.purity(),
        value: Box::new(value),
        body: Box::new(body),
    }
}

fn forced_if(lazy: bool, value: CoreExpr) -> CoreExpr {
    if lazy {
        CoreExpr::Force(Box::new(value))
    } else {
        value
    }
}

/// The tag and the name that a pattern of the constructor `name` matches.
fn pattern_tag(meta: Option<&CtorMeta>, name: &str) -> (u32, String) {
    meta.map_or_else(|| (0, name.to_owned()), |m| (m.tag, m.ctor_name.clone()))
}

fn infer_expr_type_head(ctx: &LowerCtx, expr: &Expr, scope: &FnLowerScope) -> Option<String> {
    match expr {
        Expr::Nat(_) => Some("Int".to_owned()),
        Expr::Neg(inner) => match &inner.node {
            Expr::Nat(_) => Some("Int".to_owned()),
            _ => infer_expr_type_head(ctx, &inner.node, scope),
        },
        Expr::Char(_) => Some("Char".to_owned()),
        Expr::String(_) | Expr::Symbol(_) => Some("String".to_owned()),
        Expr::Unit => Some("Unit".to_owned()),
        Expr::Con(name) => {
            if name == "True" || name == "False" {
                Some("Bool".to_owned())
            } else {
                ctx.lookup_ctor(&scope.module_id, name)
                    .map(|m| m.type_name.clone())
            }
        }
        Expr::Record { name, .. } => ctx
            .lookup_ctor(&scope.module_id, name)
            .map(|m| m.type_name.clone()),
        Expr::Tuple(xs) => Some(format!("__Tuple{}", xs.len())),
        Expr::List(_) => Some("List".to_owned()),
        Expr::Var(v) => {
            if scope.is_local(v) {
                return scope.var_types.get(v).cloned();
            }
            ctx.fn_ret_types.get(&scope.global(v)).cloned()
        }
        Expr::BinOp { op, lhs, rhs } => match op {
            BinOp::Eq
            | BinOp::Ne
            | BinOp::Lt
            | BinOp::Le
            | BinOp::Gt
            | BinOp::Ge
            | BinOp::And
            | BinOp::Or => Some("Bool".to_owned()),
            BinOp::Concat => infer_expr_type_head(ctx, &lhs.node, scope),
            BinOp::Cons => Some("List".to_owned()),
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
                infer_expr_type_head(ctx, &lhs.node, scope)
                    .or_else(|| infer_expr_type_head(ctx, &rhs.node, scope))
                    .or_else(|| Some("Int".to_owned()))
            }
        },
        Expr::Ternary {
            then_br, else_br, ..
        } => infer_expr_type_head(ctx, &then_br.node, scope)
            .or_else(|| infer_expr_type_head(ctx, &else_br.node, scope)),
        Expr::Qualified(segs) => infer_qualified_ret_head(ctx, segs, scope),
        Expr::FieldAccess { target, field } => {
            if let Some((alias, segs)) = extract_field_chain(&target.node, field)
                && let Some(mod_id) = scope.qualified_aliases.get(alias)
                && let Some(sym) = segs.last()
            {
                if let Some(hs_sym) = ctx
                    .haskell_qualified_symbols
                    .get(&(mod_id.clone(), (*sym).to_owned()))
                    && let Some(rt) = ctx.fn_ret_types.get(hs_sym)
                {
                    return Some(rt.clone());
                }
                let mangled = mangle_module_symbol(mod_id, false, sym);
                if let Some(rt) = ctx.fn_ret_types.get(&mangled) {
                    return Some(rt.clone());
                }
                if let Some(rt) = std_qualified_ret_head(alias, sym) {
                    return Some(rt.to_owned());
                }
            }
            None
        }
        Expr::App(_, _) => {
            let mut head = expr;
            while let Expr::App(f, _) = head {
                head = &f.node;
            }
            match head {
                Expr::Con(c) => ctx
                    .lookup_ctor(&scope.module_id, c)
                    .map(|m| m.type_name.clone()),
                Expr::Var(v) if scope.is_local(v) => None,
                Expr::Var(v) => ctx.fn_ret_types.get(&scope.global(v)).cloned(),
                Expr::Qualified(segs) => infer_qualified_ret_head(ctx, segs, scope),
                Expr::FieldAccess { target, field } => {
                    if let Some((alias, segs)) = extract_field_chain(&target.node, field) {
                        if let Some(mod_id) = scope.qualified_aliases.get(alias)
                            && let Some(sym) = segs.last()
                        {
                            if let Some(hs_sym) = ctx
                                .haskell_qualified_symbols
                                .get(&(mod_id.clone(), (*sym).to_owned()))
                                && let Some(rt) = ctx.fn_ret_types.get(hs_sym)
                            {
                                return Some(rt.clone());
                            }
                            let mangled = mangle_module_symbol(mod_id, false, sym);
                            if let Some(rt) = ctx.fn_ret_types.get(&mangled) {
                                return Some(rt.clone());
                            }
                        }
                        if let Some(sym) = segs.last()
                            && let Some(rt) = std_qualified_ret_head(alias, sym)
                        {
                            return Some(rt.to_owned());
                        }
                    }
                    None
                }
                _ => None,
            }
        }
        Expr::Assume { body, .. } | Expr::Lazy(body) => {
            infer_expr_type_head(ctx, &body.node, scope)
        }
        _ => None,
    }
}

fn infer_qualified_ret_head(
    ctx: &LowerCtx,
    segs: &[String],
    scope: &FnLowerScope,
) -> Option<String> {
    let (sym, prefix) = segs.split_last()?;
    if prefix.len() == 1
        && let Some(rt) = std_qualified_ret_head(prefix[0].as_str(), sym)
    {
        return Some(rt.to_owned());
    }
    let key = prefix.join("::");
    if let Some(mod_id) = scope.qualified_aliases.get(&key) {
        if let Some(hs_sym) = ctx
            .haskell_qualified_symbols
            .get(&(mod_id.clone(), sym.clone()))
            && let Some(rt) = ctx.fn_ret_types.get(hs_sym)
        {
            return Some(rt.clone());
        }
        let mangled = mangle_module_symbol(mod_id, false, sym);
        if let Some(rt) = ctx.fn_ret_types.get(&mangled) {
            return Some(rt.clone());
        }
    }
    if let Some(alias) = prefix.last()
        && let Some(rt) = std_qualified_ret_head(alias, sym)
    {
        return Some(rt.to_owned());
    }
    None
}

fn std_qualified_ret_head(alias: &str, sym: &str) -> Option<&'static str> {
    match alias {
        "ByteString" => match sym {
            "empty" | "pack" | "singleton" | "append" | "concat" | "slice" | "fromBytes"
            | "take" | "drop" | "reverse" | "map" | "filter" | "cons" | "snoc" | "tail"
            | "init" | "intercalate" | "__min" | "__max" => Some("ByteString"),
            _ => None,
        },
        "Bytes" => match sym {
            "empty" | "fromList" | "singleton" | "concat" | "concatList" | "slice" => Some("Bytes"),
            _ => None,
        },
        "Text" => match sym {
            "empty" | "pack" | "singleton" | "cons" | "snoc" | "append" | "concat" | "take"
            | "drop" | "reverse" | "map" | "filter" | "replace" | "strip" | "stripStart"
            | "stripEnd" | "toLower" | "toUpper" | "intercalate" | "unlines" | "unwords"
            | "justifyLeft" | "justifyRight" | "center" | "__min" | "__max" => Some("Text"),
            _ => None,
        },
        "Encoding" => match sym {
            "encodeUtf8" => Some("ByteString"),
            "decodeUtf8Lenient" => Some("Text"),
            _ => None,
        },
        "Haskell" => match sym {
            "toInt" | "toInteger" | "toOrdering" => Some("Int"),
            "toDouble" => Some("Double"),
            "toFloat" => Some("Float"),
            "toChar" => Some("Char"),
            "toBool" => Some("Bool"),
            "toString" => Some("String"),
            "toText" => Some("Text"),
            "toByteString" => Some("ByteString"),
            _ => None,
        },
        _ => None,
    }
}

fn extract_field_chain<'a>(
    target: &'a Expr,
    last_field: &'a str,
) -> Option<(&'a str, Vec<&'a str>)> {
    let mut segs = vec![last_field];
    let mut cur = target;
    while let Expr::FieldAccess {
        target: inner,
        field,
    } = cur
    {
        segs.push(field.as_str());
        cur = &inner.node;
    }
    if let Expr::Var(root) = cur {
        segs.reverse();
        Some((root.as_str(), segs))
    } else {
        None
    }
}

/// The function of the standard library that the qualified name `segs` means although its
/// qualifier is also the name of the imported Haskell module `mod_id`. The type checker reads
/// such a name as the one of the standard library, also when the Haskell module has a function
/// of that name. `List.map` is one after `import hs::Data::List::{intersperse}`.
fn std_export_behind_haskell(
    segs: &[String],
    mod_id: &str,
    haskell_qualified: &BTreeMap<(String, String), String>,
) -> Option<crate::stdlib::StdExportSig> {
    let start = (mod_id.to_owned(), String::new());
    let is_haskell = haskell_qualified
        .range(start..)
        .next()
        .is_some_and(|((module, _), _)| module == mod_id);
    is_haskell
        .then(|| crate::stdlib::lookup_qualified_segs(segs))
        .flatten()
}

fn resolve_qualified_symbol(
    segs: &[String],
    scope: &FnLowerScope,
    haskell_qualified: &BTreeMap<(String, String), String>,
) -> String {
    if segs.len() >= 2 {
        let mod_part = segs[..segs.len() - 1].join("::");
        let sym = &segs[segs.len() - 1];
        if let Some(mod_id) = scope
            .qualified_aliases
            .get(&mod_part)
            .or_else(|| scope.qualified_aliases.get(&segs[0]))
        {
            if let Some(spec) = std_export_behind_haskell(segs, mod_id, haskell_qualified) {
                return spec.canonical.to_owned();
            }
            if let Some(hs_sym) = haskell_qualified.get(&(mod_id.clone(), sym.clone())) {
                return hs_sym.clone();
            }
            return mangle_module_symbol(mod_id, false, sym);
        }
        if let Some(spec) = crate::stdlib::lookup_qualified_segs(segs) {
            return spec.canonical.to_owned();
        }
    }
    segs.join("::")
}

fn resolve_qualified_symbol_arity(
    segs: &[String],
    scope: &FnLowerScope,
    fn_arities: &BTreeMap<String, usize>,
    haskell_qualified: &BTreeMap<(String, String), String>,
) -> (String, Option<usize>) {
    let resolved = resolve_qualified_symbol(segs, scope, haskell_qualified);
    let arity = fn_arities
        .get(&resolved)
        .copied()
        .or_else(|| crate::stdlib::lookup_qualified_segs(segs).map(|s| s.arity));
    (resolved, arity)
}

fn extract_erased_params(mut ty: &TypeExpr) -> Vec<bool> {
    let mut out = Vec::new();
    loop {
        match ty {
            TypeExpr::Forall { ty: inner, .. }
            | TypeExpr::Constrained { ty: inner, .. }
            | TypeExpr::EffectAnnotated { ty: inner, .. } => ty = &inner.node,
            TypeExpr::Fun {
                multiplicity, ret, ..
            }
            | TypeExpr::DepFun {
                multiplicity, ret, ..
            } => {
                out.push(*multiplicity == Multiplicity::Zero);
                ty = &ret.node;
            }
            _ => break,
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn lower_known_application(
    ctx: &mut LowerCtx,
    name: String,
    mut args: Vec<CoreExpr>,
    arity: usize,
    tail: bool,
    span: Option<ByteRange>,
    scope: &FnLowerScope,
    bag: &mut DiagnosticBag,
) -> CoreExpr {
    if let Some(erased) = ctx.fn_erased_params.get(&name) {
        let mut kept = Vec::with_capacity(args.len());
        for (i, a) in args.into_iter().enumerate() {
            if !erased.get(i).copied().unwrap_or(false) {
                kept.push(a);
            }
        }
        args = kept;
    }
    let witnesses = ctx.effect_witness_args(&name, span, scope, bag);
    let witness_count = witnesses.len();
    if witness_count > 0 {
        let mut with_witnesses = witnesses;
        with_witnesses.extend(args);
        args = with_witnesses;
    }
    // Only the pure Category instance produces a directly callable value.
    if name == "Category.cid" && !args.is_empty() {
        let input = args.remove(0);
        if args.is_empty() {
            input
        } else {
            CoreExpr::CallClosure {
                callee: Box::new(input),
                args,
                is_tail: tail,
            }
        }
    } else {
        ctx.ensure_typeclass_builtin(&name);
        ctx.saturated(name, args, arity + witness_count, tail)
    }
}

fn build_saturated_call(
    func: String,
    mut args: Vec<CoreExpr>,
    arity: usize,
    is_tail: bool,
) -> CoreExpr {
    if args.len() < arity {
        CoreExpr::Closure {
            func,
            captures: args,
        }
    } else if args.len() > arity {
        let rest = args.split_off(arity);
        let callee = CoreExpr::App {
            func,
            args,
            is_tail: false,
        };
        CoreExpr::CallClosure {
            callee: Box::new(callee),
            args: rest,
            is_tail,
        }
    } else {
        CoreExpr::App {
            func,
            args,
            is_tail,
        }
    }
}

fn lift_tail_resume_body(expr: &CoreExpr) -> Option<CoreExpr> {
    match expr {
        CoreExpr::Resume(inner) => Some((**inner).clone()),
        CoreExpr::Let {
            name,
            value,
            body,
            purity,
        } => {
            let lifted_body = lift_tail_resume_body(body)?;
            Some(CoreExpr::Let {
                name: name.clone(),
                value: value.clone(),
                body: Box::new(lifted_body),
                purity: *purity,
            })
        }
        CoreExpr::Assume { cond, body } => {
            let lifted_body = lift_tail_resume_body(body)?;
            Some(CoreExpr::Assume {
                cond: cond.clone(),
                body: Box::new(lifted_body),
            })
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let t = lift_tail_resume_body(then_br)?;
            let e = lift_tail_resume_body(else_br)?;
            Some(CoreExpr::If {
                cond: cond.clone(),
                then_br: Box::new(t),
                else_br: Box::new(e),
            })
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            let mut new_alts = Vec::with_capacity(alts.len());
            for a in alts {
                let b = lift_tail_resume_body(&a.body)?;
                new_alts.push(CoreAlt {
                    pat: a.pat.clone(),
                    bindings: a.bindings.clone(),
                    body: b,
                });
            }
            let new_def = match default {
                Some(d) => Some(Box::new(lift_tail_resume_body(d)?)),
                None => None,
            };
            Some(CoreExpr::Case {
                scrutinee: scrutinee.clone(),
                alts: new_alts,
                default: new_def,
            })
        }
        _ => None,
    }
}

fn lower_spanned_expr(
    ctx: &mut LowerCtx,
    expr: &crate::syntax::Spanned<Expr>,
    scope: &FnLowerScope,
    tail_pos: bool,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    match ctx.lower_number(expr, scope) {
        Some(LoweredNumber::Literal(literal)) => return Ok(literal),
        Some(LoweredNumber::Conversion(func)) => {
            let value = lower_expr(ctx, &expr.node, Some(expr.span), scope, false, bag)?;
            return Ok(CoreExpr::App {
                func,
                args: vec![value],
                is_tail: false,
            });
        }
        None => {}
    }
    lower_expr(ctx, &expr.node, Some(expr.span), scope, tail_pos, bag)
}

fn lower_expr(
    ctx: &mut LowerCtx,
    expr: &Expr,
    span: Option<ByteRange>,
    scope: &FnLowerScope,
    tail_pos: bool,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    if let Some(method) = ctx.comparison_method(expr, span, scope, bag) {
        return Ok(ctx.apply_comparison(method, Vec::new(), false));
    }
    if let Some((func, arity)) = ctx.planned_standard(expr, span, scope, bag) {
        return Ok(ctx.saturated(func, Vec::new(), arity, tail_pos));
    }
    if let Some((func, arity)) = ctx.written_standard(expr, span, scope, bag) {
        return Ok(ctx.saturated(func, Vec::new(), arity, tail_pos));
    }
    if let Some((func, arity)) = class_method_target(ctx, expr, span, scope) {
        ctx.record_reference(&func, span, scope);
        ctx.ensure_typeclass_builtin(&func);
        return Ok(ctx.saturated(func, Vec::new(), arity, tail_pos));
    }
    match expr {
        Expr::Var(v) => {
            if let Some(wf) = scope.where_fns.get(v) {
                let mut captures: Vec<_> = wf.captures.iter().cloned().map(CoreExpr::Var).collect();
                let func = wf.lifted_name.clone();
                let witnesses = ctx.effect_witness_args(&func, span, scope, bag);
                let arity = wf.own_arity + captures.len() + witnesses.len();
                captures.extend(witnesses);
                let func = ctx.where_fn_name(&func, span, scope);
                return Ok(ctx.saturated(func, captures, arity, tail_pos));
            }
            if scope.locals.contains(v) {
                return Ok(CoreExpr::Var(v.clone()));
            }
            let mut resolved = scope.global(v);
            if let Some(copy) = ctx
                .declared_method(v, span, scope, bag)
                .or_else(|| ctx.constrained_call(&resolved, span, scope, bag))
                .or_else(|| ctx.number_copy(&resolved, span, scope))
            {
                resolved = copy;
            }
            if let Some(&arity) = ctx.fn_arities.get(&resolved) {
                ctx.record_reference(&resolved, span, scope);
                ctx.ensure_typeclass_builtin(&resolved);
                Ok(lower_known_application(
                    ctx,
                    resolved,
                    Vec::new(),
                    arity,
                    tail_pos,
                    span,
                    scope,
                    bag,
                ))
            } else {
                Ok(CoreExpr::Var(resolved))
            }
        }
        Expr::Qualified(segs) => {
            if let Some(meta) = ctx.qualified_std_ctor(segs, scope) {
                return Ok(ctx.apply_ctor(&meta, Vec::new()));
            }
            if segs.len() >= 2
                && let Some(sym) = segs.last()
            {
                let mod_part = segs[..segs.len() - 1].join("::");
                if let Some(mod_id) = scope
                    .qualified_aliases
                    .get(&mod_part)
                    .or_else(|| scope.qualified_aliases.get(&segs[0]))
                    && !ctx
                        .haskell_qualified_symbols
                        .contains_key(&(mod_id.clone(), sym.clone()))
                    && std_export_behind_haskell(segs, mod_id, &ctx.haskell_qualified_symbols)
                        .is_none()
                    && let Some(reason) = ctx
                        .haskell_ineligible_symbols
                        .get(&(mod_id.clone(), sym.clone()))
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E03006"),
                        Span::new("", 1, 1, span.unwrap_or(ByteRange::new(0, 0))),
                        format!(
                            "Haskell symbol `{}` cannot cross the Emet boundary: {reason}",
                            segs.join(".")
                        ),
                    ));
                    return Err(bag.clone());
                }
            }
            let (resolved, arity_opt) = resolve_qualified_symbol_arity(
                segs,
                scope,
                &ctx.fn_arities,
                &ctx.haskell_qualified_symbols,
            );
            let copy = ctx.reference_copy(&resolved, span, scope, bag);
            let (resolved, arity_opt) = copy.unwrap_or((resolved, arity_opt));
            if let Some(arity) = arity_opt {
                ctx.record_reference(&resolved, span, scope);
                ctx.ensure_typeclass_builtin(&resolved);
                Ok(lower_known_application(
                    ctx,
                    resolved,
                    Vec::new(),
                    arity,
                    tail_pos,
                    span,
                    scope,
                    bag,
                ))
            } else {
                Ok(CoreExpr::Var(resolved))
            }
        }
        Expr::Con(name) => {
            if name == "True" {
                return Ok(CoreExpr::Lit(CoreLit::Bool(true)));
            }
            if name == "False" {
                return Ok(CoreExpr::Lit(CoreLit::Bool(false)));
            }
            Ok(ctx.lower_ctor_application(&scope.module_id, name, Vec::new()))
        }
        Expr::Unit => Ok(CoreExpr::Lit(CoreLit::Unit)),
        Expr::Nat(n) => Ok(CoreExpr::Lit(CoreLit::Nat(n.clone()))),
        Expr::Rat(r) => Ok(CoreExpr::Lit(CoreLit::Rat(r.clone()))),
        Expr::Char(c) => Ok(CoreExpr::Lit(CoreLit::Char(*c))),
        Expr::String(s) => Ok(CoreExpr::Lit(CoreLit::String(s.clone()))),
        Expr::Symbol(s) => Ok(CoreExpr::Lit(CoreLit::Symbol(s.clone()))),
        Expr::Tuple(xs) => {
            let mut items = Vec::with_capacity(xs.len());
            for x in xs {
                items.push(lower_spanned_expr(ctx, x, scope, false, bag)?);
            }
            Ok(CoreExpr::MakeTuple(items))
        }
        Expr::List(xs) => {
            let mut items = Vec::with_capacity(xs.len());
            for x in xs {
                items.push(lower_spanned_expr(ctx, x, scope, false, bag)?);
            }
            Ok(CoreExpr::MakeList(items))
        }
        Expr::AnonRecord { fields } => {
            // The values are evaluated in the order in which they are written, before the
            // fields are sorted (Emet ADR 0149).
            let mut bindings = Vec::with_capacity(fields.len());
            let mut sorted = Vec::with_capacity(fields.len());
            for (label, value) in fields {
                let value = lower_spanned_expr(ctx, value, scope, false, bag)?;
                let var = ctx.fresh("rfld");
                sorted.push((label.clone(), CoreExpr::Var(var.clone())));
                bindings.push((var, value));
            }
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(bindings.into_iter().rev().fold(
                CoreExpr::RecordMake { fields: sorted },
                |body, (var, value)| bind(var, value, body),
            ))
        }
        Expr::RecordUpdate { base, ops } => {
            let lazy = ctx.record_site(span).is_some_and(|site| site.lazy);
            let base = lower_spanned_expr(ctx, base, scope, false, bag)?;
            let record = ctx.fresh("rec");
            let mut bindings = vec![(record.clone(), forced_if(lazy, base))];
            let mut updated = CoreExpr::Var(record);
            for op in ops {
                let value = lower_spanned_expr(ctx, &op.value, scope, false, bag)?;
                let var = ctx.fresh("rfld");
                updated = CoreExpr::RecordSet {
                    record: Box::new(updated),
                    label: op.field.clone(),
                    value: Box::new(CoreExpr::Var(var.clone())),
                };
                bindings.push((var, value));
            }
            Ok(bindings
                .into_iter()
                .rev()
                .fold(updated, |body, (var, value)| bind(var, value, body)))
        }
        Expr::Record { name, fields } => {
            let meta = ctx.lookup_ctor(&scope.module_id, name).cloned();
            let ordered_names: Vec<String> = meta
                .as_ref()
                .and_then(|m| m.field_names.clone())
                .unwrap_or_else(|| fields.iter().map(|(k, _)| k.clone()).collect());
            let mut lowered_fields = Vec::with_capacity(ordered_names.len());
            let strict = meta
                .as_ref()
                .and_then(|m| ctx.haskell_strict_fields.get(&m.ctor_name).cloned());
            for (i, fname) in ordered_names.iter().enumerate() {
                if let Some((_, fexpr)) = fields.iter().find(|(k, _)| k == fname) {
                    lowered_fields.push(match &strict {
                        Some(strict) => {
                            let is_strict = strict.get(i).copied().unwrap_or(false);
                            lower_haskell_arg(ctx, fexpr, is_strict, scope, bag)?
                        }
                        None => lower_spanned_expr(ctx, fexpr, scope, false, bag)?,
                    });
                }
            }
            Ok(CoreExpr::MakeCon {
                type_name: meta
                    .as_ref()
                    .map_or_else(|| name.clone(), |m| m.type_name.clone()),
                type_module: meta.as_ref().and_then(|m| m.type_module.clone()),
                tag: meta.as_ref().map_or(0, |m| m.tag),
                ctor_name: meta
                    .as_ref()
                    .map_or_else(|| name.clone(), |m| m.ctor_name.clone()),
                field_names: Some(ordered_names),
                fields: lowered_fields,
            })
        }
        Expr::FieldAccess { target, field } => {
            if let Some((root_var, rest_segs)) = extract_field_chain(&target.node, field)
                && !scope.is_local(root_var)
            {
                let (mod_key, sym) = match rest_segs.split_last() {
                    Some((last, prefix)) => {
                        let key = if prefix.is_empty() {
                            root_var.to_owned()
                        } else {
                            format!("{root_var}::{}", prefix.join("::"))
                        };
                        (key, (*last).to_owned())
                    }
                    None => (root_var.to_owned(), field.clone()),
                };
                if let Some(mod_id) = scope.qualified_aliases.get(&mod_key).or_else(|| {
                    rest_segs
                        .len()
                        .checked_sub(2)
                        .and_then(|idx| scope.qualified_aliases.get(rest_segs[idx]))
                }) {
                    let segs: Vec<String> = mod_key
                        .split("::")
                        .chain([sym.as_str()])
                        .map(str::to_owned)
                        .collect();
                    if std_export_behind_haskell(&segs, mod_id, &ctx.haskell_qualified_symbols)
                        .is_some()
                    {
                        return lower_expr(ctx, &Expr::Qualified(segs), span, scope, tail_pos, bag);
                    }
                    if let Some(hs_sym) = ctx
                        .haskell_qualified_symbols
                        .get(&(mod_id.clone(), sym.clone()))
                    {
                        return Ok(CoreExpr::Var(hs_sym.clone()));
                    }
                    if let Some(reason) = ctx
                        .haskell_ineligible_symbols
                        .get(&(mod_id.clone(), sym.clone()))
                    {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::from_static("E03006"),
                            Span::new("", 1, 1, span.unwrap_or(ByteRange::new(0, 0))),
                            format!(
                                "Haskell symbol `{mod_key}.{sym}` cannot cross the Emet boundary: {reason}"
                            ),
                        ));
                        return Err(bag.clone());
                    }
                    let symbol = mangle_module_symbol(mod_id, false, &sym);
                    return Ok(match ctx.reference_copy(&symbol, span, scope, bag) {
                        Some((func, arity)) => {
                            ctx.saturated(func, Vec::new(), arity.unwrap_or(0), tail_pos)
                        }
                        None => CoreExpr::Var(symbol),
                    });
                }
            }
            let site = ctx.record_site(span);
            // A function of a host module has no record; the names of modules start with a
            // capital letter.
            let of_module = extract_field_chain(&target.node, field)
                .is_some_and(|(root, _)| root.starts_with(char::is_uppercase));
            if site.is_none() && !of_module && !ctx.class_sites.is_empty() {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E09003"),
                    Span::new("", 1, 1, span.unwrap_or(ByteRange::new(0, 0))),
                    format!("the type of the record is not known for field `{field}`"),
                ));
                return Err(bag.clone());
            }
            let lazy = site.as_ref().is_some_and(|site| site.lazy);
            let target = forced_if(lazy, lower_spanned_expr(ctx, target, scope, false, bag)?);
            Ok(match site.map(|site| site.target) {
                Some(RecordTarget::Structural) => {
                    // The backend splits an expression at `perform` in the value of a
                    // `Let`, but not in the operand of a record operation.
                    let record = ctx.fresh("rec");
                    bind(
                        record.clone(),
                        target,
                        CoreExpr::RecordGet {
                            record: Box::new(CoreExpr::Var(record)),
                            label: field.clone(),
                        },
                    )
                }
                Some(RecordTarget::Nominal(name)) => CoreExpr::FieldGet {
                    target: Box::new(target),
                    field: field.clone(),
                    type_name: Some(name),
                },
                None => CoreExpr::FieldGet {
                    target: Box::new(target),
                    field: field.clone(),
                    type_name: None,
                },
            })
        }
        Expr::Neg(inner) => {
            // Fold literal `-N` directly into Int/Rat literal when possible.
            match &inner.node {
                Expr::Nat(n) => Ok(CoreExpr::Lit(CoreLit::Int(
                    BigInt::from_nat(n.clone()).negate(),
                ))),
                Expr::Rat(r) => Ok(CoreExpr::Lit(CoreLit::Rat(r.negate()))),
                _ => {
                    ctx.check_arithmetic("`-`", span, scope);
                    Ok(CoreExpr::Prim {
                        op: PrimOp::Neg,
                        repr: ctx.operand_repr(span, scope),
                        args: vec![lower_spanned_expr(ctx, inner, scope, false, bag)?],
                    })
                }
            }
        }
        Expr::Lazy(inner) => lower_lazy_thunk(ctx, inner, scope, bag),
        Expr::App(_, _) => lower_app_chain(ctx, expr, scope, tail_pos, bag),
        Expr::BinOp { op, lhs, rhs } => match op {
            BinOp::And => {
                let l = lower_spanned_expr(ctx, lhs, scope, false, bag)?;
                let r = lower_spanned_expr(ctx, rhs, scope, tail_pos, bag)?;
                Ok(CoreExpr::If {
                    cond: Box::new(l),
                    then_br: Box::new(r),
                    else_br: Box::new(CoreExpr::Lit(CoreLit::Bool(false))),
                })
            }
            BinOp::Or => {
                let l = lower_spanned_expr(ctx, lhs, scope, false, bag)?;
                let r = lower_spanned_expr(ctx, rhs, scope, tail_pos, bag)?;
                Ok(CoreExpr::If {
                    cond: Box::new(l),
                    then_br: Box::new(CoreExpr::Lit(CoreLit::Bool(true))),
                    else_br: Box::new(r),
                })
            }
            other => {
                let l = lower_spanned_expr(ctx, lhs, scope, false, bag)?;
                let r = lower_spanned_expr(ctx, rhs, scope, false, bag)?;
                // The standard library has no types from the type checker.
                if !ctx.class_sites.contains_key(&scope.module_id)
                    && matches!(
                        other,
                        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                    )
                {
                    let lhs_ty = infer_expr_type_head(ctx, &lhs.node, scope);
                    let rhs_ty = infer_expr_type_head(ctx, &rhs.node, scope);
                    if matches!(lhs_ty.as_deref(), Some("ByteString" | "Bytes"))
                        || matches!(rhs_ty.as_deref(), Some("ByteString" | "Bytes"))
                    {
                        let cmp = CoreExpr::App {
                            func: "ByteString.__compare".to_owned(),
                            args: vec![l, r],
                            is_tail: false,
                        };
                        return Ok(CoreExpr::Prim {
                            op: map_binop(*other),
                            repr: OperandRepr::Exact,
                            args: vec![cmp, CoreExpr::Lit(CoreLit::Int(BigInt::zero()))],
                        });
                    }
                    if matches!(lhs_ty.as_deref(), Some("Text"))
                        || matches!(rhs_ty.as_deref(), Some("Text"))
                    {
                        let cmp = CoreExpr::App {
                            func: "Text.__compare".to_owned(),
                            args: vec![l, r],
                            is_tail: false,
                        };
                        return Ok(CoreExpr::Prim {
                            op: map_binop(*other),
                            repr: OperandRepr::Exact,
                            args: vec![cmp, CoreExpr::Lit(CoreLit::Int(BigInt::zero()))],
                        });
                    }
                }
                if *other == BinOp::Concat {
                    let ty =
                        span.and_then(|sp| ctx.class_sites.get(&scope.module_id)?.appends.get(&sp));
                    let lowered = ctx.append_sites.lower(ty, vec![l, r]);
                    ctx.record_reference(appends::UNDECIDED, span, scope);
                    return Ok(lowered);
                }
                let op = map_binop(*other);
                if op.compares() && *other != BinOp::Cons {
                    let kind = if matches!(op, PrimOp::Eq | PrimOp::Ne) {
                        CompareKind::Eq
                    } else {
                        CompareKind::Ord
                    };
                    if op == PrimOp::Ne
                        && let Some(neq) = ctx.written_neq(span, scope, bag)
                    {
                        let arity = ctx.fn_arities.get(&neq).copied().unwrap_or(2);
                        return Ok(ctx.saturated(neq, vec![l, r], arity, tail_pos));
                    }
                    if let Some(comparer) = ctx.planned_comparer(kind, span, scope, bag) {
                        return Ok(ctx.planned_operator(op, &comparer, l, r, false));
                    }
                }
                let repr = match other {
                    BinOp::Concat | BinOp::Cons => OperandRepr::Other,
                    _ if map_binop(*other).compares() => ctx.comparison_repr(span, scope),
                    _ => {
                        ctx.check_arithmetic(&format!("`{}`", other.symbol()), span, scope);
                        ctx.operand_repr(span, scope)
                    }
                };
                Ok(CoreExpr::Prim {
                    op: map_binop(*other),
                    repr,
                    args: vec![l, r],
                })
            }
        },
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            let c = lower_spanned_expr(ctx, cond, scope, false, bag)?;
            let t = lower_spanned_expr(ctx, then_br, scope, tail_pos, bag)?;
            let e = lower_spanned_expr(ctx, else_br, scope, tail_pos, bag)?;
            Ok(CoreExpr::If {
                cond: Box::new(c),
                then_br: Box::new(t),
                else_br: Box::new(e),
            })
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            let scrut = lower_spanned_expr(ctx, scrutinee, scope, false, bag)?;
            let scrut_ty = infer_expr_type_head(ctx, &scrutinee.node, scope);
            let scrut_te = match &scrutinee.node {
                Expr::Var(v) => scope.var_type_exprs.get(v).cloned(),
                _ => None,
            };
            let scrut_var = ctx.fresh("scrut");
            let mut acc = CoreExpr::MatchFail;
            for (rev_idx, br) in branches.iter().rev().enumerate() {
                let mut br_scope = scope.clone();
                br_scope.bind_pattern(&br.node.pat.node);
                if let Some(ty) = &scrut_ty {
                    bind_pattern_var_types(&br.node.pat.node, ty, &mut br_scope.var_types);
                }
                if let Some(te) = &scrut_te {
                    bind_pattern_type_exprs(&br.node.pat.node, te, &mut br_scope);
                }
                // A guard that fails continues with the next arm, like a
                // pattern that fails (Emet ADR 0136).
                let next_j = (rev_idx > 0).then(|| ctx.fresh("case_next"));
                let on_fail = fail_continuation(next_j.as_deref());
                let arm_body =
                    lower_eq_body(ctx, &br.node.body, &br_scope, tail_pos, &on_fail, bag)?;
                let matched = compile_single_pattern(
                    ctx,
                    CoreExpr::Var(scrut_var.clone()),
                    &br.node.pat,
                    &br_scope,
                    arm_body,
                    on_fail,
                    bag,
                )?;
                acc = join_next(next_j, acc, matched);
            }
            Ok(CoreExpr::Let {
                name: scrut_var,
                value: Box::new(scrut),
                body: Box::new(acc),
                purity: Purity::TotalPure,
            })
        }
        Expr::Assume { cond, body } => {
            let c = lower_spanned_expr(ctx, cond, scope, false, bag)?;
            let b = lower_spanned_expr(ctx, body, scope, tail_pos, bag)?;
            Ok(CoreExpr::Assume {
                cond: Box::new(c),
                body: Box::new(b),
            })
        }
        Expr::Perform { effect, op, args } => {
            let mut lowered_args = Vec::with_capacity(args.len());
            for a in args {
                lowered_args.push(lower_spanned_expr(ctx, a, scope, false, bag)?);
            }
            let resolved_eff = if effect.is_some() {
                effect.clone()
            } else {
                ctx.get_op_effects(op).and_then(|cands| {
                    if cands.len() == 1 {
                        Some(cands[0].clone())
                    } else {
                        None
                    }
                })
            };
            if let Some(site) = span
                && let Some(ty) = ctx
                    .class_sites
                    .get(&scope.module_id)
                    .and_then(|sites| sites.effect_labels.get(&site))
                && unresolved_effect_key(ty, scope)
            {
                bag.push(effect_key_diagnostic(&scope.module_id, site, ty));
            }
            let effect_key = span
                .and_then(|site| {
                    ctx.class_sites
                        .get(&scope.module_id)?
                        .effect_labels
                        .get(&site)
                })
                .filter(|_| {
                    resolved_eff
                        .as_deref()
                        .is_some_and(|name| !crate::effects::is_protected_host_effect(name))
                })
                .and_then(|ty| effect_key(ty, scope));
            Ok(CoreExpr::Perform {
                effect: resolved_eff,
                op: op.clone(),
                effect_key,
                args: lowered_args,
            })
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            let lowered_body = lower_spanned_expr(ctx, body, scope, false, bag)?;
            let ret = if let Some(rc) = return_clauses.first() {
                let mut ret_scope = scope.clone();
                ret_scope.bind_pattern(&rc.node.pat.node);
                let body_ty = infer_expr_type_head(ctx, &body.node, scope);
                if let Some(ty) = &body_ty {
                    bind_pattern_var_types(&rc.node.pat.node, ty, &mut ret_scope.var_types);
                }
                let lowered_ret =
                    lower_spanned_expr(ctx, &rc.node.body, &ret_scope, tail_pos, bag)?;
                match &rc.node.pat.node {
                    Pattern::Var(v) => Some((v.clone(), Box::new(lowered_ret))),
                    Pattern::Wildcard | Pattern::Unit => {
                        let v = ctx.fresh("ret");
                        Some((v, Box::new(lowered_ret)))
                    }
                    _ => {
                        let v = ctx.fresh("ret");
                        let wrapped = compile_single_pattern(
                            ctx,
                            CoreExpr::Var(v.clone()),
                            &rc.node.pat,
                            scope,
                            lowered_ret,
                            CoreExpr::MatchFail,
                            bag,
                        )?;
                        Some((v, Box::new(wrapped)))
                    }
                }
            } else {
                None
            };

            let mut handlers = Vec::with_capacity(op_clauses.len());
            for clause in op_clauses {
                let raw_kind = classify_handler_clause(&clause.node.body.node);
                let mut params = Vec::with_capacity(clause.node.params.len());
                let mut non_trivial: Vec<(CoreExpr, &Spanned<Pattern>)> = Vec::new();
                let mut clause_scope = scope.clone();
                for pat in &clause.node.params {
                    clause_scope.bind_pattern(&pat.node);
                    match &pat.node {
                        Pattern::Var(v) => params.push(v.clone()),
                        Pattern::Wildcard | Pattern::Unit => params.push(ctx.fresh("hp")),
                        _ => {
                            let pvar = ctx.fresh("hp");
                            params.push(pvar.clone());
                            non_trivial.push((CoreExpr::Var(pvar), pat));
                        }
                    }
                }
                let inner_body =
                    lower_spanned_expr(ctx, &clause.node.body, &clause_scope, false, bag)?;
                let compiled_body = if non_trivial.is_empty() {
                    inner_body
                } else {
                    compile_pattern_sequence(
                        ctx,
                        &non_trivial,
                        scope,
                        inner_body,
                        CoreExpr::MatchFail,
                        bag,
                    )?
                };
                let (kind, body) = if raw_kind == HandlerKind::TailResumptive {
                    if matches!(compiled_body, CoreExpr::Resume(_)) {
                        (HandlerKind::TailResumptive, compiled_body)
                    } else if let Some(lifted) = lift_tail_resume_body(&compiled_body) {
                        (
                            HandlerKind::TailResumptive,
                            CoreExpr::Resume(Box::new(lifted)),
                        )
                    } else {
                        (HandlerKind::GeneralCont, compiled_body)
                    }
                } else {
                    (raw_kind, compiled_body)
                };
                let effect = clause.node.effect.clone().or_else(|| {
                    ctx.get_op_effects(&clause.node.op)
                        .and_then(|cands| (cands.len() == 1).then(|| cands[0].clone()))
                });
                if let Some(ty) = ctx
                    .class_sites
                    .get(&scope.module_id)
                    .and_then(|sites| sites.effect_labels.get(&clause.span))
                    && unresolved_effect_key(ty, scope)
                {
                    bag.push(effect_key_diagnostic(&scope.module_id, clause.span, ty));
                }
                let effect_match =
                    ctx.class_sites
                        .get(&scope.module_id)
                        .and_then(|sites| sites.effect_labels.get(&clause.span))
                        .filter(|_| {
                            effect
                                .as_deref()
                                .is_some_and(|name| !crate::effects::is_protected_host_effect(name))
                        })
                        .and_then(|ty| effect_key(ty, scope))
                        .map(|key| {
                            let wide = ctx.class_sites.get(&scope.module_id).is_some_and(|sites| {
                                sites.effect_wide_handlers.contains(&clause.span)
                            });
                            if wide && key.args.is_empty() {
                                CoreEffectMatch::EffectWide(key.effect)
                            } else {
                                CoreEffectMatch::Exact(key)
                            }
                        });
                handlers.push(CoreHandler {
                    effect,
                    effect_match,
                    op: clause.node.op.clone(),
                    params,
                    kind,
                    body,
                });
            }

            Ok(CoreExpr::Handle {
                body: Box::new(lowered_body),
                handlers,
                ret,
            })
        }
        Expr::Resume => Ok(CoreExpr::Resume(Box::new(CoreExpr::Lit(CoreLit::Unit)))),
        Expr::Lambda { params, body } => lower_lambda(ctx, params, body, scope, bag),
    }
}

/// Lifts a lambda to the function `__lambda_<enclosing function>_<number>` whose first
/// parameters are the variables the lambda captures, and returns the closure that holds
/// them (Emet ADR 0079). Dictionary and `where` variables that the body uses are captured
/// like any other free variable of the lowered body.
fn lower_lambda(
    ctx: &mut LowerCtx,
    params: &[crate::syntax::Spanned<Pattern>],
    body: &crate::syntax::Spanned<Expr>,
    scope: &FnLowerScope,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    let id = ctx.next_id;
    ctx.next_id += 1;
    let lifted_name = format!("__lambda_{}_{id}", ctx.current_fn);
    let arg_names: Vec<String> = (0..params.len())
        .map(|i| format!("_larg_{id}_{i}"))
        .collect();
    let mut body_scope = scope.clone();
    for p in params {
        body_scope.bind_pattern(&p.node);
    }
    let on_match = lower_spanned_expr(ctx, body, &body_scope, true, bag)?;
    let pairs: Vec<(CoreExpr, &Spanned<Pattern>)> = arg_names
        .iter()
        .zip(params)
        .map(|(a, p)| (CoreExpr::Var(a.clone()), p))
        .collect();
    let lifted_body =
        compile_pattern_sequence(ctx, &pairs, scope, on_match, CoreExpr::MatchFail, bag)?;
    let mut free = BTreeSet::new();
    collect_core_free_vars(&lifted_body, &BTreeSet::new(), &mut free);
    for a in &arg_names {
        free.remove(a);
    }
    let mut witness_names: Vec<_> = scope.effect_witnesses.iter().collect();
    witness_names.sort_by_key(|(_, index)| **index);
    let mut captures: Vec<String> = witness_names
        .iter()
        .map(|(name, _)| format!("$effect_witness:{name}"))
        .collect();
    for name in &captures {
        free.remove(name);
    }
    captures.extend(free);
    let mut lifted_params = captures.clone();
    lifted_params.extend(arg_names);
    ctx.fn_arities
        .insert(lifted_name.clone(), lifted_params.len());
    let purity = lifted_body.purity();
    ctx.extra_funcs.push(CoreFunc {
        name: lifted_name.clone(),
        is_pub: false,
        params: lifted_params,
        return_type: None,
        purity,
        body: lifted_body,
    });
    Ok(CoreExpr::Closure {
        func: lifted_name,
        captures: captures.into_iter().map(CoreExpr::Var).collect(),
    })
}

/// The variables that `expr` uses and does not bind. Function names of calls and
/// closures are not variables.
fn collect_core_free_vars(expr: &CoreExpr, bound: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    let with = |names: &[String]| {
        let mut b = bound.clone();
        b.extend(names.iter().cloned());
        b
    };
    match expr {
        CoreExpr::Var(v) => {
            if !bound.contains(v) {
                out.insert(v.clone());
            }
        }
        CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => {}
        CoreExpr::MakeEffectWitness { arg } => {
            arg.visit_values(&mut |value| collect_core_free_vars(value, bound, out))
        }
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => {
            collect_core_free_vars(e, bound, out);
        }
        CoreExpr::RecordMake { fields } => {
            for (_, field) in fields {
                collect_core_free_vars(field, bound, out);
            }
        }
        CoreExpr::RecordSet { record, value, .. } => {
            collect_core_free_vars(record, bound, out);
            collect_core_free_vars(value, bound, out);
        }
        CoreExpr::Let {
            name, value, body, ..
        }
        | CoreExpr::LetThunk {
            name, value, body, ..
        } => {
            collect_core_free_vars(value, bound, out);
            collect_core_free_vars(body, &with(std::slice::from_ref(name)), out);
        }
        CoreExpr::LetRec { bindings, body } => {
            let names: Vec<String> = bindings.iter().map(|b| b.name.clone()).collect();
            let inner = with(&names);
            for b in bindings {
                collect_core_free_vars(&b.value, &inner, out);
            }
            collect_core_free_vars(body, &inner, out);
        }
        CoreExpr::Join {
            params, body, cont, ..
        } => {
            collect_core_free_vars(body, &with(params), out);
            collect_core_free_vars(cont, bound, out);
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::Perform { args, .. }
        | CoreExpr::App { args, .. }
        | CoreExpr::Closure { captures: args, .. } => {
            for a in args {
                collect_core_free_vars(a, bound, out);
            }
        }
        CoreExpr::CallClosure { callee, args, .. } => {
            collect_core_free_vars(callee, bound, out);
            for a in args {
                collect_core_free_vars(a, bound, out);
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_core_free_vars(cond, bound, out);
            collect_core_free_vars(then_br, bound, out);
            collect_core_free_vars(else_br, bound, out);
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            collect_core_free_vars(scrutinee, bound, out);
            for alt in alts {
                collect_core_free_vars(&alt.body, &with(&alt.bindings), out);
            }
            if let Some(d) = default {
                collect_core_free_vars(d, bound, out);
            }
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            collect_core_free_vars(body, bound, out);
            for h in handlers {
                collect_core_free_vars(&h.body, &with(&h.params), out);
            }
            if let Some((v, rb)) = ret {
                collect_core_free_vars(rb, &with(std::slice::from_ref(v)), out);
            }
        }
        CoreExpr::Assume { cond, body } => {
            collect_core_free_vars(cond, bound, out);
            collect_core_free_vars(body, bound, out);
        }
    }
}

/// `show` for `Int` and `Nat`.
pub(crate) const SHOW_INTEGER: &str = "__typeclass_show_integer";
/// `show` for `Float`.
pub(crate) const SHOW_FLOAT: &str = "__typeclass_show_float";
/// `show` for `Double`.
pub(crate) const SHOW_DOUBLE: &str = "__typeclass_show_double";

/// The canonical name of the standard function or method that `expr` names.
fn standard_name(ctx: &LowerCtx, expr: &Expr, scope: &FnLowerScope) -> Option<String> {
    let name = match expr {
        Expr::Var(v) if !scope.is_local(v) => scope.global(v),
        Expr::Qualified(segs) => {
            resolve_qualified_symbol(segs, scope, &ctx.haskell_qualified_symbols)
        }
        Expr::FieldAccess { target, field } => {
            let (root, rest) = extract_field_chain(&target.node, field)?;
            if scope.is_local(root) {
                return None;
            }
            let segments = std::iter::once(root)
                .chain(rest)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            crate::stdlib::lookup_qualified_segs(&segments)?
                .canonical
                .to_owned()
        }
        _ => return None,
    };
    // A package function of the same name takes precedence over a builtin.
    (!ctx.fn_ret_types.contains_key(&name)).then_some(name)
}

fn class_method_target(
    ctx: &mut LowerCtx,
    expr: &Expr,
    span: Option<ByteRange>,
    scope: &FnLowerScope,
) -> Option<(String, usize)> {
    let name = standard_name(ctx, expr, scope)?;
    if let Some(typed) = ctx.typed_method(&name, span, scope) {
        return Some(typed);
    }
    if let Some(method) = ctx.given_standard_method(&name, span, scope) {
        let arity = ctx.fn_arities.get(&method).copied().unwrap_or(0);
        return Some((method, arity));
    }
    let sites = ctx.class_sites.get(&scope.module_id)?.site(
        span?,
        ctx.copies.types_mut(),
        &scope.evidence,
    )?;
    if name == "Foldable.foldMap" && sites.get("Foldable") == Some(&"List") {
        let function = list_fold_map_target(ctx, span, scope);
        return Some((function.to_owned(), 2));
    }
    standard_target(&name, &sites)
}

/// The builtin for the method `name` of a class of the standard library at the types `sites`.
fn standard_target(name: &str, sites: &BTreeMap<String, &'static str>) -> Option<(String, usize)> {
    let target = match name {
        "Arrow.arr" => crate::stdlib::arrow_arr_target(sites).map(|target| (target, 1)),
        "ArrowApply.appA" => crate::stdlib::arrow_apply_target(sites),
        "ArrowZero.zeroArrow" => crate::stdlib::arrow_zero_target(sites),
        "Category.cid" => crate::stdlib::category_cid_target(sites).map(|target| (target, 0)),
        "show" if matches!(sites.get("Show").copied(), Some("Nat" | "Int")) => {
            Some((SHOW_INTEGER, 1))
        }
        "show" if sites.get("Show") == Some(&"Float") => Some((SHOW_FLOAT, 1)),
        "show" if sites.get("Show") == Some(&"Double") => Some((SHOW_DOUBLE, 1)),
        "show" if matches!(sites.get("Show").copied(), Some("Rat" | "Identity")) => {
            Some(("__typeclass_show_value", 1))
        }
        "Applicative.liftA2" if sites.get("Applicative") == Some(&"Identity") => {
            Some(("__typeclass_lift_a2_identity", 3))
        }
        "Functor.fmap" if sites.get("Functor") == Some(&"Identity") => {
            Some(("__typeclass_fmap_identity", 2))
        }
        // `Foldable` methods on a list use the `List` definitions (Emet ADR 0136).
        "Foldable.foldr" if sites.get("Foldable") == Some(&"List") => Some(("List.foldr", 3)),
        "Foldable.foldl'" if sites.get("Foldable") == Some(&"List") => Some(("List.foldl'", 3)),
        _ => crate::stdlib::alternative_target(name, sites),
    };
    if let Some((func, arity)) = target {
        return Some((func.to_owned(), arity));
    }
    let (class, op, arity) = match name {
        "Read.read" => ("Read", "__read", 1),
        "show" => ("Show", "__show", 1),
        "Semigroup.append" => ("Semigroup", "append", 2),
        "Monoid.mempty" => ("Monoid", "empty", 0),
        "Monoid.mconcat" => ("Monoid", "concat", 1),
        "compare" => ("Ord", "__compare", 2),
        "Ord.ordering" => ("Ord", "__ordering", 2),
        "Ord.min" => ("Ord", "__min", 2),
        "Ord.max" => ("Ord", "__max", 2),
        _ => return None,
    };
    let ty = sites.get(class)?;
    Some((format!("{ty}.{op}"), arity))
}

/// The definition that `foldMap` on a list calls (Emet ADR 0136). When the
/// monoid is itself a list, `foldMap f` is `List.concatMap f`, which needs no
/// `Monoid` methods; otherwise it is `List.foldMap`.
fn list_fold_map_target(
    ctx: &mut LowerCtx,
    span: Option<ByteRange>,
    scope: &FnLowerScope,
) -> &'static str {
    let monoid = span.and_then(|sp| {
        ctx.class_sites.get(&scope.module_id)?.instance_head(
            sp,
            "Monoid",
            ctx.copies.types_mut(),
            &scope.evidence,
        )
    });
    if monoid.as_deref() == Some("List") {
        "List.concatMap"
    } else {
        "List.foldMap"
    }
}

/// Which arguments of an application of `head`, a function or a constructor of Haskell, are
/// evaluated before the call: the strict fields, and the arguments after the parameters of
/// the function. The others wait until Haskell uses them (Emet ADR 0142).
fn haskell_strict_args(
    ctx: &LowerCtx,
    head: &Expr,
    count: usize,
    scope: &FnLowerScope,
) -> Option<Vec<bool>> {
    let resolved = match head {
        Expr::Con(name) => {
            let meta = ctx
                .haskell_ctors
                .get(&(scope.module_id.clone(), name.clone()))?;
            return ctx.haskell_strict_fields.get(&meta.ctor_name).cloned();
        }
        Expr::Var(name) if scope.is_local(name) => return None,
        Expr::Var(name) => scope.module_renames.get(name)?.clone(),
        Expr::Qualified(segs) => {
            resolve_qualified_symbol(segs, scope, &ctx.haskell_qualified_symbols)
        }
        _ => return None,
    };
    if !ctx.haskell_functions.contains(&resolved) {
        return None;
    }
    let arity = ctx.fn_arities.get(&resolved).copied().unwrap_or(0);
    Some((0..count).map(|i| i >= arity).collect())
}

/// Lowers an argument of a function or a constructor of Haskell. An argument that may have an
/// effect is evaluated before the call, because the time when Haskell uses it is unknown.
fn lower_haskell_arg(
    ctx: &mut LowerCtx,
    arg: &crate::syntax::Spanned<Expr>,
    is_strict: bool,
    scope: &FnLowerScope,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    if matches!(arg.node, Expr::Lazy(_)) && !is_strict {
        return lower_spanned_expr(ctx, arg, scope, false, bag);
    }
    let is_eager = is_strict
        || ctx
            .class_sites
            .get(&scope.module_id)
            .is_some_and(|sites| sites.eager_args.contains(&arg.span));
    let value = lower_spanned_expr(ctx, arg, scope, false, bag)?;
    if is_eager {
        return Ok(CoreExpr::Force(Box::new(value)));
    }
    if matches!(value, CoreExpr::Lit(_) | CoreExpr::Closure { .. }) {
        return Ok(value);
    }
    let name = ctx.fresh(lazy::LAZY_THUNK_PREFIX);
    Ok(CoreExpr::LetThunk {
        name: name.clone(),
        cycle_mode: CycleMode::Blackhole,
        value: Box::new(CoreExpr::Force(Box::new(value))),
        body: Box::new(CoreExpr::Var(name)),
    })
}

/// `lazy e`: a thunk kept where it is put (Emet ADR 0134).
fn lower_lazy_thunk(
    ctx: &mut LowerCtx,
    inner: &crate::syntax::Spanned<Expr>,
    scope: &FnLowerScope,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    let val = lower_spanned_expr(ctx, inner, scope, false, bag)?;
    let tname = ctx.fresh(lazy::LAZY_THUNK_PREFIX);
    ctx.keeps_lazy_thunks = true;
    Ok(CoreExpr::LetThunk {
        name: tname.clone(),
        cycle_mode: CycleMode::BlackholeAt(ctx.lazy_origin()),
        value: Box::new(val),
        body: Box::new(CoreExpr::Var(tname)),
    })
}

/// The parameters that the callee `head` declares `lazy`, by source
/// position, when the callee is a top-level or `where` function named at
/// the call (Emet ADR 0137). An argument at such a position is lowered as if
/// the caller had written `lazy e`. Any other callee gives no entries.
fn callee_lazy_params(ctx: &LowerCtx, head: &Expr, scope: &FnLowerScope) -> Vec<bool> {
    let resolved = match head {
        Expr::Var(name) => {
            if let Some(wf) = scope.where_fns.get(name) {
                return wf.lazy_params.clone();
            }
            if scope.locals.contains(name) {
                return Vec::new();
            }
            scope.global(name)
        }
        Expr::Qualified(segs) if segs.len() >= 2 => {
            resolve_qualified_symbol(segs, scope, &ctx.haskell_qualified_symbols)
        }
        _ => return Vec::new(),
    };
    ctx.fn_lazy_params
        .get(&resolved)
        .cloned()
        .unwrap_or_default()
}

fn lower_app_chain(
    ctx: &mut LowerCtx,
    expr: &Expr,
    scope: &FnLowerScope,
    tail_pos: bool,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    let mut rev_args = Vec::new();
    let mut head = expr;
    let mut head_span = None;
    while let Expr::App(f, a) = head {
        rev_args.push(a.as_ref());
        head = &f.node;
        head_span = Some(f.span);
    }
    rev_args.reverse();

    let haskell_strict = haskell_strict_args(ctx, head, rev_args.len(), scope);
    let lazy_params = callee_lazy_params(ctx, head, scope);
    let mut args = Vec::with_capacity(rev_args.len());
    for (i, arg) in rev_args.iter().enumerate() {
        if let Some(strict) = &haskell_strict {
            let is_strict = strict.get(i).copied().unwrap_or(false);
            args.push(lower_haskell_arg(ctx, arg, is_strict, scope, bag)?);
            continue;
        }
        let deferred =
            lazy_params.get(i).copied().unwrap_or(false) && !matches!(arg.node, Expr::Lazy(_));
        args.push(if deferred {
            lower_lazy_thunk(ctx, arg, scope, bag)?
        } else {
            lower_spanned_expr(ctx, arg, scope, false, bag)?
        });
    }
    if let Some(method) = ctx.comparison_method(head, head_span, scope, bag) {
        return Ok(ctx.apply_comparison(method, args, tail_pos));
    }
    if let Some((func, arity)) = ctx.planned_standard(head, head_span, scope, bag) {
        return Ok(ctx.saturated(func, args, arity, tail_pos));
    }
    if let Some((func, arity)) = ctx.written_standard(head, head_span, scope, bag) {
        return Ok(ctx.saturated(func, args, arity, tail_pos));
    }
    if let Some((func, arity)) = class_method_target(ctx, head, head_span, scope) {
        ctx.record_reference(&func, head_span, scope);
        ctx.ensure_typeclass_builtin(&func);
        return Ok(ctx.saturated(func, args, arity, tail_pos));
    }

    match head {
        Expr::Resume => {
            if args.is_empty() {
                Ok(CoreExpr::Resume(Box::new(CoreExpr::Lit(CoreLit::Unit))))
            } else if args.len() == 1 {
                Ok(CoreExpr::Resume(Box::new(args.into_iter().next().unwrap())))
            } else {
                let first = args.remove(0);
                Ok(CoreExpr::CallClosure {
                    callee: Box::new(CoreExpr::Resume(Box::new(first))),
                    args,
                    is_tail: tail_pos,
                })
            }
        }
        Expr::Con(ctor_name) => Ok(ctx.lower_ctor_application(&scope.module_id, ctor_name, args)),
        Expr::Var(name) => {
            if let Some(wf) = scope.where_fns.get(name) {
                let mut full_args: Vec<CoreExpr> =
                    wf.captures.iter().cloned().map(CoreExpr::Var).collect();
                let lifted_name = wf.lifted_name.clone();
                let witnesses = ctx.effect_witness_args(&lifted_name, head_span, scope, bag);
                let arity = wf.own_arity + wf.captures.len() + witnesses.len();
                full_args.extend(witnesses);
                full_args.extend(args);
                let func = ctx.where_fn_name(&lifted_name, head_span, scope);
                return Ok(ctx.saturated(func, full_args, arity, tail_pos));
            }

            if scope.locals.contains(name) {
                return Ok(CoreExpr::CallClosure {
                    callee: Box::new(CoreExpr::Var(name.clone())),
                    args,
                    is_tail: tail_pos,
                });
            }
            let resolved = scope.global(name);

            // 1. Class method call resolution: the instance that the type checker's types
            //    select (Emet ADR 0155), or without them a guess from the enclosing
            //    specialization and the argument, or the dictionary.
            if let Some(method) = ctx.declared_method(name, head_span, scope, bag) {
                let arity = ctx.fn_arities.get(&method).copied().unwrap_or(args.len());
                return Ok(ctx.saturated(method, args, arity, tail_pos));
            }
            if let Some(cm) = ctx.method_to_class.get(&resolved).cloned() {
                let inferred_ty = scope.spec_type_map.values().next().cloned().or_else(|| {
                    let pos = cm.dispatch_arg_pos.unwrap_or(0);
                    rev_args
                        .get(pos)
                        .and_then(|arg_e| infer_expr_type_head(ctx, &arg_e.node, scope))
                });
                if let Some(ty_key) = inferred_ty
                    && let Some(inst_fn) = ctx
                        .instance_methods
                        .get(&(cm.class_name.clone(), ty_key, resolved.clone()))
                        .cloned()
                {
                    let arity = ctx.fn_arities.get(&inst_fn).copied().unwrap_or(cm.arity);
                    return Ok(build_saturated_call(inst_fn, args, arity, tail_pos));
                }
                if let Some(dict_var) = scope.dict_params.get(&cm.class_name).cloned()
                    && let Some(cmeta) = ctx.classes.get(&cm.class_name)
                    && let Some(m_idx) = cmeta.method_order.iter().position(|m| m == &resolved)
                {
                    let bindings: Vec<String> = cmeta
                        .method_order
                        .iter()
                        .map(|m| format!("_dm_{m}"))
                        .collect();
                    let chosen = bindings[m_idx].clone();
                    let dict_ctor = format!("__Dict_{}", cm.class_name);
                    return Ok(CoreExpr::Case {
                        scrutinee: Box::new(CoreExpr::Var(dict_var)),
                        alts: vec![CoreAlt {
                            pat: CoreAltTag::Ctor {
                                ctor_name: dict_ctor,
                                tag: 0,
                            },
                            bindings,
                            body: CoreExpr::CallClosure {
                                callee: Box::new(CoreExpr::Var(chosen)),
                                args,
                                is_tail: tail_pos,
                            },
                        }],
                        default: Some(Box::new(CoreExpr::MatchFail)),
                    });
                }
            }

            // 2. Constrained polymorphic function call specialization, first
            //    with the evidence the type checker resolved (Emet ADR 0054).
            if let Some(spec_fn) = ctx
                .constrained_call(&resolved, head_span, scope, bag)
                .or_else(|| ctx.number_copy(&resolved, head_span, scope))
            {
                let arity = ctx.fn_arities.get(&spec_fn).copied().unwrap_or(args.len());
                return Ok(ctx.saturated(spec_fn, args, arity, tail_pos));
            }
            if ctx.constrained_fns.contains_key(&resolved) {
                let inferred_ty = scope.spec_type_map.values().next().cloned().or_else(|| {
                    rev_args
                        .iter()
                        .find_map(|arg_e| infer_expr_type_head(ctx, &arg_e.node, scope))
                });
                if let Some(ty_key) = inferred_ty
                    && let Some(spec_fn) = ctx.head_specialization(&resolved, &ty_key)
                {
                    let arity = ctx.fn_arities.get(&spec_fn).copied().unwrap_or(args.len());
                    return Ok(build_saturated_call(spec_fn, args, arity, tail_pos));
                }
            }

            if let Some(&arity) = ctx.fn_arities.get(&resolved) {
                ctx.record_reference(&resolved, head_span, scope);
                return Ok(lower_known_application(
                    ctx, resolved, args, arity, tail_pos, head_span, scope, bag,
                ));
            }
            let callee = CoreExpr::Var(resolved);
            Ok(CoreExpr::CallClosure {
                callee: Box::new(callee),
                args,
                is_tail: tail_pos,
            })
        }
        Expr::Qualified(segs) => {
            if let Some(meta) = ctx.qualified_std_ctor(segs, scope) {
                return Ok(ctx.apply_ctor(&meta, args));
            }
            if segs.len() >= 2
                && let Some(sym) = segs.last()
            {
                let mod_part = segs[..segs.len() - 1].join("::");
                if let Some(mod_id) = scope
                    .qualified_aliases
                    .get(&mod_part)
                    .or_else(|| scope.qualified_aliases.get(&segs[0]))
                    && !ctx
                        .haskell_qualified_symbols
                        .contains_key(&(mod_id.clone(), sym.clone()))
                    && std_export_behind_haskell(segs, mod_id, &ctx.haskell_qualified_symbols)
                        .is_none()
                    && let Some(reason) = ctx
                        .haskell_ineligible_symbols
                        .get(&(mod_id.clone(), sym.clone()))
                {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E03006"),
                        Span::new("", 1, 1, ByteRange::new(0, 0)),
                        format!(
                            "Haskell symbol `{}` cannot cross the Emet boundary: {reason}",
                            segs.join(".")
                        ),
                    ));
                    return Err(bag.clone());
                }
            }
            let (resolved, arity_opt) = resolve_qualified_symbol_arity(
                segs,
                scope,
                &ctx.fn_arities,
                &ctx.haskell_qualified_symbols,
            );
            let copy = ctx.reference_copy(&resolved, head_span, scope, bag);
            let (resolved, arity_opt) = copy.unwrap_or((resolved, arity_opt));
            if let Some(arity) = arity_opt {
                ctx.record_reference(&resolved, head_span, scope);
                return Ok(lower_known_application(
                    ctx, resolved, args, arity, tail_pos, head_span, scope, bag,
                ));
            }
            Ok(CoreExpr::CallClosure {
                callee: Box::new(CoreExpr::Var(resolved)),
                args,
                is_tail: tail_pos,
            })
        }
        other => {
            let callee = lower_expr(ctx, other, head_span, scope, false, bag)?;
            Ok(CoreExpr::CallClosure {
                callee: Box::new(callee),
                args,
                is_tail: tail_pos,
            })
        }
    }
}

const fn map_binop(op: BinOp) -> PrimOp {
    match op {
        BinOp::Pow => PrimOp::Pow,
        BinOp::Mul => PrimOp::Mul,
        BinOp::Div => PrimOp::Div,
        BinOp::Mod => PrimOp::Mod,
        BinOp::Add => PrimOp::Add,
        BinOp::Sub => PrimOp::Sub,
        BinOp::Concat => PrimOp::Concat,
        BinOp::Cons => PrimOp::Cons,
        BinOp::Eq => PrimOp::Eq,
        BinOp::Ne => PrimOp::Ne,
        BinOp::Lt => PrimOp::Lt,
        BinOp::Le => PrimOp::Le,
        BinOp::Gt => PrimOp::Gt,
        BinOp::Ge => PrimOp::Ge,
        BinOp::And | BinOp::Or => unreachable!(),
    }
}

/// Runs bounded terminating optimization passes over a [`CoreProgram`].
///
/// Only eliminates dead `Let` bindings whose purity is [`Purity::TotalPure`],
/// preserving traps and non-termination in [`Purity::PartialPure`].
pub fn optimize_mcore(program: &mut CoreProgram) -> OptimizationStats {
    let mut stats = OptimizationStats::default();
    let mut final_tail_calls = 0usize;
    for _pass in 0..MAX_OPT_PASSES {
        let mut changed = false;
        let mut pass_tail_calls = 0usize;
        stats.passes_run += 1;
        let thunks = BTreeSet::new();
        for func in &mut program.funcs {
            let body = std::mem::replace(&mut func.body, CoreExpr::Erased);
            let (new_body, pass_changed, tc) = optimize_expr(body, &thunks, &mut stats, None);
            func.body = new_body;
            changed |= pass_changed;
            pass_tail_calls += tc;
        }
        final_tail_calls = pass_tail_calls;
        if !changed {
            break;
        }
    }
    stats.tail_calls_marked = final_tail_calls;
    stats
}

fn optimize_expr(
    expr: CoreExpr,
    active_thunks: &BTreeSet<String>,
    stats: &mut OptimizationStats,
    mut out_fv: Option<&mut BTreeSet<String>>,
) -> (CoreExpr, bool, usize) {
    match expr {
        CoreExpr::Let {
            name,
            value,
            body,
            purity,
        } => {
            let mut val_fv_opt = out_fv.is_some().then(BTreeSet::new);
            let (v, c1, tc_v) = optimize_expr(*value, active_thunks, stats, val_fv_opt.as_mut());
            let (b, c2, tc_b, (mentions_name, had_name)) = match out_fv.as_deref_mut() {
                Some(parent_fv) => {
                    let had_name = parent_fv.remove(&name);
                    let (b, c2, tc_b) = optimize_expr(*body, active_thunks, stats, Some(parent_fv));
                    let mentions = parent_fv.contains(&name);
                    (b, c2, tc_b, (mentions, had_name))
                }
                None => {
                    let mut local_fv = BTreeSet::new();
                    let (b, c2, tc_b) =
                        optimize_expr(*body, active_thunks, stats, Some(&mut local_fv));
                    let mentions = local_fv.contains(&name);
                    (b, c2, tc_b, (mentions, false))
                }
            };
            let effective_purity = purity.join(v.purity());
            if effective_purity == Purity::TotalPure && !mentions_name {
                stats.eliminated_dead_lets += 1;
                if let Some(parent_fv) = out_fv
                    && had_name
                {
                    parent_fv.insert(name);
                }
                return (b, true, tc_b);
            }
            if let Some(parent_fv) = out_fv {
                if !had_name {
                    parent_fv.remove(&name);
                }
                if let Some(val_fv) = val_fv_opt {
                    parent_fv.extend(val_fv);
                }
            }
            (
                CoreExpr::Let {
                    name,
                    value: Box::new(v),
                    body: Box::new(b),
                    purity: effective_purity,
                },
                c1 || c2,
                tc_v + tc_b,
            )
        }
        CoreExpr::LetThunk {
            name,
            cycle_mode,
            value,
            body,
        } => {
            let mut sub_thunks = active_thunks.clone();
            sub_thunks.insert(name.clone());
            let mut val_fv = BTreeSet::new();
            let (v, c1, tc_v) = optimize_expr(*value, &sub_thunks, stats, Some(&mut val_fv));
            let had_name = out_fv
                .as_deref_mut()
                .is_some_and(|parent_fv| parent_fv.remove(&name));
            let (b, c2, tc_b) = optimize_expr(*body, &sub_thunks, stats, out_fv.as_deref_mut());
            let references_any_thunk = sub_thunks.iter().any(|t| val_fv.contains(t));
            if let Some(parent_fv) = out_fv {
                if !had_name {
                    parent_fv.remove(&name);
                }
                parent_fv.extend(val_fv);
            }
            if v.purity() == Purity::TotalPure
                && !references_any_thunk
                && !lazy::is_explicit_lazy_thunk(&name)
            {
                stats.promoted_thunks += 1;
                return (
                    CoreExpr::Let {
                        name,
                        value: Box::new(v),
                        body: Box::new(b),
                        purity: Purity::TotalPure,
                    },
                    true,
                    tc_v + tc_b,
                );
            }
            (
                CoreExpr::LetThunk {
                    name,
                    cycle_mode,
                    value: Box::new(v),
                    body: Box::new(b),
                },
                c1 || c2,
                tc_v + tc_b,
            )
        }
        CoreExpr::LetRec { bindings, body } => {
            let mut sub_thunks = active_thunks.clone();
            let mut prev_present = Vec::with_capacity(bindings.len());
            for rb in &bindings {
                sub_thunks.insert(rb.name.clone());
                prev_present.push(out_fv.as_deref_mut().is_some_and(|fv| fv.remove(&rb.name)));
            }
            let mut changed = false;
            let mut total_tc = 0usize;
            let new_bindings: Vec<CoreRecBinding> = bindings
                .into_iter()
                .map(|rb| {
                    let (v, c, tc) =
                        optimize_expr(rb.value, &sub_thunks, stats, out_fv.as_deref_mut());
                    changed |= c;
                    total_tc += tc;
                    CoreRecBinding {
                        name: rb.name,
                        cycle_mode: rb.cycle_mode,
                        value: v,
                    }
                })
                .collect();
            let (b, c_body, tc_body) =
                optimize_expr(*body, &sub_thunks, stats, out_fv.as_deref_mut());
            changed |= c_body;
            total_tc += tc_body;
            if let Some(fv) = out_fv {
                for (rb, was_present) in new_bindings.iter().zip(prev_present) {
                    if was_present {
                        fv.insert(rb.name.clone());
                    } else {
                        fv.remove(&rb.name);
                    }
                }
            }
            (
                CoreExpr::LetRec {
                    bindings: new_bindings,
                    body: Box::new(b),
                },
                changed,
                total_tc,
            )
        }
        CoreExpr::Join {
            name,
            params,
            body,
            cont,
        } => {
            let prev_present: Vec<bool> = match out_fv.as_deref_mut() {
                Some(fv) => params.iter().map(|p| fv.remove(p)).collect(),
                None => Vec::new(),
            };
            let (b, c1, tc_b) = optimize_expr(*body, active_thunks, stats, out_fv.as_deref_mut());
            if let Some(fv) = out_fv.as_deref_mut() {
                for (p, was_present) in params.iter().zip(prev_present) {
                    if was_present {
                        fv.insert(p.clone());
                    } else {
                        fv.remove(p);
                    }
                }
            }
            let (k, c2, tc_k) = optimize_expr(*cont, active_thunks, stats, out_fv);
            (
                CoreExpr::Join {
                    name,
                    params,
                    body: Box::new(b),
                    cont: Box::new(k),
                },
                c1 || c2,
                tc_b + tc_k,
            )
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let (c, c0, tc_c) = optimize_expr(*cond, active_thunks, stats, out_fv.as_deref_mut());
            match c {
                CoreExpr::Lit(CoreLit::Bool(true)) => {
                    let (t, _, tc_t) = optimize_expr(*then_br, active_thunks, stats, out_fv);
                    let _ = optimize_expr(*else_br, active_thunks, stats, None);
                    stats.folded_constants += 1;
                    (t, true, tc_t)
                }
                CoreExpr::Lit(CoreLit::Bool(false)) => {
                    let _ = optimize_expr(*then_br, active_thunks, stats, None);
                    let (e, _, tc_e) = optimize_expr(*else_br, active_thunks, stats, out_fv);
                    stats.folded_constants += 1;
                    (e, true, tc_e)
                }
                other => {
                    let (t, c1, tc_t) =
                        optimize_expr(*then_br, active_thunks, stats, out_fv.as_deref_mut());
                    let (e, c2, tc_e) = optimize_expr(*else_br, active_thunks, stats, out_fv);
                    (
                        CoreExpr::If {
                            cond: Box::new(other),
                            then_br: Box::new(t),
                            else_br: Box::new(e),
                        },
                        c0 || c1 || c2,
                        tc_c + tc_t + tc_e,
                    )
                }
            }
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            let (s, mut changed, mut total_tc) =
                optimize_expr(*scrutinee, active_thunks, stats, out_fv.as_deref_mut());
            let new_alts = alts
                .into_iter()
                .map(|alt| {
                    let prev_present: Vec<bool> = match out_fv.as_deref_mut() {
                        Some(fv) => alt.bindings.iter().map(|b| fv.remove(b)).collect(),
                        None => Vec::new(),
                    };
                    let (b, c, tc) =
                        optimize_expr(alt.body, active_thunks, stats, out_fv.as_deref_mut());
                    if let Some(fv) = out_fv.as_deref_mut() {
                        for (bnd, was_present) in alt.bindings.iter().zip(prev_present) {
                            if was_present {
                                fv.insert(bnd.clone());
                            } else {
                                fv.remove(bnd);
                            }
                        }
                    }
                    changed |= c;
                    total_tc += tc;
                    CoreAlt { body: b, ..alt }
                })
                .collect();
            let new_default = default.map(|d| {
                let (db, c, tc) = optimize_expr(*d, active_thunks, stats, out_fv);
                changed |= c;
                total_tc += tc;
                Box::new(db)
            });
            (
                CoreExpr::Case {
                    scrutinee: Box::new(s),
                    alts: new_alts,
                    default: new_default,
                },
                changed,
                total_tc,
            )
        }
        CoreExpr::Assume { cond, body } => {
            let (c, c1, tc_c) = optimize_expr(*cond, active_thunks, stats, out_fv.as_deref_mut());
            let (b, c2, tc_b) = optimize_expr(*body, active_thunks, stats, out_fv);
            (
                CoreExpr::Assume {
                    cond: Box::new(c),
                    body: Box::new(b),
                },
                c1 || c2,
                tc_c + tc_b,
            )
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            let (b, mut changed, mut total_tc) =
                optimize_expr(*body, active_thunks, stats, out_fv.as_deref_mut());
            let new_handlers = handlers
                .into_iter()
                .map(|h| {
                    let prev_present: Vec<bool> = match out_fv.as_deref_mut() {
                        Some(fv) => h.params.iter().map(|p| fv.remove(p)).collect(),
                        None => Vec::new(),
                    };
                    let (hb, c, tc) =
                        optimize_expr(h.body, active_thunks, stats, out_fv.as_deref_mut());
                    if let Some(fv) = out_fv.as_deref_mut() {
                        for (p, was_present) in h.params.iter().zip(prev_present) {
                            if was_present {
                                fv.insert(p.clone());
                            } else {
                                fv.remove(p);
                            }
                        }
                    }
                    changed |= c;
                    total_tc += tc;
                    CoreHandler { body: hb, ..h }
                })
                .collect();
            let new_ret = ret.map(|(v, rb)| {
                let had_v = out_fv.as_deref_mut().is_some_and(|fv| fv.remove(&v));
                let (new_rb, c, tc) =
                    optimize_expr(*rb, active_thunks, stats, out_fv.as_deref_mut());
                if let Some(fv) = out_fv {
                    if had_v {
                        fv.insert(v.clone());
                    } else {
                        fv.remove(&v);
                    }
                }
                changed |= c;
                total_tc += tc;
                (v, Box::new(new_rb))
            });
            (
                CoreExpr::Handle {
                    body: Box::new(b),
                    handlers: new_handlers,
                    ret: new_ret,
                },
                changed,
                total_tc,
            )
        }
        CoreExpr::Resume(inner) => {
            let (e, c, tc) = optimize_expr(*inner, active_thunks, stats, out_fv);
            (CoreExpr::Resume(Box::new(e)), c, tc)
        }
        other => {
            let tc = match out_fv {
                Some(fv) => collect_fv_and_tail_calls(&other, fv),
                None => count_tail_calls_fast(&other),
            };
            (other, false, tc)
        }
    }
}

fn count_tail_calls_fast(expr: &CoreExpr) -> usize {
    match expr {
        CoreExpr::App { is_tail: true, .. } | CoreExpr::CallClosure { is_tail: true, .. } => 1,
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => count_tail_calls_fast(e),
        CoreExpr::RecordMake { fields } => fields
            .iter()
            .map(|(_, field)| count_tail_calls_fast(field))
            .sum(),
        CoreExpr::RecordSet { record, value, .. } => {
            count_tail_calls_fast(record) + count_tail_calls_fast(value)
        }
        CoreExpr::Let { value, body, .. }
        | CoreExpr::LetThunk { value, body, .. }
        | CoreExpr::Assume { cond: value, body } => {
            count_tail_calls_fast(value) + count_tail_calls_fast(body)
        }
        CoreExpr::LetRec { bindings, body } => {
            bindings
                .iter()
                .map(|rb| count_tail_calls_fast(&rb.value))
                .sum::<usize>()
                + count_tail_calls_fast(body)
        }
        CoreExpr::Join { body, cont, .. } => {
            count_tail_calls_fast(body) + count_tail_calls_fast(cont)
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            count_tail_calls_fast(cond)
                + count_tail_calls_fast(then_br)
                + count_tail_calls_fast(else_br)
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            count_tail_calls_fast(scrutinee)
                + alts
                    .iter()
                    .map(|a| count_tail_calls_fast(&a.body))
                    .sum::<usize>()
                + default.as_ref().map_or(0, |d| count_tail_calls_fast(d))
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            count_tail_calls_fast(body)
                + handlers
                    .iter()
                    .map(|h| count_tail_calls_fast(&h.body))
                    .sum::<usize>()
                + ret.as_ref().map_or(0, |(_, r)| count_tail_calls_fast(r))
        }
        _ => 0,
    }
}

fn with_bound_names<R>(
    out_fv: &mut BTreeSet<String>,
    names: &[String],
    f: impl FnOnce(&mut BTreeSet<String>) -> R,
) -> R {
    let prev: Vec<bool> = names.iter().map(|n| out_fv.remove(n)).collect();
    let res = f(out_fv);
    for (n, was_present) in names.iter().zip(prev) {
        if was_present {
            out_fv.insert(n.clone());
        } else {
            out_fv.remove(n);
        }
    }
    res
}

fn collect_fv_and_tail_calls(expr: &CoreExpr, out_fv: &mut BTreeSet<String>) -> usize {
    match expr {
        CoreExpr::Var(v) => {
            out_fv.insert(v.clone());
            0
        }
        CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => 0,
        CoreExpr::MakeEffectWitness { arg } => {
            let mut total = 0;
            arg.visit_values(&mut |value| total += collect_fv_and_tail_calls(value, out_fv));
            total
        }
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => collect_fv_and_tail_calls(e, out_fv),
        CoreExpr::RecordMake { fields } => fields
            .iter()
            .map(|(_, field)| collect_fv_and_tail_calls(field, out_fv))
            .sum(),
        CoreExpr::RecordSet { record, value, .. } => {
            collect_fv_and_tail_calls(record, out_fv) + collect_fv_and_tail_calls(value, out_fv)
        }
        CoreExpr::Let {
            name, value, body, ..
        }
        | CoreExpr::LetThunk {
            name, value, body, ..
        } => {
            let tc_v = collect_fv_and_tail_calls(value, out_fv);
            let had = out_fv.remove(name);
            let tc_b = collect_fv_and_tail_calls(body, out_fv);
            if had {
                out_fv.insert(name.clone());
            } else {
                out_fv.remove(name);
            }
            tc_v + tc_b
        }
        CoreExpr::LetRec { bindings, body } => {
            let names: Vec<String> = bindings.iter().map(|rb| rb.name.clone()).collect();
            with_bound_names(out_fv, &names, |fv| {
                let mut tc = 0usize;
                for rb in bindings {
                    tc += collect_fv_and_tail_calls(&rb.value, fv);
                }
                tc + collect_fv_and_tail_calls(body, fv)
            })
        }
        CoreExpr::Join {
            params, body, cont, ..
        } => {
            let tc_b = with_bound_names(out_fv, params, |fv| collect_fv_and_tail_calls(body, fv));
            tc_b + collect_fv_and_tail_calls(cont, out_fv)
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::Perform { args, .. } => {
            for a in args {
                let _ = collect_fv_and_tail_calls(a, out_fv);
            }
            0
        }
        CoreExpr::App {
            func,
            args,
            is_tail,
        } => {
            out_fv.insert(func.clone());
            for a in args {
                let _ = collect_fv_and_tail_calls(a, out_fv);
            }
            usize::from(*is_tail)
        }
        CoreExpr::Closure { func, captures } => {
            out_fv.insert(func.clone());
            for a in captures {
                let _ = collect_fv_and_tail_calls(a, out_fv);
            }
            0
        }
        CoreExpr::CallClosure {
            callee,
            args,
            is_tail,
        } => {
            let _ = collect_fv_and_tail_calls(callee, out_fv);
            for a in args {
                let _ = collect_fv_and_tail_calls(a, out_fv);
            }
            usize::from(*is_tail)
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_fv_and_tail_calls(cond, out_fv)
                + collect_fv_and_tail_calls(then_br, out_fv)
                + collect_fv_and_tail_calls(else_br, out_fv)
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            let mut tc = collect_fv_and_tail_calls(scrutinee, out_fv);
            for alt in alts {
                tc += with_bound_names(out_fv, &alt.bindings, |fv| {
                    collect_fv_and_tail_calls(&alt.body, fv)
                });
            }
            if let Some(d) = default {
                tc += collect_fv_and_tail_calls(d, out_fv);
            }
            tc
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            let mut tc = collect_fv_and_tail_calls(body, out_fv);
            for h in handlers {
                tc += with_bound_names(out_fv, &h.params, |fv| {
                    collect_fv_and_tail_calls(&h.body, fv)
                });
            }
            if let Some((v, rb)) = ret {
                let had = out_fv.remove(v);
                tc += collect_fv_and_tail_calls(rb, out_fv);
                if had {
                    out_fv.insert(v.clone());
                } else {
                    out_fv.remove(v);
                }
            }
            tc
        }
        CoreExpr::Assume { cond, body } => {
            collect_fv_and_tail_calls(cond, out_fv) + collect_fv_and_tail_calls(body, out_fv)
        }
    }
}

fn expr_mentions_var(expr: &CoreExpr, target: &str) -> bool {
    match expr {
        CoreExpr::Var(v) => v == target,
        CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => false,
        CoreExpr::MakeEffectWitness { arg } => {
            let mut found = false;
            arg.visit_values(&mut |value| found |= expr_mentions_var(value, target));
            found
        }
        CoreExpr::Force(e)
        | CoreExpr::Resume(e)
        | CoreExpr::FieldGet { target: e, .. }
        | CoreExpr::RecordGet { record: e, .. }
        | CoreExpr::RecordRest { record: e, .. } => expr_mentions_var(e, target),
        CoreExpr::RecordMake { fields } => fields
            .iter()
            .any(|(_, field)| expr_mentions_var(field, target)),
        CoreExpr::RecordSet { record, value, .. } => {
            expr_mentions_var(record, target) || expr_mentions_var(value, target)
        }
        CoreExpr::Let {
            name, value, body, ..
        }
        | CoreExpr::LetThunk {
            name, value, body, ..
        } => {
            expr_mentions_var(value, target) || (name != target && expr_mentions_var(body, target))
        }
        CoreExpr::LetRec { bindings, body } => {
            let bound_here = bindings.iter().any(|rb| rb.name == target);
            !bound_here
                && (expr_mentions_var(body, target)
                    || bindings
                        .iter()
                        .any(|rb| expr_mentions_var(&rb.value, target)))
        }
        CoreExpr::Join {
            params, body, cont, ..
        } => {
            (!params.iter().any(|p| p == target) && expr_mentions_var(body, target))
                || expr_mentions_var(cont, target)
        }
        CoreExpr::Jump { args, .. }
        | CoreExpr::Prim { args, .. }
        | CoreExpr::MakeCon { fields: args, .. }
        | CoreExpr::MakeTuple(args)
        | CoreExpr::MakeList(args)
        | CoreExpr::Perform { args, .. } => args.iter().any(|a| expr_mentions_var(a, target)),
        CoreExpr::App { func, args, .. }
        | CoreExpr::Closure {
            func,
            captures: args,
        } => func == target || args.iter().any(|a| expr_mentions_var(a, target)),
        CoreExpr::CallClosure { callee, args, .. } => {
            expr_mentions_var(callee, target) || args.iter().any(|a| expr_mentions_var(a, target))
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            expr_mentions_var(cond, target)
                || expr_mentions_var(then_br, target)
                || expr_mentions_var(else_br, target)
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            expr_mentions_var(scrutinee, target)
                || alts.iter().any(|alt| {
                    !alt.bindings.iter().any(|b| b == target)
                        && expr_mentions_var(&alt.body, target)
                })
                || default
                    .as_ref()
                    .is_some_and(|d| expr_mentions_var(d, target))
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            expr_mentions_var(body, target)
                || handlers.iter().any(|h| {
                    !h.params.iter().any(|p| p == target) && expr_mentions_var(&h.body, target)
                })
                || ret
                    .as_ref()
                    .is_some_and(|(v, rb)| v != target && expr_mentions_var(rb, target))
        }
        CoreExpr::Assume { cond, body } => {
            expr_mentions_var(cond, target) || expr_mentions_var(body, target)
        }
    }
}

/// Renders a textual dump of a [`CoreProgram`] for `--dump-mcore`.
#[must_use]
pub fn dump_mcore(program: &CoreProgram) -> String {
    let mut out = String::from("; mCore IR\n");
    for func in &program.funcs {
        let vis = if func.is_pub { "pub " } else { "" };
        let _ = writeln!(
            out,
            "{vis}fn {}({}) [{}] =",
            func.name,
            func.params.join(", "),
            func.purity.as_str()
        );
        dump_expr(&mut out, &func.body, 2);
    }
    out
}

fn dump_expr(out: &mut String, expr: &CoreExpr, indent: usize) {
    let pad = " ".repeat(indent);
    match expr {
        CoreExpr::Var(v) => {
            let _ = writeln!(out, "{pad}Var({v})");
        }
        CoreExpr::Lit(l) => {
            let _ = writeln!(out, "{pad}Lit({l:?})");
        }
        CoreExpr::Erased => {
            let _ = writeln!(out, "{pad}Erased");
        }
        CoreExpr::MakeEffectWitness { arg } => {
            let _ = writeln!(out, "{pad}MakeEffectWitness({arg:?})");
        }
        CoreExpr::MatchFail => {
            let _ = writeln!(out, "{pad}MatchFail");
        }
        CoreExpr::Let {
            name,
            value,
            body,
            purity,
        } => {
            let _ = writeln!(out, "{pad}Let {name} [{}] =", purity.as_str());
            dump_expr(out, value, indent + 2);
            let _ = writeln!(out, "{pad}in");
            dump_expr(out, body, indent + 2);
        }
        CoreExpr::LetThunk {
            name,
            cycle_mode,
            value,
            body,
        } => {
            let _ = writeln!(out, "{pad}LetThunk {name} ({cycle_mode:?}) =");
            dump_expr(out, value, indent + 2);
            let _ = writeln!(out, "{pad}in");
            dump_expr(out, body, indent + 2);
        }
        CoreExpr::LetRec { bindings, body } => {
            let _ = writeln!(out, "{pad}LetRec ({} bindings) =", bindings.len());
            for rb in bindings {
                let _ = writeln!(out, "{pad}  {} ({:?}) =", rb.name, rb.cycle_mode);
                dump_expr(out, &rb.value, indent + 4);
            }
            let _ = writeln!(out, "{pad}in");
            dump_expr(out, body, indent + 2);
        }
        CoreExpr::Force(e) => {
            let _ = writeln!(out, "{pad}Force");
            dump_expr(out, e, indent + 2);
        }
        CoreExpr::Join {
            name,
            params,
            body,
            cont,
        } => {
            let _ = writeln!(out, "{pad}Join {name}({}) =", params.join(", "));
            dump_expr(out, body, indent + 2);
            let _ = writeln!(out, "{pad}in");
            dump_expr(out, cont, indent + 2);
        }
        CoreExpr::Jump { name, args } => {
            let _ = writeln!(out, "{pad}Jump {name}({} args)", args.len());
        }
        CoreExpr::Prim { op, repr, args } => {
            let _ = match repr {
                OperandRepr::Fixed { ty, .. } if *repr != OperandRepr::RAW => {
                    writeln!(out, "{pad}Prim({op} {ty})")
                }
                _ => writeln!(out, "{pad}Prim({op})"),
            };
            for a in args {
                dump_expr(out, a, indent + 2);
            }
        }
        CoreExpr::MakeCon {
            ctor_name,
            tag,
            fields,
            ..
        } => {
            let _ = writeln!(
                out,
                "{pad}MakeCon({ctor_name}#{tag}, {} fields)",
                fields.len()
            );
            for f in fields {
                dump_expr(out, f, indent + 2);
            }
        }
        CoreExpr::MakeTuple(xs) => {
            let _ = writeln!(out, "{pad}MakeTuple({})", xs.len());
        }
        CoreExpr::MakeList(xs) => {
            let _ = writeln!(out, "{pad}MakeList({})", xs.len());
        }
        CoreExpr::FieldGet { field, target, .. } => {
            let _ = writeln!(out, "{pad}FieldGet(.{field})");
            dump_expr(out, target, indent + 2);
        }
        CoreExpr::RecordMake { fields } => {
            let labels: Vec<&str> = fields.iter().map(|(label, _)| label.as_str()).collect();
            let _ = writeln!(out, "{pad}RecordMake({})", labels.join(", "));
            for (_, value) in fields {
                dump_expr(out, value, indent + 2);
            }
        }
        CoreExpr::RecordGet { record, label } => {
            let _ = writeln!(out, "{pad}RecordGet(.{label})");
            dump_expr(out, record, indent + 2);
        }
        CoreExpr::RecordSet {
            record,
            label,
            value,
        } => {
            let _ = writeln!(out, "{pad}RecordSet(.{label})");
            dump_expr(out, record, indent + 2);
            dump_expr(out, value, indent + 2);
        }
        CoreExpr::RecordRest { record, removed } => {
            let _ = writeln!(out, "{pad}RecordRest(-{})", removed.join(", -"));
            dump_expr(out, record, indent + 2);
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            let _ = writeln!(out, "{pad}Case");
            dump_expr(out, scrutinee, indent + 2);
            for alt in alts {
                let _ = writeln!(
                    out,
                    "{pad}  alt {:?}({}) ->",
                    alt.pat,
                    alt.bindings.join(", ")
                );
                dump_expr(out, &alt.body, indent + 4);
            }
            if let Some(d) = default {
                let _ = writeln!(out, "{pad}  default ->");
                dump_expr(out, d, indent + 4);
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let _ = writeln!(out, "{pad}If");
            dump_expr(out, cond, indent + 2);
            dump_expr(out, then_br, indent + 2);
            dump_expr(out, else_br, indent + 2);
        }
        CoreExpr::App {
            func,
            args,
            is_tail,
        } => {
            let kind = if *is_tail { "TailApp" } else { "App" };
            let _ = writeln!(out, "{pad}{kind} {func}({} args)", args.len());
            for a in args {
                dump_expr(out, a, indent + 2);
            }
        }
        CoreExpr::Closure { func, captures } => {
            let _ = writeln!(out, "{pad}Closure {func}({} captures)", captures.len());
            for c in captures {
                dump_expr(out, c, indent + 2);
            }
        }
        CoreExpr::CallClosure {
            callee,
            args,
            is_tail,
        } => {
            let kind = if *is_tail {
                "TailCallClosure"
            } else {
                "CallClosure"
            };
            let _ = writeln!(out, "{pad}{kind}({} args)", args.len());
            dump_expr(out, callee, indent + 2);
        }
        CoreExpr::Perform {
            effect, op, args, ..
        } => {
            let eff_label = effect.as_deref().unwrap_or("_");
            let _ = writeln!(out, "{pad}Perform {eff_label}.{op}({} args)", args.len());
            for a in args {
                dump_expr(out, a, indent + 2);
            }
        }
        CoreExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            let _ = writeln!(out, "{pad}Handle");
            dump_expr(out, body, indent + 2);
            for h in handlers {
                let _ = writeln!(
                    out,
                    "{pad}  op {}({}) [{:?}] ->",
                    h.op,
                    h.params.join(", "),
                    h.kind
                );
                dump_expr(out, &h.body, indent + 4);
            }
            if let Some((v, rb)) = ret {
                let _ = writeln!(out, "{pad}  return {v} ->");
                dump_expr(out, rb, indent + 4);
            }
        }
        CoreExpr::Resume(inner) => {
            let _ = writeln!(out, "{pad}Resume");
            dump_expr(out, inner, indent + 2);
        }
        CoreExpr::Assume { cond, body } => {
            let _ = writeln!(out, "{pad}Assume");
            dump_expr(out, cond, indent + 2);
            dump_expr(out, body, indent + 2);
        }
    }
}

/// Whether a function holds a `handle` or a `perform`, which only `mimoid` lowers (ADR 0161).
pub(crate) fn has_effects(program: &CoreProgram) -> bool {
    let mut found = false;
    for f in &program.funcs {
        lazy::visit(&f.body, &mut |e| {
            found |= matches!(e, CoreExpr::Handle { .. } | CoreExpr::Perform { .. });
        });
    }
    found
}
