//! Pure-Rust `mcore-ir v1`/`v2` (`MCOR`) binary model, iterative encoder/decoder,
//! and lowering from Emet `mCore` (`ADR 0016`, `ADR 0017`, `ADR 0025`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::compiler::backend_support::WRITTEN;
use crate::compiler::compare_lowering::{self, CompareFns};
use crate::compiler::mcore::{
    CoreAltTag, CoreExpr, CoreLit, CoreProgram, CtorMeta, LIST_APPEND, LoweredPackage, OperandRepr,
    OptimizationStats, PrimOp as CorePrimOp, StdReference, has_lazy_thunks,
    lower_module_to_mcore_for_lowering, optimize_mcore, without_rat,
};
use crate::compiler::{BuildConfig, exact_int, float_lowering};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::embed::{HostEffectOpSpec, HostModuleSpec};
use crate::fixed_int::FixedTy;
use crate::numeric::BigInt;
use crate::syntax::{Module, TypeExpr, parse_module, validate_source_bytes};
use crate::typesys::bare_name;
use crate::typesys::numbers::{Signature, floating_ty};

pub use crate::compiler::mcore::{CycleMode, Purity};
pub use crate::effects::HandlerKind;

pub const MCORE_IR_SCHEMA_VERSION: u32 = 1;
pub const MCORE_IR_SCHEMA_VERSION_V2: u32 = 2;
pub const MCORE_BIN_MAGIC: &[u8; 4] = b"MCOR";
pub const MCORE_BIN_FLAGS: u16 = 0;
pub const MCORE_BIN_FLAG_HOST_EFFECTS: u16 = 0x0001;
pub const MCORE_BIN_FLAG_BIGINT_LITS: u16 = 0x0002;
pub const MCORE_BIN_FLAG_LETREC: u16 = 0x0004;
pub const MCORE_BIN_FLAG_EXT_V2: u16 = 0x0008;
pub const MCORE_BIN_FLAG_MUT_EXC_V2: u16 = 0x0010;
pub const MCORE_BIN_FLAG_UNIQUE_V2: u16 = 0x0020;
pub const MCORE_BIN_FLAG_INLINE_HINT_V2: u16 = 0x0040;
pub const MCORE_BIN_FLAG_HOST_CALL_V2: u16 = 0x0080;
/// The module carries an `origins` table and may use `CycleMode::BlackholeAt`
/// (mimoid root ADR 0161).
pub const MCORE_BIN_FLAG_ORIGINS_V2: u16 = 0x0100;
/// The module carries a `cafs` table (mimoid root ADR 0162).
pub const MCORE_BIN_FLAG_CAFS_V2: u16 = 0x0200;
pub const MCORE_BIN_FLAG_EFFECT_KEYS_V2: u16 = 0x0400;
pub const MCORE_BIN_KNOWN_FLAGS_V2: u16 = MCORE_BIN_FLAG_HOST_EFFECTS
    | MCORE_BIN_FLAG_BIGINT_LITS
    | MCORE_BIN_FLAG_LETREC
    | MCORE_BIN_FLAG_EXT_V2
    | MCORE_BIN_FLAG_MUT_EXC_V2
    | MCORE_BIN_FLAG_UNIQUE_V2
    | MCORE_BIN_FLAG_INLINE_HINT_V2
    | MCORE_BIN_FLAG_HOST_CALL_V2
    | MCORE_BIN_FLAG_ORIGINS_V2
    | MCORE_BIN_FLAG_CAFS_V2
    | MCORE_BIN_FLAG_EFFECT_KEYS_V2;
pub const MCORE_MAX_EXPR_DEPTH: usize = 4096;
pub(crate) const EFFECT_WITNESS_PARAM_PREFIX: &str = "$effect_witness:";
pub use crate::numeric::MAX_EXACT_INT_WORDS;

const CODE_INT_OVERFLOW: DiagnosticCode = DiagnosticCode::from_static("E09001");
const CODE_UNSUPPORTED_RAT: DiagnosticCode = DiagnosticCode::from_static("E09002");
const CODE_UNRESOLVED_FIELD: DiagnosticCode = DiagnosticCode::from_static("E09003");
const CODE_INVALID_HEADER: DiagnosticCode = DiagnosticCode::from_static("E09004");
const CODE_MALFORMED_PAYLOAD: DiagnosticCode = DiagnosticCode::from_static("E09005");
const CODE_INVALID_INDEX_OR_TAG: DiagnosticCode = DiagnosticCode::from_static("E09006");
const CODE_DEPTH_EXCEEDED: DiagnosticCode = DiagnosticCode::from_static("E09007");
const CODE_INVALID_MODULE: DiagnosticCode = DiagnosticCode::from_static("E09008");

fn builtin_arity(name: &str) -> Option<usize> {
    match name {
        "ByteString.__read" | "ByteString.__show" | "Int.__read" | "Nat.__read" | "Text.__read"
        | "Text.__show" => Some(1),
        "ByteString.__compare"
        | "ByteString.__ordering"
        | "ByteString.__min"
        | "ByteString.__max"
        | "Text.__compare"
        | "Text.__ordering"
        | "Text.__min"
        | "Text.__max" => Some(2),
        "__typeclass_compose_kleisli_apply" => Some(3),
        "__typeclass_cid_op" => Some(0),
        _ if crate::stdlib::category_cid_monad(name).is_some() => Some(0),
        _ => {
            let name = name.strip_suffix(WRITTEN).unwrap_or(name);
            exact_int::builtin_arity(name).or_else(|| crate::floating::arity(name))
        }
    }
}

fn mcore_ir_span() -> Span {
    Span::new("<mcore-ir>", 1, 1, ByteRange::new(0, 0))
}

fn err_bag(code: DiagnosticCode, message: impl Into<String>) -> DiagnosticBag {
    DiagnosticBag::new().with(Diagnostic::error(code, mcore_ir_span(), message))
}

/// Low-level value representation classification used in `mcore-ir v1`/`v2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FrontendValType {
    Scalar,
    HeapPtr,
    SmallInt,
    Unknown,
    HostOpaque,
    Float64,
    Bytes,
    Simd128,
    Simd256,
    EffectWitness,
}

/// Classification for built-in runtime functions declared in `mcore-ir v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BuiltinKind {
    Div,
    Stub,
}

/// Primitive operators supported by `mcore-ir v1` (`0..=13`) and `v2` (`14..=65`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FrontendPrimOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Neg,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Append,
    StrEq,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    Shl,
    AShr,
    LShr,
    UDiv,
    UMod,
    ULt,
    ULe,
    UGt,
    UGe,
    FAdd,
    FSub,
    FMul,
    FDiv,
    FNeg,
    FSqrt,
    FAbs,
    FEq,
    FNe,
    FLt,
    FLe,
    FGt,
    FGe,
    IntToFloat,
    FloatToInt,
    FRound32,
    StrLen,
    StrByteAt,
    CharToStr,
    IntToStr,
    StrSlice,
    RefNew,
    RefGet,
    RefSet,
    ArrayNew,
    ArrayLen,
    ArrayGet,
    ArraySet,
    BytesNew,
    BytesLen,
    BytesGet,
    BytesSet,
    ExactIsSmall,
    ExactSmallVal,
    ExactFromSmall,
    BytesCopy,
    BytesGetU32,
    BytesSetU32,
    BytesFill,
    FloatToBits,
    BitsToFloat,
}

/// Static numeric constraint predicate attached to `Assume` nodes or function signatures.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConstraintPred {
    GtZero(String),
    GeZero(String),
    NeZero(String),
}

/// Constructor declaration in `mcore-ir v1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendCtor {
    pub name: String,
    pub tag: u32,
    pub arity: usize,
    pub field_names: Vec<String>,
    pub field_types: Vec<FrontendValType>,
}

/// Built-in declaration in `mcore-ir v1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendBuiltin {
    pub name: String,
    pub arity: usize,
    pub kind: BuiltinKind,
}

/// Host effect operation declaration in `mcore-ir v2` (wire flag `0x0001`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendHostEffect {
    pub eff: Option<String>,
    pub op: String,
    pub params: Vec<FrontendValType>,
    pub ret: FrontendValType,
    pub purity: Purity,
    pub import_module: Option<String>,
    pub import_name: Option<String>,
    pub metered: bool,
}

/// Top-level `mcore-ir v1`/`v2` module payload.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontendCoreModule {
    pub schema_version: u32,
    pub source_lang: Option<String>,
    pub ctors: Vec<FrontendCtor>,
    pub builtins: Vec<FrontendBuiltin>,
    pub host_effects: Vec<FrontendHostEffect>,
    pub funcs: Vec<FrontendFunc>,
    /// Texts written when a `BlackholeAt` thunk or a CAF is found in a cycle,
    /// indexed by origin (mimoid root ADR 0161, Emet ADR 0135).
    pub origins: Vec<FrontendOrigin>,
    /// 0-arity functions evaluated once per run (mimoid root ADR 0162, Emet
    /// ADR 0134).
    pub cafs: Vec<FrontendCafDecl>,
}

/// The text a compiled program writes for a cycle (mimoid root ADR 0161).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendOrigin {
    pub cyclic_message: String,
}

/// A 0-arity function that is a CAF, with the origin its cycle reports
/// (mimoid root ADR 0162).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendCafDecl {
    pub func: String,
    pub origin: Option<u32>,
}

/// Function inlining hint in `mcore-ir v2` (wire flag `0x0040`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum FrontendInlineHint {
    #[default]
    None,
    Inlinable,
    Always,
    Never,
}

/// Function definition in `mcore-ir v1`/`v2`.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontendFunc {
    pub name: String,
    pub is_pub: bool,
    pub params: Vec<String>,
    pub param_types: Vec<FrontendValType>,
    pub ret_type: FrontendValType,
    pub constraints: Vec<String>,
    pub erased_params: BTreeSet<usize>,
    pub unique_params: BTreeSet<usize>,
    pub assumes: Vec<ConstraintPred>,
    pub inline_hint: FrontendInlineHint,
    pub body: FrontendExpr,
}

/// Pattern match branch in `FrontendExpr::Case`.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontendAlt {
    pub tag: u32,
    pub ctor_name: String,
    pub bindings: Vec<String>,
    pub body: FrontendExpr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiteralIdentity {
    Int(String),
    Rational(String),
    Char(char),
    String(String),
    Symbol(String),
    Tuple(Vec<LiteralIdentity>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiteralKind {
    Int,
    Rational,
    Char,
    String,
    Symbol,
    Tuple,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectKeyArgExpr<E> {
    Type {
        origin: String,
        name: String,
        args: Vec<EffectKeyArgExpr<E>>,
    },
    Literal(LiteralIdentity),
    Tuple(Vec<EffectKeyArgExpr<E>>),
    EvidenceParam(u32),
    FromValue {
        value: Box<E>,
        kind: LiteralKind,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectKeyExpr<E> {
    pub effect: String,
    pub args: Vec<EffectKeyArgExpr<E>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectKeyMatchExpr<E> {
    Exact(EffectKeyExpr<E>),
    EffectWide(String),
}

impl<E> EffectKeyArgExpr<E> {
    fn map<F>(&self, f: &mut impl FnMut(&E) -> F) -> EffectKeyArgExpr<F> {
        match self {
            Self::Type { origin, name, args } => EffectKeyArgExpr::Type {
                origin: origin.clone(),
                name: name.clone(),
                args: args.iter().map(|arg| arg.map(f)).collect(),
            },
            Self::Tuple(items) => {
                EffectKeyArgExpr::Tuple(items.iter().map(|item| item.map(f)).collect())
            }
            Self::Literal(literal) => EffectKeyArgExpr::Literal(literal.clone()),
            Self::EvidenceParam(index) => EffectKeyArgExpr::EvidenceParam(*index),
            Self::FromValue { value, kind } => EffectKeyArgExpr::FromValue {
                value: Box::new(f(value)),
                kind: *kind,
            },
        }
    }

    pub(crate) fn visit_values<'a>(&'a self, f: &mut impl FnMut(&'a E)) {
        match self {
            Self::Type { args, .. } | Self::Tuple(args) => {
                args.iter().for_each(|arg| arg.visit_values(f))
            }
            Self::FromValue { value, .. } => f(value),
            Self::Literal(_) | Self::EvidenceParam(_) => {}
        }
    }

    pub(crate) fn visit_values_mut<'a>(&'a mut self, f: &mut impl FnMut(&'a mut E)) {
        match self {
            Self::Type { args, .. } | Self::Tuple(args) => {
                args.iter_mut().for_each(|arg| arg.visit_values_mut(f))
            }
            Self::FromValue { value, .. } => f(value),
            Self::Literal(_) | Self::EvidenceParam(_) => {}
        }
    }
}

impl<E> EffectKeyExpr<E> {
    fn map<F>(&self, f: &mut impl FnMut(&E) -> F) -> EffectKeyExpr<F> {
        EffectKeyExpr {
            effect: self.effect.clone(),
            args: self.args.iter().map(|arg| arg.map(f)).collect(),
        }
    }
}

impl<E> EffectKeyMatchExpr<E> {
    fn map<F>(&self, f: &mut impl FnMut(&E) -> F) -> EffectKeyMatchExpr<F> {
        match self {
            Self::Exact(key) => EffectKeyMatchExpr::Exact(key.map(f)),
            Self::EffectWide(effect) => EffectKeyMatchExpr::EffectWide(effect.clone()),
        }
    }
}

/// Effect handler operation branch in `FrontendExpr::Handle`.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontendHandler {
    pub op: String,
    pub effect_match: Option<EffectKeyMatchExpr<FrontendExpr>>,
    pub params: Vec<String>,
    pub kind: HandlerKind,
    pub body: FrontendExpr,
}

/// Mutually recursive binding entry in `FrontendExpr::LetRec` (`mcore-ir v2`, tag `25`).
#[derive(Debug, Clone, PartialEq)]
pub struct FrontendRecBinding {
    pub name: String,
    pub cycle_mode: CycleMode,
    pub value: Box<FrontendExpr>,
}

/// Expression AST for `mcore-ir v1`/`v2` (wire tags `0..=29`).
#[derive(Debug, Clone)]
pub enum FrontendExpr {
    Var(String),
    IntLit(i64),
    BoolLit(bool),
    StrLit(String),
    HostOpaqueLit {
        type_tag: String,
        handle: u64,
    },
    BigIntLit {
        neg: bool,
        words: Vec<u64>,
    },
    FloatLit(f64),
    UnitLit,
    Erased,
    Let {
        name: String,
        value: Box<FrontendExpr>,
        body: Box<FrontendExpr>,
        purity: Option<Purity>,
    },
    LetThunk {
        name: String,
        cycle_mode: CycleMode,
        value: Box<FrontendExpr>,
        body: Box<FrontendExpr>,
    },
    LetRec {
        bindings: Vec<FrontendRecBinding>,
        body: Box<FrontendExpr>,
    },
    Force(Box<FrontendExpr>),
    Join {
        name: String,
        params: Vec<String>,
        body: Box<FrontendExpr>,
        cont: Box<FrontendExpr>,
    },
    Jump {
        name: String,
        args: Vec<FrontendExpr>,
    },
    Prim {
        op: FrontendPrimOp,
        args: Vec<FrontendExpr>,
    },
    MakeCon {
        tag: u32,
        ctor_name: String,
        fields: Vec<FrontendExpr>,
    },
    Case {
        scrutinee: Box<FrontendExpr>,
        alts: Vec<FrontendAlt>,
        default: Option<Box<FrontendExpr>>,
    },
    If {
        cond: Box<FrontendExpr>,
        then_br: Box<FrontendExpr>,
        else_br: Box<FrontendExpr>,
    },
    App {
        func: String,
        args: Vec<FrontendExpr>,
        is_tail: bool,
    },
    BuiltinCall {
        name: String,
        args: Vec<FrontendExpr>,
    },
    Closure {
        func: String,
        captures: Vec<FrontendExpr>,
    },
    CallClosure {
        closure: Box<FrontendExpr>,
        args: Vec<FrontendExpr>,
        is_tail: bool,
    },
    HostCall {
        eff: Option<String>,
        op: String,
        args: Vec<FrontendExpr>,
    },
    Perform {
        eff: Option<String>,
        op: String,
        effect_key: Option<EffectKeyExpr<FrontendExpr>>,
        args: Vec<FrontendExpr>,
    },
    MakeEffectWitness {
        arg: EffectKeyArgExpr<FrontendExpr>,
    },
    Handle {
        body: Box<FrontendExpr>,
        handlers: Vec<FrontendHandler>,
        ret: Option<(String, Box<FrontendExpr>)>,
    },
    Resume(Box<FrontendExpr>),
    Assume {
        pred: ConstraintPred,
        body: Box<FrontendExpr>,
    },
    While {
        cond: Box<FrontendExpr>,
        body: Box<FrontendExpr>,
    },
    Throw(Box<FrontendExpr>),
    /// A structural record (Emet ADR 0149).
    RecordMake {
        fields: Vec<(String, FrontendExpr)>,
    },
    RecordGet {
        record: Box<FrontendExpr>,
        label: String,
    },
    RecordSet {
        record: Box<FrontendExpr>,
        label: String,
        value: Box<FrontendExpr>,
    },
    TryCatch {
        body: Box<FrontendExpr>,
        catch_var: String,
        handler: Box<FrontendExpr>,
    },
}

impl PartialEq for FrontendExpr {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = vec![(self, other)];
        while let Some((lhs, rhs)) = stack.pop() {
            match (lhs, rhs) {
                (Self::Var(a), Self::Var(b)) | (Self::StrLit(a), Self::StrLit(b)) => {
                    if a != b {
                        return false;
                    }
                }
                (Self::IntLit(a), Self::IntLit(b)) => {
                    if a != b {
                        return false;
                    }
                }
                (Self::FloatLit(a), Self::FloatLit(b)) => {
                    if a.to_bits() != b.to_bits() {
                        return false;
                    }
                }
                (Self::BoolLit(a), Self::BoolLit(b)) => {
                    if a != b {
                        return false;
                    }
                }
                (
                    Self::HostOpaqueLit {
                        type_tag: t1,
                        handle: h1,
                    },
                    Self::HostOpaqueLit {
                        type_tag: t2,
                        handle: h2,
                    },
                ) => {
                    if t1 != t2 || h1 != h2 {
                        return false;
                    }
                }
                (
                    Self::BigIntLit { neg: n1, words: w1 },
                    Self::BigIntLit { neg: n2, words: w2 },
                ) => {
                    if n1 != n2 || w1 != w2 {
                        return false;
                    }
                }
                (Self::UnitLit, Self::UnitLit) | (Self::Erased, Self::Erased) => {}
                (
                    Self::Let {
                        name: n1,
                        value: v1,
                        body: b1,
                        purity: p1,
                    },
                    Self::Let {
                        name: n2,
                        value: v2,
                        body: b2,
                        purity: p2,
                    },
                ) => {
                    if n1 != n2 || p1 != p2 {
                        return false;
                    }
                    stack.push((b1, b2));
                    stack.push((v1, v2));
                }
                (
                    Self::LetThunk {
                        name: n1,
                        cycle_mode: m1,
                        value: v1,
                        body: b1,
                    },
                    Self::LetThunk {
                        name: n2,
                        cycle_mode: m2,
                        value: v2,
                        body: b2,
                    },
                ) => {
                    if n1 != n2 || m1 != m2 {
                        return false;
                    }
                    stack.push((b1, b2));
                    stack.push((v1, v2));
                }
                (
                    Self::LetRec {
                        bindings: bs1,
                        body: b1,
                    },
                    Self::LetRec {
                        bindings: bs2,
                        body: b2,
                    },
                ) => {
                    if bs1.len() != bs2.len() {
                        return false;
                    }
                    stack.push((b1, b2));
                    for (r1, r2) in bs1.iter().zip(bs2.iter()) {
                        if r1.name != r2.name || r1.cycle_mode != r2.cycle_mode {
                            return false;
                        }
                        stack.push((&r1.value, &r2.value));
                    }
                }
                (Self::Force(a), Self::Force(b))
                | (Self::Resume(a), Self::Resume(b))
                | (Self::Throw(a), Self::Throw(b)) => {
                    stack.push((a, b));
                }
                (Self::While { cond: c1, body: b1 }, Self::While { cond: c2, body: b2 }) => {
                    stack.push((b1, b2));
                    stack.push((c1, c2));
                }
                (Self::RecordMake { fields: f1 }, Self::RecordMake { fields: f2 }) => {
                    if f1.len() != f2.len() || f1.iter().zip(f2).any(|(a, b)| a.0 != b.0) {
                        return false;
                    }
                    stack.extend(f1.iter().zip(f2).map(|(a, b)| (&a.1, &b.1)));
                }
                (
                    Self::RecordGet {
                        record: r1,
                        label: l1,
                    },
                    Self::RecordGet {
                        record: r2,
                        label: l2,
                    },
                ) => {
                    if l1 != l2 {
                        return false;
                    }
                    stack.push((r1, r2));
                }
                (
                    Self::RecordSet {
                        record: r1,
                        label: l1,
                        value: v1,
                    },
                    Self::RecordSet {
                        record: r2,
                        label: l2,
                        value: v2,
                    },
                ) => {
                    if l1 != l2 {
                        return false;
                    }
                    stack.push((v1, v2));
                    stack.push((r1, r2));
                }
                (
                    Self::TryCatch {
                        body: b1,
                        catch_var: cv1,
                        handler: h1,
                    },
                    Self::TryCatch {
                        body: b2,
                        catch_var: cv2,
                        handler: h2,
                    },
                ) => {
                    if cv1 != cv2 {
                        return false;
                    }
                    stack.push((h1, h2));
                    stack.push((b1, b2));
                }
                (
                    Self::Join {
                        name: n1,
                        params: p1,
                        body: b1,
                        cont: c1,
                    },
                    Self::Join {
                        name: n2,
                        params: p2,
                        body: b2,
                        cont: c2,
                    },
                ) => {
                    if n1 != n2 || p1 != p2 {
                        return false;
                    }
                    stack.push((c1, c2));
                    stack.push((b1, b2));
                }
                (Self::Jump { name: n1, args: a1 }, Self::Jump { name: n2, args: a2 })
                | (
                    Self::BuiltinCall { name: n1, args: a1 },
                    Self::BuiltinCall { name: n2, args: a2 },
                ) => {
                    if n1 != n2 || a1.len() != a2.len() {
                        return false;
                    }
                    for (x, y) in a1.iter().zip(a2.iter()) {
                        stack.push((x, y));
                    }
                }
                (Self::Prim { op: o1, args: a1 }, Self::Prim { op: o2, args: a2 }) => {
                    if o1 != o2 || a1.len() != a2.len() {
                        return false;
                    }
                    for (x, y) in a1.iter().zip(a2.iter()) {
                        stack.push((x, y));
                    }
                }
                (
                    Self::MakeCon {
                        tag: t1,
                        ctor_name: c1,
                        fields: f1,
                    },
                    Self::MakeCon {
                        tag: t2,
                        ctor_name: c2,
                        fields: f2,
                    },
                ) => {
                    if t1 != t2 || c1 != c2 || f1.len() != f2.len() {
                        return false;
                    }
                    for (x, y) in f1.iter().zip(f2.iter()) {
                        stack.push((x, y));
                    }
                }
                (
                    Self::Case {
                        scrutinee: s1,
                        alts: a1,
                        default: d1,
                    },
                    Self::Case {
                        scrutinee: s2,
                        alts: a2,
                        default: d2,
                    },
                ) => {
                    if a1.len() != a2.len() {
                        return false;
                    }
                    match (d1, d2) {
                        (Some(x), Some(y)) => stack.push((x, y)),
                        (None, None) => {}
                        _ => return false,
                    }
                    for (x, y) in a1.iter().zip(a2.iter()) {
                        if x.tag != y.tag || x.ctor_name != y.ctor_name || x.bindings != y.bindings
                        {
                            return false;
                        }
                        stack.push((&x.body, &y.body));
                    }
                    stack.push((s1, s2));
                }
                (
                    Self::If {
                        cond: c1,
                        then_br: t1,
                        else_br: e1,
                    },
                    Self::If {
                        cond: c2,
                        then_br: t2,
                        else_br: e2,
                    },
                ) => {
                    stack.push((e1, e2));
                    stack.push((t1, t2));
                    stack.push((c1, c2));
                }
                (
                    Self::App {
                        func: f1,
                        args: a1,
                        is_tail: t1,
                    },
                    Self::App {
                        func: f2,
                        args: a2,
                        is_tail: t2,
                    },
                ) => {
                    if f1 != f2 || t1 != t2 || a1.len() != a2.len() {
                        return false;
                    }
                    for (x, y) in a1.iter().zip(a2.iter()) {
                        stack.push((x, y));
                    }
                }
                (
                    Self::Closure {
                        func: f1,
                        captures: c1,
                    },
                    Self::Closure {
                        func: f2,
                        captures: c2,
                    },
                ) => {
                    if f1 != f2 || c1.len() != c2.len() {
                        return false;
                    }
                    for (x, y) in c1.iter().zip(c2.iter()) {
                        stack.push((x, y));
                    }
                }
                (
                    Self::CallClosure {
                        closure: c1,
                        args: a1,
                        is_tail: t1,
                    },
                    Self::CallClosure {
                        closure: c2,
                        args: a2,
                        is_tail: t2,
                    },
                ) => {
                    if t1 != t2 || a1.len() != a2.len() {
                        return false;
                    }
                    for (x, y) in a1.iter().zip(a2.iter()) {
                        stack.push((x, y));
                    }
                    stack.push((c1, c2));
                }
                (
                    Self::HostCall {
                        eff: e1,
                        op: o1,
                        args: a1,
                    },
                    Self::HostCall {
                        eff: e2,
                        op: o2,
                        args: a2,
                    },
                ) => {
                    if e1 != e2 || o1 != o2 || a1.len() != a2.len() {
                        return false;
                    }
                    for (x, y) in a1.iter().zip(a2.iter()) {
                        stack.push((x, y));
                    }
                }
                (
                    Self::Perform {
                        eff: e1,
                        op: o1,
                        effect_key: k1,
                        args: a1,
                    },
                    Self::Perform {
                        eff: e2,
                        op: o2,
                        effect_key: k2,
                        args: a2,
                    },
                ) => {
                    if e1 != e2 || o1 != o2 || k1 != k2 || a1.len() != a2.len() {
                        return false;
                    }
                    stack.extend(a1.iter().zip(a2));
                }
                (Self::MakeEffectWitness { arg: a }, Self::MakeEffectWitness { arg: b })
                    if a == b => {}
                (
                    Self::Handle {
                        body: b1,
                        handlers: h1,
                        ret: r1,
                    },
                    Self::Handle {
                        body: b2,
                        handlers: h2,
                        ret: r2,
                    },
                ) => {
                    if h1.len() != h2.len() {
                        return false;
                    }
                    match (r1, r2) {
                        (Some((v1, rb1)), Some((v2, rb2))) => {
                            if v1 != v2 {
                                return false;
                            }
                            stack.push((rb1, rb2));
                        }
                        (None, None) => {}
                        _ => return false,
                    }
                    for (x, y) in h1.iter().zip(h2.iter()) {
                        if x.op != y.op
                            || x.params != y.params
                            || x.kind != y.kind
                            || x.effect_match != y.effect_match
                        {
                            return false;
                        }
                        stack.push((&x.body, &y.body));
                    }
                    stack.push((b1, b2));
                }
                (Self::Assume { pred: p1, body: b1 }, Self::Assume { pred: p2, body: b2 }) => {
                    if p1 != p2 {
                        return false;
                    }
                    stack.push((b1, b2));
                }
                _ => return false,
            }
        }
        true
    }
}

impl Drop for FrontendExpr {
    fn drop(&mut self) {
        fn push_box(b: &mut Box<FrontendExpr>, work: &mut Vec<FrontendExpr>) {
            if !matches!(**b, FrontendExpr::UnitLit) {
                work.push(std::mem::replace(b.as_mut(), FrontendExpr::UnitLit));
            }
        }

        fn push_children(expr: &mut FrontendExpr, work: &mut Vec<FrontendExpr>) {
            visit_effect_values_mut(expr, &mut |value| {
                work.push(std::mem::replace(value, FrontendExpr::UnitLit))
            });
            match expr {
                FrontendExpr::Var(_)
                | FrontendExpr::IntLit(_)
                | FrontendExpr::BoolLit(_)
                | FrontendExpr::StrLit(_)
                | FrontendExpr::HostOpaqueLit { .. }
                | FrontendExpr::BigIntLit { .. }
                | FrontendExpr::FloatLit(_)
                | FrontendExpr::UnitLit
                | FrontendExpr::Erased
                | FrontendExpr::MakeEffectWitness { .. } => {}
                FrontendExpr::Let { value, body, .. }
                | FrontendExpr::LetThunk { value, body, .. } => {
                    push_box(value, work);
                    push_box(body, work);
                }
                FrontendExpr::LetRec { bindings, body } => {
                    for rb in std::mem::take(bindings) {
                        work.push(*rb.value);
                    }
                    push_box(body, work);
                }
                FrontendExpr::Force(e)
                | FrontendExpr::Resume(e)
                | FrontendExpr::Throw(e)
                | FrontendExpr::Assume { body: e, .. } => {
                    push_box(e, work);
                }
                FrontendExpr::While { cond: value, body }
                | FrontendExpr::TryCatch {
                    body: value,
                    handler: body,
                    ..
                } => {
                    push_box(value, work);
                    push_box(body, work);
                }
                FrontendExpr::Join { body, cont, .. } => {
                    push_box(body, work);
                    push_box(cont, work);
                }
                FrontendExpr::Jump { args, .. }
                | FrontendExpr::Prim { args, .. }
                | FrontendExpr::App { args, .. }
                | FrontendExpr::BuiltinCall { args, .. }
                | FrontendExpr::HostCall { args, .. }
                | FrontendExpr::Perform { args, .. } => {
                    work.extend(std::mem::take(args));
                }
                FrontendExpr::RecordMake { fields } => {
                    work.extend(std::mem::take(fields).into_iter().map(|(_, value)| value));
                }
                FrontendExpr::RecordGet { record, .. } => {
                    push_box(record, work);
                }
                FrontendExpr::RecordSet { record, value, .. } => {
                    push_box(record, work);
                    push_box(value, work);
                }
                FrontendExpr::MakeCon { fields, .. } => {
                    work.extend(std::mem::take(fields));
                }
                FrontendExpr::Case {
                    scrutinee,
                    alts,
                    default,
                } => {
                    push_box(scrutinee, work);
                    for alt in std::mem::take(alts) {
                        work.push(alt.body);
                    }
                    if let Some(mut d) = default.take() {
                        push_box(&mut d, work);
                    }
                }
                FrontendExpr::If {
                    cond,
                    then_br,
                    else_br,
                } => {
                    push_box(cond, work);
                    push_box(then_br, work);
                    push_box(else_br, work);
                }
                FrontendExpr::Closure { captures, .. } => {
                    work.extend(std::mem::take(captures));
                }
                FrontendExpr::CallClosure { closure, args, .. } => {
                    push_box(closure, work);
                    work.extend(std::mem::take(args));
                }
                FrontendExpr::Handle {
                    body,
                    handlers,
                    ret,
                } => {
                    push_box(body, work);
                    for h in std::mem::take(handlers) {
                        work.push(h.body);
                    }
                    if let Some((_, mut rb)) = ret.take() {
                        push_box(&mut rb, work);
                    }
                }
            }
        }

        if matches!(
            self,
            Self::Var(_)
                | Self::IntLit(_)
                | Self::BoolLit(_)
                | Self::StrLit(_)
                | Self::HostOpaqueLit { .. }
                | Self::BigIntLit { .. }
                | Self::FloatLit(_)
                | Self::UnitLit
                | Self::Erased
        ) {
            return;
        }
        let mut work = Vec::new();
        push_children(self, &mut work);
        while let Some(mut node) = work.pop() {
            push_children(&mut node, &mut work);
        }
    }
}

impl FrontendCoreModule {
    fn has_effect_keys_v2(&self) -> bool {
        self.funcs.iter().any(|function| {
            function.ret_type == FrontendValType::EffectWitness
                || function
                    .param_types
                    .contains(&FrontendValType::EffectWitness)
                || expr_any(&function.body, &|expr| match expr {
                    FrontendExpr::Perform { effect_key, .. } => effect_key.is_some(),
                    FrontendExpr::Handle { handlers, .. } => handlers
                        .iter()
                        .any(|handler| handler.effect_match.is_some()),
                    FrontendExpr::MakeEffectWitness { .. } => true,
                    _ => false,
                })
        })
    }

    fn has_v2_features(&self) -> bool {
        if self.has_effect_keys_v2() {
            return true;
        }
        !self.host_effects.is_empty()
            || self.ctors.iter().any(|c| {
                c.field_types.iter().any(|vt| {
                    matches!(
                        vt,
                        FrontendValType::HostOpaque
                            | FrontendValType::Float64
                            | FrontendValType::Bytes
                            | FrontendValType::Simd128
                            | FrontendValType::Simd256
                    )
                })
            })
            || self.funcs.iter().any(|f| {
                matches!(
                    f.ret_type,
                    FrontendValType::HostOpaque
                        | FrontendValType::Float64
                        | FrontendValType::Bytes
                        | FrontendValType::Simd128
                        | FrontendValType::Simd256
                ) || f.param_types.iter().any(|vt| {
                    matches!(
                        vt,
                        FrontendValType::HostOpaque
                            | FrontendValType::Float64
                            | FrontendValType::Bytes
                            | FrontendValType::Simd128
                            | FrontendValType::Simd256
                    )
                }) || !f.unique_params.is_empty()
                    || f.inline_hint != FrontendInlineHint::None
                    || expr_has_v2_only(&f.body)
            })
            || self.has_origins_v2()
            || !self.cafs.is_empty()
    }

    fn has_origins_v2(&self) -> bool {
        !self.origins.is_empty() || self.funcs.iter().any(|f| expr_has_blackhole_at(&f.body))
    }

    fn effective_binary_header(&self) -> (u16, u16) {
        let has_host_effects = !self.host_effects.is_empty();
        let has_bigint_lits = self.funcs.iter().any(|f| expr_has_bigint_lit(&f.body));
        let has_letrec = self.funcs.iter().any(|f| expr_has_letrec(&f.body));
        let has_ext_v2 = self
            .ctors
            .iter()
            .any(|c| c.field_types.contains(&FrontendValType::Float64))
            || self.funcs.iter().any(|f| {
                f.ret_type == FrontendValType::Float64
                    || f.param_types.contains(&FrontendValType::Float64)
                    || expr_has_ext_v2(&f.body)
            });
        let has_mut_exc_v2 = self.funcs.iter().any(|f| expr_has_mut_exc_v2(&f.body));
        let has_unique_v2 = self.funcs.iter().any(|f| !f.unique_params.is_empty());
        let has_inline_hint_v2 = self
            .funcs
            .iter()
            .any(|f| f.inline_hint != FrontendInlineHint::None);
        let has_host_call_v2 = self.funcs.iter().any(|f| expr_has_host_call_v2(&f.body));
        let has_v2_only = self.has_v2_features();
        if has_v2_only {
            let mut flags = 0u16;
            if has_host_effects {
                flags |= MCORE_BIN_FLAG_HOST_EFFECTS;
            }
            if has_bigint_lits {
                flags |= MCORE_BIN_FLAG_BIGINT_LITS;
            }
            if has_letrec {
                flags |= MCORE_BIN_FLAG_LETREC;
            }
            if has_ext_v2 {
                flags |= MCORE_BIN_FLAG_EXT_V2;
            }
            if has_mut_exc_v2 {
                flags |= MCORE_BIN_FLAG_MUT_EXC_V2;
            }
            if has_unique_v2 {
                flags |= MCORE_BIN_FLAG_UNIQUE_V2;
            }
            if has_inline_hint_v2 {
                flags |= MCORE_BIN_FLAG_INLINE_HINT_V2;
            }
            if has_host_call_v2 {
                flags |= MCORE_BIN_FLAG_HOST_CALL_V2;
            }
            if self.has_origins_v2() {
                flags |= MCORE_BIN_FLAG_ORIGINS_V2;
            }
            if !self.cafs.is_empty() {
                flags |= MCORE_BIN_FLAG_CAFS_V2;
            }
            if self.has_effect_keys_v2() {
                flags |= MCORE_BIN_FLAG_EFFECT_KEYS_V2;
            }
            (MCORE_IR_SCHEMA_VERSION_V2 as u16, flags)
        } else {
            (MCORE_IR_SCHEMA_VERSION as u16, MCORE_BIN_FLAGS)
        }
    }

    /// Validates structural invariants of a `FrontendCoreModule` including depth bounds.
    pub fn validate(&self) -> Result<(), DiagnosticBag> {
        if self.schema_version != MCORE_IR_SCHEMA_VERSION
            && self.schema_version != MCORE_IR_SCHEMA_VERSION_V2
        {
            return Err(err_bag(
                CODE_INVALID_HEADER,
                format!(
                    "unsupported mcore-ir schema_version {} (expected {MCORE_IR_SCHEMA_VERSION} or {MCORE_IR_SCHEMA_VERSION_V2})",
                    self.schema_version
                ),
            ));
        }
        if self.schema_version == MCORE_IR_SCHEMA_VERSION && self.has_v2_features() {
            return Err(err_bag(
                CODE_INVALID_MODULE,
                "mcore-ir v1 module cannot contain v2 host effects, HostOpaque types, HostOpaqueLit, or BigIntLit",
            ));
        }

        for he in &self.host_effects {
            if he.ret == FrontendValType::EffectWitness
                || he.params.contains(&FrontendValType::EffectWitness)
            {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    "an effect witness cannot cross the host ABI",
                ));
            }
            if matches!(he.purity, Purity::TotalPure | Purity::PartialPure) {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    format!(
                        "host effect '{}' must have ReadOnlyEffect or MutOrHostEffect purity",
                        he.op
                    ),
                ));
            }
        }

        for c in &self.ctors {
            if c.arity != c.field_names.len() {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    format!(
                        "ctor '{}' arity {} does not match field_names length {}",
                        c.name,
                        c.arity,
                        c.field_names.len()
                    ),
                ));
            }
            if c.field_types.len() != c.arity {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    format!(
                        "ctor '{}' arity {} does not match field_types length {}",
                        c.name,
                        c.arity,
                        c.field_types.len()
                    ),
                ));
            }
        }

        for f in &self.funcs {
            if f.is_pub
                && (f.ret_type == FrontendValType::EffectWitness
                    || f.param_types.contains(&FrontendValType::EffectWitness))
            {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    "an effect witness cannot cross the public ABI",
                ));
            }
            if f.param_types.len() != f.params.len() {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    format!(
                        "func '{}' params length {} does not match param_types length {}",
                        f.name,
                        f.params.len(),
                        f.param_types.len()
                    ),
                ));
            }
            for &idx in &f.erased_params {
                if idx >= f.params.len() {
                    return Err(err_bag(
                        CODE_INVALID_MODULE,
                        format!(
                            "func '{}' erased_params index {} out of bounds for {} params",
                            f.name,
                            idx,
                            f.params.len()
                        ),
                    ));
                }
            }
            for &idx in &f.unique_params {
                if idx >= f.params.len() {
                    return Err(err_bag(
                        CODE_INVALID_MODULE,
                        format!(
                            "func '{}' unique_params index {} out of bounds for {} params",
                            f.name,
                            idx,
                            f.params.len()
                        ),
                    ));
                }
            }
            validate_effect_sites(f)?;
            check_expr_bigint_bounds(&f.body)?;
            check_expr_letrec_bounds(&f.body)?;
            if expr_matches_bool_as_ctor(&f.body) {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    "internal error: Bool matched as a constructor".to_owned(),
                ));
            }
            if expr_has_origin_out_of_range(&f.body, self.origins.len()) {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    format!(
                        "func '{}' uses a BlackholeAt origin out of range for {} origin(s)",
                        f.name,
                        self.origins.len()
                    ),
                ));
            }
        }
        self.validate_cafs()?;

        self.validate_expr_depth(MCORE_MAX_EXPR_DEPTH)
    }

    /// Rejects CAFs naming a missing function, a function with parameters,
    /// a function named twice, or an origin out of range (mimoid root ADR
    /// 0162).
    fn validate_cafs(&self) -> Result<(), DiagnosticBag> {
        let mut seen = BTreeSet::new();
        for caf in &self.cafs {
            let Some(func) = self.funcs.iter().find(|f| f.name == caf.func) else {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    format!("CAF '{}' names no function", caf.func),
                ));
            };
            if !func.params.is_empty() {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    format!("CAF '{}' has parameters", caf.func),
                ));
            }
            if !seen.insert(caf.func.as_str()) {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    format!("CAF '{}' is declared twice", caf.func),
                ));
            }
            if caf.origin.is_some_and(|o| o as usize >= self.origins.len()) {
                return Err(err_bag(
                    CODE_INVALID_MODULE,
                    format!("CAF '{}' has an origin out of range", caf.func),
                ));
            }
        }
        Ok(())
    }

    /// Verifies iteratively that all function bodies stay within `max_depth`.
    pub fn validate_expr_depth(&self, max_depth: usize) -> Result<(), DiagnosticBag> {
        for f in &self.funcs {
            check_expr_depth(&f.body, max_depth)?;
        }
        Ok(())
    }

    /// Encodes this `FrontendCoreModule` into deterministic `MCOR` v1/v2 binary bytes.
    pub fn to_binary_bytes(&self) -> Result<Vec<u8>, DiagnosticBag> {
        self.validate()?;
        let (ver, flags) = self.effective_binary_header();

        let mut strings = StringInterner::new();
        if let Some(lang) = &self.source_lang {
            strings.intern(lang);
        }
        for c in &self.ctors {
            strings.intern(&c.name);
            for fn_name in &c.field_names {
                strings.intern(fn_name);
            }
        }
        for b in &self.builtins {
            strings.intern(&b.name);
        }
        for he in &self.host_effects {
            if let Some(eff) = &he.eff {
                strings.intern(eff);
            }
            strings.intern(&he.op);
            if let Some(m) = &he.import_module {
                strings.intern(m);
            }
            if let Some(n) = &he.import_name {
                strings.intern(n);
            }
        }
        for f in &self.funcs {
            strings.intern(&f.name);
            for p in &f.params {
                strings.intern(p);
            }
            for c in &f.constraints {
                strings.intern(c);
            }
            for a in &f.assumes {
                strings.intern(constraint_pred_var(a));
            }
            collect_expr_strings(&f.body, &mut strings);
        }
        if flags & MCORE_BIN_FLAG_ORIGINS_V2 != 0 {
            for o in &self.origins {
                strings.intern(&o.cyclic_message);
            }
        }
        if flags & MCORE_BIN_FLAG_CAFS_V2 != 0 {
            for c in &self.cafs {
                strings.intern(&c.func);
            }
        }

        let mut out = Vec::new();
        out.extend_from_slice(MCORE_BIN_MAGIC);
        out.extend_from_slice(&ver.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());

        encode_uleb128(strings.entries.len() as u64, &mut out);
        for s in &strings.entries {
            encode_uleb128(s.len() as u64, &mut out);
            out.extend_from_slice(s.as_bytes());
        }

        match &self.source_lang {
            Some(lang) => {
                out.push(1);
                encode_uleb128(strings.id(lang) as u64, &mut out);
            }
            None => out.push(0),
        }

        encode_uleb128(self.ctors.len() as u64, &mut out);
        for c in &self.ctors {
            encode_uleb128(strings.id(&c.name) as u64, &mut out);
            encode_uleb128(u64::from(c.tag), &mut out);
            encode_uleb128(c.arity as u64, &mut out);
            encode_str_slice(&c.field_names, &strings, &mut out);
            encode_uleb128(c.field_types.len() as u64, &mut out);
            for vt in &c.field_types {
                out.push(val_type_tag(*vt));
            }
        }

        encode_uleb128(self.builtins.len() as u64, &mut out);
        for b in &self.builtins {
            encode_uleb128(strings.id(&b.name) as u64, &mut out);
            encode_uleb128(b.arity as u64, &mut out);
            out.push(builtin_kind_tag(b.kind));
        }

        if ver == MCORE_IR_SCHEMA_VERSION_V2 as u16 && (flags & MCORE_BIN_FLAG_HOST_EFFECTS) != 0 {
            encode_uleb128(self.host_effects.len() as u64, &mut out);
            for he in &self.host_effects {
                match &he.eff {
                    Some(e) => {
                        out.push(1);
                        encode_uleb128(strings.id(e) as u64, &mut out);
                    }
                    None => out.push(0),
                }
                encode_uleb128(strings.id(&he.op) as u64, &mut out);
                encode_uleb128(he.params.len() as u64, &mut out);
                for vt in &he.params {
                    out.push(val_type_tag(*vt));
                }
                out.push(val_type_tag(he.ret));
                out.push(purity_tag(he.purity));
                match &he.import_module {
                    Some(m) => {
                        out.push(1);
                        encode_uleb128(strings.id(m) as u64, &mut out);
                    }
                    None => out.push(0),
                }
                match &he.import_name {
                    Some(n) => {
                        out.push(1);
                        encode_uleb128(strings.id(n) as u64, &mut out);
                    }
                    None => out.push(0),
                }
                out.push(u8::from(he.metered));
            }
        }

        encode_uleb128(self.funcs.len() as u64, &mut out);
        for f in &self.funcs {
            encode_uleb128(strings.id(&f.name) as u64, &mut out);
            out.push(u8::from(f.is_pub));
            encode_str_slice(&f.params, &strings, &mut out);
            encode_uleb128(f.param_types.len() as u64, &mut out);
            for vt in &f.param_types {
                out.push(val_type_tag(*vt));
            }
            out.push(val_type_tag(f.ret_type));
            encode_str_slice(&f.constraints, &strings, &mut out);
            encode_uleb128(f.erased_params.len() as u64, &mut out);
            for &idx in &f.erased_params {
                encode_uleb128(idx as u64, &mut out);
            }
            if ver == MCORE_IR_SCHEMA_VERSION_V2 as u16 && (flags & MCORE_BIN_FLAG_UNIQUE_V2) != 0 {
                encode_uleb128(f.unique_params.len() as u64, &mut out);
                for &idx in &f.unique_params {
                    encode_uleb128(idx as u64, &mut out);
                }
            }
            if ver == MCORE_IR_SCHEMA_VERSION_V2 as u16
                && (flags & MCORE_BIN_FLAG_INLINE_HINT_V2) != 0
            {
                out.push(inline_hint_tag(f.inline_hint));
            }
            encode_uleb128(f.assumes.len() as u64, &mut out);
            for pred in &f.assumes {
                encode_constraint_pred(pred, &strings, &mut out);
            }
            encode_expr(&f.body, &strings, flags, &mut out);
        }

        if flags & MCORE_BIN_FLAG_ORIGINS_V2 != 0 {
            encode_uleb128(self.origins.len() as u64, &mut out);
            for o in &self.origins {
                encode_uleb128(strings.id(&o.cyclic_message) as u64, &mut out);
            }
        }
        if flags & MCORE_BIN_FLAG_CAFS_V2 != 0 {
            encode_uleb128(self.cafs.len() as u64, &mut out);
            for c in &self.cafs {
                encode_uleb128(strings.id(&c.func) as u64, &mut out);
                match c.origin {
                    Some(o) => {
                        out.push(1);
                        encode_uleb128(u64::from(o), &mut out);
                    }
                    None => out.push(0),
                }
            }
        }

        Ok(out)
    }

    /// Decodes and validates a `FrontendCoreModule` from `MCOR` v1 binary bytes.
    pub fn from_binary_bytes(bytes: &[u8]) -> Result<Self, DiagnosticBag> {
        parse_frontend_core_binary(bytes)
    }
}

/// Decodes and validates a `FrontendCoreModule` from `MCOR` v1 binary bytes.
pub fn parse_frontend_core_binary(bytes: &[u8]) -> Result<FrontendCoreModule, DiagnosticBag> {
    if bytes.len() < 8 {
        return Err(err_bag(
            CODE_INVALID_HEADER,
            format!(
                "truncated mcore-ir binary header: expected at least 8 bytes, got {}",
                bytes.len()
            ),
        ));
    }
    if &bytes[0..4] != MCORE_BIN_MAGIC {
        let detail = if bytes.first() == Some(&b'{') {
            "deprecated mcore-ir JSON is rejected; expected binary 'MCOR' magic"
        } else {
            "invalid mcore-ir binary magic (expected 'MCOR')"
        };
        return Err(err_bag(CODE_INVALID_HEADER, detail));
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
    match u32::from(version) {
        MCORE_IR_SCHEMA_VERSION => {
            if flags != MCORE_BIN_FLAGS {
                return Err(err_bag(
                    CODE_INVALID_HEADER,
                    format!(
                        "unsupported mcore-ir v1 binary flags {flags} (expected {MCORE_BIN_FLAGS})"
                    ),
                ));
            }
        }
        MCORE_IR_SCHEMA_VERSION_V2 => {
            if (flags & !MCORE_BIN_KNOWN_FLAGS_V2) != 0 {
                return Err(err_bag(
                    CODE_INVALID_HEADER,
                    format!(
                        "unsupported mcore-ir v2 binary flags 0x{flags:04x} (known 0x{MCORE_BIN_KNOWN_FLAGS_V2:04x})"
                    ),
                ));
            }
        }
        _ => {
            return Err(err_bag(
                CODE_INVALID_HEADER,
                format!(
                    "unsupported mcore-ir binary schema_version {version} (expected {MCORE_IR_SCHEMA_VERSION} or {MCORE_IR_SCHEMA_VERSION_V2})"
                ),
            ));
        }
    }

    let mut cursor = BinaryCursor::new(&bytes[8..]);

    let str_count = cursor.read_count()?;
    let mut strings = Vec::with_capacity(str_count);
    for idx in 0..str_count {
        let len = cursor.read_count()?;
        let slice = cursor.read_bytes(len)?;
        let s = std::str::from_utf8(slice).map_err(|e| {
            err_bag(
                CODE_MALFORMED_PAYLOAD,
                format!("invalid UTF-8 in mcore-ir string table entry {idx}: {e}"),
            )
        })?;
        strings.push(s.to_owned());
    }

    let source_lang = if cursor.read_bool("source_lang")? {
        Some(cursor.read_str(&strings)?)
    } else {
        None
    };

    let ctor_count = cursor.read_count()?;
    let mut ctors = Vec::with_capacity(ctor_count);
    for _ in 0..ctor_count {
        let name = cursor.read_str(&strings)?;
        let tag = cursor.read_u32()?;
        let arity = cursor.read_usize()?;
        let field_names = cursor.read_str_vec(&strings)?;
        let ft_len = cursor.read_count()?;
        let mut field_types = Vec::with_capacity(ft_len);
        for _ in 0..ft_len {
            field_types.push(decode_val_type(cursor.read_u8()?, version, flags)?);
        }
        ctors.push(FrontendCtor {
            name,
            tag,
            arity,
            field_names,
            field_types,
        });
    }

    let builtin_count = cursor.read_count()?;
    let mut builtins = Vec::with_capacity(builtin_count);
    for _ in 0..builtin_count {
        let name = cursor.read_str(&strings)?;
        let arity = cursor.read_usize()?;
        let kind = decode_builtin_kind(cursor.read_u8()?)?;
        builtins.push(FrontendBuiltin { name, arity, kind });
    }

    let mut host_effects = Vec::new();
    if u32::from(version) == MCORE_IR_SCHEMA_VERSION_V2
        && (flags & MCORE_BIN_FLAG_HOST_EFFECTS) != 0
    {
        let he_count = cursor.read_count()?;
        host_effects.reserve(he_count);
        for _ in 0..he_count {
            let eff = if cursor.read_bool("HostEffect.eff")? {
                Some(cursor.read_str(&strings)?)
            } else {
                None
            };
            let op = cursor.read_str(&strings)?;
            let plen = cursor.read_count()?;
            let mut params = Vec::with_capacity(plen);
            for _ in 0..plen {
                params.push(decode_val_type(cursor.read_u8()?, version, flags)?);
            }
            let ret = decode_val_type(cursor.read_u8()?, version, flags)?;
            let purity = decode_purity(cursor.read_u8()?)?;
            let import_module = if cursor.read_bool("HostEffect.import_module")? {
                Some(cursor.read_str(&strings)?)
            } else {
                None
            };
            let import_name = if cursor.read_bool("HostEffect.import_name")? {
                Some(cursor.read_str(&strings)?)
            } else {
                None
            };
            let metered = cursor.read_bool("HostEffect.metered")?;
            host_effects.push(FrontendHostEffect {
                eff,
                op,
                params,
                ret,
                purity,
                import_module,
                import_name,
                metered,
            });
        }
    }

    let func_count = cursor.read_count()?;
    let mut funcs = Vec::with_capacity(func_count);
    for _ in 0..func_count {
        let name = cursor.read_str(&strings)?;
        let is_pub = cursor.read_bool("is_pub")?;
        let params = cursor.read_str_vec(&strings)?;
        let pt_len = cursor.read_count()?;
        let mut param_types = Vec::with_capacity(pt_len);
        for _ in 0..pt_len {
            param_types.push(decode_val_type(cursor.read_u8()?, version, flags)?);
        }
        let ret_type = decode_val_type(cursor.read_u8()?, version, flags)?;
        let constraints = cursor.read_str_vec(&strings)?;
        let erased_len = cursor.read_count()?;
        let mut erased_params = BTreeSet::new();
        for _ in 0..erased_len {
            erased_params.insert(cursor.read_usize()?);
        }
        let mut unique_params = BTreeSet::new();
        if u32::from(version) == MCORE_IR_SCHEMA_VERSION_V2
            && (flags & MCORE_BIN_FLAG_UNIQUE_V2) != 0
        {
            let unique_len = cursor.read_count()?;
            for _ in 0..unique_len {
                unique_params.insert(cursor.read_usize()?);
            }
        }
        let inline_hint = if u32::from(version) == MCORE_IR_SCHEMA_VERSION_V2
            && (flags & MCORE_BIN_FLAG_INLINE_HINT_V2) != 0
        {
            decode_inline_hint(cursor.read_u8()?)?
        } else {
            FrontendInlineHint::None
        };
        let assumes_len = cursor.read_count()?;
        let mut assumes = Vec::with_capacity(assumes_len);
        for _ in 0..assumes_len {
            assumes.push(decode_constraint_pred(&mut cursor, &strings)?);
        }
        let body = decode_expr(&mut cursor, &strings, version, flags)?;
        funcs.push(FrontendFunc {
            name,
            is_pub,
            params,
            param_types,
            ret_type,
            constraints,
            erased_params,
            unique_params,
            assumes,
            inline_hint,
            body,
        });
    }

    let is_v2 = u32::from(version) == MCORE_IR_SCHEMA_VERSION_V2;
    let mut origins = Vec::new();
    if is_v2 && (flags & MCORE_BIN_FLAG_ORIGINS_V2) != 0 {
        let count = cursor.read_count()?;
        origins.reserve(count);
        for _ in 0..count {
            origins.push(FrontendOrigin {
                cyclic_message: cursor.read_str(&strings)?,
            });
        }
    }
    let mut cafs = Vec::new();
    if is_v2 && (flags & MCORE_BIN_FLAG_CAFS_V2) != 0 {
        let count = cursor.read_count()?;
        cafs.reserve(count);
        for _ in 0..count {
            let func = cursor.read_str(&strings)?;
            let origin = if cursor.read_bool("CafDecl.origin")? {
                Some(cursor.read_u32()?)
            } else {
                None
            };
            cafs.push(FrontendCafDecl { func, origin });
        }
    }

    if cursor.remaining() != 0 {
        return Err(err_bag(
            CODE_MALFORMED_PAYLOAD,
            format!(
                "unexpected {} trailing byte(s) in mcore-ir binary",
                cursor.remaining()
            ),
        ));
    }

    let module = FrontendCoreModule {
        schema_version: u32::from(version),
        source_lang,
        ctors,
        builtins,
        host_effects,
        funcs,
        origins,
        cafs,
    };
    module.validate()?;
    Ok(module)
}

/// Lowers an Emet [`CoreProgram`] into a validated [`FrontendCoreModule`].
pub fn lower_core_to_mcore_ir(program: &CoreProgram) -> Result<FrontendCoreModule, DiagnosticBag> {
    lower_core_to_mcore_ir_with_options(program, &BTreeMap::new(), &[])
}

/// Lowers an Emet [`CoreProgram`] with per-function type-class constraints into [`FrontendCoreModule`].
pub fn lower_core_to_mcore_ir_with_constraints(
    program: &CoreProgram,
    func_constraints: &BTreeMap<String, Vec<String>>,
) -> Result<FrontendCoreModule, DiagnosticBag> {
    lower_core_to_mcore_ir_with_options(program, func_constraints, &[])
}

/// Lowers an Emet [`CoreProgram`] with type-class constraints and [`HostModuleSpec`] declarations
/// into a validated [`FrontendCoreModule`] (`MCOR` v1 or v2 as required).
pub fn lower_core_to_mcore_ir_with_options(
    program: &CoreProgram,
    func_constraints: &BTreeMap<String, Vec<String>>,
    host_modules: &[HostModuleSpec],
) -> Result<FrontendCoreModule, DiagnosticBag> {
    let exports = Exports {
        signatures: &BTreeMap::new(),
        printed_end: None,
    };
    lower_core_to_mcore_ir_with_haskell(program, func_constraints, host_modules, exports, None)
}

/// Lowers an Emet [`CoreProgram`] and merges compiled Haskell dependencies before validation.
impl LoweredPackage {
    /// The public functions of the package. `printed_end` is the end of the
    /// integer that a program prints.
    pub(crate) fn exports(&self, printed_end: Option<&'static str>) -> Exports<'_> {
        Exports {
            signatures: &self.exports,
            printed_end,
        }
    }
}

/// The function with the body of the public function `name`, whose own integers are exact
/// (Emet ADR 0144).
pub(crate) fn exact_function_name(name: &str) -> String {
    format!("{name}__exact")
}

/// How code outside Emet uses the public functions.
#[derive(Clone, Copy)]
pub(crate) struct Exports<'a> {
    /// The types of the public functions with an integer in their type.
    pub(crate) signatures: &'a BTreeMap<String, Signature>,
    /// The end of the integer that `main` prints, when the output is a program.
    pub(crate) printed_end: Option<&'static str>,
}

pub(crate) fn lower_core_to_mcore_ir_with_haskell(
    program: &CoreProgram,
    func_constraints: &BTreeMap<String, Vec<String>>,
    host_modules: &[HostModuleSpec],
    exports: Exports<'_>,
    haskell_bundle: Option<&crate::haskell_import::CompiledHaskellBundle>,
) -> Result<FrontendCoreModule, DiagnosticBag> {
    let shown = exports
        .printed_end
        .and_then(|_| exports.signatures.get("main"))
        .and_then(|signature| floating_ty(&signature.result));
    let linked = float_lowering::link(program, shown)?;
    let program = linked.as_ref().unwrap_or(program);
    let mut opaque_names = BTreeSet::new();
    for hm in host_modules {
        for ot in &hm.opaque_types {
            opaque_names.insert(ot.name.clone());
        }
    }

    let mut ctors = BTreeMap::new();
    for (name, meta) in &program.ctors {
        let field_names = meta
            .field_names
            .clone()
            .unwrap_or_else(|| (0..meta.arity).map(|i| format!("f{i}")).collect());
        ctors.insert(
            name.clone(),
            FrontendCtor {
                name: name.clone(),
                tag: meta.tag,
                arity: meta.arity,
                field_names,
                field_types: vec![FrontendValType::Unknown; meta.arity],
            },
        );
    }

    let mut defined_funcs: BTreeSet<String> =
        program.funcs.iter().map(|f| f.name.clone()).collect();
    if let Some(bundle) = haskell_bundle {
        for dep in bundle.all_deps() {
            for f in &dep.core.funcs {
                defined_funcs.insert(f.name.clone());
            }
        }
    }
    let is_host = |e: &String| {
        crate::effects::is_protected_host_effect(e)
            || host_modules
                .iter()
                .any(|m| m.effects.iter().any(|s| s.name == *e))
    };
    let exported: BTreeMap<&str, &Signature> = program
        .funcs
        .iter()
        .filter_map(|func| {
            let signature = exports.signatures.get(&func.name)?;
            // The host cannot call a function that performs an effect of the program, and
            // mimoid rejects such a function that nothing calls, so it has no function for
            // the host (Emet ADR 0161).
            (func.is_pub
                && signature.params.len() == func.params.len()
                && signature.effects.iter().all(is_host))
            .then_some((func.name.as_str(), signature))
        })
        .collect();
    // Host operations keep their declared names in the ABI unless two host effects share one.
    let mut owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for f in &program.funcs {
        collect_op_owners(&f.body, &mut owners);
    }
    let mut bare_ops = BTreeSet::new();
    for (op, es) in owners {
        let mut hosts = es.into_iter().filter(is_host);
        if let (Some(e), None) = (hosts.next(), hosts.next()) {
            bare_ops.insert((e, op));
        }
    }
    let mut ctx = LowerIrCtx {
        bare_ops,
        program_ctors: &program.ctors,
        defined_funcs,
        ctors,
        builtins: BTreeMap::new(),
        next_id: 0,
        bag: DiagnosticBag::new(),
        integers: exact_int::Builder::default(),
        comparisons: CompareFns::new(
            &program.comparisons,
            haskell_bundle.is_some_and(|b| b.all_deps().next().is_some())
                || has_lazy_thunks(&program.funcs),
        ),
        builtin_functions: BTreeMap::new(),
        host_ops: unhandled_host_ops(program, host_modules),
        exported,
    };

    let mut funcs = Vec::with_capacity(program.funcs.len());
    for cf in &program.funcs {
        let body = ctx.lower_expr(&cf.body);
        let param_types = cf
            .params
            .iter()
            .map(|param| {
                if param.starts_with(EFFECT_WITNESS_PARAM_PREFIX) {
                    FrontendValType::EffectWitness
                } else {
                    FrontendValType::Unknown
                }
            })
            .collect();
        let ret_type = cf
            .return_type
            .as_ref()
            .map_or(FrontendValType::Unknown, |ty| {
                val_type_from_type_expr_with_opaque(ty, &opaque_names)
            });
        let constraints = func_constraints.get(&cf.name).cloned().unwrap_or_default();
        let signature = ctx.exported.get(cf.name.as_str()).copied();
        let name = ctx.function_name(&cf.name);
        if let Some(signature) = signature {
            let printed_end = exports.printed_end.filter(|_| cf.name == "main");
            funcs.push(exact_int::exported_function(
                &cf.name,
                &name,
                signature,
                printed_end,
            ));
        }
        funcs.push(FrontendFunc {
            name,
            is_pub: cf.is_pub && signature.is_none(),
            params: cf.params.clone(),
            param_types,
            ret_type,
            constraints,
            erased_params: BTreeSet::new(),
            unique_params: BTreeSet::new(),
            assumes: Vec::new(),
            inline_hint: FrontendInlineHint::None,
            body,
        });
    }

    funcs.extend(ctx.comparison_functions());
    funcs.extend(std::mem::take(&mut ctx.builtin_functions).into_values());
    reject_unresolved(&mut funcs, &mut ctx.builtins, &mut ctx.bag);
    if ctx.bag.has_errors(false) {
        return Err(ctx.bag);
    }

    erase_missing_dictionaries(&mut funcs);
    demote_escaped_tail_resumptive_handlers(&mut funcs);
    let host_effects = collect_declared_host_effects(&funcs, host_modules, &opaque_names);
    // A CAF shows only at a reference, so a 0-arity function that no body
    // refers to, such as `main`, is not listed, and a module without
    // `BlackholeAt` thunks or listed CAFs carries no origins and keeps its
    // bytes (Emet ADR 0134, 0135).
    let referenced = referenced_func_names(
        funcs
            .iter()
            .filter(|func| !ctx.exported.contains_key(func.name.as_str())),
    );
    let cafs: Vec<FrontendCafDecl> = program
        .funcs
        .iter()
        .filter(|cf| {
            cf.params.is_empty()
                && cf.purity != Purity::MutOrHostEffect
                && referenced.contains(&ctx.function_name(&cf.name))
        })
        .filter_map(|cf| {
            program.cafs.get(&cf.name).map(|o| FrontendCafDecl {
                func: ctx.function_name(&cf.name),
                origin: Some(*o),
            })
        })
        .collect();
    let origins = if cafs.is_empty() && !funcs.iter().any(|f| expr_has_blackhole_at(&f.body)) {
        Vec::new()
    } else {
        program
            .origins
            .iter()
            .map(|o| FrontendOrigin {
                cyclic_message: o.message.clone(),
            })
            .collect()
    };
    // The instance bodies of Emet ADR 0156 add these constructors to the compiler's table.
    // Keep the output of a program that uses none of them byte-for-byte unchanged.
    let mut used_wrappers = BTreeSet::new();
    for func in &funcs {
        visit_frontend_expr(&func.body, &mut |expr| match expr {
            FrontendExpr::MakeCon { ctor_name, .. } => {
                used_wrappers.insert(ctor_name.clone());
            }
            FrontendExpr::Case { alts, .. } => {
                used_wrappers.extend(alts.iter().map(|alt| alt.ctor_name.clone()));
            }
            _ => {}
        });
    }
    ctx.ctors.retain(|name, _| {
        !matches!(name.as_str(), "Sum" | "Product" | "Generically")
            || program
                .ctors
                .get(name)
                .is_none_or(|meta| meta.type_module.is_some())
            || used_wrappers.contains(name)
    });
    let mut module = FrontendCoreModule {
        schema_version: MCORE_IR_SCHEMA_VERSION,
        source_lang: Some("emet".to_owned()),
        ctors: ctx.ctors.into_values().collect(),
        builtins: ctx.builtins.into_values().collect(),
        host_effects,
        funcs,
        origins,
        cafs,
    };
    if let Some(bundle) = haskell_bundle {
        crate::haskell_import::merge_haskell_into_frontend(&mut module, bundle)?;
    }
    super::byte_text_lowering::lower_byte_text_builtins(&mut module);
    add_integer_helpers(&mut module);
    if module.has_v2_features() {
        module.schema_version = MCORE_IR_SCHEMA_VERSION_V2;
    }
    module.validate()?;
    Ok(module)
}

/// Adds the functions on integers that the module calls, with their builtins and
/// constructors.
fn add_integer_helpers(module: &mut FrontendCoreModule) {
    module.funcs.extend(exact_int::helpers(&module.funcs));
    let mut called = BTreeMap::new();
    for func in &module.funcs {
        visit_frontend_expr(&func.body, &mut |expr| {
            if let FrontendExpr::BuiltinCall { name, args } = expr
                && (exact_int::STOPS.contains(&name.as_str())
                    || exact_int::EXACT_BUILTINS.contains(&(name.as_str(), args.len())))
            {
                called.insert(name.clone(), args.len());
            }
        });
    }
    for builtin in &module.builtins {
        called.remove(&builtin.name);
    }
    module
        .builtins
        .extend(called.into_iter().map(|(name, arity)| FrontendBuiltin {
            name,
            arity,
            kind: BuiltinKind::Stub,
        }));
    super::byte_text_lowering::add_used_ctors(module);
}

/// The operations of `host_modules` that no handler of the program handles.
fn unhandled_host_ops<'a>(
    program: &CoreProgram,
    host_modules: &'a [HostModuleSpec],
) -> BTreeMap<(String, String), &'a HostEffectOpSpec> {
    if host_modules.is_empty() {
        return BTreeMap::new();
    }
    let mut handled = BTreeSet::new();
    for func in &program.funcs {
        super::mcore::handled_ops(&func.body, &mut handled);
    }
    host_modules
        .iter()
        .flat_map(|module| &module.effects)
        .flat_map(|effect| effect.ops.iter().map(move |op| (&effect.name, op)))
        .filter(|(effect, op)| {
            !handled.contains(&(None, op.op.clone()))
                && !handled.contains(&(Some((*effect).clone()), op.op.clone()))
        })
        .map(|(effect, op)| ((effect.clone(), op.op.clone()), op))
        .collect()
}

/// Intermediate artifacts produced when emitting `mcore-ir v1`/`v2` from an Emet [`Module`].
#[derive(Debug, Clone)]
pub struct McoreIrArtifacts {
    pub core: CoreProgram,
    pub stats: OptimizationStats,
    pub frontend: FrontendCoreModule,
    pub binary: Vec<u8>,
    /// The references to standard library functions in the user's modules
    /// (Emet ADR 0157).
    pub references: Vec<StdReference>,
}

/// Optimizes a lowered `mCore` package, converts it to `FrontendCoreModule`,
/// and encodes it into `MCOR` v1/v2 binary bytes.
pub fn emit_mcore_ir_from_lowered(
    lowered: LoweredPackage,
    config: &BuildConfig,
) -> Result<McoreIrArtifacts, DiagnosticBag> {
    emit_mcore_ir_from_lowered_with_host(lowered, config, &[])
}

/// Optimizes a lowered `mCore` package with [`HostModuleSpec`] declarations, converts it
/// to `FrontendCoreModule`, and encodes it into `MCOR` v1/v2 binary bytes.
pub fn emit_mcore_ir_from_lowered_with_host(
    mut lowered: LoweredPackage,
    config: &BuildConfig,
    host_modules: &[HostModuleSpec],
) -> Result<McoreIrArtifacts, DiagnosticBag> {
    let stats = if config.optimize {
        optimize_mcore(&mut lowered.program)
    } else {
        OptimizationStats::default()
    };
    let frontend = lower_core_to_mcore_ir_with_haskell(
        &lowered.program,
        &lowered.func_constraints,
        host_modules,
        lowered.exports(config.printed_end()),
        Some(&lowered.compiled_haskell),
    )?;
    let binary = frontend.to_binary_bytes()?;
    Ok(McoreIrArtifacts {
        core: lowered.program,
        stats,
        frontend,
        binary,
        references: lowered.references,
    })
}

/// Type-checks, lowers to `mCore`, optionally optimizes, converts to `FrontendCoreModule`,
/// and encodes into `MCOR` v1 binary bytes.
pub fn emit_mcore_ir_artifacts(
    file: &str,
    source: &str,
    module: &Module,
    config: &BuildConfig,
) -> Result<McoreIrArtifacts, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let sites = crate::typesys::check_module_for_lowering_with_boundary(
        file,
        source,
        module,
        &mut bag,
        None,
        &config.boundary,
    );
    if bag.has_errors(false) {
        return Err(bag);
    }

    let mut lowered = lower_module_to_mcore_for_lowering(module, Some(sites))?;
    render_single_file_origins(&mut lowered, file, source);
    emit_mcore_ir_from_lowered(lowered, config)
}

/// Renders the cycle origins of a program lowered from the one file `file`
/// (Emet ADR 0135), and locates its references (Emet ADR 0157).
pub(crate) fn render_single_file_origins(lowered: &mut LoweredPackage, file: &str, source: &str) {
    let locate = |module_id: &str| {
        module_id
            .is_empty()
            .then(|| (file.to_owned(), source.to_owned()))
    };
    crate::compiler::mcore::render_cyclic_origins(&mut lowered.program, &locate);
    crate::compiler::mcore::locate_std_references(&mut lowered.references, &locate);
}

/// Emits `MCOR` v1 binary bytes from a parsed Emet [`Module`].
pub fn emit_mcore_ir_from_module(
    file: &str,
    source: &str,
    module: &Module,
    config: &BuildConfig,
) -> Result<Vec<u8>, DiagnosticBag> {
    emit_mcore_ir_artifacts(file, source, module, config).map(|a| a.binary)
}

/// Validates, parses, type-checks, lowers, and encodes Emet source text to `MCOR` v1 bytes.
pub fn compile_source_to_mcore_ir(
    file: &str,
    source: &str,
    config: &BuildConfig,
) -> Result<Vec<u8>, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let Some(valid_src) = validate_source_bytes(file, source.as_bytes(), &mut bag) else {
        return Err(bag);
    };
    let Some(module) = parse_module(file, &valid_src, &mut bag) else {
        return Err(bag);
    };
    emit_mcore_ir_from_module(file, &valid_src, &module, config)
}

struct LowerIrCtx<'a> {
    bare_ops: BTreeSet<(String, String)>,
    program_ctors: &'a BTreeMap<String, CtorMeta>,
    defined_funcs: BTreeSet<String>,
    ctors: BTreeMap<String, FrontendCtor>,
    builtins: BTreeMap<String, FrontendBuiltin>,
    next_id: usize,
    bag: DiagnosticBag,
    integers: exact_int::Builder,
    comparisons: CompareFns,
    /// The functions that call a builtin with conversions, by name.
    builtin_functions: BTreeMap<String, FrontendFunc>,
    /// The operations of the host that no handler of the program handles.
    host_ops: BTreeMap<(String, String), &'a HostEffectOpSpec>,
    /// The public functions that code outside Emet calls with 64-bit integers.
    exported: BTreeMap<&'a str, &'a Signature>,
}

impl<'a> LowerIrCtx<'a> {
    /// The functions for the types that the lowered functions compare (Emet ADR 0147).
    fn comparison_functions(&mut self) -> Vec<FrontendFunc> {
        let mut funcs = Vec::new();
        loop {
            let created = self.comparisons.take_functions();
            if created.is_empty() {
                return funcs;
            }
            for func in created {
                funcs.push(FrontendFunc {
                    is_pub: false,
                    param_types: vec![FrontendValType::Unknown; func.params.len()],
                    ret_type: FrontendValType::Unknown,
                    constraints: Vec::new(),
                    erased_params: BTreeSet::new(),
                    unique_params: BTreeSet::new(),
                    assumes: Vec::new(),
                    inline_hint: FrontendInlineHint::None,
                    body: self.lower_expr(&func.body),
                    name: func.name,
                    params: func.params,
                });
            }
        }
    }

    fn unresolved(&mut self, args: Vec<FrontendExpr>) -> FrontendExpr {
        self.ensure_builtin(UNRESOLVED, args.len(), BuiltinKind::Stub);
        FrontendExpr::BuiltinCall {
            name: UNRESOLVED.to_owned(),
            args,
        }
    }

    /// An operator that compares values of a type without an operator of the target, or
    /// `compare` on numbers. `None` for the other operators.
    fn lower_comparison(
        &mut self,
        op: CorePrimOp,
        repr: OperandRepr,
        args: &[CoreExpr],
    ) -> Option<FrontendExpr> {
        let [x, y] = args else {
            return None;
        };
        let (x, y) = (x.clone(), y.clone());
        let expr = match repr {
            OperandRepr::Structural(ty) if op.compares() => {
                match self.comparisons.operator(op, ty, x, y) {
                    Ok(expr) => expr,
                    Err(diagnostic) => {
                        self.bag.push(*diagnostic);
                        return Some(FrontendExpr::UnitLit);
                    }
                }
            }
            OperandRepr::Exact
            | OperandRepr::Fixed { .. }
            | OperandRepr::Float(_)
            | OperandRepr::Other
                if op == CorePrimOp::Compare =>
            {
                self.comparisons.scalar(repr, x, y)
            }
            _ => return None,
        };
        Some(self.lower_expr(&expr))
    }

    fn op_name(&self, effect: Option<&str>, op: &str) -> String {
        if let Some(e) = effect
            && self.bare_ops.contains(&(e.to_owned(), op.to_owned()))
        {
            return op.to_owned();
        }
        qualified_op(effect, op)
    }

    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!("_{prefix}_{id}")
    }

    fn ensure_tuple_ctor(&mut self, arity: usize) -> String {
        let name = format!("__Tuple{arity}");
        self.ctors
            .entry(name.clone())
            .or_insert_with(|| FrontendCtor {
                name: name.clone(),
                tag: 0,
                arity,
                field_names: (0..arity).map(|i| format!("f{i}")).collect(),
                field_types: vec![FrontendValType::Unknown; arity],
            });
        name
    }

    fn ensure_list_ctors(&mut self) {
        self.ctors
            .entry("Nil".to_owned())
            .or_insert_with(|| FrontendCtor {
                name: "Nil".to_owned(),
                tag: 0,
                arity: 0,
                field_names: Vec::new(),
                field_types: Vec::new(),
            });
        self.ctors
            .entry("Cons".to_owned())
            .or_insert_with(|| FrontendCtor {
                name: "Cons".to_owned(),
                tag: 1,
                arity: 2,
                field_names: vec!["head".to_owned(), "tail".to_owned()],
                field_types: vec![FrontendValType::Unknown, FrontendValType::HeapPtr],
            });
    }

    fn ensure_builtin(&mut self, name: &str, arity: usize, kind: BuiltinKind) {
        self.builtins
            .entry(name.to_owned())
            .or_insert(FrontendBuiltin {
                name: name.to_owned(),
                arity,
                kind,
            });
    }

    /// Reports an operator that `Float` and `Double` do not have (Emet ADR 0146).
    fn reject_floating(&mut self, what: &str) {
        self.bag.push(Diagnostic::error(
            CODE_UNSUPPORTED_RAT,
            mcore_ir_span(),
            format!("{what} is not supported in mcore-ir"),
        ));
    }

    fn lower_lit(&mut self, lit: &CoreLit) -> FrontendExpr {
        match lit {
            CoreLit::Unit => FrontendExpr::UnitLit,
            CoreLit::Bool(b) => FrontendExpr::BoolLit(*b),
            CoreLit::Int(n) => self.lower_integer(n),
            CoreLit::Nat(n) => self.lower_integer(&BigInt::from_nat(n.clone())),
            CoreLit::Fixed { ty, value } => exact_int::fixed_lit(*ty, value),
            CoreLit::Rat(r) => {
                self.bag.push(Diagnostic::error(
                    CODE_UNSUPPORTED_RAT,
                    mcore_ir_span(),
                    format!("exact rational literal `{r}` cannot be represented in mcore-ir v1"),
                ));
                FrontendExpr::UnitLit
            }
            CoreLit::Floating(x) => FrontendExpr::FloatLit(x.to_f64()),
            CoreLit::Char(c) => FrontendExpr::IntLit(i64::from(*c as u32)),
            CoreLit::String(s) => FrontendExpr::StrLit(s.clone()),
            CoreLit::Symbol(s) => FrontendExpr::StrLit(format!(":{s}")),
        }
    }

    /// The name of the function `name` of Emet. A public function with integers has the
    /// name of its function for the outside.
    fn function_name(&self, name: &str) -> String {
        if self.exported.contains_key(name) {
            exact_function_name(name)
        } else {
            name.to_owned()
        }
    }

    /// The exact integer `n`. The size has a limit (Emet ADR 0144).
    fn lower_integer(&mut self, n: &BigInt) -> FrontendExpr {
        if n.to_sign_and_u64_words().1.len() > MAX_EXACT_INT_WORDS {
            self.bag.push(Diagnostic::error(
                CODE_INT_OVERFLOW,
                mcore_ir_span(),
                format!(
                    "integer literal exceeds the limit of {MAX_EXACT_INT_WORDS} words for mcore-ir v2"
                ),
            ));
            return FrontendExpr::IntLit(0);
        }
        exact_int::lit(n)
    }

    /// Calls the builtin `name` of the runtime system or of the code generator.
    fn call_builtin(&mut self, name: &str, args: Vec<FrontendExpr>) -> FrontendExpr {
        if let Some(prim) = lower_mutable_prim(name, &args) {
            return prim;
        }
        self.ensure_builtin(name, args.len(), BuiltinKind::Stub);
        FrontendExpr::BuiltinCall {
            name: name.to_owned(),
            args,
        }
    }

    /// The function for the builtin `name` as a value.
    fn builtin_value(&mut self, name: &str, arity: usize) -> String {
        let function = exact_int::builtin_function_name(name);
        if self.builtin_functions.contains_key(&function) {
            return function;
        }
        let built = exact_int::builtin_function(name, arity, |args| self.call_builtin(name, args));
        match built {
            Some(built) => {
                self.builtin_functions.insert(function.clone(), built);
                function
            }
            None => {
                self.ensure_builtin(name, arity, BuiltinKind::Stub);
                name.to_owned()
            }
        }
    }

    fn lower_perform(
        &mut self,
        effect: Option<&String>,
        op: &str,
        effect_key: Option<&EffectKeyExpr<CoreExpr>>,
        args: &[CoreExpr],
    ) -> FrontendExpr {
        let args = args.iter().map(|a| self.lower_expr(a)).collect();
        let name = self.op_name(effect.map(String::as_str), op);
        let effect_key = effect_key.map(|key| key.map(&mut |expr| self.lower_expr(expr)));
        let perform = |args| FrontendExpr::Perform {
            eff: effect.cloned(),
            op: name,
            effect_key,
            args,
        };
        let spec = self
            .host_ops
            .iter()
            .find_map(|((host_effect, host_op), spec)| {
                let is_effect = effect.is_none_or(|effect| effect == host_effect);
                (is_effect && host_op == op).then_some(*spec)
            });
        match spec {
            Some(spec) => {
                exact_int::host_call(&mut self.integers, &spec.args, &spec.ret, args, perform)
            }
            None => perform(args),
        }
    }

    fn lower_expr(&mut self, expr: &CoreExpr) -> FrontendExpr {
        match expr {
            CoreExpr::Var(v) => FrontendExpr::Var(v.clone()),
            CoreExpr::Lit(lit) => self.lower_lit(lit),
            CoreExpr::Erased => FrontendExpr::Erased,
            CoreExpr::Let {
                name,
                value,
                body,
                purity,
            } => FrontendExpr::Let {
                name: name.clone(),
                value: Box::new(self.lower_expr(value)),
                body: Box::new(self.lower_expr(body)),
                purity: Some(*purity),
            },
            CoreExpr::LetThunk {
                name,
                cycle_mode,
                value,
                body,
            } => FrontendExpr::LetThunk {
                name: name.clone(),
                cycle_mode: *cycle_mode,
                value: Box::new(self.lower_expr(value)),
                body: Box::new(self.lower_expr(body)),
            },
            CoreExpr::LetRec { bindings, body } => FrontendExpr::LetRec {
                bindings: bindings
                    .iter()
                    .map(|rb| FrontendRecBinding {
                        name: rb.name.clone(),
                        cycle_mode: rb.cycle_mode,
                        value: Box::new(self.lower_expr(&rb.value)),
                    })
                    .collect(),
                body: Box::new(self.lower_expr(body)),
            },
            CoreExpr::Force(e) => FrontendExpr::Force(Box::new(self.lower_expr(e))),
            CoreExpr::Join {
                name,
                params,
                body,
                cont,
            } => FrontendExpr::Join {
                name: name.clone(),
                params: params.clone(),
                body: Box::new(self.lower_expr(body)),
                cont: Box::new(self.lower_expr(cont)),
            },
            CoreExpr::Jump { name, args } => FrontendExpr::Jump {
                name: name.clone(),
                args: args.iter().map(|a| self.lower_expr(a)).collect(),
            },
            CoreExpr::Prim { op, repr, args } => self.lower_prim(*op, *repr, args),
            CoreExpr::MakeCon {
                tag,
                ctor_name,
                fields,
                ..
            } => FrontendExpr::MakeCon {
                tag: *tag,
                ctor_name: ctor_name.clone(),
                fields: fields.iter().map(|f| self.lower_expr(f)).collect(),
            },
            CoreExpr::MakeTuple(elems) => {
                let ctor_name = self.ensure_tuple_ctor(elems.len());
                let fields = elems.iter().map(|e| self.lower_expr(e)).collect();
                FrontendExpr::MakeCon {
                    tag: 0,
                    ctor_name,
                    fields,
                }
            }
            CoreExpr::MakeList(elems) => {
                self.ensure_list_ctors();
                let mut acc = FrontendExpr::MakeCon {
                    tag: 0,
                    ctor_name: "Nil".to_owned(),
                    fields: Vec::new(),
                };
                for elem in elems.iter().rev() {
                    let lowered = self.lower_expr(elem);
                    acc = FrontendExpr::MakeCon {
                        tag: 1,
                        ctor_name: "Cons".to_owned(),
                        fields: vec![lowered, acc],
                    };
                }
                acc
            }
            CoreExpr::FieldGet {
                target,
                field,
                type_name,
            } => self.lower_field_get(target, field, type_name.as_deref()),
            CoreExpr::RecordMake { fields } => FrontendExpr::RecordMake {
                fields: fields
                    .iter()
                    .map(|(label, value)| (label.clone(), self.lower_expr(value)))
                    .collect(),
            },
            CoreExpr::RecordGet { record, label } => FrontendExpr::RecordGet {
                record: Box::new(self.lower_expr(record)),
                label: label.clone(),
            },
            CoreExpr::RecordSet {
                record,
                label,
                value,
            } => FrontendExpr::RecordSet {
                record: Box::new(self.lower_expr(record)),
                label: label.clone(),
                value: Box::new(self.lower_expr(value)),
            },
            // The type of the rest does not have the removed fields, so a program cannot
            // read them (Emet ADR 0149).
            CoreExpr::RecordRest { record, .. } => self.lower_expr(record),
            CoreExpr::Case {
                scrutinee,
                alts,
                default,
            } => self.lower_case(scrutinee, alts, default.as_deref()),
            CoreExpr::If {
                cond,
                then_br,
                else_br,
            } => FrontendExpr::If {
                cond: Box::new(self.lower_expr(cond)),
                then_br: Box::new(self.lower_expr(then_br)),
                else_br: Box::new(self.lower_expr(else_br)),
            },
            CoreExpr::App {
                func,
                args,
                is_tail,
            } => {
                let lowered_args: Vec<FrontendExpr> =
                    args.iter().map(|a| self.lower_expr(a)).collect();
                let func = without_rat(func);
                match func {
                    compare_lowering::STRING_EQ => {
                        return FrontendExpr::Prim {
                            op: FrontendPrimOp::StrEq,
                            args: lowered_args,
                        };
                    }
                    compare_lowering::TEXT_ORDER => {
                        return self.call_builtin("Text.__compare", lowered_args);
                    }
                    compare_lowering::BYTES_ORDER => {
                        return self.call_builtin("ByteString.__compare", lowered_args);
                    }
                    UNRESOLVED => return self.unresolved(lowered_args),
                    _ => {}
                }
                if self.defined_funcs.contains(func) {
                    return FrontendExpr::App {
                        func: self.function_name(func),
                        args: lowered_args,
                        is_tail: *is_tail,
                    };
                }
                if let Some(value) = float_lowering::call(&mut self.integers, func, &lowered_args) {
                    return value;
                }
                let mut integers = std::mem::take(&mut self.integers);
                let converted =
                    exact_int::builtin_call(&mut integers, func, lowered_args.clone(), |args| {
                        self.call_builtin(func, args)
                    });
                self.integers = integers;
                if let Some(converted) = converted {
                    converted
                } else if builtin_arity(func).is_some()
                    || lower_mutable_prim(func, &lowered_args).is_some()
                {
                    self.call_builtin(func, lowered_args)
                } else {
                    FrontendExpr::App {
                        func: func.to_owned(),
                        args: lowered_args,
                        is_tail: *is_tail,
                    }
                }
            }
            CoreExpr::Closure { func, captures } => {
                let func = without_rat(func);
                if !self.defined_funcs.contains(func)
                    && let Some(value) = float_lowering::call(&mut self.integers, func, &[])
                {
                    return value;
                }
                let func = match builtin_arity(func) {
                    Some(arity) if !self.defined_funcs.contains(func) => {
                        self.builtin_value(func, arity)
                    }
                    _ => self.function_name(func),
                };
                FrontendExpr::Closure {
                    func,
                    captures: captures.iter().map(|c| self.lower_expr(c)).collect(),
                }
            }
            CoreExpr::CallClosure {
                callee,
                args,
                is_tail,
            } => FrontendExpr::CallClosure {
                closure: Box::new(self.lower_expr(callee)),
                args: args.iter().map(|a| self.lower_expr(a)).collect(),
                is_tail: *is_tail,
            },
            CoreExpr::Perform {
                effect,
                op,
                effect_key,
                args,
            } => self.lower_perform(effect.as_ref(), op, effect_key.as_ref(), args),
            CoreExpr::MakeEffectWitness { arg } => FrontendExpr::MakeEffectWitness {
                arg: arg.map(&mut |expr| self.lower_expr(expr)),
            },
            CoreExpr::Handle {
                body,
                handlers,
                ret,
            } => FrontendExpr::Handle {
                body: Box::new(self.lower_expr(body)),
                handlers: handlers
                    .iter()
                    .map(|h| FrontendHandler {
                        op: self.op_name(h.effect.as_deref(), &h.op),
                        effect_match: h
                            .effect_match
                            .as_ref()
                            .map(|matcher| matcher.map(&mut |expr| self.lower_expr(expr))),
                        params: h.params.clone(),
                        kind: h.kind,
                        body: self.lower_expr(&h.body),
                    })
                    .collect(),
                ret: ret
                    .as_ref()
                    .map(|(v, rb)| (v.clone(), Box::new(self.lower_expr(rb)))),
            },
            CoreExpr::Resume(inner) => FrontendExpr::Resume(Box::new(self.lower_expr(inner))),
            CoreExpr::Assume { cond, body } => {
                let lowered_body = self.lower_expr(body);
                if let Some(pred) = extract_constraint_pred(cond) {
                    FrontendExpr::Assume {
                        pred,
                        body: Box::new(lowered_body),
                    }
                } else {
                    let lowered_cond = self.lower_expr(cond);
                    self.ensure_builtin("__assume_fail", 0, BuiltinKind::Stub);
                    FrontendExpr::If {
                        cond: Box::new(lowered_cond),
                        then_br: Box::new(lowered_body),
                        else_br: Box::new(FrontendExpr::BuiltinCall {
                            name: "__assume_fail".to_owned(),
                            args: Vec::new(),
                        }),
                    }
                }
            }
            CoreExpr::MatchFail => {
                self.ensure_builtin("__match_fail", 0, BuiltinKind::Stub);
                FrontendExpr::BuiltinCall {
                    name: "__match_fail".to_owned(),
                    args: Vec::new(),
                }
            }
        }
    }

    fn lower_prim(&mut self, op: CorePrimOp, repr: OperandRepr, args: &[CoreExpr]) -> FrontendExpr {
        if let Some(comparison) = self.lower_comparison(op, repr, args) {
            return comparison;
        }
        let lowered_args: Vec<FrontendExpr> = args.iter().map(|a| self.lower_expr(a)).collect();
        let has_str = args.iter().any(is_string_core_expr)
            || lowered_args.iter().any(is_string_frontend_expr);
        // Code that the type checker did not see has no types.
        let is_number = !has_str && !args.iter().any(is_raw_lit);
        match repr {
            OperandRepr::Rat | OperandRepr::Exact | OperandRepr::Fixed { .. }
                if op == CorePrimOp::Div || repr == OperandRepr::Rat =>
            {
                self.bag.push(Diagnostic::error(
                    CODE_UNSUPPORTED_RAT,
                    mcore_ir_span(),
                    format!("operator `{op}` on rational numbers is not supported in mcore-ir"),
                ));
                return FrontendExpr::UnitLit;
            }
            OperandRepr::Float(width) => {
                return float_lowering::operator(op, width, lowered_args).unwrap_or_else(|| {
                    self.reject_floating(&format!("operator `{op}` on `{width}`"));
                    FrontendExpr::UnitLit
                });
            }
            OperandRepr::Exact if is_number => return self.integers.exact_op(op, lowered_args),
            OperandRepr::Fixed { ty, nat } if is_number => {
                return self.integers.fixed_op(op, ty, nat, lowered_args);
            }
            OperandRepr::Unresolved if is_number => {
                return self.unresolved(lowered_args);
            }
            _ => {}
        }
        match op {
            CorePrimOp::Add => FrontendExpr::Prim {
                op: FrontendPrimOp::Add,
                args: lowered_args,
            },
            CorePrimOp::Sub => FrontendExpr::Prim {
                op: FrontendPrimOp::Sub,
                args: lowered_args,
            },
            CorePrimOp::Mul => FrontendExpr::Prim {
                op: FrontendPrimOp::Mul,
                args: lowered_args,
            },
            CorePrimOp::Div => FrontendExpr::Prim {
                op: FrontendPrimOp::Div,
                args: lowered_args,
            },
            CorePrimOp::Mod => FrontendExpr::Prim {
                op: FrontendPrimOp::Mod,
                args: lowered_args,
            },
            CorePrimOp::Neg => FrontendExpr::Prim {
                op: FrontendPrimOp::Neg,
                args: lowered_args,
            },
            CorePrimOp::Eq => FrontendExpr::Prim {
                op: if has_str {
                    FrontendPrimOp::StrEq
                } else {
                    FrontendPrimOp::Eq
                },
                args: lowered_args,
            },
            CorePrimOp::Ne => {
                if has_str {
                    FrontendExpr::If {
                        cond: Box::new(FrontendExpr::Prim {
                            op: FrontendPrimOp::StrEq,
                            args: lowered_args,
                        }),
                        then_br: Box::new(FrontendExpr::BoolLit(false)),
                        else_br: Box::new(FrontendExpr::BoolLit(true)),
                    }
                } else {
                    FrontendExpr::Prim {
                        op: FrontendPrimOp::Ne,
                        args: lowered_args,
                    }
                }
            }
            CorePrimOp::Lt => FrontendExpr::Prim {
                op: FrontendPrimOp::Lt,
                args: lowered_args,
            },
            CorePrimOp::Le => FrontendExpr::Prim {
                op: FrontendPrimOp::Le,
                args: lowered_args,
            },
            CorePrimOp::Gt => FrontendExpr::Prim {
                op: FrontendPrimOp::Gt,
                args: lowered_args,
            },
            CorePrimOp::Ge => FrontendExpr::Prim {
                op: FrontendPrimOp::Ge,
                args: lowered_args,
            },
            // `lower_comparison` lowers it when the type of the operands is known.
            CorePrimOp::Compare => self.unresolved(lowered_args),
            CorePrimOp::Concat => FrontendExpr::Prim {
                op: FrontendPrimOp::Append,
                args: lowered_args,
            },
            CorePrimOp::ListAppend if self.defined_funcs.contains(LIST_APPEND) => {
                FrontendExpr::App {
                    func: LIST_APPEND.to_owned(),
                    args: lowered_args,
                    is_tail: false,
                }
            }
            CorePrimOp::ListAppend | CorePrimOp::UndecidedAppend => {
                let name = if op == CorePrimOp::ListAppend {
                    LIST_APPEND
                } else {
                    op.symbol()
                };
                self.ensure_builtin(name, 2, BuiltinKind::Stub);
                FrontendExpr::BuiltinCall {
                    name: name.to_owned(),
                    args: lowered_args,
                }
            }
            CorePrimOp::Cons => {
                self.ensure_list_ctors();
                if lowered_args.len() == 2 {
                    FrontendExpr::MakeCon {
                        tag: 1,
                        ctor_name: "Cons".to_owned(),
                        fields: lowered_args,
                    }
                } else {
                    self.ensure_builtin("__cons", lowered_args.len(), BuiltinKind::Stub);
                    FrontendExpr::BuiltinCall {
                        name: "__cons".to_owned(),
                        args: lowered_args,
                    }
                }
            }
            CorePrimOp::Pow => {
                self.ensure_builtin("__pow", lowered_args.len(), BuiltinKind::Stub);
                FrontendExpr::BuiltinCall {
                    name: "__pow".to_owned(),
                    args: lowered_args,
                }
            }
        }
    }

    fn lower_field_get(
        &mut self,
        target: &CoreExpr,
        field: &str,
        type_name: Option<&str>,
    ) -> FrontendExpr {
        let lowered_target = self.lower_expr(target);
        let mut matching: Vec<(&CtorMeta, usize)> = Vec::new();
        for meta in self.program_ctors.values() {
            if type_name.is_none_or(|name| bare_name(name) == meta.type_name)
                && let Some(fields) = &meta.field_names
                && let Some(pos) = fields.iter().position(|f| f == field)
            {
                matching.push((meta, pos));
            }
        }
        // Two modules can declare a type of the same name.
        if let Some((_, module)) = type_name.and_then(|name| name.split_once('@')) {
            let of_module =
                |(meta, _): &(&CtorMeta, usize)| meta.type_module.as_deref() == Some(module);
            if matching.iter().any(of_module) {
                matching.retain(of_module);
            }
        }
        let type_names: BTreeSet<&str> =
            matching.iter().map(|(m, _)| m.type_name.as_str()).collect();
        if type_names.len() != 1 {
            let reason = if type_names.is_empty() {
                format!("record field `{field}` does not match any constructor in scope")
            } else {
                format!("record field `{field}` is ambiguous across multiple record types")
            };
            self.bag.push(Diagnostic::error(
                CODE_UNRESOLVED_FIELD,
                mcore_ir_span(),
                reason,
            ));
            return FrontendExpr::UnitLit;
        }

        matching.sort_by(|(a, _), (b, _)| {
            a.tag
                .cmp(&b.tag)
                .then_with(|| a.ctor_name.cmp(&b.ctor_name))
        });
        let mut alts = Vec::with_capacity(matching.len());
        for (meta, pos) in matching {
            let bindings: Vec<String> = (0..meta.arity).map(|_| self.fresh("fld")).collect();
            let chosen = bindings[pos].clone();
            alts.push(FrontendAlt {
                tag: meta.tag,
                ctor_name: meta.ctor_name.clone(),
                bindings,
                body: FrontendExpr::Var(chosen),
            });
        }
        self.ensure_builtin("__match_fail", 0, BuiltinKind::Stub);
        FrontendExpr::Case {
            scrutinee: Box::new(lowered_target),
            alts,
            default: Some(Box::new(FrontendExpr::BuiltinCall {
                name: "__match_fail".to_owned(),
                args: Vec::new(),
            })),
        }
    }

    fn lower_case(
        &mut self,
        scrutinee: &CoreExpr,
        alts: &[crate::compiler::mcore::CoreAlt],
        default: Option<&CoreExpr>,
    ) -> FrontendExpr {
        let lowered_scrut = self.lower_expr(scrutinee);
        let lowered_default = default.map(|d| Box::new(self.lower_expr(d)));

        if alts.iter().any(|a| matches!(a.pat, CoreAltTag::Lit(_))) {
            let scrut_var = self.fresh("scrut");
            let mut fallback = lowered_default.map_or_else(
                || {
                    self.ensure_builtin("__match_fail", 0, BuiltinKind::Stub);
                    FrontendExpr::BuiltinCall {
                        name: "__match_fail".to_owned(),
                        args: Vec::new(),
                    }
                },
                |d| *d,
            );

            for alt in alts.iter().rev() {
                let body = self.lower_expr(&alt.body);
                match &alt.pat {
                    CoreAltTag::Lit(lit) => {
                        let is_str = matches!(lit, CoreLit::String(_) | CoreLit::Symbol(_));
                        let lit_expr = self.lower_lit(lit);
                        let op = if is_str {
                            FrontendPrimOp::StrEq
                        } else {
                            FrontendPrimOp::Eq
                        };
                        fallback = FrontendExpr::If {
                            cond: Box::new(FrontendExpr::Prim {
                                op,
                                args: vec![FrontendExpr::Var(scrut_var.clone()), lit_expr],
                            }),
                            then_br: Box::new(body),
                            else_br: Box::new(fallback),
                        };
                    }
                    _ => {
                        let (tag, ctor_name) = self.lower_alt_tag(&alt.pat);
                        fallback = FrontendExpr::Case {
                            scrutinee: Box::new(FrontendExpr::Var(scrut_var.clone())),
                            alts: vec![FrontendAlt {
                                tag,
                                ctor_name,
                                bindings: alt.bindings.clone(),
                                body,
                            }],
                            default: Some(Box::new(fallback)),
                        };
                    }
                }
            }

            return FrontendExpr::Let {
                name: scrut_var,
                value: Box::new(lowered_scrut),
                body: Box::new(fallback),
                purity: Some(Purity::TotalPure),
            };
        }

        let mut frontend_alts = Vec::with_capacity(alts.len());
        for alt in alts {
            let (tag, ctor_name) = self.lower_alt_tag(&alt.pat);
            frontend_alts.push(FrontendAlt {
                tag,
                ctor_name,
                bindings: alt.bindings.clone(),
                body: self.lower_expr(&alt.body),
            });
        }
        FrontendExpr::Case {
            scrutinee: Box::new(lowered_scrut),
            alts: frontend_alts,
            default: lowered_default,
        }
    }

    fn lower_alt_tag(&mut self, pat: &CoreAltTag) -> (u32, String) {
        match pat {
            CoreAltTag::Ctor { ctor_name, tag } => (*tag, ctor_name.clone()),
            CoreAltTag::Tuple { arity } => {
                let name = self.ensure_tuple_ctor(*arity);
                (0, name)
            }
            CoreAltTag::ListNil => {
                self.ensure_list_ctors();
                (0, "Nil".to_owned())
            }
            CoreAltTag::ListCons => {
                self.ensure_list_ctors();
                (1, "Cons".to_owned())
            }
            CoreAltTag::Lit(_) => unreachable!("lit alt handled separately"),
        }
    }
}

fn lower_mutable_prim(func: &str, args: &[FrontendExpr]) -> Option<FrontendExpr> {
    let op = match (func, args.len()) {
        ("ST.newSTRef" | "Mut.newMutRef", 1) => FrontendPrimOp::RefNew,
        ("ST.readSTRef" | "Mut.readMutRef", 1) => FrontendPrimOp::RefGet,
        ("ST.writeSTRef" | "Mut.writeMutRef", 2) => FrontendPrimOp::RefSet,
        ("ST.newSTArray" | "Mut.newMutArray", 2) => FrontendPrimOp::ArrayNew,
        ("Array.denseLength", 1) => FrontendPrimOp::ArrayLen,
        ("ST.readSTArray" | "Mut.readMutArray", 2) => FrontendPrimOp::ArrayGet,
        ("ST.writeSTArray" | "Mut.writeMutArray", 3) => FrontendPrimOp::ArraySet,
        _ => return None,
    };
    Some(FrontendExpr::Prim {
        op,
        args: args.to_vec(),
    })
}

fn is_zero_lit(expr: &CoreExpr) -> bool {
    match expr {
        CoreExpr::Lit(CoreLit::Nat(n)) => n.is_zero(),
        CoreExpr::Lit(CoreLit::Int(n) | CoreLit::Fixed { value: n, .. }) => n.is_zero(),
        _ => false,
    }
}

fn extract_constraint_pred(cond: &CoreExpr) -> Option<ConstraintPred> {
    let CoreExpr::Prim { op, args, .. } = cond else {
        return None;
    };
    if args.len() != 2 {
        return None;
    }
    match (&args[0], &args[1]) {
        (CoreExpr::Var(v), lit) if is_zero_lit(lit) => match op {
            CorePrimOp::Gt => Some(ConstraintPred::GtZero(v.clone())),
            CorePrimOp::Ge => Some(ConstraintPred::GeZero(v.clone())),
            CorePrimOp::Ne => Some(ConstraintPred::NeZero(v.clone())),
            _ => None,
        },
        (lit, CoreExpr::Var(v)) if is_zero_lit(lit) => match op {
            CorePrimOp::Lt => Some(ConstraintPred::GtZero(v.clone())),
            CorePrimOp::Le => Some(ConstraintPred::GeZero(v.clone())),
            CorePrimOp::Ne => Some(ConstraintPred::NeZero(v.clone())),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `expr` is a literal of a type that is not a number.
fn is_raw_lit(expr: &CoreExpr) -> bool {
    matches!(
        expr,
        CoreExpr::Lit(CoreLit::Char(_) | CoreLit::Bool(_) | CoreLit::Unit)
    )
}

/// Calls of this builtin stand for the operators whose operands have an unknown type.
const UNRESOLVED: &str = compare_lowering::UNKNOWN;

/// Rejects the operators whose operands have an unknown type in the functions that the
/// program uses, and removes the other functions with such operators (Emet ADR 0144).
fn reject_unresolved(
    funcs: &mut Vec<FrontendFunc>,
    builtins: &mut BTreeMap<String, FrontendBuiltin>,
    bag: &mut DiagnosticBag,
) {
    if !builtins.contains_key(UNRESOLVED) {
        return;
    }
    let is_unresolved = |func: &FrontendFunc| {
        expr_any(
            &func.body,
            &|expr| matches!(expr, FrontendExpr::BuiltinCall { name, .. } if name == UNRESOLVED),
        )
    };
    let by_name: BTreeMap<&str, &FrontendFunc> = funcs
        .iter()
        .map(|func| (func.name.as_str(), func))
        .collect();
    let has_main = by_name.contains_key("main");
    let mut queue: Vec<&FrontendFunc> = funcs
        .iter()
        .filter(|func| {
            if has_main {
                func.name == "main"
            } else {
                func.is_pub
            }
        })
        .collect();
    let mut used: BTreeSet<&str> = queue.iter().map(|func| func.name.as_str()).collect();
    while let Some(func) = queue.pop() {
        if is_unresolved(func) {
            bag.push(
                Diagnostic::error(
                    CODE_INVALID_MODULE,
                    mcore_ir_span(),
                    format!(
                        "cannot compile `{}`: the type of the values that an operator calculates with or compares is not known",
                        func.name.trim_end_matches("__exact")
                    ),
                )
                .with_help("give the function a type without a type variable"),
            );
        }
        visit_frontend_expr(&func.body, &mut |expr| {
            let (FrontendExpr::App { func: name, .. } | FrontendExpr::Closure { func: name, .. }) =
                expr
            else {
                return;
            };
            if let Some(func) = by_name.get(name.as_str())
                && used.insert(func.name.as_str())
            {
                queue.push(func);
            }
        });
    }
    // A function that refers to a removed one goes too.
    let mut callers: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut removed: Vec<&str> = Vec::new();
    for func in funcs.iter() {
        if func.is_pub || used.contains(func.name.as_str()) {
            continue;
        }
        if is_unresolved(func) {
            removed.push(&func.name);
        }
        visit_frontend_expr(&func.body, &mut |expr| {
            if let FrontendExpr::App { func: name, .. } | FrontendExpr::Closure { func: name, .. } =
                expr
                && let Some((&name, _)) = by_name.get_key_value(name.as_str())
            {
                callers.entry(name).or_default().push(&func.name);
            }
        });
    }
    let mut unused: BTreeSet<String> = BTreeSet::new();
    while let Some(name) = removed.pop() {
        if unused.insert(name.to_owned()) {
            removed.extend(callers.get(name).into_iter().flatten());
        }
    }
    funcs.retain(|func| !unused.contains(&func.name));
    if !funcs.iter().any(is_unresolved) {
        builtins.remove(UNRESOLVED);
    }
}

fn is_string_core_expr(expr: &CoreExpr) -> bool {
    matches!(expr, CoreExpr::Lit(CoreLit::String(_) | CoreLit::Symbol(_)))
}

fn is_string_frontend_expr(expr: &FrontendExpr) -> bool {
    match expr {
        FrontendExpr::StrLit(_) => true,
        FrontendExpr::Prim {
            op: FrontendPrimOp::Append,
            args,
        } => args.iter().any(is_string_frontend_expr),
        _ => false,
    }
}

fn val_type_from_type_expr_with_opaque(
    ty: &TypeExpr,
    opaque_names: &BTreeSet<String>,
) -> FrontendValType {
    match ty {
        TypeExpr::Unit => FrontendValType::Scalar,
        TypeExpr::Con(name) => match name.as_str() {
            "Int" | "Nat" => FrontendValType::SmallInt,
            "Bool" | "Char" | "Unit" => FrontendValType::Scalar,
            name if FixedTy::from_name(name).is_some() => FrontendValType::Scalar,
            "String" | "Symbol" => FrontendValType::HeapPtr,
            other if opaque_names.contains(other) => FrontendValType::HostOpaque,
            _ => FrontendValType::Unknown,
        },
        TypeExpr::Tuple(_)
        | TypeExpr::Fun { .. }
        | TypeExpr::DepFun { .. }
        | TypeExpr::App(_, _) => FrontendValType::HeapPtr,
        TypeExpr::EffectAnnotated { ty: inner, .. }
        | TypeExpr::Constrained { ty: inner, .. }
        | TypeExpr::Refined { base: inner, .. } => {
            val_type_from_type_expr_with_opaque(&inner.node, opaque_names)
        }
        _ => FrontendValType::Unknown,
    }
}

fn val_type_from_type_str(raw: &str, opaque_names: &BTreeSet<String>) -> FrontendValType {
    let trimmed = raw.trim();
    if opaque_names.contains(trimmed) {
        return FrontendValType::HostOpaque;
    }
    match trimmed {
        "Int" | "Nat" | "Bool" | "Char" | "Unit" | "()" => FrontendValType::Scalar,
        name if FixedTy::from_name(name).is_some() => FrontendValType::Scalar,
        "Float" | "Double" => FrontendValType::Float64,
        "String" | "Symbol" => FrontendValType::HeapPtr,
        s if s.contains("->") || (s.starts_with('(') && s.ends_with(')')) => {
            FrontendValType::HeapPtr
        }
        _ => FrontendValType::Unknown,
    }
}

fn collect_uncaught_performs(root: &FrontendExpr, out: &mut BTreeSet<(Option<String>, String)>) {
    let mut stack: Vec<(&FrontendExpr, BTreeSet<String>)> = vec![(root, BTreeSet::new())];
    while let Some((expr, handled)) = stack.pop() {
        match expr {
            FrontendExpr::HostCall { eff, op, args } => {
                out.insert((eff.clone(), op.clone()));
                for a in args {
                    stack.push((a, handled.clone()));
                }
            }
            FrontendExpr::Perform { eff, op, args, .. } => {
                if !handled.contains(op) {
                    out.insert((eff.clone(), op.clone()));
                }
                for a in args {
                    stack.push((a, handled.clone()));
                }
            }
            FrontendExpr::Handle {
                body,
                handlers,
                ret,
            } => {
                let mut inner_handled = handled.clone();
                for h in handlers {
                    inner_handled.insert(h.op.clone());
                    stack.push((&h.body, handled.clone()));
                }
                if let Some((_, rb)) = ret {
                    stack.push((rb, handled));
                }
                stack.push((body, inner_handled));
            }
            FrontendExpr::Var(_)
            | FrontendExpr::IntLit(_)
            | FrontendExpr::BoolLit(_)
            | FrontendExpr::StrLit(_)
            | FrontendExpr::HostOpaqueLit { .. }
            | FrontendExpr::BigIntLit { .. }
            | FrontendExpr::FloatLit(_)
            | FrontendExpr::UnitLit
            | FrontendExpr::Erased
            | FrontendExpr::MakeEffectWitness { .. } => {}
            FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
                stack.push((value, handled.clone()));
                stack.push((body, handled));
            }
            FrontendExpr::LetRec { bindings, body } => {
                for rb in bindings {
                    stack.push((&rb.value, handled.clone()));
                }
                stack.push((body, handled));
            }
            FrontendExpr::Force(e)
            | FrontendExpr::Resume(e)
            | FrontendExpr::Throw(e)
            | FrontendExpr::Assume { body: e, .. } => {
                stack.push((e, handled));
            }
            FrontendExpr::Join { body, cont, .. }
            | FrontendExpr::While {
                cond: body,
                body: cont,
            }
            | FrontendExpr::TryCatch {
                body,
                handler: cont,
                ..
            } => {
                stack.push((body, handled.clone()));
                stack.push((cont, handled));
            }
            FrontendExpr::Jump { args, .. }
            | FrontendExpr::Prim { args, .. }
            | FrontendExpr::App { args, .. }
            | FrontendExpr::BuiltinCall { args, .. } => {
                for a in args {
                    stack.push((a, handled.clone()));
                }
            }
            FrontendExpr::RecordMake { fields } => {
                for (_, value) in fields {
                    stack.push((value, handled.clone()));
                }
            }
            FrontendExpr::RecordGet { record, .. } => {
                stack.push((record, handled.clone()));
            }
            FrontendExpr::RecordSet { record, value, .. } => {
                stack.push((record, handled.clone()));
                stack.push((value, handled.clone()));
            }
            FrontendExpr::MakeCon { fields, .. } => {
                for f in fields {
                    stack.push((f, handled.clone()));
                }
            }
            FrontendExpr::Case {
                scrutinee,
                alts,
                default,
            } => {
                stack.push((scrutinee, handled.clone()));
                for a in alts {
                    stack.push((&a.body, handled.clone()));
                }
                if let Some(d) = default {
                    stack.push((d, handled));
                }
            }
            FrontendExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                stack.push((cond, handled.clone()));
                stack.push((then_br, handled.clone()));
                stack.push((else_br, handled));
            }
            FrontendExpr::Closure { captures, .. } => {
                for c in captures {
                    stack.push((c, handled.clone()));
                }
            }
            FrontendExpr::CallClosure { closure, args, .. } => {
                stack.push((closure, handled.clone()));
                for a in args {
                    stack.push((a, handled.clone()));
                }
            }
        }
    }
}

fn collect_op_owners(expr: &CoreExpr, out: &mut BTreeMap<String, BTreeSet<String>>) {
    let mut add = |e: &Option<String>, op: &String| {
        if let Some(e) = e {
            out.entry(op.clone()).or_default().insert(e.clone());
        }
    };
    if let CoreExpr::Perform { effect, op, .. } = expr {
        add(effect, op);
    }
    if let CoreExpr::Handle { handlers, .. } = expr {
        for h in handlers {
            add(&h.effect, &h.op);
        }
    }
    let mut children = Vec::new();
    super::mcore::lazy::push_children(expr, &mut children);
    for c in children {
        collect_op_owners(c, out);
    }
}

fn qualified_op(effect: Option<&str>, op: &str) -> String {
    effect.map_or_else(|| op.to_owned(), |e| format!("{e}.{op}"))
}

fn collect_declared_host_effects(
    funcs: &[FrontendFunc],
    host_modules: &[HostModuleSpec],
    opaque_names: &BTreeSet<String>,
) -> Vec<FrontendHostEffect> {
    if host_modules.is_empty() {
        return Vec::new();
    }
    let mut uncaught = BTreeSet::new();
    for f in funcs {
        collect_uncaught_performs(&f.body, &mut uncaught);
    }
    if uncaught.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for (eff_opt, op_name) in uncaught {
        let mut matched = None;
        for mod_spec in host_modules {
            for eff_spec in &mod_spec.effects {
                if let Some(ref e) = eff_opt
                    && e != &eff_spec.name
                {
                    continue;
                }
                if let Some(op_spec) = eff_spec.ops.iter().find(|o| {
                    o.op == op_name || qualified_op(Some(&eff_spec.name), &o.op) == op_name
                }) {
                    matched = Some((mod_spec, eff_spec, op_spec));
                    break;
                }
            }
            if matched.is_some() {
                break;
            }
        }
        if let Some((mod_spec, eff_spec, op_spec)) = matched
            && seen.insert((Some(eff_spec.name.clone()), op_spec.op.clone()))
        {
            out.push(FrontendHostEffect {
                eff: Some(eff_spec.name.clone()),
                op: op_name.clone(),
                params: op_spec
                    .args
                    .iter()
                    .map(|a| val_type_from_type_str(a, opaque_names))
                    .collect(),
                ret: val_type_from_type_str(&op_spec.ret, opaque_names),
                purity: Purity::MutOrHostEffect,
                import_module: None,
                import_name: Some(format!(
                    "{}_{}_{}",
                    mod_spec.module_name, eff_spec.name, op_spec.op
                )),
                metered: true,
            });
        }
    }
    out
}

pub(crate) fn expr_any(root: &FrontendExpr, pred: &dyn Fn(&FrontendExpr) -> bool) -> bool {
    let mut stack = vec![root];
    while let Some(expr) = stack.pop() {
        if pred(expr) {
            return true;
        }
        push_children(expr, &mut stack);
    }
    false
}

pub(crate) fn visit_effect_values<'a>(
    expr: &'a FrontendExpr,
    f: &mut impl FnMut(&'a FrontendExpr),
) {
    match expr {
        FrontendExpr::MakeEffectWitness { arg } => arg.visit_values(f),
        FrontendExpr::Perform {
            effect_key: Some(key),
            ..
        } => {
            key.args.iter().for_each(|arg| arg.visit_values(f));
        }
        FrontendExpr::Handle { handlers, .. } => {
            for handler in handlers {
                if let Some(EffectKeyMatchExpr::Exact(key)) = &handler.effect_match {
                    key.args.iter().for_each(|arg| arg.visit_values(f));
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn visit_effect_values_mut(
    expr: &mut FrontendExpr,
    f: &mut impl FnMut(&mut FrontendExpr),
) {
    match expr {
        FrontendExpr::MakeEffectWitness { arg } => arg.visit_values_mut(&mut |expr| f(expr)),
        FrontendExpr::Perform {
            effect_key: Some(key),
            ..
        } => {
            key.args
                .iter_mut()
                .for_each(|arg| arg.visit_values_mut(&mut |expr| f(expr)));
        }
        FrontendExpr::Handle { handlers, .. } => {
            for handler in handlers {
                if let Some(EffectKeyMatchExpr::Exact(key)) = &mut handler.effect_match {
                    key.args
                        .iter_mut()
                        .for_each(|arg| arg.visit_values_mut(&mut |expr| f(expr)));
                }
            }
        }
        _ => {}
    }
}

/// Pushes the expressions directly in `expr`, the first one last.
fn push_children<'e>(expr: &'e FrontendExpr, stack: &mut Vec<&'e FrontendExpr>) {
    visit_effect_values(expr, &mut |value| stack.push(value));
    match expr {
        FrontendExpr::Var(_)
        | FrontendExpr::IntLit(_)
        | FrontendExpr::BoolLit(_)
        | FrontendExpr::StrLit(_)
        | FrontendExpr::HostOpaqueLit { .. }
        | FrontendExpr::BigIntLit { .. }
        | FrontendExpr::FloatLit(_)
        | FrontendExpr::UnitLit
        | FrontendExpr::Erased
        | FrontendExpr::MakeEffectWitness { .. } => {}
        FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
            stack.push(body);
            stack.push(value);
        }
        FrontendExpr::LetRec { bindings, body } => {
            stack.push(body);
            for rb in bindings {
                stack.push(&rb.value);
            }
        }
        FrontendExpr::Force(e)
        | FrontendExpr::Resume(e)
        | FrontendExpr::Throw(e)
        | FrontendExpr::Assume { body: e, .. } => {
            stack.push(e);
        }
        FrontendExpr::Join { body, cont, .. }
        | FrontendExpr::While {
            cond: body,
            body: cont,
        }
        | FrontendExpr::TryCatch {
            body,
            handler: cont,
            ..
        } => {
            stack.push(cont);
            stack.push(body);
        }
        FrontendExpr::Jump { args, .. }
        | FrontendExpr::Prim { args, .. }
        | FrontendExpr::App { args, .. }
        | FrontendExpr::BuiltinCall { args, .. }
        | FrontendExpr::HostCall { args, .. }
        | FrontendExpr::Perform { args, .. } => {
            stack.extend(args);
        }
        FrontendExpr::RecordMake { fields } => {
            stack.extend(fields.iter().map(|(_, value)| value));
        }
        FrontendExpr::RecordGet { record, .. } => {
            stack.push(record);
        }
        FrontendExpr::RecordSet { record, value, .. } => {
            stack.push(record);
            stack.push(value);
        }
        FrontendExpr::MakeCon { fields, .. } => {
            stack.extend(fields);
        }
        FrontendExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            if let Some(d) = default {
                stack.push(d);
            }
            for a in alts {
                stack.push(&a.body);
            }
            stack.push(scrutinee);
        }
        FrontendExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            stack.push(else_br);
            stack.push(then_br);
            stack.push(cond);
        }
        FrontendExpr::Closure { captures, .. } => {
            stack.extend(captures);
        }
        FrontendExpr::CallClosure { closure, args, .. } => {
            stack.extend(args);
            stack.push(closure);
        }
        FrontendExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            if let Some((_, rb)) = ret {
                stack.push(rb);
            }
            for h in handlers {
                stack.push(&h.body);
            }
            stack.push(body);
        }
    }
}

/// The names that the `Var` expressions of `func` refer to and that `func` does not bind. A
/// variable hides a function of the same name.
pub(crate) fn free_vars(func: &FrontendFunc) -> BTreeSet<&str> {
    enum Work<'e> {
        Expr(&'e FrontendExpr),
        Bind(Vec<&'e str>),
        Unbind(Vec<&'e str>),
    }
    /// Visits `expr` with `names` bound.
    fn scoped<'e>(work: &mut Vec<Work<'e>>, names: Vec<&'e str>, expr: &'e FrontendExpr) {
        work.push(Work::Unbind(names.clone()));
        work.push(Work::Expr(expr));
        work.push(Work::Bind(names));
    }
    fn strs(names: &[String]) -> Vec<&str> {
        names.iter().map(String::as_str).collect()
    }

    let mut free = BTreeSet::new();
    let mut bound: BTreeMap<&str, usize> = BTreeMap::new();
    let mut work = Vec::new();
    scoped(&mut work, strs(&func.params), &func.body);
    while let Some(next) = work.pop() {
        let expr = match next {
            Work::Expr(expr) => expr,
            Work::Bind(names) => {
                for name in names {
                    *bound.entry(name).or_default() += 1;
                }
                continue;
            }
            Work::Unbind(names) => {
                for name in names {
                    if let Some(count) = bound.get_mut(name) {
                        *count -= 1;
                    }
                }
                continue;
            }
        };
        visit_effect_values(expr, &mut |value| work.push(Work::Expr(value)));
        match expr {
            FrontendExpr::Var(name) => {
                if bound.get(name.as_str()).is_none_or(|count| *count == 0) {
                    free.insert(name.as_str());
                }
            }
            FrontendExpr::Let {
                name, value, body, ..
            } => {
                work.push(Work::Expr(value));
                scoped(&mut work, vec![name], body);
            }
            FrontendExpr::LetThunk {
                name, value, body, ..
            } => {
                scoped(&mut work, vec![name], value);
                scoped(&mut work, vec![name], body);
            }
            FrontendExpr::LetRec { bindings, body } => {
                let names: Vec<&str> = bindings.iter().map(|b| b.name.as_str()).collect();
                for binding in bindings {
                    scoped(&mut work, names.clone(), &binding.value);
                }
                scoped(&mut work, names, body);
            }
            FrontendExpr::Join {
                params, body, cont, ..
            } => {
                work.push(Work::Expr(cont));
                scoped(&mut work, strs(params), body);
            }
            FrontendExpr::Case {
                scrutinee,
                alts,
                default,
            } => {
                work.push(Work::Expr(scrutinee));
                work.extend(default.as_deref().map(Work::Expr));
                for alt in alts {
                    scoped(&mut work, strs(&alt.bindings), &alt.body);
                }
            }
            FrontendExpr::TryCatch {
                body,
                catch_var,
                handler,
            } => {
                work.push(Work::Expr(body));
                scoped(&mut work, vec![catch_var], handler);
            }
            FrontendExpr::Handle {
                body,
                handlers,
                ret,
            } => {
                work.push(Work::Expr(body));
                for handler in handlers {
                    scoped(&mut work, strs(&handler.params), &handler.body);
                }
                if let Some((name, body)) = ret {
                    scoped(&mut work, vec![name], body);
                }
            }
            _ => {
                let mut children = Vec::new();
                push_children(expr, &mut children);
                work.extend(children.into_iter().map(Work::Expr));
            }
        }
    }
    free
}

fn expr_has_bigint_lit(root: &FrontendExpr) -> bool {
    expr_any(root, &|e| matches!(e, FrontendExpr::BigIntLit { .. }))
}

fn expr_has_letrec(root: &FrontendExpr) -> bool {
    expr_any(root, &|e| matches!(e, FrontendExpr::LetRec { .. }))
}

fn expr_has_ext_v2(root: &FrontendExpr) -> bool {
    expr_any(root, &|e| match e {
        FrontendExpr::FloatLit(_) => true,
        FrontendExpr::Prim { op, .. } => matches!(prim_op_tag(*op), 14..=47 | 59..=61),
        _ => false,
    })
}

fn expr_has_mut_exc_v2(root: &FrontendExpr) -> bool {
    expr_any(root, &|e| match e {
        FrontendExpr::While { .. } | FrontendExpr::Throw(_) | FrontendExpr::TryCatch { .. } => true,
        FrontendExpr::Prim { op, .. } => matches!(prim_op_tag(*op), 48..=58 | 62..=65),
        _ => false,
    })
}

/// Names of the functions that a body refers to by `Var` or by `App`.
fn referenced_func_names<'f>(funcs: impl Iterator<Item = &'f FrontendFunc>) -> BTreeSet<String> {
    let names = std::cell::RefCell::new(BTreeSet::new());
    for f in funcs {
        expr_any(&f.body, &|e| {
            match e {
                FrontendExpr::Var(name) | FrontendExpr::App { func: name, .. } => {
                    names.borrow_mut().insert(name.clone());
                }
                _ => {}
            }
            false
        });
    }
    names.into_inner()
}

fn expr_has_blackhole_at(root: &FrontendExpr) -> bool {
    expr_any(root, &|e| match e {
        FrontendExpr::LetThunk { cycle_mode, .. } => {
            matches!(cycle_mode, CycleMode::BlackholeAt(_))
        }
        FrontendExpr::LetRec { bindings, .. } => bindings
            .iter()
            .any(|b| matches!(b.cycle_mode, CycleMode::BlackholeAt(_))),
        _ => false,
    })
}

/// Whether an alternative of a `Case` is `True` or `False`. A `Bool` is a raw value, so no
/// such alternative is right (Emet ADR 0148). A constructor of a Haskell module has the name
/// of the module in front.
fn expr_matches_bool_as_ctor(root: &FrontendExpr) -> bool {
    expr_any(root, &|e| match e {
        FrontendExpr::Case { alts, .. } => alts
            .iter()
            .any(|a| a.bindings.is_empty() && matches!(a.ctor_name.as_str(), "True" | "False")),
        _ => false,
    })
}

fn expr_has_origin_out_of_range(root: &FrontendExpr, origin_count: usize) -> bool {
    let out = |m: CycleMode| matches!(m, CycleMode::BlackholeAt(o) if o as usize >= origin_count);
    expr_any(root, &|e| match e {
        FrontendExpr::LetThunk { cycle_mode, .. } => out(*cycle_mode),
        FrontendExpr::LetRec { bindings, .. } => bindings.iter().any(|b| out(b.cycle_mode)),
        _ => false,
    })
}

fn expr_has_host_call_v2(root: &FrontendExpr) -> bool {
    expr_any(root, &|e| matches!(e, FrontendExpr::HostCall { .. }))
}

fn expr_has_v2_only(root: &FrontendExpr) -> bool {
    expr_any(root, &|e| match e {
        FrontendExpr::BigIntLit { .. }
        | FrontendExpr::HostOpaqueLit { .. }
        | FrontendExpr::LetRec { .. }
        | FrontendExpr::FloatLit(_)
        | FrontendExpr::HostCall { .. }
        | FrontendExpr::While { .. }
        | FrontendExpr::Throw(_)
        | FrontendExpr::TryCatch { .. }
        | FrontendExpr::RecordMake { .. }
        | FrontendExpr::RecordGet { .. }
        | FrontendExpr::RecordSet { .. } => true,
        FrontendExpr::Prim { op, .. } => prim_op_tag(*op) >= 14,
        _ => false,
    })
}

fn check_expr_letrec_bounds(root: &FrontendExpr) -> Result<(), DiagnosticBag> {
    let mut stack = vec![root];
    while let Some(expr) = stack.pop() {
        visit_effect_values(expr, &mut |value| stack.push(value));
        match expr {
            FrontendExpr::LetRec { bindings, body } => {
                let mut seen = BTreeSet::new();
                for rb in bindings {
                    if rb.name.is_empty() {
                        return Err(err_bag(
                            CODE_INVALID_MODULE,
                            "LetRec binding name must not be empty",
                        ));
                    }
                    if !seen.insert(rb.name.as_str()) {
                        return Err(err_bag(
                            CODE_INVALID_MODULE,
                            format!("duplicate binding `{}` in LetRec", rb.name),
                        ));
                    }
                    stack.push(&rb.value);
                }
                stack.push(body);
            }
            FrontendExpr::Var(_)
            | FrontendExpr::IntLit(_)
            | FrontendExpr::BoolLit(_)
            | FrontendExpr::StrLit(_)
            | FrontendExpr::HostOpaqueLit { .. }
            | FrontendExpr::BigIntLit { .. }
            | FrontendExpr::FloatLit(_)
            | FrontendExpr::UnitLit
            | FrontendExpr::Erased
            | FrontendExpr::MakeEffectWitness { .. } => {}
            FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
                stack.push(body);
                stack.push(value);
            }
            FrontendExpr::Force(e)
            | FrontendExpr::Resume(e)
            | FrontendExpr::Throw(e)
            | FrontendExpr::Assume { body: e, .. } => {
                stack.push(e);
            }
            FrontendExpr::Join { body, cont, .. }
            | FrontendExpr::While {
                cond: body,
                body: cont,
            }
            | FrontendExpr::TryCatch {
                body,
                handler: cont,
                ..
            } => {
                stack.push(cont);
                stack.push(body);
            }
            FrontendExpr::Jump { args, .. }
            | FrontendExpr::Prim { args, .. }
            | FrontendExpr::App { args, .. }
            | FrontendExpr::BuiltinCall { args, .. }
            | FrontendExpr::HostCall { args, .. }
            | FrontendExpr::Perform { args, .. } => stack.extend(args),
            FrontendExpr::RecordMake { fields } => {
                stack.extend(fields.iter().map(|(_, value)| value));
            }
            FrontendExpr::RecordGet { record, .. } => {
                stack.push(record);
            }
            FrontendExpr::RecordSet { record, value, .. } => {
                stack.push(record);
                stack.push(value);
            }
            FrontendExpr::MakeCon { fields, .. } => stack.extend(fields),
            FrontendExpr::Case {
                scrutinee,
                alts,
                default,
            } => {
                if let Some(d) = default {
                    stack.push(d);
                }
                for a in alts {
                    stack.push(&a.body);
                }
                stack.push(scrutinee);
            }
            FrontendExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                stack.push(else_br);
                stack.push(then_br);
                stack.push(cond);
            }
            FrontendExpr::Closure { captures, .. } => stack.extend(captures),
            FrontendExpr::CallClosure { closure, args, .. } => {
                stack.extend(args);
                stack.push(closure);
            }
            FrontendExpr::Handle {
                body,
                handlers,
                ret,
            } => {
                if let Some((_, rb)) = ret {
                    stack.push(rb);
                }
                for h in handlers {
                    stack.push(&h.body);
                }
                stack.push(body);
            }
        }
    }
    Ok(())
}

fn check_expr_bigint_bounds(root: &FrontendExpr) -> Result<(), DiagnosticBag> {
    let mut stack = vec![root];
    while let Some(expr) = stack.pop() {
        visit_effect_values(expr, &mut |value| stack.push(value));
        match expr {
            FrontendExpr::BigIntLit { words, .. } => {
                if words.len() > MAX_EXACT_INT_WORDS {
                    return Err(err_bag(
                        CODE_INT_OVERFLOW,
                        format!(
                            "BigIntLit words length {} exceeds MAX_EXACT_INT_WORDS ({MAX_EXACT_INT_WORDS})",
                            words.len()
                        ),
                    ));
                }
            }
            FrontendExpr::Var(_)
            | FrontendExpr::IntLit(_)
            | FrontendExpr::BoolLit(_)
            | FrontendExpr::StrLit(_)
            | FrontendExpr::HostOpaqueLit { .. }
            | FrontendExpr::FloatLit(_)
            | FrontendExpr::UnitLit
            | FrontendExpr::Erased
            | FrontendExpr::MakeEffectWitness { .. } => {}
            FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
                stack.push(body);
                stack.push(value);
            }
            FrontendExpr::LetRec { bindings, body } => {
                stack.push(body);
                for rb in bindings {
                    stack.push(&rb.value);
                }
            }
            FrontendExpr::Force(e)
            | FrontendExpr::Resume(e)
            | FrontendExpr::Throw(e)
            | FrontendExpr::Assume { body: e, .. } => {
                stack.push(e);
            }
            FrontendExpr::Join { body, cont, .. }
            | FrontendExpr::While {
                cond: body,
                body: cont,
            }
            | FrontendExpr::TryCatch {
                body,
                handler: cont,
                ..
            } => {
                stack.push(cont);
                stack.push(body);
            }
            FrontendExpr::Jump { args, .. }
            | FrontendExpr::Prim { args, .. }
            | FrontendExpr::App { args, .. }
            | FrontendExpr::BuiltinCall { args, .. }
            | FrontendExpr::HostCall { args, .. }
            | FrontendExpr::Perform { args, .. } => {
                stack.extend(args);
            }
            FrontendExpr::RecordMake { fields } => {
                stack.extend(fields.iter().map(|(_, value)| value));
            }
            FrontendExpr::RecordGet { record, .. } => {
                stack.push(record);
            }
            FrontendExpr::RecordSet { record, value, .. } => {
                stack.push(record);
                stack.push(value);
            }
            FrontendExpr::MakeCon { fields, .. } => {
                stack.extend(fields);
            }
            FrontendExpr::Case {
                scrutinee,
                alts,
                default,
            } => {
                if let Some(d) = default {
                    stack.push(d);
                }
                for a in alts {
                    stack.push(&a.body);
                }
                stack.push(scrutinee);
            }
            FrontendExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                stack.push(else_br);
                stack.push(then_br);
                stack.push(cond);
            }
            FrontendExpr::Closure { captures, .. } => {
                stack.extend(captures);
            }
            FrontendExpr::CallClosure { closure, args, .. } => {
                stack.extend(args);
                stack.push(closure);
            }
            FrontendExpr::Handle {
                body,
                handlers,
                ret,
            } => {
                if let Some((_, rb)) = ret {
                    stack.push(rb);
                }
                for h in handlers {
                    stack.push(&h.body);
                }
                stack.push(body);
            }
        }
    }
    Ok(())
}

struct StringInterner<'a> {
    map: HashMap<&'a str, usize>,
    entries: Vec<&'a str>,
}

impl<'a> StringInterner<'a> {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            entries: Vec::new(),
        }
    }

    fn intern(&mut self, s: &'a str) -> usize {
        if let Some(&id) = self.map.get(s) {
            return id;
        }
        let id = self.entries.len();
        self.entries.push(s);
        self.map.insert(s, id);
        id
    }

    fn id(&self, s: &str) -> usize {
        self.map[s]
    }
}

fn constraint_pred_var(pred: &ConstraintPred) -> &str {
    match pred {
        ConstraintPred::GtZero(v) | ConstraintPred::GeZero(v) | ConstraintPred::NeZero(v) => v,
    }
}

fn validate_effect_sites(func: &FrontendFunc) -> Result<(), DiagnosticBag> {
    fn validate_arg(
        argument: &EffectKeyArgExpr<FrontendExpr>,
        params: &[FrontendValType],
        depth: usize,
    ) -> Result<(), DiagnosticBag> {
        if depth > MCORE_MAX_EXPR_DEPTH {
            return Err(err_bag(
                CODE_DEPTH_EXCEEDED,
                "effect key nesting depth exceeded",
            ));
        }
        match argument {
            EffectKeyArgExpr::Type { origin, name, args } => {
                if origin.is_empty() || name.is_empty() {
                    return Err(err_bag(CODE_INVALID_MODULE, "empty effect type identity"));
                }
                args.iter()
                    .try_for_each(|arg| validate_arg(arg, params, depth + 1))
            }
            EffectKeyArgExpr::Tuple(items) => items
                .iter()
                .try_for_each(|item| validate_arg(item, params, depth + 1)),
            EffectKeyArgExpr::EvidenceParam(index)
                if params.get(*index as usize) != Some(&FrontendValType::EffectWitness) =>
            {
                Err(err_bag(
                    CODE_INVALID_MODULE,
                    format!(
                        "effect evidence parameter {index} does not name an EffectWitness parameter"
                    ),
                ))
            }
            EffectKeyArgExpr::FromValue { value, .. }
                if !matches!(value.as_ref(), FrontendExpr::Var(_)) =>
            {
                Err(err_bag(
                    CODE_INVALID_MODULE,
                    "effect witness conversion requires a bound value",
                ))
            }
            _ => Ok(()),
        }
    }

    let validate_key = |key: &EffectKeyExpr<FrontendExpr>| {
        if key.effect.is_empty() {
            return Err(err_bag(CODE_INVALID_MODULE, "empty effect key name"));
        }
        key.args
            .iter()
            .try_for_each(|arg| validate_arg(arg, &func.param_types, 1))
    };
    let mut result = Ok(());
    visit_frontend_expr(&func.body, &mut |expr| {
        if result.is_err() {
            return;
        }
        result = match expr {
            FrontendExpr::MakeEffectWitness { arg } => validate_arg(arg, &func.param_types, 1),
            FrontendExpr::Perform {
                effect_key: Some(key),
                ..
            } => validate_key(key),
            FrontendExpr::Handle { handlers, .. } => {
                handlers
                    .iter()
                    .try_for_each(|handler| match &handler.effect_match {
                        Some(EffectKeyMatchExpr::Exact(key)) => validate_key(key),
                        Some(EffectKeyMatchExpr::EffectWide(effect)) if effect.is_empty() => Err(
                            err_bag(CODE_INVALID_MODULE, "empty effect-wide handler key"),
                        ),
                        _ => Ok(()),
                    })
            }
            _ => Ok(()),
        };
    });
    result
}

fn check_expr_depth(root: &FrontendExpr, max_depth: usize) -> Result<(), DiagnosticBag> {
    let mut stack = vec![(root, 1usize)];
    while let Some((expr, depth)) = stack.pop() {
        if depth > max_depth {
            return Err(err_bag(
                CODE_DEPTH_EXCEEDED,
                format!("mcore-ir expression nesting depth {depth} exceeds limit {max_depth}"),
            ));
        }
        let next = depth + 1;
        visit_effect_values(expr, &mut |value| stack.push((value, next)));
        match expr {
            FrontendExpr::Var(_)
            | FrontendExpr::IntLit(_)
            | FrontendExpr::BoolLit(_)
            | FrontendExpr::StrLit(_)
            | FrontendExpr::HostOpaqueLit { .. }
            | FrontendExpr::BigIntLit { .. }
            | FrontendExpr::FloatLit(_)
            | FrontendExpr::UnitLit
            | FrontendExpr::Erased
            | FrontendExpr::MakeEffectWitness { .. } => {}
            FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
                stack.push((body, next));
                stack.push((value, next));
            }
            FrontendExpr::LetRec { bindings, body } => {
                stack.push((body, next));
                for rb in bindings {
                    stack.push((&rb.value, next));
                }
            }
            FrontendExpr::Force(e)
            | FrontendExpr::Resume(e)
            | FrontendExpr::Throw(e)
            | FrontendExpr::Assume { body: e, .. } => {
                stack.push((e, next));
            }
            FrontendExpr::Join { body, cont, .. }
            | FrontendExpr::While {
                cond: body,
                body: cont,
            }
            | FrontendExpr::TryCatch {
                body,
                handler: cont,
                ..
            } => {
                stack.push((cont, next));
                stack.push((body, next));
            }
            FrontendExpr::Jump { args, .. }
            | FrontendExpr::Prim { args, .. }
            | FrontendExpr::App { args, .. }
            | FrontendExpr::BuiltinCall { args, .. }
            | FrontendExpr::HostCall { args, .. }
            | FrontendExpr::Perform { args, .. } => {
                for a in args {
                    stack.push((a, next));
                }
            }
            FrontendExpr::RecordMake { fields } => {
                for (_, value) in fields {
                    stack.push((value, next));
                }
            }
            FrontendExpr::RecordGet { record, .. } => {
                stack.push((record, next));
            }
            FrontendExpr::RecordSet { record, value, .. } => {
                stack.push((record, next));
                stack.push((value, next));
            }
            FrontendExpr::MakeCon { fields, .. } => {
                for f in fields {
                    stack.push((f, next));
                }
            }
            FrontendExpr::Case {
                scrutinee,
                alts,
                default,
            } => {
                if let Some(d) = default {
                    stack.push((d, next));
                }
                for a in alts {
                    stack.push((&a.body, next));
                }
                stack.push((scrutinee, next));
            }
            FrontendExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                stack.push((else_br, next));
                stack.push((then_br, next));
                stack.push((cond, next));
            }
            FrontendExpr::Closure { captures, .. } => {
                for c in captures {
                    stack.push((c, next));
                }
            }
            FrontendExpr::CallClosure { closure, args, .. } => {
                for a in args {
                    stack.push((a, next));
                }
                stack.push((closure, next));
            }
            FrontendExpr::Handle {
                body,
                handlers,
                ret,
            } => {
                if let Some((_, rb)) = ret {
                    stack.push((rb, next));
                }
                for h in handlers {
                    stack.push((&h.body, next));
                }
                stack.push((body, next));
            }
        }
    }
    Ok(())
}

fn collect_expr_strings<'a>(root: &'a FrontendExpr, strings: &mut StringInterner<'a>) {
    let mut stack = vec![root];
    while let Some(expr) = stack.pop() {
        visit_effect_values(expr, &mut |value| stack.push(value));
        match expr {
            FrontendExpr::Var(s) | FrontendExpr::StrLit(s) => {
                strings.intern(s);
            }
            FrontendExpr::HostOpaqueLit { type_tag, .. } => {
                strings.intern(type_tag);
            }
            FrontendExpr::IntLit(_)
            | FrontendExpr::BigIntLit { .. }
            | FrontendExpr::FloatLit(_)
            | FrontendExpr::BoolLit(_)
            | FrontendExpr::UnitLit
            | FrontendExpr::Erased
            | FrontendExpr::MakeEffectWitness { .. } => {}
            FrontendExpr::Let {
                name, value, body, ..
            }
            | FrontendExpr::LetThunk {
                name, value, body, ..
            } => {
                strings.intern(name);
                stack.push(body);
                stack.push(value);
            }
            FrontendExpr::LetRec { bindings, body } => {
                stack.push(body);
                for rb in bindings.iter().rev() {
                    strings.intern(&rb.name);
                    stack.push(&rb.value);
                }
            }
            FrontendExpr::Force(e) | FrontendExpr::Resume(e) | FrontendExpr::Throw(e) => {
                stack.push(e);
            }
            FrontendExpr::While { cond, body } => {
                stack.push(body);
                stack.push(cond);
            }
            FrontendExpr::TryCatch {
                body,
                catch_var,
                handler,
            } => {
                strings.intern(catch_var);
                stack.push(handler);
                stack.push(body);
            }
            FrontendExpr::Join {
                name,
                params,
                body,
                cont,
            } => {
                strings.intern(name);
                for p in params {
                    strings.intern(p);
                }
                stack.push(cont);
                stack.push(body);
            }
            FrontendExpr::Jump { name, args } | FrontendExpr::BuiltinCall { name, args } => {
                strings.intern(name);
                for a in args.iter().rev() {
                    stack.push(a);
                }
            }
            FrontendExpr::Prim { args, .. } => {
                for a in args.iter().rev() {
                    stack.push(a);
                }
            }
            FrontendExpr::RecordMake { fields } => {
                for (label, value) in fields.iter().rev() {
                    strings.intern(label);
                    stack.push(value);
                }
            }
            FrontendExpr::RecordGet { record, label } => {
                strings.intern(label);
                stack.push(record);
            }
            FrontendExpr::RecordSet {
                record,
                label,
                value,
            } => {
                strings.intern(label);
                stack.push(value);
                stack.push(record);
            }
            FrontendExpr::MakeCon {
                ctor_name, fields, ..
            } => {
                strings.intern(ctor_name);
                for f in fields.iter().rev() {
                    stack.push(f);
                }
            }
            FrontendExpr::Case {
                scrutinee,
                alts,
                default,
            } => {
                if let Some(d) = default {
                    stack.push(d);
                }
                for a in alts.iter().rev() {
                    strings.intern(&a.ctor_name);
                    for b in &a.bindings {
                        strings.intern(b);
                    }
                    stack.push(&a.body);
                }
                stack.push(scrutinee);
            }
            FrontendExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                stack.push(else_br);
                stack.push(then_br);
                stack.push(cond);
            }
            FrontendExpr::App { func, args, .. } => {
                strings.intern(func);
                for a in args.iter().rev() {
                    stack.push(a);
                }
            }
            FrontendExpr::Closure { func, captures } => {
                strings.intern(func);
                for c in captures.iter().rev() {
                    stack.push(c);
                }
            }
            FrontendExpr::CallClosure { closure, args, .. } => {
                for a in args.iter().rev() {
                    stack.push(a);
                }
                stack.push(closure);
            }
            FrontendExpr::HostCall { eff, op, args }
            | FrontendExpr::Perform { eff, op, args, .. } => {
                if let Some(e) = eff {
                    strings.intern(e);
                }
                strings.intern(op);
                for a in args.iter().rev() {
                    stack.push(a);
                }
            }
            FrontendExpr::Handle {
                body,
                handlers,
                ret,
            } => {
                if let Some((v, rb)) = ret {
                    strings.intern(v);
                    stack.push(rb);
                }
                for h in handlers.iter().rev() {
                    strings.intern(&h.op);
                    for p in &h.params {
                        strings.intern(p);
                    }
                    stack.push(&h.body);
                }
                stack.push(body);
            }
            FrontendExpr::Assume { pred, body } => {
                strings.intern(constraint_pred_var(pred));
                stack.push(body);
            }
        }
    }
}

fn encode_uleb128(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

const fn zigzag_encode(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

const fn zigzag_decode(v: u64) -> i64 {
    ((v >> 1) as i64) ^ (-((v & 1) as i64))
}

fn encode_str_slice(slice: &[String], strings: &StringInterner<'_>, out: &mut Vec<u8>) {
    encode_uleb128(slice.len() as u64, out);
    for s in slice {
        encode_uleb128(strings.id(s) as u64, out);
    }
}

const fn val_type_tag(vt: FrontendValType) -> u8 {
    match vt {
        FrontendValType::Scalar => 0,
        FrontendValType::HeapPtr => 1,
        FrontendValType::SmallInt => 2,
        FrontendValType::Unknown => 3,
        FrontendValType::HostOpaque => 4,
        FrontendValType::Float64 => 5,
        FrontendValType::Bytes => 6,
        FrontendValType::Simd128 => 7,
        FrontendValType::Simd256 => 8,
        FrontendValType::EffectWitness => 10,
    }
}

fn decode_val_type(tag: u8, version: u16, flags: u16) -> Result<FrontendValType, DiagnosticBag> {
    match tag {
        10 if flags & MCORE_BIN_FLAG_EFFECT_KEYS_V2 != 0 => Ok(FrontendValType::EffectWitness),
        0 => Ok(FrontendValType::Scalar),
        1 => Ok(FrontendValType::HeapPtr),
        2 => Ok(FrontendValType::SmallInt),
        3 => Ok(FrontendValType::Unknown),
        4 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => Ok(FrontendValType::HostOpaque),
        5 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => Ok(FrontendValType::Float64),
        6 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => Ok(FrontendValType::Bytes),
        7 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => Ok(FrontendValType::Simd128),
        8 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => Ok(FrontendValType::Simd256),
        _ => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid ValType tag {tag} for mcore-ir version {version}"),
        )),
    }
}

const fn builtin_kind_tag(kind: BuiltinKind) -> u8 {
    match kind {
        BuiltinKind::Div => 0,
        BuiltinKind::Stub => 1,
    }
}

fn decode_builtin_kind(tag: u8) -> Result<BuiltinKind, DiagnosticBag> {
    match tag {
        0 => Ok(BuiltinKind::Div),
        1 => Ok(BuiltinKind::Stub),
        _ => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid BuiltinKind tag {tag}"),
        )),
    }
}

const fn purity_tag(p: Purity) -> u8 {
    match p {
        Purity::TotalPure => 0,
        Purity::PartialPure => 1,
        Purity::ReadOnlyEffect => 2,
        Purity::MutOrHostEffect => 3,
    }
}

fn decode_purity(tag: u8) -> Result<Purity, DiagnosticBag> {
    match tag {
        0 => Ok(Purity::TotalPure),
        1 => Ok(Purity::PartialPure),
        2 => Ok(Purity::ReadOnlyEffect),
        3 => Ok(Purity::MutOrHostEffect),
        _ => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid Purity tag {tag}"),
        )),
    }
}

/// Writes the tag of `mode`, followed by the origin of `BlackholeAt` (mimoid
/// root ADR 0161).
fn encode_cycle_mode(mode: CycleMode, out: &mut Vec<u8>) {
    match mode {
        CycleMode::StrictCycleError => out.push(0),
        CycleMode::Blackhole => out.push(1),
        CycleMode::BlackholeAt(o) => {
            out.push(2);
            encode_uleb128(u64::from(o), out);
        }
    }
}

fn decode_cycle_mode(
    cursor: &mut BinaryCursor<'_>,
    flags: u16,
) -> Result<CycleMode, DiagnosticBag> {
    match cursor.read_u8()? {
        0 => Ok(CycleMode::StrictCycleError),
        1 => Ok(CycleMode::Blackhole),
        2 if flags & MCORE_BIN_FLAG_ORIGINS_V2 != 0 => {
            Ok(CycleMode::BlackholeAt(cursor.read_u32()?))
        }
        tag => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid CycleMode tag {tag}"),
        )),
    }
}

const fn handler_kind_tag(kind: HandlerKind) -> u8 {
    match kind {
        HandlerKind::TailResumptive => 0,
        HandlerKind::Abortive => 1,
        HandlerKind::GeneralCont => 2,
    }
}

fn decode_handler_kind(tag: u8) -> Result<HandlerKind, DiagnosticBag> {
    match tag {
        0 => Ok(HandlerKind::TailResumptive),
        1 => Ok(HandlerKind::Abortive),
        2 => Ok(HandlerKind::GeneralCont),
        _ => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid HandlerKind tag {tag}"),
        )),
    }
}

const fn prim_op_tag(op: FrontendPrimOp) -> u8 {
    match op {
        FrontendPrimOp::Add => 0,
        FrontendPrimOp::Sub => 1,
        FrontendPrimOp::Mul => 2,
        FrontendPrimOp::Div => 3,
        FrontendPrimOp::Mod => 4,
        FrontendPrimOp::Neg => 5,
        FrontendPrimOp::Eq => 6,
        FrontendPrimOp::Ne => 7,
        FrontendPrimOp::Lt => 8,
        FrontendPrimOp::Le => 9,
        FrontendPrimOp::Gt => 10,
        FrontendPrimOp::Ge => 11,
        FrontendPrimOp::Append => 12,
        FrontendPrimOp::StrEq => 13,
        FrontendPrimOp::BitAnd => 14,
        FrontendPrimOp::BitOr => 15,
        FrontendPrimOp::BitXor => 16,
        FrontendPrimOp::BitNot => 17,
        FrontendPrimOp::Shl => 18,
        FrontendPrimOp::AShr => 19,
        FrontendPrimOp::LShr => 20,
        FrontendPrimOp::UDiv => 21,
        FrontendPrimOp::UMod => 22,
        FrontendPrimOp::ULt => 23,
        FrontendPrimOp::ULe => 24,
        FrontendPrimOp::UGt => 25,
        FrontendPrimOp::UGe => 26,
        FrontendPrimOp::FAdd => 27,
        FrontendPrimOp::FSub => 28,
        FrontendPrimOp::FMul => 29,
        FrontendPrimOp::FDiv => 30,
        FrontendPrimOp::FNeg => 31,
        FrontendPrimOp::FSqrt => 32,
        FrontendPrimOp::FAbs => 33,
        FrontendPrimOp::FEq => 34,
        FrontendPrimOp::FNe => 35,
        FrontendPrimOp::FLt => 36,
        FrontendPrimOp::FLe => 37,
        FrontendPrimOp::FGt => 38,
        FrontendPrimOp::FGe => 39,
        FrontendPrimOp::IntToFloat => 40,
        FrontendPrimOp::FloatToInt => 41,
        FrontendPrimOp::FRound32 => 42,
        FrontendPrimOp::StrLen => 43,
        FrontendPrimOp::StrByteAt => 44,
        FrontendPrimOp::CharToStr => 45,
        FrontendPrimOp::IntToStr => 46,
        FrontendPrimOp::StrSlice => 47,
        FrontendPrimOp::RefNew => 48,
        FrontendPrimOp::RefGet => 49,
        FrontendPrimOp::RefSet => 50,
        FrontendPrimOp::ArrayNew => 51,
        FrontendPrimOp::ArrayLen => 52,
        FrontendPrimOp::ArrayGet => 53,
        FrontendPrimOp::ArraySet => 54,
        FrontendPrimOp::BytesNew => 55,
        FrontendPrimOp::BytesLen => 56,
        FrontendPrimOp::BytesGet => 57,
        FrontendPrimOp::BytesSet => 58,
        FrontendPrimOp::ExactIsSmall => 59,
        FrontendPrimOp::ExactSmallVal => 60,
        FrontendPrimOp::ExactFromSmall => 61,
        FrontendPrimOp::BytesCopy => 62,
        FrontendPrimOp::BytesGetU32 => 63,
        FrontendPrimOp::BytesSetU32 => 64,
        FrontendPrimOp::BytesFill => 65,
        FrontendPrimOp::FloatToBits => 66,
        FrontendPrimOp::BitsToFloat => 67,
    }
}

const fn inline_hint_tag(hint: FrontendInlineHint) -> u8 {
    match hint {
        FrontendInlineHint::None => 0,
        FrontendInlineHint::Inlinable => 1,
        FrontendInlineHint::Always => 2,
        FrontendInlineHint::Never => 3,
    }
}

fn decode_inline_hint(tag: u8) -> Result<FrontendInlineHint, DiagnosticBag> {
    match tag {
        0 => Ok(FrontendInlineHint::None),
        1 => Ok(FrontendInlineHint::Inlinable),
        2 => Ok(FrontendInlineHint::Always),
        3 => Ok(FrontendInlineHint::Never),
        _ => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid InlineHint tag {tag}"),
        )),
    }
}

fn decode_prim_op(tag: u8, version: u16) -> Result<FrontendPrimOp, DiagnosticBag> {
    match tag {
        0 => Ok(FrontendPrimOp::Add),
        1 => Ok(FrontendPrimOp::Sub),
        2 => Ok(FrontendPrimOp::Mul),
        3 => Ok(FrontendPrimOp::Div),
        4 => Ok(FrontendPrimOp::Mod),
        5 => Ok(FrontendPrimOp::Neg),
        6 => Ok(FrontendPrimOp::Eq),
        7 => Ok(FrontendPrimOp::Ne),
        8 => Ok(FrontendPrimOp::Lt),
        9 => Ok(FrontendPrimOp::Le),
        10 => Ok(FrontendPrimOp::Gt),
        11 => Ok(FrontendPrimOp::Ge),
        12 => Ok(FrontendPrimOp::Append),
        13 => Ok(FrontendPrimOp::StrEq),
        14..=47 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => match tag {
            14 => Ok(FrontendPrimOp::BitAnd),
            15 => Ok(FrontendPrimOp::BitOr),
            16 => Ok(FrontendPrimOp::BitXor),
            17 => Ok(FrontendPrimOp::BitNot),
            18 => Ok(FrontendPrimOp::Shl),
            19 => Ok(FrontendPrimOp::AShr),
            20 => Ok(FrontendPrimOp::LShr),
            21 => Ok(FrontendPrimOp::UDiv),
            22 => Ok(FrontendPrimOp::UMod),
            23 => Ok(FrontendPrimOp::ULt),
            24 => Ok(FrontendPrimOp::ULe),
            25 => Ok(FrontendPrimOp::UGt),
            26 => Ok(FrontendPrimOp::UGe),
            27 => Ok(FrontendPrimOp::FAdd),
            28 => Ok(FrontendPrimOp::FSub),
            29 => Ok(FrontendPrimOp::FMul),
            30 => Ok(FrontendPrimOp::FDiv),
            31 => Ok(FrontendPrimOp::FNeg),
            32 => Ok(FrontendPrimOp::FSqrt),
            33 => Ok(FrontendPrimOp::FAbs),
            34 => Ok(FrontendPrimOp::FEq),
            35 => Ok(FrontendPrimOp::FNe),
            36 => Ok(FrontendPrimOp::FLt),
            37 => Ok(FrontendPrimOp::FLe),
            38 => Ok(FrontendPrimOp::FGt),
            39 => Ok(FrontendPrimOp::FGe),
            40 => Ok(FrontendPrimOp::IntToFloat),
            41 => Ok(FrontendPrimOp::FloatToInt),
            42 => Ok(FrontendPrimOp::FRound32),
            43 => Ok(FrontendPrimOp::StrLen),
            44 => Ok(FrontendPrimOp::StrByteAt),
            45 => Ok(FrontendPrimOp::CharToStr),
            46 => Ok(FrontendPrimOp::IntToStr),
            47 => Ok(FrontendPrimOp::StrSlice),
            _ => unreachable!(),
        },
        48..=58 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => match tag {
            48 => Ok(FrontendPrimOp::RefNew),
            49 => Ok(FrontendPrimOp::RefGet),
            50 => Ok(FrontendPrimOp::RefSet),
            51 => Ok(FrontendPrimOp::ArrayNew),
            52 => Ok(FrontendPrimOp::ArrayLen),
            53 => Ok(FrontendPrimOp::ArrayGet),
            54 => Ok(FrontendPrimOp::ArraySet),
            55 => Ok(FrontendPrimOp::BytesNew),
            56 => Ok(FrontendPrimOp::BytesLen),
            57 => Ok(FrontendPrimOp::BytesGet),
            58 => Ok(FrontendPrimOp::BytesSet),
            _ => unreachable!(),
        },
        59..=67 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => match tag {
            59 => Ok(FrontendPrimOp::ExactIsSmall),
            60 => Ok(FrontendPrimOp::ExactSmallVal),
            61 => Ok(FrontendPrimOp::ExactFromSmall),
            62 => Ok(FrontendPrimOp::BytesCopy),
            63 => Ok(FrontendPrimOp::BytesGetU32),
            64 => Ok(FrontendPrimOp::BytesSetU32),
            65 => Ok(FrontendPrimOp::BytesFill),
            66 => Ok(FrontendPrimOp::FloatToBits),
            67 => Ok(FrontendPrimOp::BitsToFloat),
            _ => unreachable!(),
        },
        _ => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid PrimOp tag {tag} for mcore-ir version {version}"),
        )),
    }
}

fn encode_constraint_pred(pred: &ConstraintPred, strings: &StringInterner<'_>, out: &mut Vec<u8>) {
    match pred {
        ConstraintPred::GtZero(v) => {
            out.push(0);
            encode_uleb128(strings.id(v) as u64, out);
        }
        ConstraintPred::GeZero(v) => {
            out.push(1);
            encode_uleb128(strings.id(v) as u64, out);
        }
        ConstraintPred::NeZero(v) => {
            out.push(2);
            encode_uleb128(strings.id(v) as u64, out);
        }
    }
}

fn decode_constraint_pred(
    cursor: &mut BinaryCursor<'_>,
    strings: &[String],
) -> Result<ConstraintPred, DiagnosticBag> {
    let tag = cursor.read_u8()?;
    let var = cursor.read_str(strings)?;
    match tag {
        0 => Ok(ConstraintPred::GtZero(var)),
        1 => Ok(ConstraintPred::GeZero(var)),
        2 => Ok(ConstraintPred::NeZero(var)),
        _ => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid ConstraintPred tag {tag}"),
        )),
    }
}

fn encode_key_string(value: &str, out: &mut Vec<u8>) {
    encode_uleb128(value.len() as u64, out);
    out.extend_from_slice(value.as_bytes());
}

fn decode_key_string(cursor: &mut BinaryCursor<'_>) -> Result<String, DiagnosticBag> {
    let length = cursor.read_count()?;
    let bytes = cursor.read_bytes(length)?;
    String::from_utf8(bytes.to_vec())
        .map_err(|_| err_bag(CODE_MALFORMED_PAYLOAD, "invalid UTF-8 in effect key"))
}

fn encode_literal(literal: &LiteralIdentity, out: &mut Vec<u8>) {
    match literal {
        LiteralIdentity::Int(value) => {
            out.push(0);
            encode_key_string(value, out);
        }
        LiteralIdentity::Rational(value) => {
            out.push(1);
            encode_key_string(value, out);
        }
        LiteralIdentity::Char(value) => {
            out.push(2);
            encode_uleb128(u64::from(*value), out);
        }
        LiteralIdentity::String(value) => {
            out.push(3);
            encode_key_string(value, out);
        }
        LiteralIdentity::Symbol(value) => {
            out.push(4);
            encode_key_string(value, out);
        }
        LiteralIdentity::Tuple(values) => {
            out.push(5);
            encode_uleb128(values.len() as u64, out);
            for value in values {
                encode_literal(value, out);
            }
        }
    }
}

fn decode_literal(
    cursor: &mut BinaryCursor<'_>,
    depth: usize,
) -> Result<LiteralIdentity, DiagnosticBag> {
    if depth > MCORE_MAX_EXPR_DEPTH {
        return Err(err_bag(
            CODE_MALFORMED_PAYLOAD,
            "effect literal nesting depth exceeded",
        ));
    }
    match cursor.read_u8()? {
        0 => Ok(LiteralIdentity::Int(decode_key_string(cursor)?)),
        1 => Ok(LiteralIdentity::Rational(decode_key_string(cursor)?)),
        2 => {
            let code = cursor.read_u32()?;
            let value = char::from_u32(code).ok_or_else(|| {
                err_bag(
                    CODE_INVALID_INDEX_OR_TAG,
                    format!("invalid effect character {code}"),
                )
            })?;
            Ok(LiteralIdentity::Char(value))
        }
        3 => Ok(LiteralIdentity::String(decode_key_string(cursor)?)),
        4 => Ok(LiteralIdentity::Symbol(decode_key_string(cursor)?)),
        5 => {
            let count = cursor.read_count()?;
            let mut values = Vec::with_capacity(count);
            for _ in 0..count {
                values.push(decode_literal(cursor, depth + 1)?);
            }
            Ok(LiteralIdentity::Tuple(values))
        }
        tag => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid effect literal tag {tag}"),
        )),
    }
}

fn literal_kind_tag(kind: LiteralKind) -> u8 {
    match kind {
        LiteralKind::Int => 0,
        LiteralKind::Rational => 1,
        LiteralKind::Char => 2,
        LiteralKind::String => 3,
        LiteralKind::Symbol => 4,
        LiteralKind::Tuple => 5,
    }
}

fn decode_literal_kind(tag: u8) -> Result<LiteralKind, DiagnosticBag> {
    match tag {
        0 => Ok(LiteralKind::Int),
        1 => Ok(LiteralKind::Rational),
        2 => Ok(LiteralKind::Char),
        3 => Ok(LiteralKind::String),
        4 => Ok(LiteralKind::Symbol),
        5 => Ok(LiteralKind::Tuple),
        _ => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid effect literal kind {tag}"),
        )),
    }
}

fn encode_effect_arg(
    arg: &EffectKeyArgExpr<FrontendExpr>,
    strings: &StringInterner<'_>,
    flags: u16,
    out: &mut Vec<u8>,
) {
    match arg {
        EffectKeyArgExpr::Type { origin, name, args } => {
            out.push(0);
            encode_key_string(origin, out);
            encode_key_string(name, out);
            encode_uleb128(args.len() as u64, out);
            for child in args {
                encode_effect_arg(child, strings, flags, out);
            }
        }
        EffectKeyArgExpr::Tuple(items) => {
            out.push(4);
            encode_uleb128(items.len() as u64, out);
            for item in items {
                encode_effect_arg(item, strings, flags, out);
            }
        }
        EffectKeyArgExpr::Literal(value) => {
            out.push(1);
            encode_literal(value, out);
        }
        EffectKeyArgExpr::EvidenceParam(index) => {
            out.push(2);
            encode_uleb128(u64::from(*index), out);
        }
        EffectKeyArgExpr::FromValue { value, kind } => {
            out.push(3);
            out.push(literal_kind_tag(*kind));
            let mut bytes = Vec::new();
            encode_expr(value, strings, flags, &mut bytes);
            encode_uleb128(bytes.len() as u64, out);
            out.extend_from_slice(&bytes);
        }
    }
}

fn decode_effect_arg(
    cursor: &mut BinaryCursor<'_>,
    strings: &[String],
    version: u16,
    flags: u16,
    depth: usize,
) -> Result<EffectKeyArgExpr<FrontendExpr>, DiagnosticBag> {
    if depth > MCORE_MAX_EXPR_DEPTH {
        return Err(err_bag(
            CODE_MALFORMED_PAYLOAD,
            "effect key nesting depth exceeded",
        ));
    }
    match cursor.read_u8()? {
        0 => {
            let origin = decode_key_string(cursor)?;
            let name = decode_key_string(cursor)?;
            let count = cursor.read_count()?;
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                args.push(decode_effect_arg(
                    cursor,
                    strings,
                    version,
                    flags,
                    depth + 1,
                )?);
            }
            Ok(EffectKeyArgExpr::Type { origin, name, args })
        }
        1 => Ok(EffectKeyArgExpr::Literal(decode_literal(
            cursor,
            depth + 1,
        )?)),
        2 => Ok(EffectKeyArgExpr::EvidenceParam(cursor.read_u32()?)),
        3 => {
            let kind = decode_literal_kind(cursor.read_u8()?)?;
            let length = cursor.read_count()?;
            let bytes = cursor.read_bytes(length)?;
            let mut nested = BinaryCursor::new(bytes);
            let value = decode_expr_at_depth(&mut nested, strings, version, flags, depth + 1)?;
            if nested.remaining() != 0 {
                return Err(err_bag(
                    CODE_MALFORMED_PAYLOAD,
                    "trailing bytes in effect witness expression",
                ));
            }
            Ok(EffectKeyArgExpr::FromValue {
                value: Box::new(value),
                kind,
            })
        }
        4 => {
            let count = cursor.read_count()?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(decode_effect_arg(
                    cursor,
                    strings,
                    version,
                    flags,
                    depth + 1,
                )?);
            }
            Ok(EffectKeyArgExpr::Tuple(items))
        }
        tag => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid effect key argument tag {tag}"),
        )),
    }
}

fn encode_effect_key(
    key: Option<&EffectKeyExpr<FrontendExpr>>,
    strings: &StringInterner<'_>,
    flags: u16,
    out: &mut Vec<u8>,
) {
    match key {
        Some(key) => {
            out.push(1);
            encode_key_string(&key.effect, out);
            encode_uleb128(key.args.len() as u64, out);
            for arg in &key.args {
                encode_effect_arg(arg, strings, flags, out);
            }
        }
        None => out.push(0),
    }
}

fn decode_effect_key(
    cursor: &mut BinaryCursor<'_>,
    strings: &[String],
    version: u16,
    flags: u16,
    depth: usize,
) -> Result<Option<EffectKeyExpr<FrontendExpr>>, DiagnosticBag> {
    if !cursor.read_bool("effect key")? {
        return Ok(None);
    }
    let effect = decode_key_string(cursor)?;
    let count = cursor.read_count()?;
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        args.push(decode_effect_arg(
            cursor,
            strings,
            version,
            flags,
            depth + 1,
        )?);
    }
    Ok(Some(EffectKeyExpr { effect, args }))
}

fn encode_effect_match(
    matcher: Option<&EffectKeyMatchExpr<FrontendExpr>>,
    strings: &StringInterner<'_>,
    flags: u16,
    out: &mut Vec<u8>,
) {
    match matcher {
        None => out.push(0),
        Some(EffectKeyMatchExpr::Exact(key)) => {
            out.push(1);
            encode_effect_key(Some(key), strings, flags, out);
        }
        Some(EffectKeyMatchExpr::EffectWide(effect)) => {
            out.push(2);
            encode_key_string(effect, out);
        }
    }
}

fn decode_effect_match(
    cursor: &mut BinaryCursor<'_>,
    strings: &[String],
    version: u16,
    flags: u16,
    depth: usize,
) -> Result<Option<EffectKeyMatchExpr<FrontendExpr>>, DiagnosticBag> {
    match cursor.read_u8()? {
        0 => Ok(None),
        1 => Ok(Some(EffectKeyMatchExpr::Exact(
            decode_effect_key(cursor, strings, version, flags, depth)?
                .ok_or_else(|| err_bag(CODE_MALFORMED_PAYLOAD, "missing exact effect key"))?,
        ))),
        2 => Ok(Some(EffectKeyMatchExpr::EffectWide(decode_key_string(
            cursor,
        )?))),
        tag => Err(err_bag(
            CODE_INVALID_INDEX_OR_TAG,
            format!("invalid effect handler match tag {tag}"),
        )),
    }
}

enum EncodeWork<'a> {
    Expr(&'a FrontendExpr),
    Byte(u8),
    Str(&'a str),
    Alt(&'a FrontendAlt),
    Handler(&'a FrontendHandler),
    RecBinding(&'a FrontendRecBinding),
}

fn encode_expr(root: &FrontendExpr, strings: &StringInterner<'_>, flags: u16, out: &mut Vec<u8>) {
    let mut stack = vec![EncodeWork::Expr(root)];
    while let Some(item) = stack.pop() {
        match item {
            EncodeWork::Byte(b) => out.push(b),
            EncodeWork::Str(s) => encode_uleb128(strings.id(s) as u64, out),
            EncodeWork::Alt(a) => {
                encode_uleb128(u64::from(a.tag), out);
                encode_uleb128(strings.id(&a.ctor_name) as u64, out);
                encode_str_slice(&a.bindings, strings, out);
                stack.push(EncodeWork::Expr(&a.body));
            }
            EncodeWork::Handler(h) => {
                encode_uleb128(strings.id(&h.op) as u64, out);
                encode_str_slice(&h.params, strings, out);
                out.push(handler_kind_tag(h.kind));
                if flags & MCORE_BIN_FLAG_EFFECT_KEYS_V2 != 0 {
                    encode_effect_match(h.effect_match.as_ref(), strings, flags, out);
                }
                stack.push(EncodeWork::Expr(&h.body));
            }
            EncodeWork::RecBinding(rb) => {
                encode_uleb128(strings.id(&rb.name) as u64, out);
                encode_cycle_mode(rb.cycle_mode, out);
                stack.push(EncodeWork::Expr(&rb.value));
            }
            EncodeWork::Expr(expr) => match expr {
                FrontendExpr::Var(v) => {
                    out.push(0);
                    encode_uleb128(strings.id(v) as u64, out);
                }
                FrontendExpr::IntLit(n) => {
                    out.push(1);
                    encode_uleb128(zigzag_encode(*n), out);
                }
                FrontendExpr::BoolLit(b) => {
                    out.push(2);
                    out.push(u8::from(*b));
                }
                FrontendExpr::StrLit(s) => {
                    out.push(3);
                    encode_uleb128(strings.id(s) as u64, out);
                }
                FrontendExpr::UnitLit => out.push(4),
                FrontendExpr::Erased => out.push(5),
                FrontendExpr::Let {
                    name,
                    value,
                    body,
                    purity,
                } => {
                    out.push(6);
                    encode_uleb128(strings.id(name) as u64, out);
                    match purity {
                        Some(p) => {
                            out.push(1);
                            out.push(purity_tag(*p));
                        }
                        None => out.push(0),
                    }
                    stack.push(EncodeWork::Expr(body));
                    stack.push(EncodeWork::Expr(value));
                }
                FrontendExpr::LetThunk {
                    name,
                    cycle_mode,
                    value,
                    body,
                } => {
                    out.push(7);
                    encode_uleb128(strings.id(name) as u64, out);
                    encode_cycle_mode(*cycle_mode, out);
                    stack.push(EncodeWork::Expr(body));
                    stack.push(EncodeWork::Expr(value));
                }
                FrontendExpr::Force(e) => {
                    out.push(8);
                    stack.push(EncodeWork::Expr(e));
                }
                FrontendExpr::Join {
                    name,
                    params,
                    body,
                    cont,
                } => {
                    out.push(9);
                    encode_uleb128(strings.id(name) as u64, out);
                    encode_str_slice(params, strings, out);
                    stack.push(EncodeWork::Expr(cont));
                    stack.push(EncodeWork::Expr(body));
                }
                FrontendExpr::Jump { name, args } => {
                    out.push(10);
                    encode_uleb128(strings.id(name) as u64, out);
                    encode_uleb128(args.len() as u64, out);
                    for a in args.iter().rev() {
                        stack.push(EncodeWork::Expr(a));
                    }
                }
                FrontendExpr::Prim { op, args } => {
                    out.push(11);
                    out.push(prim_op_tag(*op));
                    encode_uleb128(args.len() as u64, out);
                    for a in args.iter().rev() {
                        stack.push(EncodeWork::Expr(a));
                    }
                }
                FrontendExpr::MakeCon {
                    tag,
                    ctor_name,
                    fields,
                } => {
                    out.push(12);
                    encode_uleb128(u64::from(*tag), out);
                    encode_uleb128(strings.id(ctor_name) as u64, out);
                    encode_uleb128(fields.len() as u64, out);
                    for f in fields.iter().rev() {
                        stack.push(EncodeWork::Expr(f));
                    }
                }
                FrontendExpr::Case {
                    scrutinee,
                    alts,
                    default,
                } => {
                    out.push(13);
                    match default {
                        Some(d) => {
                            stack.push(EncodeWork::Expr(d));
                            stack.push(EncodeWork::Byte(1));
                        }
                        None => stack.push(EncodeWork::Byte(0)),
                    }
                    for a in alts.iter().rev() {
                        stack.push(EncodeWork::Alt(a));
                    }
                    encode_uleb128(alts.len() as u64, out);
                    stack.push(EncodeWork::Expr(scrutinee));
                }
                FrontendExpr::If {
                    cond,
                    then_br,
                    else_br,
                } => {
                    out.push(14);
                    stack.push(EncodeWork::Expr(else_br));
                    stack.push(EncodeWork::Expr(then_br));
                    stack.push(EncodeWork::Expr(cond));
                }
                FrontendExpr::App {
                    func,
                    args,
                    is_tail,
                } => {
                    out.push(15);
                    encode_uleb128(strings.id(func) as u64, out);
                    out.push(u8::from(*is_tail));
                    encode_uleb128(args.len() as u64, out);
                    for a in args.iter().rev() {
                        stack.push(EncodeWork::Expr(a));
                    }
                }
                FrontendExpr::BuiltinCall { name, args } => {
                    out.push(16);
                    encode_uleb128(strings.id(name) as u64, out);
                    encode_uleb128(args.len() as u64, out);
                    for a in args.iter().rev() {
                        stack.push(EncodeWork::Expr(a));
                    }
                }
                FrontendExpr::Closure { func, captures } => {
                    out.push(17);
                    encode_uleb128(strings.id(func) as u64, out);
                    encode_uleb128(captures.len() as u64, out);
                    for c in captures.iter().rev() {
                        stack.push(EncodeWork::Expr(c));
                    }
                }
                FrontendExpr::CallClosure {
                    closure,
                    args,
                    is_tail,
                } => {
                    out.push(18);
                    out.push(u8::from(*is_tail));
                    encode_uleb128(args.len() as u64, out);
                    for a in args.iter().rev() {
                        stack.push(EncodeWork::Expr(a));
                    }
                    stack.push(EncodeWork::Expr(closure));
                }
                FrontendExpr::HostCall { eff, op, args } => {
                    out.push(33);
                    match eff {
                        Some(e) => {
                            out.push(1);
                            encode_uleb128(strings.id(e) as u64, out);
                        }
                        None => out.push(0),
                    }
                    encode_uleb128(strings.id(op) as u64, out);
                    encode_uleb128(args.len() as u64, out);
                    for a in args.iter().rev() {
                        stack.push(EncodeWork::Expr(a));
                    }
                }
                FrontendExpr::MakeEffectWitness { arg } => {
                    out.push(34);
                    encode_effect_arg(arg, strings, flags, out);
                }
                FrontendExpr::Perform {
                    eff,
                    op,
                    effect_key,
                    args,
                } => {
                    out.push(19);
                    match eff {
                        Some(e) => {
                            out.push(1);
                            encode_uleb128(strings.id(e) as u64, out);
                        }
                        None => out.push(0),
                    }
                    encode_uleb128(strings.id(op) as u64, out);
                    encode_uleb128(args.len() as u64, out);
                    if flags & MCORE_BIN_FLAG_EFFECT_KEYS_V2 != 0 {
                        encode_effect_key(effect_key.as_ref(), strings, flags, out);
                    }
                    for a in args.iter().rev() {
                        stack.push(EncodeWork::Expr(a));
                    }
                }
                FrontendExpr::Handle {
                    body,
                    handlers,
                    ret,
                } => {
                    out.push(20);
                    encode_uleb128(handlers.len() as u64, out);
                    match ret {
                        Some((v, rb)) => {
                            stack.push(EncodeWork::Expr(rb));
                            stack.push(EncodeWork::Str(v));
                            stack.push(EncodeWork::Byte(1));
                        }
                        None => stack.push(EncodeWork::Byte(0)),
                    }
                    for h in handlers.iter().rev() {
                        stack.push(EncodeWork::Handler(h));
                    }
                    stack.push(EncodeWork::Expr(body));
                }
                FrontendExpr::Resume(e) => {
                    out.push(21);
                    stack.push(EncodeWork::Expr(e));
                }
                FrontendExpr::Assume { pred, body } => {
                    out.push(22);
                    encode_constraint_pred(pred, strings, out);
                    stack.push(EncodeWork::Expr(body));
                }
                FrontendExpr::HostOpaqueLit { type_tag, handle } => {
                    out.push(23);
                    encode_uleb128(strings.id(type_tag) as u64, out);
                    encode_uleb128(*handle, out);
                }
                FrontendExpr::BigIntLit { neg, words } => {
                    out.push(24);
                    out.push(u8::from(*neg));
                    encode_uleb128(words.len() as u64, out);
                    for &w in words {
                        encode_uleb128(w, out);
                    }
                }
                FrontendExpr::LetRec { bindings, body } => {
                    out.push(25);
                    encode_uleb128(bindings.len() as u64, out);
                    stack.push(EncodeWork::Expr(body));
                    for rb in bindings.iter().rev() {
                        stack.push(EncodeWork::RecBinding(rb));
                    }
                }
                FrontendExpr::FloatLit(v) => {
                    out.push(26);
                    out.extend_from_slice(&v.to_bits().to_le_bytes());
                }
                FrontendExpr::While { cond, body } => {
                    out.push(27);
                    stack.push(EncodeWork::Expr(body));
                    stack.push(EncodeWork::Expr(cond));
                }
                FrontendExpr::Throw(e) => {
                    out.push(28);
                    stack.push(EncodeWork::Expr(e));
                }
                FrontendExpr::TryCatch {
                    body,
                    catch_var,
                    handler,
                } => {
                    out.push(29);
                    encode_uleb128(strings.id(catch_var) as u64, out);
                    stack.push(EncodeWork::Expr(handler));
                    stack.push(EncodeWork::Expr(body));
                }
                FrontendExpr::RecordMake { fields } => {
                    out.push(30);
                    encode_uleb128(fields.len() as u64, out);
                    for (label, value) in fields.iter().rev() {
                        stack.push(EncodeWork::Expr(value));
                        stack.push(EncodeWork::Str(label));
                    }
                }
                FrontendExpr::RecordGet { record, label } => {
                    out.push(31);
                    encode_uleb128(strings.id(label) as u64, out);
                    stack.push(EncodeWork::Expr(record));
                }
                FrontendExpr::RecordSet {
                    record,
                    label,
                    value,
                } => {
                    out.push(32);
                    encode_uleb128(strings.id(label) as u64, out);
                    stack.push(EncodeWork::Expr(value));
                    stack.push(EncodeWork::Expr(record));
                }
            },
        }
    }
}

struct BinaryCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> BinaryCursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8, DiagnosticBag> {
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err(err_bag(
                CODE_MALFORMED_PAYLOAD,
                "unexpected EOF while reading mcore-ir binary",
            ));
        };
        self.pos += 1;
        Ok(b)
    }

    fn read_bool(&mut self, field: &str) -> Result<bool, DiagnosticBag> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(err_bag(
                CODE_MALFORMED_PAYLOAD,
                format!("invalid boolean tag {other} for '{field}'"),
            )),
        }
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], DiagnosticBag> {
        if len > self.remaining() {
            return Err(err_bag(
                CODE_MALFORMED_PAYLOAD,
                format!(
                    "unexpected EOF while reading {len} byte(s) (remaining {})",
                    self.remaining()
                ),
            ));
        }
        let slice = &self.bytes[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }

    fn read_uleb128(&mut self) -> Result<u64, DiagnosticBag> {
        let mut val = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let byte = self.read_u8()?;
            if shift == 63 && byte > 1 {
                return Err(err_bag(CODE_MALFORMED_PAYLOAD, "ULEB128 integer overflow"));
            }
            val |= u64::from(byte & 0x7f) << shift;
            if (byte & 0x80) == 0 {
                return Ok(val);
            }
            shift += 7;
        }
        Err(err_bag(
            CODE_MALFORMED_PAYLOAD,
            "ULEB128 integer exceeded 10 bytes",
        ))
    }

    fn read_usize(&mut self) -> Result<usize, DiagnosticBag> {
        let v = self.read_uleb128()?;
        usize::try_from(v).map_err(|_| {
            err_bag(
                CODE_MALFORMED_PAYLOAD,
                format!("integer {v} exceeds usize range"),
            )
        })
    }

    fn read_count(&mut self) -> Result<usize, DiagnosticBag> {
        let n = self.read_usize()?;
        if n > self.remaining() {
            return Err(err_bag(
                CODE_MALFORMED_PAYLOAD,
                format!(
                    "mcore-ir count {n} exceeds remaining {} byte(s)",
                    self.remaining()
                ),
            ));
        }
        Ok(n)
    }

    fn read_u32(&mut self) -> Result<u32, DiagnosticBag> {
        let v = self.read_uleb128()?;
        u32::try_from(v).map_err(|_| {
            err_bag(
                CODE_MALFORMED_PAYLOAD,
                format!("integer {v} exceeds u32 range"),
            )
        })
    }

    fn read_str(&mut self, strings: &[String]) -> Result<String, DiagnosticBag> {
        let id = self.read_usize()?;
        strings.get(id).cloned().ok_or_else(|| {
            err_bag(
                CODE_INVALID_INDEX_OR_TAG,
                format!(
                    "out-of-bounds string table index {id} (len {})",
                    strings.len()
                ),
            )
        })
    }

    fn read_str_vec(&mut self, strings: &[String]) -> Result<Vec<String>, DiagnosticBag> {
        let len = self.read_count()?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.read_str(strings)?);
        }
        Ok(out)
    }
}

enum DecodeFrame {
    Let {
        depth: usize,
        name: String,
        purity: Option<Purity>,
        value: Option<FrontendExpr>,
    },
    LetThunk {
        depth: usize,
        name: String,
        cycle_mode: CycleMode,
        value: Option<FrontendExpr>,
    },
    LetRec {
        depth: usize,
        total: usize,
        bindings: Vec<FrontendRecBinding>,
        pending_name: Option<String>,
        pending_mode: Option<CycleMode>,
    },
    Force,
    Join {
        depth: usize,
        name: String,
        params: Vec<String>,
        body: Option<FrontendExpr>,
    },
    Jump {
        depth: usize,
        name: String,
        total: usize,
        args: Vec<FrontendExpr>,
    },
    Prim {
        depth: usize,
        op: FrontendPrimOp,
        total: usize,
        args: Vec<FrontendExpr>,
    },
    MakeCon {
        depth: usize,
        tag: u32,
        ctor_name: String,
        total: usize,
        fields: Vec<FrontendExpr>,
    },
    CaseScrutinee {
        depth: usize,
        alts_count: usize,
    },
    CaseAltBody {
        depth: usize,
        scrutinee: Box<FrontendExpr>,
        alts: Vec<FrontendAlt>,
        remaining_alts_after: usize,
        alt_tag: u32,
        alt_ctor_name: String,
        alt_bindings: Vec<String>,
    },
    CaseDefault {
        scrutinee: Box<FrontendExpr>,
        alts: Vec<FrontendAlt>,
    },
    If {
        depth: usize,
        cond: Option<FrontendExpr>,
        then_br: Option<FrontendExpr>,
    },
    App {
        depth: usize,
        func: String,
        is_tail: bool,
        total: usize,
        args: Vec<FrontendExpr>,
    },
    BuiltinCall {
        depth: usize,
        name: String,
        total: usize,
        args: Vec<FrontendExpr>,
    },
    Closure {
        depth: usize,
        func: String,
        total: usize,
        captures: Vec<FrontendExpr>,
    },
    CallClosureClosure {
        depth: usize,
        is_tail: bool,
        args_count: usize,
    },
    CallClosureArgs {
        depth: usize,
        closure: Box<FrontendExpr>,
        is_tail: bool,
        total: usize,
        args: Vec<FrontendExpr>,
    },
    HostCall {
        depth: usize,
        eff: Option<String>,
        op: String,
        total: usize,
        args: Vec<FrontendExpr>,
    },
    Perform {
        depth: usize,
        eff: Option<String>,
        op: String,
        effect_key: Option<EffectKeyExpr<FrontendExpr>>,
        total: usize,
        args: Vec<FrontendExpr>,
    },
    HandleBody {
        depth: usize,
        handlers_count: usize,
    },
    HandleHandlerBody {
        depth: usize,
        body: Box<FrontendExpr>,
        handlers: Vec<FrontendHandler>,
        remaining_handlers_after: usize,
        op: String,
        params: Vec<String>,
        kind: HandlerKind,
        effect_match: Option<EffectKeyMatchExpr<FrontendExpr>>,
    },
    HandleRetBody {
        body: Box<FrontendExpr>,
        handlers: Vec<FrontendHandler>,
        ret_var: String,
    },
    Resume,
    Assume {
        pred: ConstraintPred,
    },
    While {
        depth: usize,
        cond: Option<FrontendExpr>,
    },
    Throw,
    RecordMake {
        depth: usize,
        total: usize,
        fields: Vec<(String, FrontendExpr)>,
        label: String,
    },
    RecordGet {
        label: String,
    },
    RecordSet {
        depth: usize,
        label: String,
        record: Option<FrontendExpr>,
    },
    TryCatch {
        depth: usize,
        catch_var: String,
        body: Option<FrontendExpr>,
    },
}

fn decode_expr(
    cursor: &mut BinaryCursor<'_>,
    strings: &[String],
    version: u16,
    flags: u16,
) -> Result<FrontendExpr, DiagnosticBag> {
    decode_expr_at_depth(cursor, strings, version, flags, 1)
}

fn decode_expr_at_depth(
    cursor: &mut BinaryCursor<'_>,
    strings: &[String],
    version: u16,
    flags: u16,
    mut next_depth: usize,
) -> Result<FrontendExpr, DiagnosticBag> {
    let mut frames: Vec<DecodeFrame> = Vec::new();

    'outer: loop {
        if next_depth > MCORE_MAX_EXPR_DEPTH {
            return Err(err_bag(
                CODE_DEPTH_EXCEEDED,
                format!(
                    "mcore-ir expression nesting depth {next_depth} exceeds limit {MCORE_MAX_EXPR_DEPTH}"
                ),
            ));
        }

        let tag = cursor.read_u8()?;
        let mut completed: Option<FrontendExpr> = None;

        match tag {
            0 => completed = Some(FrontendExpr::Var(cursor.read_str(strings)?)),
            1 => completed = Some(FrontendExpr::IntLit(zigzag_decode(cursor.read_uleb128()?))),
            2 => completed = Some(FrontendExpr::BoolLit(cursor.read_bool("BoolLit")?)),
            3 => completed = Some(FrontendExpr::StrLit(cursor.read_str(strings)?)),
            4 => completed = Some(FrontendExpr::UnitLit),
            5 => completed = Some(FrontendExpr::Erased),
            6 => {
                let name = cursor.read_str(strings)?;
                let purity = if cursor.read_bool("Let.purity")? {
                    Some(decode_purity(cursor.read_u8()?)?)
                } else {
                    None
                };
                frames.push(DecodeFrame::Let {
                    depth: next_depth,
                    name,
                    purity,
                    value: None,
                });
                next_depth += 1;
            }
            7 => {
                let name = cursor.read_str(strings)?;
                let cycle_mode = decode_cycle_mode(cursor, flags)?;
                frames.push(DecodeFrame::LetThunk {
                    depth: next_depth,
                    name,
                    cycle_mode,
                    value: None,
                });
                next_depth += 1;
            }
            8 => {
                frames.push(DecodeFrame::Force);
                next_depth += 1;
            }
            9 => {
                let name = cursor.read_str(strings)?;
                let params = cursor.read_str_vec(strings)?;
                frames.push(DecodeFrame::Join {
                    depth: next_depth,
                    name,
                    params,
                    body: None,
                });
                next_depth += 1;
            }
            10 => {
                let name = cursor.read_str(strings)?;
                let count = cursor.read_count()?;
                if count == 0 {
                    completed = Some(FrontendExpr::Jump {
                        name,
                        args: Vec::new(),
                    });
                } else {
                    frames.push(DecodeFrame::Jump {
                        depth: next_depth,
                        name,
                        total: count,
                        args: Vec::with_capacity(count),
                    });
                    next_depth += 1;
                }
            }
            11 => {
                let op = decode_prim_op(cursor.read_u8()?, version)?;
                let count = cursor.read_count()?;
                if count == 0 {
                    completed = Some(FrontendExpr::Prim {
                        op,
                        args: Vec::new(),
                    });
                } else {
                    frames.push(DecodeFrame::Prim {
                        depth: next_depth,
                        op,
                        total: count,
                        args: Vec::with_capacity(count),
                    });
                    next_depth += 1;
                }
            }
            12 => {
                let ctor_tag = cursor.read_u32()?;
                let ctor_name = cursor.read_str(strings)?;
                let count = cursor.read_count()?;
                if count == 0 {
                    completed = Some(FrontendExpr::MakeCon {
                        tag: ctor_tag,
                        ctor_name,
                        fields: Vec::new(),
                    });
                } else {
                    frames.push(DecodeFrame::MakeCon {
                        depth: next_depth,
                        tag: ctor_tag,
                        ctor_name,
                        total: count,
                        fields: Vec::with_capacity(count),
                    });
                    next_depth += 1;
                }
            }
            13 => {
                let alts_count = cursor.read_count()?;
                frames.push(DecodeFrame::CaseScrutinee {
                    depth: next_depth,
                    alts_count,
                });
                next_depth += 1;
            }
            14 => {
                frames.push(DecodeFrame::If {
                    depth: next_depth,
                    cond: None,
                    then_br: None,
                });
                next_depth += 1;
            }
            15 => {
                let func = cursor.read_str(strings)?;
                let is_tail = cursor.read_bool("App.is_tail")?;
                let count = cursor.read_count()?;
                if count == 0 {
                    completed = Some(FrontendExpr::App {
                        func,
                        args: Vec::new(),
                        is_tail,
                    });
                } else {
                    frames.push(DecodeFrame::App {
                        depth: next_depth,
                        func,
                        is_tail,
                        total: count,
                        args: Vec::with_capacity(count),
                    });
                    next_depth += 1;
                }
            }
            16 => {
                let name = cursor.read_str(strings)?;
                let count = cursor.read_count()?;
                if count == 0 {
                    completed = Some(FrontendExpr::BuiltinCall {
                        name,
                        args: Vec::new(),
                    });
                } else {
                    frames.push(DecodeFrame::BuiltinCall {
                        depth: next_depth,
                        name,
                        total: count,
                        args: Vec::with_capacity(count),
                    });
                    next_depth += 1;
                }
            }
            17 => {
                let func = cursor.read_str(strings)?;
                let count = cursor.read_count()?;
                if count == 0 {
                    completed = Some(FrontendExpr::Closure {
                        func,
                        captures: Vec::new(),
                    });
                } else {
                    frames.push(DecodeFrame::Closure {
                        depth: next_depth,
                        func,
                        total: count,
                        captures: Vec::with_capacity(count),
                    });
                    next_depth += 1;
                }
            }
            18 => {
                let is_tail = cursor.read_bool("CallClosure.is_tail")?;
                let args_count = cursor.read_count()?;
                frames.push(DecodeFrame::CallClosureClosure {
                    depth: next_depth,
                    is_tail,
                    args_count,
                });
                next_depth += 1;
            }
            19 => {
                let eff = if cursor.read_bool("Perform.eff")? {
                    Some(cursor.read_str(strings)?)
                } else {
                    None
                };
                let op = cursor.read_str(strings)?;
                let count = cursor.read_count()?;
                let effect_key = if flags & MCORE_BIN_FLAG_EFFECT_KEYS_V2 != 0 {
                    decode_effect_key(cursor, strings, version, flags, next_depth)?
                } else {
                    None
                };
                if count == 0 {
                    completed = Some(FrontendExpr::Perform {
                        eff,
                        op,
                        effect_key,
                        args: Vec::new(),
                    });
                } else {
                    frames.push(DecodeFrame::Perform {
                        depth: next_depth,
                        eff,
                        op,
                        effect_key,
                        total: count,
                        args: Vec::with_capacity(count),
                    });
                    next_depth += 1;
                }
            }
            20 => {
                let handlers_count = cursor.read_count()?;
                frames.push(DecodeFrame::HandleBody {
                    depth: next_depth,
                    handlers_count,
                });
                next_depth += 1;
            }
            21 => {
                frames.push(DecodeFrame::Resume);
                next_depth += 1;
            }
            22 => {
                let pred = decode_constraint_pred(cursor, strings)?;
                frames.push(DecodeFrame::Assume { pred });
                next_depth += 1;
            }
            23 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => {
                let type_tag = cursor.read_str(strings)?;
                let handle = cursor.read_uleb128()?;
                completed = Some(FrontendExpr::HostOpaqueLit { type_tag, handle });
            }
            24 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => {
                let neg = cursor.read_bool("BigIntLit.neg")?;
                let wlen = cursor.read_count()?;
                if wlen > MAX_EXACT_INT_WORDS {
                    return Err(err_bag(
                        CODE_INT_OVERFLOW,
                        format!(
                            "BigIntLit words length {wlen} exceeds MAX_EXACT_INT_WORDS ({MAX_EXACT_INT_WORDS})"
                        ),
                    ));
                }
                let mut words = Vec::with_capacity(wlen);
                for _ in 0..wlen {
                    words.push(cursor.read_uleb128()?);
                }
                completed = Some(FrontendExpr::BigIntLit { neg, words });
            }
            25 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => {
                let count = cursor.read_count()?;
                if count == 0 {
                    frames.push(DecodeFrame::LetRec {
                        depth: next_depth,
                        total: 0,
                        bindings: Vec::new(),
                        pending_name: None,
                        pending_mode: None,
                    });
                } else {
                    let name = cursor.read_str(strings)?;
                    let cycle_mode = decode_cycle_mode(cursor, flags)?;
                    frames.push(DecodeFrame::LetRec {
                        depth: next_depth,
                        total: count,
                        bindings: Vec::with_capacity(count),
                        pending_name: Some(name),
                        pending_mode: Some(cycle_mode),
                    });
                }
                next_depth += 1;
            }
            26 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => {
                let mut raw = [0u8; 8];
                for slot in &mut raw {
                    *slot = cursor.read_u8()?;
                }
                completed = Some(FrontendExpr::FloatLit(f64::from_le_bytes(raw)));
            }
            27 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => {
                frames.push(DecodeFrame::While {
                    depth: next_depth,
                    cond: None,
                });
                next_depth += 1;
            }
            28 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => {
                frames.push(DecodeFrame::Throw);
                next_depth += 1;
            }
            29 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => {
                let catch_var = cursor.read_str(strings)?;
                frames.push(DecodeFrame::TryCatch {
                    depth: next_depth,
                    catch_var,
                    body: None,
                });
                next_depth += 1;
            }
            30 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => {
                let total = cursor.read_count()?;
                if total == 0 {
                    completed = Some(FrontendExpr::RecordMake { fields: Vec::new() });
                } else {
                    let label = cursor.read_str(strings)?;
                    frames.push(DecodeFrame::RecordMake {
                        depth: next_depth,
                        total,
                        fields: Vec::with_capacity(total),
                        label,
                    });
                    next_depth += 1;
                }
            }
            31 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => {
                let label = cursor.read_str(strings)?;
                frames.push(DecodeFrame::RecordGet { label });
                next_depth += 1;
            }
            32 if u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2 => {
                let label = cursor.read_str(strings)?;
                frames.push(DecodeFrame::RecordSet {
                    depth: next_depth,
                    label,
                    record: None,
                });
                next_depth += 1;
            }
            34 if flags & MCORE_BIN_FLAG_EFFECT_KEYS_V2 != 0 => {
                completed = Some(FrontendExpr::MakeEffectWitness {
                    arg: decode_effect_arg(cursor, strings, version, flags, next_depth + 1)?,
                });
            }
            33 => {
                if u32::from(version) < MCORE_IR_SCHEMA_VERSION_V2
                    || (flags & MCORE_BIN_FLAG_HOST_CALL_V2) == 0
                {
                    return Err(err_bag(
                        CODE_INVALID_INDEX_OR_TAG,
                        "HostCall opcode (33) requires v2 schema with MCORE_BIN_FLAG_HOST_CALL_V2",
                    ));
                }
                let eff = if cursor.read_bool("HostCall.eff")? {
                    Some(cursor.read_str(strings)?)
                } else {
                    None
                };
                let op = cursor.read_str(strings)?;
                let count = cursor.read_count()?;
                if count == 0 {
                    completed = Some(FrontendExpr::HostCall {
                        eff,
                        op,
                        args: Vec::new(),
                    });
                } else {
                    frames.push(DecodeFrame::HostCall {
                        depth: next_depth,
                        eff,
                        op,
                        total: count,
                        args: Vec::with_capacity(count),
                    });
                    next_depth += 1;
                }
            }
            other => {
                return Err(err_bag(
                    CODE_INVALID_INDEX_OR_TAG,
                    format!("unknown FrontendExpr tag {other}"),
                ));
            }
        }

        let Some(mut expr) = completed else {
            continue;
        };

        while let Some(frame) = frames.pop() {
            match frame {
                DecodeFrame::Let {
                    depth,
                    name,
                    purity,
                    value: None,
                } => {
                    frames.push(DecodeFrame::Let {
                        depth,
                        name,
                        purity,
                        value: Some(expr),
                    });
                    next_depth = depth + 1;
                    continue 'outer;
                }
                DecodeFrame::Let {
                    name,
                    purity,
                    value: Some(val),
                    ..
                } => {
                    expr = FrontendExpr::Let {
                        name,
                        value: Box::new(val),
                        body: Box::new(expr),
                        purity,
                    };
                }
                DecodeFrame::LetThunk {
                    depth,
                    name,
                    cycle_mode,
                    value: None,
                } => {
                    frames.push(DecodeFrame::LetThunk {
                        depth,
                        name,
                        cycle_mode,
                        value: Some(expr),
                    });
                    next_depth = depth + 1;
                    continue 'outer;
                }
                DecodeFrame::LetThunk {
                    name,
                    cycle_mode,
                    value: Some(val),
                    ..
                } => {
                    expr = FrontendExpr::LetThunk {
                        name,
                        cycle_mode,
                        value: Box::new(val),
                        body: Box::new(expr),
                    };
                }
                DecodeFrame::LetRec {
                    depth,
                    total,
                    mut bindings,
                    pending_name,
                    pending_mode,
                } => {
                    if let (Some(name), Some(cycle_mode)) = (pending_name, pending_mode) {
                        bindings.push(FrontendRecBinding {
                            name,
                            cycle_mode,
                            value: Box::new(expr),
                        });
                        if bindings.len() < total {
                            let next_name = cursor.read_str(strings)?;
                            let next_mode = decode_cycle_mode(cursor, flags)?;
                            frames.push(DecodeFrame::LetRec {
                                depth,
                                total,
                                bindings,
                                pending_name: Some(next_name),
                                pending_mode: Some(next_mode),
                            });
                        } else {
                            frames.push(DecodeFrame::LetRec {
                                depth,
                                total,
                                bindings,
                                pending_name: None,
                                pending_mode: None,
                            });
                        }
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::LetRec {
                        bindings,
                        body: Box::new(expr),
                    };
                }
                DecodeFrame::Force => {
                    expr = FrontendExpr::Force(Box::new(expr));
                }
                DecodeFrame::Join {
                    depth,
                    name,
                    params,
                    body: None,
                } => {
                    frames.push(DecodeFrame::Join {
                        depth,
                        name,
                        params,
                        body: Some(expr),
                    });
                    next_depth = depth + 1;
                    continue 'outer;
                }
                DecodeFrame::Join {
                    name,
                    params,
                    body: Some(body),
                    ..
                } => {
                    expr = FrontendExpr::Join {
                        name,
                        params,
                        body: Box::new(body),
                        cont: Box::new(expr),
                    };
                }
                DecodeFrame::Jump {
                    depth,
                    name,
                    total,
                    mut args,
                } => {
                    args.push(expr);
                    if args.len() < total {
                        frames.push(DecodeFrame::Jump {
                            depth,
                            name,
                            total,
                            args,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::Jump { name, args };
                }
                DecodeFrame::Prim {
                    depth,
                    op,
                    total,
                    mut args,
                } => {
                    args.push(expr);
                    if args.len() < total {
                        frames.push(DecodeFrame::Prim {
                            depth,
                            op,
                            total,
                            args,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::Prim { op, args };
                }
                DecodeFrame::MakeCon {
                    depth,
                    tag,
                    ctor_name,
                    total,
                    mut fields,
                } => {
                    fields.push(expr);
                    if fields.len() < total {
                        frames.push(DecodeFrame::MakeCon {
                            depth,
                            tag,
                            ctor_name,
                            total,
                            fields,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::MakeCon {
                        tag,
                        ctor_name,
                        fields,
                    };
                }
                DecodeFrame::CaseScrutinee { depth, alts_count } => {
                    let scrutinee = Box::new(expr);
                    if alts_count > 0 {
                        let alt_tag = cursor.read_u32()?;
                        let alt_ctor_name = cursor.read_str(strings)?;
                        let alt_bindings = cursor.read_str_vec(strings)?;
                        frames.push(DecodeFrame::CaseAltBody {
                            depth,
                            scrutinee,
                            alts: Vec::with_capacity(alts_count),
                            remaining_alts_after: alts_count - 1,
                            alt_tag,
                            alt_ctor_name,
                            alt_bindings,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    if cursor.read_bool("Case.default")? {
                        frames.push(DecodeFrame::CaseDefault {
                            scrutinee,
                            alts: Vec::new(),
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::Case {
                        scrutinee,
                        alts: Vec::new(),
                        default: None,
                    };
                }
                DecodeFrame::CaseAltBody {
                    depth,
                    scrutinee,
                    mut alts,
                    remaining_alts_after,
                    alt_tag,
                    alt_ctor_name,
                    alt_bindings,
                } => {
                    alts.push(FrontendAlt {
                        tag: alt_tag,
                        ctor_name: alt_ctor_name,
                        bindings: alt_bindings,
                        body: expr,
                    });
                    if remaining_alts_after > 0 {
                        let next_tag = cursor.read_u32()?;
                        let next_ctor_name = cursor.read_str(strings)?;
                        let next_bindings = cursor.read_str_vec(strings)?;
                        frames.push(DecodeFrame::CaseAltBody {
                            depth,
                            scrutinee,
                            alts,
                            remaining_alts_after: remaining_alts_after - 1,
                            alt_tag: next_tag,
                            alt_ctor_name: next_ctor_name,
                            alt_bindings: next_bindings,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    if cursor.read_bool("Case.default")? {
                        frames.push(DecodeFrame::CaseDefault { scrutinee, alts });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::Case {
                        scrutinee,
                        alts,
                        default: None,
                    };
                }
                DecodeFrame::CaseDefault { scrutinee, alts } => {
                    expr = FrontendExpr::Case {
                        scrutinee,
                        alts,
                        default: Some(Box::new(expr)),
                    };
                }
                DecodeFrame::If {
                    depth,
                    cond: None,
                    then_br: None,
                } => {
                    frames.push(DecodeFrame::If {
                        depth,
                        cond: Some(expr),
                        then_br: None,
                    });
                    next_depth = depth + 1;
                    continue 'outer;
                }
                DecodeFrame::If {
                    depth,
                    cond: Some(cond),
                    then_br: None,
                } => {
                    frames.push(DecodeFrame::If {
                        depth,
                        cond: Some(cond),
                        then_br: Some(expr),
                    });
                    next_depth = depth + 1;
                    continue 'outer;
                }
                DecodeFrame::If {
                    cond: Some(cond),
                    then_br: Some(then_br),
                    ..
                } => {
                    expr = FrontendExpr::If {
                        cond: Box::new(cond),
                        then_br: Box::new(then_br),
                        else_br: Box::new(expr),
                    };
                }
                DecodeFrame::If { cond: None, .. } => unreachable!(),
                DecodeFrame::App {
                    depth,
                    func,
                    is_tail,
                    total,
                    mut args,
                } => {
                    args.push(expr);
                    if args.len() < total {
                        frames.push(DecodeFrame::App {
                            depth,
                            func,
                            is_tail,
                            total,
                            args,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::App {
                        func,
                        args,
                        is_tail,
                    };
                }
                DecodeFrame::BuiltinCall {
                    depth,
                    name,
                    total,
                    mut args,
                } => {
                    args.push(expr);
                    if args.len() < total {
                        frames.push(DecodeFrame::BuiltinCall {
                            depth,
                            name,
                            total,
                            args,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::BuiltinCall { name, args };
                }
                DecodeFrame::Closure {
                    depth,
                    func,
                    total,
                    mut captures,
                } => {
                    captures.push(expr);
                    if captures.len() < total {
                        frames.push(DecodeFrame::Closure {
                            depth,
                            func,
                            total,
                            captures,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::Closure { func, captures };
                }
                DecodeFrame::CallClosureClosure {
                    depth,
                    is_tail,
                    args_count,
                } => {
                    let closure = Box::new(expr);
                    if args_count == 0 {
                        expr = FrontendExpr::CallClosure {
                            closure,
                            args: Vec::new(),
                            is_tail,
                        };
                    } else {
                        frames.push(DecodeFrame::CallClosureArgs {
                            depth,
                            closure,
                            is_tail,
                            total: args_count,
                            args: Vec::with_capacity(args_count),
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                }
                DecodeFrame::CallClosureArgs {
                    depth,
                    closure,
                    is_tail,
                    total,
                    mut args,
                } => {
                    args.push(expr);
                    if args.len() < total {
                        frames.push(DecodeFrame::CallClosureArgs {
                            depth,
                            closure,
                            is_tail,
                            total,
                            args,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::CallClosure {
                        closure,
                        args,
                        is_tail,
                    };
                }
                DecodeFrame::HostCall {
                    depth,
                    eff,
                    op,
                    total,
                    mut args,
                } => {
                    args.push(expr);
                    if args.len() < total {
                        frames.push(DecodeFrame::HostCall {
                            depth,
                            eff,
                            op,
                            total,
                            args,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::HostCall { eff, op, args };
                }
                DecodeFrame::Perform {
                    depth,
                    eff,
                    op,
                    effect_key,
                    total,
                    mut args,
                } => {
                    args.push(expr);
                    if args.len() < total {
                        frames.push(DecodeFrame::Perform {
                            depth,
                            eff,
                            op,
                            effect_key,
                            total,
                            args,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::Perform {
                        eff,
                        op,
                        effect_key,
                        args,
                    };
                }
                DecodeFrame::HandleBody {
                    depth,
                    handlers_count,
                } => {
                    let body = Box::new(expr);
                    if handlers_count > 0 {
                        let op = cursor.read_str(strings)?;
                        let params = cursor.read_str_vec(strings)?;
                        let kind = decode_handler_kind(cursor.read_u8()?)?;
                        let effect_match = if flags & MCORE_BIN_FLAG_EFFECT_KEYS_V2 != 0 {
                            decode_effect_match(cursor, strings, version, flags, depth)?
                        } else {
                            None
                        };
                        frames.push(DecodeFrame::HandleHandlerBody {
                            depth,
                            body,
                            handlers: Vec::with_capacity(handlers_count),
                            remaining_handlers_after: handlers_count - 1,
                            op,
                            params,
                            kind,
                            effect_match,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    if cursor.read_bool("Handle.ret")? {
                        let ret_var = cursor.read_str(strings)?;
                        frames.push(DecodeFrame::HandleRetBody {
                            body,
                            handlers: Vec::new(),
                            ret_var,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::Handle {
                        body,
                        handlers: Vec::new(),
                        ret: None,
                    };
                }
                DecodeFrame::HandleHandlerBody {
                    depth,
                    body,
                    mut handlers,
                    remaining_handlers_after,
                    op,
                    params,
                    kind,
                    effect_match,
                } => {
                    handlers.push(FrontendHandler {
                        op,
                        params,
                        kind,
                        effect_match,
                        body: expr,
                    });
                    if remaining_handlers_after > 0 {
                        let next_op = cursor.read_str(strings)?;
                        let next_params = cursor.read_str_vec(strings)?;
                        let next_kind = decode_handler_kind(cursor.read_u8()?)?;
                        let next_match = if flags & MCORE_BIN_FLAG_EFFECT_KEYS_V2 != 0 {
                            decode_effect_match(cursor, strings, version, flags, depth)?
                        } else {
                            None
                        };
                        frames.push(DecodeFrame::HandleHandlerBody {
                            depth,
                            body,
                            handlers,
                            remaining_handlers_after: remaining_handlers_after - 1,
                            op: next_op,
                            params: next_params,
                            kind: next_kind,
                            effect_match: next_match,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    if cursor.read_bool("Handle.ret")? {
                        let ret_var = cursor.read_str(strings)?;
                        frames.push(DecodeFrame::HandleRetBody {
                            body,
                            handlers,
                            ret_var,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::Handle {
                        body,
                        handlers,
                        ret: None,
                    };
                }
                DecodeFrame::HandleRetBody {
                    body,
                    handlers,
                    ret_var,
                } => {
                    expr = FrontendExpr::Handle {
                        body,
                        handlers,
                        ret: Some((ret_var, Box::new(expr))),
                    };
                }
                DecodeFrame::Resume => {
                    expr = FrontendExpr::Resume(Box::new(expr));
                }
                DecodeFrame::Assume { pred } => {
                    expr = FrontendExpr::Assume {
                        pred,
                        body: Box::new(expr),
                    };
                }
                DecodeFrame::While { depth, cond: None } => {
                    frames.push(DecodeFrame::While {
                        depth,
                        cond: Some(expr),
                    });
                    next_depth = depth + 1;
                    continue 'outer;
                }
                DecodeFrame::While {
                    cond: Some(cond), ..
                } => {
                    expr = FrontendExpr::While {
                        cond: Box::new(cond),
                        body: Box::new(expr),
                    };
                }
                DecodeFrame::Throw => {
                    expr = FrontendExpr::Throw(Box::new(expr));
                }
                DecodeFrame::RecordMake {
                    depth,
                    total,
                    mut fields,
                    label,
                } => {
                    fields.push((label, expr));
                    if fields.len() < total {
                        let label = cursor.read_str(strings)?;
                        frames.push(DecodeFrame::RecordMake {
                            depth,
                            total,
                            fields,
                            label,
                        });
                        next_depth = depth + 1;
                        continue 'outer;
                    }
                    expr = FrontendExpr::RecordMake { fields };
                }
                DecodeFrame::RecordGet { label } => {
                    expr = FrontendExpr::RecordGet {
                        record: Box::new(expr),
                        label,
                    };
                }
                DecodeFrame::RecordSet {
                    depth,
                    label,
                    record: None,
                } => {
                    frames.push(DecodeFrame::RecordSet {
                        depth,
                        label,
                        record: Some(expr),
                    });
                    next_depth = depth + 1;
                    continue 'outer;
                }
                DecodeFrame::RecordSet {
                    label,
                    record: Some(record),
                    ..
                } => {
                    expr = FrontendExpr::RecordSet {
                        record: Box::new(record),
                        label,
                        value: Box::new(expr),
                    };
                }
                DecodeFrame::TryCatch {
                    depth,
                    catch_var,
                    body: None,
                } => {
                    frames.push(DecodeFrame::TryCatch {
                        depth,
                        catch_var,
                        body: Some(expr),
                    });
                    next_depth = depth + 1;
                    continue 'outer;
                }
                DecodeFrame::TryCatch {
                    catch_var,
                    body: Some(body),
                    ..
                } => {
                    expr = FrontendExpr::TryCatch {
                        body: Box::new(body),
                        catch_var,
                        handler: Box::new(expr),
                    };
                }
            }
        }

        return Ok(expr);
    }
}

/// Gives `Erased` for the dictionaries that a call lacks, in the functions that no entry
/// reaches. A function with constraints also has a version without evidence, which only such
/// functions call, and mimoid checks the number of arguments of every call (`tett23/mimoid ADR
/// 0294`). A call that an entry reaches stays wrong, so mimoid rejects it.
fn erase_missing_dictionaries(funcs: &mut [FrontendFunc]) {
    /// The parameters of the version of a function without evidence.
    struct Open {
        params: usize,
        dictionaries: usize,
    }
    let is_dictionary = |name: &&String| name.starts_with("__dict_");
    let open: BTreeMap<String, Open> = funcs
        .iter()
        .filter(|f| !f.constraints.is_empty())
        .map(|f| {
            let open = Open {
                params: f.params.len(),
                dictionaries: f.params.iter().take_while(is_dictionary).count(),
            };
            (f.name.clone(), open)
        })
        .filter(|(_, open)| open.dictionaries > 0)
        .collect();
    if open.is_empty() {
        return;
    }

    let index: BTreeMap<&str, usize> = funcs
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    let mut is_reached = vec![false; funcs.len()];
    let mut pending: Vec<usize> = (0..funcs.len())
        .filter(|&i| {
            let f = &funcs[i];
            f.name == "main" || (f.is_pub && !open.contains_key(&f.name))
        })
        .collect();
    while let Some(i) = pending.pop() {
        if std::mem::replace(&mut is_reached[i], true) {
            continue;
        }
        visit_frontend_expr(&funcs[i].body, &mut |e| {
            if let FrontendExpr::App { func, .. } | FrontendExpr::Closure { func, .. } = e {
                pending.extend(index.get(func.as_str()));
            }
        });
    }

    for (f, _) in funcs
        .iter_mut()
        .zip(is_reached)
        .filter(|(_, reached)| !reached)
    {
        visit_frontend_expr_mut(&mut f.body, &mut |e| {
            if let FrontendExpr::App { func, args, .. } = e
                && let Some(open) = open.get(func.as_str())
                && args.len() + open.dictionaries == open.params
            {
                args.splice(0..0, vec![FrontendExpr::Erased; open.dictionaries]);
            }
        });
    }
}

/// Demotes `TailResumptive` handlers to `GeneralCont` when the handled operation may be
/// performed inside a function value that escapes into closures or constructors.
///
/// `mimoid`'s cross-function tail-resumptive lowering only passes evidence to direct `App`
/// calls; effectful closures stored in data constructors (e.g. `Task asker` in ADR 0077)
/// require the general continuation bounce runtime.
fn demote_escaped_tail_resumptive_handlers(funcs: &mut [FrontendFunc]) {
    if !funcs
        .iter()
        .any(|f| expr_has_tail_resumptive_handler(&f.body))
    {
        return;
    }

    let defined_funcs: BTreeSet<String> = funcs.iter().map(|f| f.name.clone()).collect();
    let mut reachable_ops: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut all_escaped = BTreeSet::new();

    for f in funcs.iter() {
        let mut uncaught = BTreeSet::new();
        let mut refs = BTreeSet::new();
        let mut escaped = BTreeSet::new();
        let mut caught = BTreeSet::new();
        let mut shadowed: BTreeSet<String> = f.params.iter().cloned().collect();
        collect_effect_escape_info(
            &f.body,
            &defined_funcs,
            &mut caught,
            &mut shadowed,
            &mut uncaught,
            &mut refs,
            &mut escaped,
        );
        reachable_ops.insert(f.name.clone(), uncaught);
        edges.insert(f.name.clone(), refs);
        all_escaped.extend(escaped);
    }

    if all_escaped.is_empty() {
        return;
    }

    loop {
        let mut changed = false;
        for (name, targets) in &edges {
            let mut extra = BTreeSet::new();
            for target in targets {
                if let Some(ops) = reachable_ops.get(target) {
                    extra.extend(ops.iter().cloned());
                }
            }
            if let Some(entry) = reachable_ops.get_mut(name) {
                for op in extra {
                    if entry.insert(op) {
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut escaped_ops = BTreeSet::new();
    for fn_name in &all_escaped {
        if let Some(ops) = reachable_ops.get(fn_name) {
            escaped_ops.extend(ops.iter().cloned());
        }
    }
    if escaped_ops.is_empty() {
        return;
    }

    for f in funcs.iter_mut() {
        demote_handlers_in_expr(&mut f.body, &escaped_ops);
    }
}

/// Visits `expr` and all expressions in it, without recursion.
pub(super) fn visit_frontend_expr<'e>(
    expr: &'e FrontendExpr,
    visit: &mut impl FnMut(&'e FrontendExpr),
) {
    let mut stack = vec![expr];
    while let Some(expr) = stack.pop() {
        visit(expr);
        visit_effect_values(expr, &mut |value| stack.push(value));
        match expr {
            FrontendExpr::RecordMake { fields } => {
                stack.extend(fields.iter().map(|(_, field)| field));
            }
            FrontendExpr::RecordGet { record, .. } => stack.push(record),
            FrontendExpr::RecordSet { record, value, .. } => {
                stack.push(record);
                stack.push(value);
            }
            FrontendExpr::Var(_)
            | FrontendExpr::IntLit(_)
            | FrontendExpr::BoolLit(_)
            | FrontendExpr::StrLit(_)
            | FrontendExpr::HostOpaqueLit { .. }
            | FrontendExpr::BigIntLit { .. }
            | FrontendExpr::FloatLit(_)
            | FrontendExpr::UnitLit
            | FrontendExpr::Erased
            | FrontendExpr::MakeEffectWitness { .. } => {}
            FrontendExpr::Let { value, body, .. }
            | FrontendExpr::LetThunk { value, body, .. }
            | FrontendExpr::While { cond: value, body }
            | FrontendExpr::Join {
                body: value,
                cont: body,
                ..
            }
            | FrontendExpr::TryCatch {
                body: value,
                handler: body,
                ..
            } => stack.extend([&**value, &**body]),
            FrontendExpr::LetRec { bindings, body } => {
                stack.extend(bindings.iter().map(|binding| &*binding.value));
                stack.push(body);
            }
            FrontendExpr::Force(inner)
            | FrontendExpr::Resume(inner)
            | FrontendExpr::Throw(inner)
            | FrontendExpr::Assume { body: inner, .. } => stack.push(inner),
            FrontendExpr::Jump { args, .. }
            | FrontendExpr::Prim { args, .. }
            | FrontendExpr::BuiltinCall { args, .. }
            | FrontendExpr::App { args, .. }
            | FrontendExpr::HostCall { args, .. }
            | FrontendExpr::Perform { args, .. }
            | FrontendExpr::MakeCon { fields: args, .. }
            | FrontendExpr::Closure { captures: args, .. } => stack.extend(args),
            FrontendExpr::CallClosure { closure, args, .. } => {
                stack.push(closure);
                stack.extend(args);
            }
            FrontendExpr::Case {
                scrutinee,
                alts,
                default,
            } => {
                stack.push(scrutinee);
                stack.extend(alts.iter().map(|alt| &alt.body));
                stack.extend(default.as_deref());
            }
            FrontendExpr::If {
                cond,
                then_br,
                else_br,
            } => stack.extend([&**cond, &**then_br, &**else_br]),
            FrontendExpr::Handle {
                body,
                handlers,
                ret,
            } => {
                stack.push(body);
                stack.extend(handlers.iter().map(|handler| &handler.body));
                stack.extend(ret.as_ref().map(|(_, body)| &**body));
            }
        }
    }
}

/// The same as [`visit_frontend_expr`], for a change of each expression.
fn visit_frontend_expr_mut(expr: &mut FrontendExpr, visit: &mut impl FnMut(&mut FrontendExpr)) {
    let mut stack = vec![expr];
    while let Some(expr) = stack.pop() {
        visit(&mut *expr);
        visit_effect_values_mut(expr, &mut |value| visit_frontend_expr_mut(value, visit));
        match expr {
            FrontendExpr::RecordMake { fields } => {
                stack.extend(fields.iter_mut().map(|(_, field)| field));
            }
            FrontendExpr::RecordGet { record, .. } => stack.push(record),
            FrontendExpr::RecordSet { record, value, .. } => {
                stack.push(record);
                stack.push(value);
            }
            FrontendExpr::Var(_)
            | FrontendExpr::IntLit(_)
            | FrontendExpr::BoolLit(_)
            | FrontendExpr::StrLit(_)
            | FrontendExpr::HostOpaqueLit { .. }
            | FrontendExpr::BigIntLit { .. }
            | FrontendExpr::FloatLit(_)
            | FrontendExpr::UnitLit
            | FrontendExpr::Erased
            | FrontendExpr::MakeEffectWitness { .. } => {}
            FrontendExpr::Let { value, body, .. }
            | FrontendExpr::LetThunk { value, body, .. }
            | FrontendExpr::While { cond: value, body }
            | FrontendExpr::Join {
                body: value,
                cont: body,
                ..
            }
            | FrontendExpr::TryCatch {
                body: value,
                handler: body,
                ..
            } => stack.extend([&mut **value, &mut **body]),
            FrontendExpr::LetRec { bindings, body } => {
                stack.extend(bindings.iter_mut().map(|binding| &mut *binding.value));
                stack.push(body);
            }
            FrontendExpr::Force(inner)
            | FrontendExpr::Resume(inner)
            | FrontendExpr::Throw(inner)
            | FrontendExpr::Assume { body: inner, .. } => stack.push(inner),
            FrontendExpr::Jump { args, .. }
            | FrontendExpr::Prim { args, .. }
            | FrontendExpr::BuiltinCall { args, .. }
            | FrontendExpr::App { args, .. }
            | FrontendExpr::HostCall { args, .. }
            | FrontendExpr::Perform { args, .. }
            | FrontendExpr::MakeCon { fields: args, .. }
            | FrontendExpr::Closure { captures: args, .. } => stack.extend(args),
            FrontendExpr::CallClosure { closure, args, .. } => {
                stack.push(closure);
                stack.extend(args);
            }
            FrontendExpr::Case {
                scrutinee,
                alts,
                default,
            } => {
                stack.push(scrutinee);
                stack.extend(alts.iter_mut().map(|alt| &mut alt.body));
                stack.extend(default.as_deref_mut());
            }
            FrontendExpr::If {
                cond,
                then_br,
                else_br,
            } => stack.extend([&mut **cond, &mut **then_br, &mut **else_br]),
            FrontendExpr::Handle {
                body,
                handlers,
                ret,
            } => {
                stack.push(body);
                stack.extend(handlers.iter_mut().map(|handler| &mut handler.body));
                stack.extend(ret.as_mut().map(|(_, body)| &mut **body));
            }
        }
    }
}

fn expr_has_tail_resumptive_handler(expr: &FrontendExpr) -> bool {
    let mut stack = vec![expr];
    while let Some(cur) = stack.pop() {
        visit_effect_values(cur, &mut |value| stack.push(value));
        match cur {
            FrontendExpr::Var(_)
            | FrontendExpr::IntLit(_)
            | FrontendExpr::BoolLit(_)
            | FrontendExpr::StrLit(_)
            | FrontendExpr::HostOpaqueLit { .. }
            | FrontendExpr::BigIntLit { .. }
            | FrontendExpr::FloatLit(_)
            | FrontendExpr::UnitLit
            | FrontendExpr::Erased
            | FrontendExpr::MakeEffectWitness { .. } => {}
            FrontendExpr::Let { value, body, .. } | FrontendExpr::LetThunk { value, body, .. } => {
                stack.push(value);
                stack.push(body);
            }
            FrontendExpr::LetRec { bindings, body } => {
                for b in bindings {
                    stack.push(&b.value);
                }
                stack.push(body);
            }
            FrontendExpr::Force(inner)
            | FrontendExpr::Resume(inner)
            | FrontendExpr::Throw(inner)
            | FrontendExpr::Assume { body: inner, .. } => stack.push(inner),
            FrontendExpr::Join { body, cont, .. } => {
                stack.push(body);
                stack.push(cont);
            }
            FrontendExpr::Jump { args, .. }
            | FrontendExpr::Prim { args, .. }
            | FrontendExpr::BuiltinCall { args, .. }
            | FrontendExpr::App { args, .. }
            | FrontendExpr::HostCall { args, .. }
            | FrontendExpr::Perform { args, .. } => {
                for a in args {
                    stack.push(a);
                }
            }
            FrontendExpr::RecordMake { fields } => {
                for (_, value) in fields {
                    stack.push(value);
                }
            }
            FrontendExpr::RecordGet { record, .. } => {
                stack.push(record);
            }
            FrontendExpr::RecordSet { record, value, .. } => {
                stack.push(record);
                stack.push(value);
            }
            FrontendExpr::MakeCon { fields, .. } => {
                for f in fields {
                    stack.push(f);
                }
            }
            FrontendExpr::Case {
                scrutinee,
                alts,
                default,
            } => {
                stack.push(scrutinee);
                for alt in alts {
                    stack.push(&alt.body);
                }
                if let Some(d) = default {
                    stack.push(d);
                }
            }
            FrontendExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                stack.push(cond);
                stack.push(then_br);
                stack.push(else_br);
            }
            FrontendExpr::Closure { captures, .. } => {
                for c in captures {
                    stack.push(c);
                }
            }
            FrontendExpr::CallClosure { closure, args, .. } => {
                stack.push(closure);
                for a in args {
                    stack.push(a);
                }
            }
            FrontendExpr::Handle {
                body,
                handlers,
                ret,
            } => {
                if handlers
                    .iter()
                    .any(|h| h.kind == HandlerKind::TailResumptive)
                {
                    return true;
                }
                stack.push(body);
                for h in handlers {
                    stack.push(&h.body);
                }
                if let Some((_, rb)) = ret {
                    stack.push(rb);
                }
            }
            FrontendExpr::While { cond, body } => {
                stack.push(cond);
                stack.push(body);
            }
            FrontendExpr::TryCatch { body, handler, .. } => {
                stack.push(body);
                stack.push(handler);
            }
        }
    }
    false
}

fn collect_effect_escape_info(
    expr: &FrontendExpr,
    defined_funcs: &BTreeSet<String>,
    caught: &mut BTreeSet<String>,
    shadowed: &mut BTreeSet<String>,
    uncaught: &mut BTreeSet<String>,
    refs: &mut BTreeSet<String>,
    escaped: &mut BTreeSet<String>,
) {
    visit_effect_values(expr, &mut |value| {
        collect_effect_escape_info(
            value,
            defined_funcs,
            caught,
            shadowed,
            uncaught,
            refs,
            escaped,
        );
    });
    match expr {
        FrontendExpr::Var(name) => {
            if defined_funcs.contains(name) && !shadowed.contains(name) {
                refs.insert(name.clone());
                escaped.insert(name.clone());
            }
        }
        FrontendExpr::IntLit(_)
        | FrontendExpr::BoolLit(_)
        | FrontendExpr::StrLit(_)
        | FrontendExpr::HostOpaqueLit { .. }
        | FrontendExpr::BigIntLit { .. }
        | FrontendExpr::FloatLit(_)
        | FrontendExpr::UnitLit
        | FrontendExpr::Erased
        | FrontendExpr::MakeEffectWitness { .. } => {}
        FrontendExpr::Let {
            name, value, body, ..
        }
        | FrontendExpr::LetThunk {
            name, value, body, ..
        } => {
            collect_effect_escape_info(
                value,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            let newly_shadowed = shadowed.insert(name.clone());
            collect_effect_escape_info(
                body,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            if newly_shadowed {
                shadowed.remove(name);
            }
        }
        FrontendExpr::LetRec { bindings, body } => {
            let mut added = Vec::new();
            for b in bindings {
                if shadowed.insert(b.name.clone()) {
                    added.push(b.name.clone());
                }
            }
            for b in bindings {
                collect_effect_escape_info(
                    &b.value,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
            }
            collect_effect_escape_info(
                body,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            for name in added {
                shadowed.remove(&name);
            }
        }
        FrontendExpr::Force(inner)
        | FrontendExpr::Resume(inner)
        | FrontendExpr::Throw(inner)
        | FrontendExpr::Assume { body: inner, .. } => {
            collect_effect_escape_info(
                inner,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
        }
        FrontendExpr::Join {
            params, body, cont, ..
        } => {
            collect_effect_escape_info(
                cont,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            let mut added = Vec::new();
            for p in params {
                if shadowed.insert(p.clone()) {
                    added.push(p.clone());
                }
            }
            collect_effect_escape_info(
                body,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            for p in added {
                shadowed.remove(&p);
            }
        }
        FrontendExpr::Jump { args, .. }
        | FrontendExpr::Prim { args, .. }
        | FrontendExpr::BuiltinCall { args, .. } => {
            for a in args {
                collect_effect_escape_info(
                    a,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
            }
        }
        FrontendExpr::RecordMake { fields } => {
            for (_, value) in fields {
                collect_effect_escape_info(
                    value,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
            }
        }
        FrontendExpr::RecordGet { record, .. } => {
            collect_effect_escape_info(
                record,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
        }
        FrontendExpr::RecordSet { record, value, .. } => {
            collect_effect_escape_info(
                record,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            collect_effect_escape_info(
                value,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
        }
        FrontendExpr::MakeCon { fields, .. } => {
            for f in fields {
                collect_effect_escape_info(
                    f,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
            }
        }
        FrontendExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            collect_effect_escape_info(
                scrutinee,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            for alt in alts {
                let mut added = Vec::new();
                for b in &alt.bindings {
                    if shadowed.insert(b.clone()) {
                        added.push(b.clone());
                    }
                }
                collect_effect_escape_info(
                    &alt.body,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
                for b in added {
                    shadowed.remove(&b);
                }
            }
            if let Some(d) = default {
                collect_effect_escape_info(
                    d,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
            }
        }
        FrontendExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_effect_escape_info(
                cond,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            collect_effect_escape_info(
                then_br,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            collect_effect_escape_info(
                else_br,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
        }
        FrontendExpr::App { func, args, .. } => {
            if defined_funcs.contains(func) {
                refs.insert(func.clone());
            }
            for a in args {
                collect_effect_escape_info(
                    a,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
            }
        }
        FrontendExpr::Closure { func, captures } => {
            if defined_funcs.contains(func) {
                refs.insert(func.clone());
                escaped.insert(func.clone());
            }
            for c in captures {
                collect_effect_escape_info(
                    c,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
            }
        }
        FrontendExpr::CallClosure { closure, args, .. } => {
            collect_effect_escape_info(
                closure,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            for a in args {
                collect_effect_escape_info(
                    a,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
            }
        }
        FrontendExpr::HostCall { args, .. } => {
            for a in args {
                collect_effect_escape_info(
                    a,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
            }
        }
        FrontendExpr::Perform { op, args, .. } => {
            if !caught.contains(op) {
                uncaught.insert(op.clone());
            }
            for a in args {
                collect_effect_escape_info(
                    a,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
            }
        }
        FrontendExpr::Handle {
            body,
            handlers,
            ret,
        } => {
            let mut newly_caught = Vec::new();
            for h in handlers {
                if caught.insert(h.op.clone()) {
                    newly_caught.push(h.op.clone());
                }
            }
            collect_effect_escape_info(
                body,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            for op in newly_caught {
                caught.remove(&op);
            }
            for h in handlers {
                let mut added = Vec::new();
                for p in &h.params {
                    if shadowed.insert(p.clone()) {
                        added.push(p.clone());
                    }
                }
                collect_effect_escape_info(
                    &h.body,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
                for p in added {
                    shadowed.remove(&p);
                }
            }
            if let Some((v, rb)) = ret {
                let newly_shadowed = shadowed.insert(v.clone());
                collect_effect_escape_info(
                    rb,
                    defined_funcs,
                    caught,
                    shadowed,
                    uncaught,
                    refs,
                    escaped,
                );
                if newly_shadowed {
                    shadowed.remove(v);
                }
            }
        }
        FrontendExpr::While { cond, body } => {
            collect_effect_escape_info(
                cond,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            collect_effect_escape_info(
                body,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
        }
        FrontendExpr::TryCatch {
            body,
            catch_var,
            handler,
        } => {
            collect_effect_escape_info(
                body,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            let newly_shadowed = shadowed.insert(catch_var.clone());
            collect_effect_escape_info(
                handler,
                defined_funcs,
                caught,
                shadowed,
                uncaught,
                refs,
                escaped,
            );
            if newly_shadowed {
                shadowed.remove(catch_var);
            }
        }
    }
}

fn demote_handlers_in_expr(expr: &mut FrontendExpr, escaped_ops: &BTreeSet<String>) {
    visit_frontend_expr_mut(expr, &mut |expr| {
        if let FrontendExpr::Handle { handlers, .. } = expr {
            for h in handlers {
                if h.kind == HandlerKind::TailResumptive && escaped_ops.contains(&h.op) {
                    h.kind = HandlerKind::GeneralCont;
                }
            }
        }
    });
}

/// Adds `base` to the origins of the thunks in `expr`, whose table follows `base` others.
pub(crate) fn shift_origins(expr: &mut FrontendExpr, base: u32) {
    visit_frontend_expr_mut(expr, &mut |expr| {
        let modes: Vec<&mut CycleMode> = match expr {
            FrontendExpr::LetThunk { cycle_mode, .. } => vec![cycle_mode],
            FrontendExpr::LetRec { bindings, .. } => {
                bindings.iter_mut().map(|b| &mut b.cycle_mode).collect()
            }
            _ => return,
        };
        for mode in modes {
            if let CycleMode::BlackholeAt(origin) = mode {
                *origin += base;
            }
        }
    });
}
