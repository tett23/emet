//! Iterative CEK / trampolined evaluator for Emet core.
//!
//! Implements:
//! - Left-to-right strict argument evaluation (`&&` and `||` short-circuiting)
//! - `where` 0-argument lazy memoization and explicit `lazy` call-by-need thunks
//! - Immediate cycle detection (`E04102`)
//! - Mutual tail-call optimization (constant non-tail frame depth, `I3`)
//! - Deterministic step limit (`E04100`) and non-tail depth limit (`E04101`)

mod classes;
mod comparison;
mod integers;
mod liveness;
mod name;
mod names;
mod typeclassopedia;
mod unit;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, ThreadId};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::effects::{BUILTIN_HOST_OPS, BUILTIN_TEST_OPS, is_protected_host_effect};
pub use crate::effects::{HandlerKind, classify_handler_clause};
use crate::embed::{HostCallContext, HostFnCallback, HostModuleSpec};
use crate::fixed_int::FixedTy;
use crate::floating::{self, Floating};
pub use crate::floating::{DoubleBits, FloatBits};
use crate::instances::Evidence;
use crate::numeric::{
    BigInt, BigNat, BigRat, NumericError, NumericValue, RatLimit, Unmetered, WorkMeter,
};
use crate::packed::builtins::{
    append_bytes, append_text, dispatch_packed_builtin, is_evaluator_builtin, read_bytes,
    read_text, show_bytes, show_text,
};
use crate::packed::{ByteSlice, TextSlice};

mod packed_values;
use crate::profiler::{EvalProfile, ProfileTimer};
use crate::ratio::{RatFunction, RatResult};
use crate::syntax::{
    BinOp, CtorKind, DataCtor, Decl, EqBody, Expr, FloatWidth, FunEq, GuardCond, ImportTarget,
    Module, Pattern, Spanned, TypeExpr, TypeParam, VisibilitySpec, WhereItem, parse_module,
};
use crate::testing::sandbox::{DeterministicSandbox, TestRng};
use crate::type_table::{TypeId, TypeTable};
use crate::typesys::numbers::fixed_host_result;
use crate::typesys::{ResolvedClassSites, Ty, check_module_for_lowering, concretize_type};
use comparison::{CompareOp, PLANNED, Planned, ProgramComparison, compare_vals, merge_sort};
use name::Name;
use unit::std_haskell_failure;
pub(crate) use unit::{
    EvalUnit, HaskellName, clear_unit_program, eval_unit_doctest, eval_unit_test_tree,
    invoke_unit_callable, invoke_unit_test_tree, take_haskell_failure,
};

/// Default deterministic evaluation step budget.
pub const DEFAULT_STEP_LIMIT: u64 = 100_000_000;
/// Default maximum non-tail call depth before halting with `E04101`.
pub const DEFAULT_MAX_NON_TAIL_DEPTH: usize = 10_000;

/// Runtime checking mode for `assume p in e` expressions (ADR 0003 A3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssumeMode {
    /// Evaluate `p` at runtime and halt with `E04106` if `p` evaluates to `False`.
    #[default]
    Check,
    /// Trust static verification and erase the runtime `p` check.
    Trust,
}

/// Configuration for [`eval_function`] and [`compile_and_eval`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalConfig {
    pub step_limit: u64,
    pub max_non_tail_depth: usize,
    pub record_trace: bool,
    pub assume_mode: AssumeMode,
    pub seed: u64,
    pub max_return_spread: Option<u64>,
    pub allowed_effects: Option<BTreeSet<String>>,
    pub closure_only: bool,
    pub enable_profiling: bool,
}

impl Default for EvalConfig {
    fn default() -> Self {
        Self {
            step_limit: DEFAULT_STEP_LIMIT,
            max_non_tail_depth: DEFAULT_MAX_NON_TAIL_DEPTH,
            record_trace: false,
            assume_mode: AssumeMode::Check,
            seed: 1,
            max_return_spread: None,
            allowed_effects: None,
            closure_only: false,
            enable_profiling: false,
        }
    }
}

/// Execution telemetry recorded by the CEK evaluator.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EvalStats {
    pub steps: u64,
    pub tail_calls: u64,
    pub max_non_tail_depth: usize,
    pub trace: Vec<String>,
    pub profile: Option<EvalProfile>,
    pub live_heap_cells: usize,
}

/// Forced public runtime value returned by evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    ByteString(Vec<u8>),
    Text(String),
    Unit,
    Bool(bool),
    Nat(BigNat),
    Int(BigInt),
    Rat(BigRat),
    Float(FloatBits),
    Double(DoubleBits),
    Char(char),
    String(String),
    Symbol(String),
    Tuple(Vec<Value>),
    List(Vec<Value>),
    Data {
        type_name: String,
        ctor_name: String,
        type_module: Option<String>,
        fields: Vec<Value>,
        field_names: Option<Vec<String>>,
    },
    Function(String),
    HostOpaque {
        type_tag: String,
        handle: u64,
    },
}

/// Result of successful evaluation together with execution statistics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalResult {
    pub value: Value,
    pub stats: EvalStats,
}

/// Evaluation result paired with an optional structured host exit code (`Exit.exitWith`, ADR 0022).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalOutcome {
    pub result: EvalResult,
    pub exit_code: Option<i64>,
}

/// Rendered REPL evaluation result paired with an optional structured exit code (ADR 0022).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplEvalResult {
    pub rendered: String,
    pub exit_code: Option<i64>,
    pub stats: EvalStats,
}

/// Resolved `import` entry attached to an [`ImportedEvalModule`] (ADR 0035).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEvalImport {
    pub target_key: String,
    pub items: crate::syntax::ImportItems,
    /// Whether `alias::name` can name the module. A relative import gives it no alias.
    pub qualified: bool,
}

/// Prepared imported module unit for multi-module evaluation (ADR 0022).
#[derive(Debug, Clone)]
pub struct ImportedEvalModule {
    pub module_key: String,
    pub aliases: Vec<String>,
    pub module: Module,
    pub import_all: bool,
    pub import_named: Option<Vec<String>>,
    pub export_unqualified: bool,
    pub resolved_imports: Vec<ResolvedEvalImport>,
}

/// The elements of a tuple, a constructor or a partial application. Copying a
/// value shares them (Emet ADR 0165). `None` when there is no element.
#[derive(Debug, Clone, Default)]
struct Fields(Option<Rc<Vec<RuntimeVal>>>);

/// Builds [`Fields`] with the syntax of `vec!`.
macro_rules! fields {
    ($($t:tt)*) => { $crate::eval::Fields::from(vec![$($t)*]) };
}
use fields;

impl Fields {
    /// Moves the elements out when this is the only reference, and copies one
    /// level when they are shared.
    fn into_vec(mut self) -> Vec<RuntimeVal> {
        self.0.take().map_or_else(Vec::new, Rc::unwrap_or_clone)
    }
}

impl From<Vec<RuntimeVal>> for Fields {
    fn from(elems: Vec<RuntimeVal>) -> Self {
        Self((!elems.is_empty()).then(|| Rc::new(elems)))
    }
}

impl FromIterator<RuntimeVal> for Fields {
    fn from_iter<I: IntoIterator<Item = RuntimeVal>>(iter: I) -> Self {
        iter.into_iter().collect::<Vec<_>>().into()
    }
}

impl std::ops::Deref for Fields {
    type Target = Vec<RuntimeVal>;

    fn deref(&self) -> &Self::Target {
        const EMPTY: &Vec<RuntimeVal> = &Vec::new();
        self.0.as_deref().unwrap_or(EMPTY)
    }
}

/// Changing shared elements copies one level first.
impl std::ops::DerefMut for Fields {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Rc::make_mut(self.0.get_or_insert_default())
    }
}

impl IntoIterator for Fields {
    type Item = RuntimeVal;
    type IntoIter = std::vec::IntoIter<RuntimeVal>;

    fn into_iter(self) -> Self::IntoIter {
        self.into_vec().into_iter()
    }
}

impl<'a> IntoIterator for &'a Fields {
    type Item = &'a RuntimeVal;
    type IntoIter = std::slice::Iter<'a, RuntimeVal>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

thread_local! {
    /// The values that wait to be dropped, or `None` when no drop runs.
    static DROPPING: RefCell<Option<Vec<RuntimeVal>>> = const { RefCell::new(None) };
}

/// Drops the elements in a loop, so that the depth of a value does not use the
/// stack (Emet ADR 0165). Elements reached inside the loop, also through a list
/// or a thunk, join the waiting values of the outermost drop.
impl Drop for Fields {
    fn drop(&mut self) {
        let Some(mut elems) = self.0.take().and_then(Rc::into_inner) else {
            return;
        };
        if elems.iter().all(RuntimeVal::is_leaf) {
            return;
        }
        // Where the thread ends and `DROPPING` is gone, the elements drop here.
        let outermost = DROPPING.try_with(|waiting| match &mut *waiting.borrow_mut() {
            Some(waiting) => {
                waiting.append(&mut elems);
                false
            }
            none => {
                *none = Some(std::mem::take(&mut elems));
                true
            }
        });
        if outermost != Ok(true) {
            return;
        }
        while let Some(val) = DROPPING.with_borrow_mut(|w| w.as_mut().and_then(Vec::pop)) {
            drop(val);
        }
        DROPPING.set(None);
    }
}

impl RuntimeVal {
    /// Whether the value holds no other value.
    fn is_leaf(&self) -> bool {
        matches!(
            self,
            Self::Unit
                | Self::Bool(_)
                | Self::Nat(_)
                | Self::Int(_)
                | Self::Rat(_)
                | Self::Floating(_)
                | Self::Char(_)
                | Self::String(_)
                | Self::Symbol(_)
        )
    }
}

#[derive(Debug, Clone)]
enum RuntimeVal {
    Unit,
    Bool(bool),
    Nat(BigNat),
    Int(BigInt),
    Rat(BigRat),
    Floating(Floating),
    Char(char),
    String(String),
    Symbol(String),
    Tuple(Fields),
    List(Rc<ListCell>),
    Bytes(ByteSlice),
    ByteString(ByteSlice),
    Text(TextSlice),
    MapTree(Rc<crate::containers::AvlMapNode<RuntimeVal, RuntimeVal>>),
    SetTree(Rc<crate::containers::AvlSetNode<RuntimeVal>>),
    IntMapTree(Rc<crate::containers::AvlMapNode<i64, RuntimeVal>>),
    IntSetTree(Rc<crate::containers::AvlSetNode<i64>>),
    SeqTree(Rc<crate::containers::AvlSeqNode<RuntimeVal>>),
    GraphVal(Rc<crate::containers::GraphData>),
    ArrayVal(Rc<ArrayData>),
    DenseArrayVal(Rc<[RuntimeVal]>),
    MutRefVal(Rc<std::cell::RefCell<RuntimeVal>>),
    MutArrayVal(Rc<std::cell::RefCell<MutArrayData>>),
    Data {
        type_name: Name,
        ctor_name: Name,
        type_module: Option<Name>,
        fields: Fields,
        field_names: Option<Rc<Vec<String>>>,
        test_registration: Option<Rc<ByteRange>>,
    },
    PartialFn {
        fn_def: Rc<FnDef>,
        defining: Option<Env>,
        args: Fields,
    },
    PartialCtor {
        type_name: Name,
        ctor_name: Name,
        type_module: Option<Name>,
        arity: usize,
        field_names: Option<Rc<Vec<String>>>,
        args: Fields,
    },
    PartialClassMethod {
        name: Name,
        arity: usize,
        args: Fields,
    },
    BuiltinFn {
        name: Name,
        arity: usize,
        args: Fields,
    },
    Continuation(Rc<CapturedCont>),
    Thunk(ResolvedThunk),
    HostOpaque {
        type_tag: String,
        handle: u64,
    },
}

#[derive(Debug, Clone)]
struct EvalExprRef(Rc<EvalExpr>);

impl std::ops::Deref for EvalExprRef {
    type Target = EvalExpr;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl EvalExprRef {
    #[inline]
    fn new(expr: EvalExpr) -> Self {
        Self(Rc::new(expr))
    }
}

#[derive(Debug, Clone)]
enum EvalGlobalTarget {
    Unresolved,
    FnIdx(usize),
    ClassMethod {
        name: Rc<str>,
        idx: usize,
    },
    Builtin {
        canonical: Name,
        arity: usize,
    },
    HostFnIdx(usize),
    /// A name that the module of an [`EvalUnit`] cannot use (Emet ADR 0145).
    Missing,
}

#[derive(Debug, Clone)]
enum EvalQualifiedTarget {
    Builtin {
        canonical: Name,
        arity: usize,
    },
    Fallback {
        mod_full: Rc<str>,
        mod_prev: Option<Rc<str>>,
        mod_first: Rc<str>,
        sym: Rc<str>,
        joined_dot: Rc<str>,
    },
}

#[derive(Debug, Clone)]
enum EvalExpr {
    Unit,
    Bool(bool),
    Nat(BigNat),
    Rat(BigRat),
    Floating(Floating),
    Char(char),
    String(String),
    Symbol(String),
    Var {
        name: Rc<str>,
        is_local: bool,
        in_captured_module: bool,
        global_target: EvalGlobalTarget,
    },
    Qualified(EvalQualifiedTarget),
    /// A standard method selected at run time from the evidence of the
    /// enclosing constrained function (Emet ADR 0054).
    EvidenceMethod {
        canonical: Name,
        params: Rc<[(String, TypeId)]>,
        fallback: EvalExprRef,
    },
    /// A reference to a constrained function together with the types its
    /// type variables were instantiated with (Emet ADR 0054).
    EvidenceFn(Rc<classes::FunctionRef>),
    /// An operator or a builtin that may compare by a written instance (Emet ADR 0152).
    Comparison(Rc<classes::ComparisonRef>),
    /// A builtin that joins values, by the plan for their type or, when the type needs none,
    /// by the expression.
    Joined(Rc<classes::ComparisonRef>, EvalExprRef),
    /// A method of a class that a program declares, with the types that the type checker
    /// resolved for the class (Emet ADR 0155).
    DeclaredMethod(Rc<classes::MethodRef>),
    Con(Rc<str>),
    Tuple(Rc<[EvalExprRef]>),
    List(Rc<[EvalExprRef]>),
    Record {
        name: Rc<str>,
        fields: Rc<[(Rc<str>, EvalExprRef)]>,
    },
    AnonRecord {
        fields: Rc<[(Rc<str>, EvalExprRef)]>,
    },
    RecordUpdate {
        base: EvalExprRef,
        ops: Rc<[(Rc<str>, bool, EvalExprRef)]>,
    },
    FieldAccess {
        target: EvalExprRef,
        field: Rc<str>,
    },
    FieldChain {
        root_var: Rc<str>,
        root_is_local: bool,
        in_captured_module: bool,
        target: EvalExprRef,
        field: Rc<str>,
        mod_key: Rc<str>,
        fallback_mod_key: Option<Rc<str>>,
        sym: Rc<str>,
    },
    Neg(EvalExprRef),
    Lazy(EvalExprRef),
    App {
        head: EvalExprRef,
        args: Rc<[EvalExprRef]>,
        range: ByteRange,
    },
    BinOp {
        op: BinOp,
        lhs: EvalExprRef,
        rhs: EvalExprRef,
        /// The type of the result of an arithmetic operator (Emet ADR 0144).
        ty: Option<integers::NumberTy>,
    },
    /// The value of the expression, which has to fit in the type (Emet ADR 0144).
    InRange {
        value: EvalExprRef,
        ty: integers::NumberTy,
    },
    /// The value of the expression, as a `Rat` when `when` applies (Emet ADR 0186).
    ToRat {
        value: EvalExprRef,
        when: integers::ToRat,
    },
    /// A numeric literal whose type is a type variable (Emet ADR 0146).
    OpenLiteral {
        ty: integers::NumberTy,
        float: Floating,
        double: Floating,
        /// The value for another type.
        exact: EvalExprRef,
    },
    /// A method whose result depends on the range of a type that is known at run time
    /// (Emet ADR 0144).
    NumberMethod {
        canonical: Name,
        arity: usize,
        ty: integers::NumberTy,
        fallback: EvalExprRef,
    },
    /// A reference to a local function together with the types of its type variables
    /// (Emet ADR 0144).
    LocalEvidence {
        function: EvalExprRef,
        types: Rc<classes::PassedTypes>,
    },
    ShortCircuit {
        is_or: bool,
        lhs: EvalExprRef,
        rhs: EvalExprRef,
    },
    Ternary {
        cond: EvalExprRef,
        then_br: EvalExprRef,
        else_br: EvalExprRef,
    },
    Case {
        scrutinee: EvalExprRef,
        branches: Rc<[EvalCaseBranch]>,
    },
    Assume {
        cond: EvalExprRef,
        body: EvalExprRef,
    },
    Perform {
        effect: Option<Rc<str>>,
        op: Rc<str>,
        args: Rc<[EvalExprRef]>,
    },
    Handle {
        body: EvalExprRef,
        return_clause: Option<Rc<EvalReturnClause>>,
        op_clauses: Rc<[EvalHandlerOp]>,
        too_many_returns: bool,
    },
    Resume,
    /// A lambda, an unnamed function of one equation whose value captures the
    /// environment where the lambda is evaluated (Emet ADR 0079).
    Lambda(Rc<FnDef>),
}

#[derive(Debug, Clone)]
enum EvalPattern {
    Wildcard,
    Var(Rc<str>),
    Lazy(Box<EvalPattern>),
    Unit,
    Bool(bool),
    Nat {
        nat: BigNat,
        as_int: BigInt,
    },
    NegNat(BigInt),
    Rat(BigRat),
    NegRat(BigRat),
    Char(char),
    String(String),
    Symbol(String),
    Tuple(Box<[EvalPattern]>),
    List(Box<[EvalPattern]>),
    Cons(Box<EvalPattern>, Box<EvalPattern>),
    Con {
        name: Rc<str>,
        args: Box<[EvalPattern]>,
    },
    Record {
        name: Rc<str>,
        fields: Box<[(Rc<str>, EvalPattern)]>,
    },
    Or(Box<[EvalPattern]>),
    AnonRecord {
        fields: Box<[(Rc<str>, EvalPattern)]>,
        rest: Option<Rc<str>>,
    },
}

#[derive(Debug, Clone)]
enum EvalGuardCond {
    Otherwise,
    Expr(EvalExprRef),
}

#[derive(Debug, Clone)]
struct EvalGuardBranch {
    cond: EvalGuardCond,
    body: EvalExprRef,
}

#[derive(Debug, Clone)]
enum EvalEqBody {
    Simple(EvalExprRef),
    Guarded(Rc<[EvalGuardBranch]>),
}

#[derive(Debug, Clone)]
struct EvalCaseBranch {
    pat: EvalPattern,
    binding_hint: usize,
    body: EvalEqBody,
}

#[derive(Debug, Clone)]
struct EvalReturnClause {
    pat: EvalPattern,
    binding_hint: usize,
    body: EvalExprRef,
}

#[derive(Debug, Clone)]
struct EvalHandlerOp {
    effect: Option<Rc<str>>,
    is_host_effect: bool,
    op: Rc<str>,
    params: Rc<[EvalPattern]>,
    kind: HandlerKind,
    body: EvalExprRef,
    tail_resume_arg: Option<EvalExprRef>,
}

impl EvalHandlerOp {
    fn matches_op(&self, effect: Option<&str>, op: &str) -> bool {
        self.op.as_ref() == op
            && match (effect, self.effect.as_deref()) {
                (Some(e1), Some(e2)) => e1 == e2,
                (None, _) | (_, None) => true,
            }
    }
}

#[derive(Debug, Clone)]
struct EvalWhereThunkSpec {
    name: String,
    trace_name: Rc<str>,
    expr: EvalExprRef,
    type_hint: Option<TypeHint>,
    /// The source expression and type annotation, kept so that freezing can
    /// copy an unevaluated binding (Emet ADR 0082).
    raw_expr: Rc<Spanned<Expr>>,
    raw_type: Option<TypeExpr>,
}

#[derive(Debug, Clone)]
struct EvalWhereFnSpec {
    name: String,
    fn_def_template: Rc<FnDef>,
}

#[derive(Debug, Clone)]
struct EvalWhereTemplate {
    thunks: Vec<EvalWhereThunkSpec>,
    fns: Vec<EvalWhereFnSpec>,
}

#[derive(Debug, Clone)]
struct EvalFunEq {
    params: Rc<[EvalPattern]>,
    binding_hint: usize,
    body: EvalEqBody,
    where_template: Option<Rc<EvalWhereTemplate>>,
}

#[derive(Debug, Clone)]
struct HandlerFrame {
    return_clause: Option<Rc<EvalReturnClause>>,
    op_clauses: Rc<[EvalHandlerOp]>,
    env: Env,
}

impl HandlerFrame {
    fn matches_op(&self, effect: Option<&str>, op: &str) -> bool {
        self.op_clauses.iter().any(|oc| oc.matches_op(effect, op))
    }
}

/// The type that a call has to give. Every call of a function shares it.
type TypeHint = Rc<HintedType>;

#[derive(Debug)]
struct HintedType {
    head: String,
    ty: TypeExpr,
}

#[derive(Debug, Clone)]
struct CapturedCont {
    handler: HandlerFrame,
    handle_tail: bool,
    frames: Vec<Frame>,
    call_return_count: usize,
    hints: Vec<TypeHint>,
}

#[derive(Debug, Clone)]
enum ListCellInner {
    Nil,
    Cons(RuntimeVal, Rc<ListCell>),
    Append(Rc<ListCell>, Rc<ListCell>),
    /// The rest of a list kept as an explicit `lazy` thunk, as in the tail
    /// of `1 : lazy xs` (Emet ADR 0134). Its value is a `RuntimeVal::List`.
    Lazy(ResolvedThunk),
}

#[derive(Debug, Clone)]
struct ListCell(ListCellInner);

impl ListCell {
    #[inline]
    fn nil() -> Self {
        Self(ListCellInner::Nil)
    }

    #[inline]
    fn cons(head: RuntimeVal, tail: Rc<Self>) -> Self {
        Self(ListCellInner::Cons(head, tail))
    }

    #[inline]
    fn append(left: Rc<Self>, right: Rc<Self>) -> Self {
        Self(ListCellInner::Append(left, right))
    }

    /// A list whose cells are produced by an explicit `lazy` thunk
    /// (Emet ADR 0134).
    fn lazy(thunk: ResolvedThunk) -> Self {
        note_lazy_value_stored();
        Self(ListCellInner::Lazy(thunk))
    }
}

thread_local! {
    /// Set once a `lazy` thunk is put in a field, an argument, or the tail
    /// of a list on this thread, so that the other programs skip the retry
    /// bookkeeping of builtins (Emet ADR 0134).
    static LAZY_VALUES_STORED: Cell<bool> = const { Cell::new(false) };
    /// The first pending thunk that an operation outside the machine
    /// reached. The machine forces it and runs the operation again
    /// (Emet ADR 0134).
    static PENDING_THUNK: RefCell<Option<ResolvedThunk>> = const { RefCell::new(None) };
}

fn note_lazy_value_stored() {
    LAZY_VALUES_STORED.with(|stored| stored.set(true));
}

fn lazy_values_stored() -> bool {
    LAZY_VALUES_STORED.with(Cell::get)
}

fn note_pending_thunk(thunk: ResolvedThunk) {
    PENDING_THUNK.with(|pending| {
        let mut pending = pending.borrow_mut();
        if pending.is_none() {
            *pending = Some(thunk);
        }
    });
}

fn has_pending_thunk() -> bool {
    PENDING_THUNK.with(|pending| pending.borrow().is_some())
}

fn take_pending_thunk() -> Option<ResolvedThunk> {
    PENDING_THUNK.with(|pending| pending.borrow_mut().take())
}

/// Resolves the cells of a `lazy` list tail. Returns the thunk when it has
/// not been evaluated yet.
fn resolve_lazy_list(thunk: &ResolvedThunk) -> Result<Rc<ListCell>, ResolvedThunk> {
    match thunk.map_done(Clone::clone) {
        Some(RuntimeVal::List(cell)) => Ok(cell),
        // The type checker gives a `lazy` list tail a list type, so another
        // value cannot be written; an empty list keeps the walk total.
        Some(_) => Ok(Rc::new(ListCell::nil())),
        None => Err(thunk.clone()),
    }
}

impl Drop for ListCell {
    fn drop(&mut self) {
        if matches!(self.0, ListCellInner::Nil) {
            return;
        }
        let mut stack = Vec::new();
        let mut current = std::mem::replace(&mut self.0, ListCellInner::Nil);
        loop {
            match current {
                ListCellInner::Nil => {}
                ListCellInner::Cons(_head, tail) => {
                    stack.push(tail);
                }
                ListCellInner::Append(left, right) => {
                    stack.push(right);
                    stack.push(left);
                }
                ListCellInner::Lazy(thunk) => {
                    // Take the evaluated rest out of a thunk that only this
                    // cell holds, so that a long stream is dropped in this
                    // loop instead of by recursion (Emet ADR 0134).
                    if let Some(rest) = thunk.take_unique_list() {
                        stack.push(rest);
                    }
                }
            }
            loop {
                match stack.pop() {
                    Some(rc) => {
                        if let Ok(mut cell) = Rc::try_unwrap(rc) {
                            current = std::mem::replace(&mut cell.0, ListCellInner::Nil);
                            break;
                        }
                    }
                    None => return,
                }
            }
        }
    }
}

/// State of a memo cell (Emet ADR 0081).
///
/// `Busy` keeps the spec so that a cell whose writer frame was dropped by a
/// handler (its guard is gone) can be evaluated again from the start.
#[derive(Debug)]
enum ThunkState<P> {
    Pending(P),
    Busy {
        spec: P,
        owner: ThreadId,
        guard: std::sync::Weak<ForceGuard>,
    },
    Done(RuntimeVal),
}

#[derive(Debug)]
struct MemoCellInner<P> {
    state: Mutex<ThunkState<P>>,
    ready: Condvar,
}

type MemoCell<P> = Arc<MemoCellInner<P>>;

impl<P> MemoCellInner<P> {
    // The evaluator still runs on one thread and `P` and `RuntimeVal` hold
    // `Rc`, so the cell is not `Send`; Emet ADR 0081 puts the cell in `Arc`
    // with a `Mutex` and `Condvar` now so that a later ADR that runs the
    // evaluator on several threads does not have to rebuild it.
    #[allow(clippy::arc_with_non_send_sync)]
    fn new_cell(state: ThunkState<P>) -> MemoCell<P> {
        Arc::new(Self {
            state: Mutex::new(state),
            ready: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, ThunkState<P>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Clones the value of a `Done` cell. The lock is released before the
    /// caller looks into the value, because the value may refer to this cell.
    fn done_value(&self) -> Option<RuntimeVal> {
        match &*self.lock() {
            ThunkState::Done(val) => Some(val.clone()),
            ThunkState::Pending(_) | ThunkState::Busy { .. } => None,
        }
    }

    fn complete(&self, val: RuntimeVal) {
        let old = std::mem::replace(&mut *self.lock(), ThunkState::Done(val));
        self.ready.notify_all();
        // The previous state (an earlier `Done` value of a multi-shot resume)
        // may own guards of this cell, so it is dropped after the lock.
        drop(old);
    }

    fn wake(&self) {
        drop(self.lock());
        self.ready.notify_all();
    }
}

/// Whether the guard of a `Busy` cell is alive. `strong_count` is used
/// instead of `upgrade` so that checking never makes this thread drop the
/// last strong reference (and run `ForceGuard::drop`) while it holds the lock.
fn guard_alive(guard: &std::sync::Weak<ForceGuard>) -> bool {
    guard.strong_count() > 0
}

/// Kept by `Frame::ForceThunk` while a memo cell is being evaluated. When the
/// last frame holding it is dropped (the value was written, or a handler
/// dropped the continuation), the cell's waiters are woken (Emet ADR 0081).
#[derive(Debug)]
struct ForceGuard {
    cell: ThunkUpdate,
    /// The machine that evaluates the cell (Emet ADR 0190).
    machine: u64,
}

impl Drop for ForceGuard {
    fn drop(&mut self) {
        self.cell.wake();
    }
}

/// Spec of a `lazy` memo cell. `Knot` is the feedback cell of a typeclass
/// fixpoint (`loop`, `mfix`): it has no expression to evaluate, and only the
/// typeclass continuation writes it, so requesting it before it is written is
/// always `E04102`.
#[derive(Debug)]
enum LazySpec {
    Expr(LazyExpr),
    Knot,
    /// A top-level 0-arity binding evaluated once per run (Emet ADR 0134).
    Caf(Rc<FnDef>),
}

#[derive(Debug)]
struct LazyExpr {
    expr: EvalExprRef,
    env: Env,
}

#[derive(Debug, Clone)]
enum ResolvedThunk {
    Lazy(MemoCell<LazySpec>),
    Local {
        cell: MemoCell<EvalWhereThunkSpec>,
        defining: Env,
    },
}

#[derive(Debug, Clone)]
enum ThunkUpdate {
    Lazy(MemoCell<LazySpec>),
    Local(MemoCell<EvalWhereThunkSpec>),
}

enum ThunkBody {
    Expr { expr: EvalExprRef, env: Env },
    Caf(Rc<FnDef>),
}

struct ThunkCode {
    body: ThunkBody,
    trace_name: Option<Rc<str>>,
    type_hint: Option<TypeHint>,
}

struct ThunkEval {
    code: ThunkCode,
    update: ThunkUpdate,
    guard: Arc<ForceGuard>,
}

/// Result of requesting a memo cell (Emet ADR 0081, steps 1 to 3).
enum ThunkStart {
    Done(RuntimeVal),
    /// The cell is being evaluated; the binding it belongs to, when known.
    Cycle(Option<CycleSite>),
    /// A frame that evaluates the cell is left. It may be one that nothing can resume (Emet ADR
    /// 0190).
    Busy(BusyCell),
    Eval(ThunkEval),
}

/// A request for a cell that is marked as being evaluated.
struct BusyRequest {
    thunk: ResolvedThunk,
    cell: BusyCell,
    tail: bool,
}

/// A cell that is marked as being evaluated.
struct BusyCell {
    guard: std::sync::Weak<ForceGuard>,
    site: Option<CycleSite>,
}

/// The binding of a cell found in a cycle: its name and the source range of
/// its right-hand side (Emet ADR 0135).
struct CycleSite {
    name: String,
    range: ByteRange,
}

impl CycleSite {
    fn of_where(spec: &EvalWhereThunkSpec) -> Self {
        Self {
            name: spec.name.clone(),
            range: spec.raw_expr.span,
        }
    }

    fn of_caf(fn_def: &FnDef) -> Option<Self> {
        let range = match &fn_def.raw_equations.first()?.body {
            EqBody::Simple(expr) => expr.span,
            EqBody::Guarded(branches) => branches.first()?.span,
            EqBody::With { scrutinee, .. } => scrutinee.span,
        };
        Some(Self {
            name: fn_def.name.clone(),
            range,
        })
    }
}

impl ResolvedThunk {
    fn lazy(expr: EvalExprRef, env: Env) -> Self {
        Self::Lazy(MemoCellInner::new_cell(ThunkState::Pending(
            LazySpec::Expr(LazyExpr { expr, env }),
        )))
    }

    /// Requests the value for `machine`. A cell whose guard is `abandoned` starts again.
    fn start(&self, machine: u64, abandoned: Option<&std::sync::Weak<ForceGuard>>) -> ThunkStart {
        /// Judges a request in the order of Emet ADR 0081 while holding the
        /// cell's lock. `eval` returns `None` for a spec that cannot be
        /// evaluated (a typeclass knot), which is a cycle.
        // `ForceGuard` holds the cell, whose spec holds `Rc`; see
        // `MemoCellInner::new_cell`.
        #[allow(clippy::arc_with_non_send_sync)]
        fn start_cell<P>(
            cell: &MemoCell<P>,
            update: ThunkUpdate,
            machine: u64,
            abandoned: Option<&std::sync::Weak<ForceGuard>>,
            eval: impl FnOnce(&P) -> Option<ThunkCode>,
            site: impl Fn(&P) -> Option<CycleSite>,
        ) -> ThunkStart {
            let me = thread::current().id();
            let mut state = cell.lock();
            loop {
                match &*state {
                    ThunkState::Done(val) => return ThunkStart::Done(val.clone()),
                    ThunkState::Busy { owner, guard, spec }
                        if guard_alive(guard)
                            && !abandoned.is_some_and(|known| known.ptr_eq(guard)) =>
                    {
                        if *owner == me {
                            return ThunkStart::Busy(BusyCell {
                                guard: guard.clone(),
                                site: site(spec),
                            });
                        }
                        // Step 4: another thread owns the evaluation, so wait
                        // until it writes the value or drops its guard, then
                        // judge again. The cells hold `Rc` and are not `Send`
                        // yet, so no other thread can reach this branch; the
                        // wait-chain check on `WaitGraph` is left to the ADR
                        // that runs the evaluator on several threads.
                        state = cell
                            .ready
                            .wait(state)
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                    ThunkState::Pending(spec) | ThunkState::Busy { spec, .. } => {
                        let Some(code) = eval(spec) else {
                            return ThunkStart::Cycle(None);
                        };
                        let guard = Arc::new(ForceGuard {
                            cell: update.clone(),
                            machine,
                        });
                        let weak = Arc::downgrade(&guard);
                        let previous =
                            std::mem::replace(&mut *state, ThunkState::Done(RuntimeVal::Unit));
                        let (ThunkState::Pending(spec) | ThunkState::Busy { spec, .. }) = previous
                        else {
                            unreachable!("the state was matched as Pending or Busy above");
                        };
                        *state = ThunkState::Busy {
                            spec,
                            owner: me,
                            guard: weak,
                        };
                        return ThunkStart::Eval(ThunkEval {
                            code,
                            update,
                            guard,
                        });
                    }
                }
            }
        }

        match self {
            Self::Lazy(cell) => start_cell(
                cell,
                ThunkUpdate::Lazy(Arc::clone(cell)),
                machine,
                abandoned,
                |spec| match spec {
                    LazySpec::Expr(lazy) => Some(ThunkCode {
                        body: ThunkBody::Expr {
                            expr: lazy.expr.clone(),
                            env: lazy.env.clone(),
                        },
                        trace_name: None,
                        type_hint: None,
                    }),
                    LazySpec::Caf(fn_def) => Some(ThunkCode {
                        body: ThunkBody::Caf(Rc::clone(fn_def)),
                        trace_name: None,
                        type_hint: None,
                    }),
                    LazySpec::Knot => None,
                },
                |spec| match spec {
                    LazySpec::Caf(fn_def) => CycleSite::of_caf(fn_def),
                    LazySpec::Expr(_) | LazySpec::Knot => None,
                },
            ),
            Self::Local { cell, defining } => start_cell(
                cell,
                ThunkUpdate::Local(Arc::clone(cell)),
                machine,
                abandoned,
                |spec| {
                    Some(ThunkCode {
                        body: ThunkBody::Expr {
                            expr: spec.expr.clone(),
                            env: defining.clone(),
                        },
                        trace_name: Some(Rc::clone(&spec.trace_name)),
                        type_hint: spec.type_hint.clone(),
                    })
                },
                |spec| Some(CycleSite::of_where(spec)),
            ),
        }
    }

    /// Takes the evaluated list out of a `lazy` thunk that no one else
    /// holds. Used by `ListCell::drop` (Emet ADR 0134).
    fn take_unique_list(self) -> Option<Rc<ListCell>> {
        let Self::Lazy(cell) = self else {
            return None;
        };
        let inner = Arc::try_unwrap(cell).ok()?;
        let state = inner
            .state
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        match state {
            ThunkState::Done(RuntimeVal::List(rest)) => Some(rest),
            _ => None,
        }
    }

    fn map_done<T>(&self, map: impl FnOnce(&RuntimeVal) -> T) -> Option<T> {
        let val = match self {
            Self::Lazy(cell) => cell.done_value(),
            Self::Local { cell, .. } => cell.done_value(),
        };
        val.as_ref().map(map)
    }
}

impl ThunkUpdate {
    fn identity(&self) -> usize {
        match self {
            Self::Lazy(cell) => Arc::as_ptr(cell) as usize,
            Self::Local(cell) => Arc::as_ptr(cell) as usize,
        }
    }

    fn complete(&self, val: RuntimeVal) {
        match self {
            Self::Lazy(cell) => cell.complete(val),
            Self::Local(cell) => cell.complete(val),
        }
    }

    fn wake(&self) {
        match self {
            Self::Lazy(cell) => cell.wake(),
            Self::Local(cell) => cell.wake(),
        }
    }
}

#[derive(Debug, Clone)]
enum LocalBinding {
    Function(Rc<FnDef>),
    Delayed(MemoCell<EvalWhereThunkSpec>),
}

const SMALL_SCOPE_LIMIT: usize = 8;

#[derive(Debug, Clone)]
enum EnvNode {
    Scope {
        module_key: Option<String>,
        bindings: BTreeMap<String, RuntimeVal>,
        parent: Option<Env>,
    },
    SmallScope {
        bindings: Vec<(Rc<str>, RuntimeVal)>,
        parent: Option<Env>,
    },
    ModuleWhereFrame {
        bindings: Rc<RefCell<BTreeMap<String, RuntimeVal>>>,
        parent: Option<Env>,
    },
    LocalFrame {
        bindings: BTreeMap<String, LocalBinding>,
        parent: Env,
    },
    /// Class evidence of the constrained function whose body runs below.
    Evidence { evidence: Rc<Evidence>, parent: Env },
}

#[derive(Debug, Clone)]
struct Env(Rc<EnvNode>);

impl Env {
    fn scope(bindings: BTreeMap<String, RuntimeVal>, parent: Option<Env>) -> Self {
        Self(Rc::new(EnvNode::Scope {
            module_key: None,
            bindings,
            parent,
        }))
    }

    fn extend_from_vec(parent: Env, bindings: Vec<(Rc<str>, RuntimeVal)>) -> Self {
        if bindings.is_empty() {
            return parent;
        }
        if bindings.len() <= SMALL_SCOPE_LIMIT {
            return Self(Rc::new(EnvNode::SmallScope {
                bindings,
                parent: Some(parent),
            }));
        }
        let map: BTreeMap<String, RuntimeVal> = bindings
            .into_iter()
            .map(|(k, v)| (k.as_ref().to_owned(), v))
            .collect();
        Self::scope(map, Some(parent))
    }

    fn module_scope(bindings: BTreeMap<String, RuntimeVal>, module_key: String) -> Self {
        Self(Rc::new(EnvNode::Scope {
            module_key: Some(module_key),
            bindings,
            parent: None,
        }))
    }

    fn local_frame(bindings: BTreeMap<String, LocalBinding>, parent: Env) -> Self {
        Self(Rc::new(EnvNode::LocalFrame { bindings, parent }))
    }

    fn with_evidence(evidence: Rc<Evidence>, parent: Env) -> Self {
        Self(Rc::new(EnvNode::Evidence { evidence, parent }))
    }

    /// The evidence of the innermost constrained function this environment
    /// belongs to.
    fn evidence(&self) -> Option<&Rc<Evidence>> {
        let mut cur = Some(self);
        while let Some(node) = cur {
            cur = match &*node.0 {
                EnvNode::Evidence { evidence, .. } => return Some(evidence),
                EnvNode::Scope { parent, .. }
                | EnvNode::SmallScope { parent, .. }
                | EnvNode::ModuleWhereFrame { parent, .. } => parent.as_ref(),
                EnvNode::LocalFrame { parent, .. } => Some(parent),
            };
        }
        None
    }

    fn module_where_frame(
        bindings: Rc<RefCell<BTreeMap<String, RuntimeVal>>>,
        parent: Option<Env>,
    ) -> Self {
        Self(Rc::new(EnvNode::ModuleWhereFrame { bindings, parent }))
    }

    fn defining_module(&self) -> Option<&str> {
        let mut cur = Some(self);
        while let Some(node) = cur {
            match &*node.0 {
                EnvNode::Scope {
                    module_key, parent, ..
                } => {
                    if let Some(m) = module_key.as_deref() {
                        return Some(m);
                    }
                    cur = parent.as_ref();
                }
                EnvNode::SmallScope { parent, .. } | EnvNode::ModuleWhereFrame { parent, .. } => {
                    cur = parent.as_ref();
                }
                EnvNode::LocalFrame { parent, .. } | EnvNode::Evidence { parent, .. } => {
                    cur = Some(parent);
                }
            }
        }
        None
    }

    fn lookup(&self, name: &str) -> Option<RuntimeVal> {
        self.find_binding(
            name,
            false,
            RuntimeVal::clone,
            |binding, defining| match binding {
                LocalBinding::Function(fn_def) => RuntimeVal::PartialFn {
                    fn_def: Rc::clone(fn_def),
                    defining: Some(defining.clone()),
                    args: Fields::default(),
                },
                LocalBinding::Delayed(cell) => RuntimeVal::Thunk(ResolvedThunk::Local {
                    cell: Arc::clone(cell),
                    defining: defining.clone(),
                }),
            },
        )
    }

    fn contains(&self, name: &str, module_only: bool) -> bool {
        self.find_binding(name, module_only, |_| (), |_, _| ())
            .is_some()
    }

    fn lookup_module_env(&self, name: &str) -> Option<RuntimeVal> {
        self.find_binding(name, true, RuntimeVal::clone, |_, _| {
            unreachable!("module lookup never resolves a local binding")
        })
    }

    fn find_binding<T>(
        &self,
        name: &str,
        module_only: bool,
        from_value: impl Fn(&RuntimeVal) -> T,
        from_local: impl Fn(&LocalBinding, &Env) -> T,
    ) -> Option<T> {
        let mut cur = Some(self);
        while let Some(node) = cur {
            match &*node.0 {
                EnvNode::Scope {
                    module_key,
                    bindings,
                    parent,
                } if !module_only || module_key.is_some() => {
                    if let Some(val) = bindings.get(name) {
                        return Some(from_value(val));
                    }
                    cur = parent.as_ref();
                }
                EnvNode::SmallScope { bindings, parent } if !module_only => {
                    if let Some((_, val)) = bindings.iter().rev().find(|(k, _)| k.as_ref() == name)
                    {
                        return Some(from_value(val));
                    }
                    cur = parent.as_ref();
                }
                EnvNode::Scope { parent, .. } | EnvNode::SmallScope { parent, .. } => {
                    cur = parent.as_ref();
                }
                EnvNode::ModuleWhereFrame { bindings, parent } => {
                    if let Some(val) = bindings.borrow().get(name) {
                        return Some(from_value(val));
                    }
                    cur = parent.as_ref();
                }
                EnvNode::LocalFrame { bindings, parent } => {
                    if !module_only && let Some(binding) = bindings.get(name) {
                        return Some(from_local(binding, node));
                    }
                    cur = Some(parent);
                }
                EnvNode::Evidence { parent, .. } => cur = Some(parent),
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
struct FnDef {
    name: String,
    arity: usize,
    lazy_params: Rc<[bool]>,
    return_type: Option<TypeExpr>,
    return_type_hint: Option<TypeHint>,
    /// Evaluated once per run (Emet ADR 0134).
    is_caf: bool,
    equations: Rc<[EvalFunEq]>,
    raw_equations: Rc<[FunEq]>,
    captured_env: Option<Env>,
}

#[derive(Debug, Clone)]
struct CtorDef {
    type_name: Name,
    ctor_name: Name,
    type_module: Option<Name>,
    arity: usize,
    field_names: Option<Rc<Vec<String>>>,
    fields: CtorFields,
}

impl CtorDef {
    /// The constructor as a value: a function, unless it has no fields.
    fn value(&self) -> RuntimeVal {
        if self.arity == 0 {
            RuntimeVal::Data {
                type_name: self.type_name,
                ctor_name: self.ctor_name,
                type_module: self.type_module,
                fields: Fields::default(),
                field_names: self.field_names.clone(),
                test_registration: None,
            }
        } else {
            RuntimeVal::PartialCtor {
                type_name: self.type_name,
                ctor_name: self.ctor_name,
                type_module: self.type_module,
                arity: self.arity,
                field_names: self.field_names.clone(),
                args: Fields::default(),
            }
        }
    }
}

/// The types of the fields of a constructor, over the parameters of its data type.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CtorFields {
    type_params: Vec<String>,
    field_types: Vec<TypeExpr>,
}

impl CtorFields {
    pub(crate) fn new(params: &[TypeParam], kind: &CtorKind) -> Self {
        let field_types = match kind {
            CtorKind::Positional(args) => args.iter().map(|a| a.node.clone()).collect(),
            CtorKind::Record(fields) => fields.iter().map(|f| f.node.ty.node.clone()).collect(),
            CtorKind::Gadt(ty) => extract_gadt_field_types(&ty.node),
        };
        Self {
            type_params: params.iter().map(|p| p.name.clone()).collect(),
            field_types,
        }
    }

    /// The fields of a constructor that no module declares.
    pub(crate) fn builtin(ctor: &str) -> Self {
        let var = |name: &str| Spanned::new(TypeExpr::Var(name.to_owned()), ByteRange::new(0, 0));
        let (params, field_types): (&[&str], _) = match ctor {
            "Just" => (&["a"], vec![var("a").node]),
            "Left" => (&["a", "b"], vec![var("a").node]),
            "Right" => (&["a", "b"], vec![var("b").node]),
            "NonEmpty" => {
                let list = Spanned::new(TypeExpr::Con("List".to_owned()), ByteRange::new(0, 0));
                let rest = TypeExpr::App(Box::new(list), Box::new(var("a")));
                (&["a"], vec![var("a").node, rest])
            }
            _ => (&[], Vec::new()),
        };
        Self {
            type_params: params.iter().map(|&p| p.to_owned()).collect(),
            field_types,
        }
    }
}

#[derive(Debug, Clone)]
struct ClassMethodDispatch {
    arity: usize,
    dispatch_arg_pos: Option<usize>,
    /// The methods by the type constructor of the first argument of their instance.
    instances: BTreeMap<String, Vec<Rc<FnDef>>>,
    default_fn: Option<Rc<FnDef>>,
    builtin_canonical: Option<&'static str>,
}

impl ClassMethodDispatch {
    /// Adds the method `function` of an instance for the type constructor `head`. A module
    /// that is loaded twice has the same instances.
    fn add_instance(&mut self, head: &str, function: Rc<FnDef>) {
        let functions = self.instances.entry(head.to_owned()).or_default();
        functions.retain(|other| other.raw_equations != function.raw_equations);
        functions.push(function);
    }
}

#[derive(Clone)]
struct HostFnBinding {
    canonical_key: String,
    arity: usize,
    required_effect: Option<String>,
    callback: HostFnCallback,
    /// The type of the result when it has a fixed-width integer in it.
    fixed_result: Option<Ty>,
}

impl std::fmt::Debug for HostFnBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostFnBinding")
            .field("canonical_key", &self.canonical_key)
            .field("arity", &self.arity)
            .field("required_effect", &self.required_effect)
            .finish()
    }
}

struct PendingClassDecl {
    name: String,
    arity: usize,
    dispatch_arg_pos: Option<usize>,
    default_eqs: Option<Vec<FunEq>>,
}

struct Program {
    functions: BTreeMap<String, Rc<FnDef>>,
    fn_table: Vec<Rc<FnDef>>,
    fn_indices: BTreeMap<String, usize>,
    qualified_functions: BTreeMap<String, BTreeMap<String, Rc<FnDef>>>,
    ctors: BTreeMap<String, CtorDef>,
    module_ctors: BTreeMap<String, BTreeMap<String, CtorDef>>,
    ctor_order: BTreeMap<String, usize>,
    derived_functors: BTreeSet<String>,
    derived_foldables: BTreeSet<String>,
    derived_traversables: BTreeSet<String>,
    derived_via: BTreeMap<(String, String), String>,
    class_methods: BTreeMap<String, ClassMethodDispatch>,
    class_method_table: Vec<(Rc<str>, ClassMethodDispatch)>,
    class_method_indices: BTreeMap<String, usize>,
    op_to_effect: BTreeMap<String, Vec<String>>,
    std_unqualified: BTreeMap<String, (&'static str, usize)>,
    host_functions: BTreeMap<String, HostFnBinding>,
    host_fn_table: Vec<HostFnBinding>,
    host_fn_indices: BTreeMap<String, usize>,
    host_functions_by_key: BTreeMap<String, HostFnBinding>,
    qualified_host_functions: BTreeMap<String, BTreeMap<String, HostFnBinding>>,
    custom_host_effects: BTreeSet<String>,
    cached_top_env: Env,
    /// The types of the parameters of the functions of the entry module that receive
    /// fixed-width integers (Emet ADR 0144).
    fixed_params: BTreeMap<String, Vec<Ty>>,
    /// The scope of each module of an [`EvalUnit`] (Emet ADR 0145). Empty for a program of
    /// one standalone module and for the programs of the REPL and the embedding API.
    scopes: BTreeMap<String, unit::ModuleScope>,
    class_sites: Arc<BTreeMap<String, ResolvedClassSites>>,
    haskell_names: Arc<BTreeMap<String, BTreeMap<String, HaskellName>>>,
    classes: classes::ClassRuntime,
}

impl Program {
    fn from_module(module: &Module) -> Self {
        Self::from_modules_and_host(module, &[], &[])
    }

    fn from_modules_with_imports(main_module: &Module, imported: &[ImportedEvalModule]) -> Self {
        Self::from_modules_and_host(main_module, imported, &[])
    }

    fn from_modules_and_host(
        main_module: &Module,
        imported: &[ImportedEvalModule],
        host_modules: &[HostModuleSpec],
    ) -> Self {
        Self::from_modules_with_entry_and_host(main_module, imported, host_modules, "package", None)
    }

    fn from_modules_with_entry_and_host(
        main_module: &Module,
        imported: &[ImportedEvalModule],
        host_modules: &[HostModuleSpec],
        entry_module_key: &str,
        class_sites: Option<&BTreeMap<String, ResolvedClassSites>>,
    ) -> Self {
        let mut sig_ret: BTreeMap<String, TypeExpr> = BTreeMap::new();
        let mut ctors: BTreeMap<String, CtorDef> = BTreeMap::new();
        let mut derived_functors = BTreeSet::from(["Down".to_owned()]);
        let mut derived_foldables = BTreeSet::new();
        let mut derived_traversables = BTreeSet::new();
        let mut derived_via = BTreeMap::new();
        let mut module_ctors: BTreeMap<String, BTreeMap<String, CtorDef>> = BTreeMap::new();
        // The module, the name, and the position of each constructor.
        let mut ctor_order: Vec<(Option<String>, String, usize)> = Vec::new();
        let mut class_methods: BTreeMap<String, ClassMethodDispatch> = BTreeMap::new();
        let classes = classes::ClassRuntime::new(class_sites);
        for &(mname, arity, dispatch_arg_pos, canonical) in [
            ("eq", 2usize, Some(0usize), "eq"),
            ("neq", 2, Some(0), "Eq.neq"),
            ("compare", 2, Some(0), "compare"),
            ("ordering", 2, Some(0), "Ord.ordering"),
            ("min", 2, Some(0), "Ord.min"),
            ("max", 2, Some(0), "Ord.max"),
            ("show", 1, Some(0), "show"),
            ("read", 1, None, "Read.read"),
            ("succ", 1, Some(0), "Enum.succ"),
            ("pred", 1, Some(0), "Enum.pred"),
            ("toEnum", 1, None, "Enum.toEnum"),
            ("fromEnum", 1, Some(0), "Enum.fromEnum"),
            ("minBound", 0, None, "Bounded.minBound"),
            ("maxBound", 0, None, "Bounded.maxBound"),
            ("abs", 1, Some(0), "Num.abs"),
            ("negate", 1, Some(0), "Num.negate"),
            ("signum", 1, Some(0), "Num.signum"),
            ("toRational", 1, Some(0), "Real.toRational"),
            ("quot", 2, Some(0), "Integral.quot"),
            ("rem", 2, Some(0), "Integral.rem"),
            ("div", 2, Some(0), "Integral.div"),
            ("mod", 2, Some(0), "Integral.mod"),
            ("toInteger", 1, Some(0), "Integral.toInteger"),
            ("gcd", 2, Some(0), "Integral.gcd"),
            ("lcm", 2, Some(0), "Integral.lcm"),
            ("recip", 1, Some(0), "Fractional.recip"),
            ("fromRational", 1, None, "Fractional.fromRational"),
            ("properFraction", 1, Some(0), "RealFrac.properFraction"),
            ("truncate", 1, Some(0), "RealFrac.truncate"),
            ("round", 1, Some(0), "RealFrac.round"),
            ("ceiling", 1, Some(0), "RealFrac.ceiling"),
            ("floor", 1, Some(0), "RealFrac.floor"),
            ("append", 2, Some(0), "Semigroup.append"),
            ("mempty", 0, None, "Monoid.mempty"),
            ("mconcat", 1, None, "Monoid.mconcat"),
            ("fmap", 2, Some(1), "Functor.fmap"),
            ("mapConst", 2, Some(1), "Functor.mapConst"),
            ("pure", 1, None, "Applicative.pure"),
            ("ap", 2, Some(0), "Applicative.ap"),
            ("liftA2", 3, Some(1), "Applicative.liftA2"),
            ("bind", 2, Some(0), "Monad.bind"),
            ("seq", 2, Some(0), "Monad.seq"),
            ("fail", 1, None, "MonadFail.fail"),
            ("foldMap", 2, Some(1), "Foldable.foldMap"),
            ("foldr", 3, Some(2), "Foldable.foldr"),
            ("foldl'", 3, Some(2), "Foldable.foldl'"),
            ("traverse", 2, Some(1), "Traversable.traverse"),
            ("sequenceA", 1, Some(0), "Traversable.sequenceA"),
        ]
        .iter()
        {
            class_methods.insert(
                mname.to_owned(),
                ClassMethodDispatch {
                    arity,
                    dispatch_arg_pos,
                    instances: BTreeMap::new(),
                    default_fn: None,
                    builtin_canonical: Some(canonical),
                },
            );
        }
        let mut op_to_effect: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut qualified_functions: BTreeMap<String, BTreeMap<String, Rc<FnDef>>> =
            BTreeMap::new();
        let mut host_functions: BTreeMap<String, HostFnBinding> = BTreeMap::new();
        let mut host_functions_by_key: BTreeMap<String, HostFnBinding> = BTreeMap::new();
        let mut qualified_host_functions: BTreeMap<String, BTreeMap<String, HostFnBinding>> =
            BTreeMap::new();
        let mut custom_host_effects: BTreeSet<String> = BTreeSet::new();

        for spec in host_modules {
            for eff in &spec.effects {
                custom_host_effects.insert(eff.name.clone());
                for op_spec in &eff.ops {
                    let entry = op_to_effect.entry(op_spec.op.clone()).or_default();
                    if !entry.iter().any(|e| e == &eff.name) {
                        entry.push(eff.name.clone());
                    }
                }
            }
            let mut mod_map = BTreeMap::new();
            for f in &spec.functions {
                let key = format!("__hostfn::{}::{}", spec.module_name, f.name);
                let binding = HostFnBinding {
                    canonical_key: key.clone(),
                    arity: f.arity,
                    required_effect: f.required_effect.clone(),
                    callback: Arc::clone(&f.callback),
                    fixed_result: fixed_host_result(&f.signature, f.arity),
                };
                host_functions_by_key.insert(key, binding.clone());
                mod_map.insert(f.name.clone(), binding.clone());
                host_functions.entry(f.name.clone()).or_insert(binding);
            }
            qualified_host_functions
                .entry(spec.module_name.clone())
                .or_default()
                .extend(mod_map.clone());
            if let Some(last) = spec.module_name.rsplit("::").next() {
                qualified_host_functions
                    .entry(last.to_owned())
                    .or_default()
                    .extend(mod_map);
            }
        }

        for host_op in BUILTIN_HOST_OPS.iter().chain(BUILTIN_TEST_OPS.iter()) {
            let entry = op_to_effect.entry(host_op.op.to_owned()).or_default();
            if !entry.iter().any(|e| e == host_op.effect) {
                entry.push(host_op.effect.to_owned());
            }
        }

        ctors.insert(
            "True".to_owned(),
            CtorDef {
                type_name: Name::of(&"Bool"),
                ctor_name: Name::of(&"True"),
                type_module: None,
                arity: 0,
                field_names: None,
                fields: CtorFields::default(),
            },
        );
        ctors.insert(
            "False".to_owned(),
            CtorDef {
                type_name: Name::of(&"Bool"),
                ctor_name: Name::of(&"False"),
                type_module: None,
                arity: 0,
                field_names: None,
                fields: CtorFields::default(),
            },
        );
        ctor_order.push((None, "False".to_owned(), 0));
        ctor_order.push((None, "True".to_owned(), 1));

        ctors.insert(
            "Nothing".to_owned(),
            CtorDef {
                type_name: Name::of(&"Maybe"),
                ctor_name: Name::of(&"Nothing"),
                type_module: None,
                arity: 0,
                field_names: None,
                fields: CtorFields::default(),
            },
        );
        ctors.insert(
            "Just".to_owned(),
            CtorDef {
                type_name: Name::of(&"Maybe"),
                ctor_name: Name::of(&"Just"),
                type_module: None,
                arity: 1,
                field_names: None,
                fields: CtorFields::builtin("Just"),
            },
        );
        ctor_order.push((None, "Nothing".to_owned(), 0));
        ctor_order.push((None, "Just".to_owned(), 1));

        for (ord_idx, ord_ctor) in ["LT", "EQ", "GT"].iter().enumerate() {
            ctors.insert(
                (*ord_ctor).to_owned(),
                CtorDef {
                    type_name: Name::of(&"Ordering"),
                    ctor_name: Name::from(*ord_ctor),
                    type_module: None,
                    arity: 0,
                    field_names: None,
                    fields: CtorFields::default(),
                },
            );
            ctor_order.push((None, (*ord_ctor).to_owned(), ord_idx));
        }
        ctors.insert(
            "Left".to_owned(),
            CtorDef {
                type_name: Name::of(&"Either"),
                ctor_name: Name::of(&"Left"),
                type_module: None,
                arity: 1,
                field_names: None,
                fields: CtorFields::builtin("Left"),
            },
        );
        ctors.insert(
            "Right".to_owned(),
            CtorDef {
                type_name: Name::of(&"Either"),
                ctor_name: Name::of(&"Right"),
                type_module: None,
                arity: 1,
                field_names: None,
                fields: CtorFields::builtin("Right"),
            },
        );
        ctor_order.push((None, "Left".to_owned(), 0));
        ctor_order.push((None, "Right".to_owned(), 1));
        ctors.insert(
            "NonEmpty".to_owned(),
            CtorDef {
                type_name: Name::of(&"NonEmpty"),
                ctor_name: Name::of(&"NonEmpty"),
                type_module: None,
                arity: 2,
                field_names: None,
                fields: CtorFields::builtin("NonEmpty"),
            },
        );
        ctor_order.push((None, "NonEmpty".to_owned(), 0));
        for (idx, (cname, tname, arity)) in [
            ("EmptyL", "ViewL", 0),
            ("ConsL", "ViewL", 2),
            ("EmptyR", "ViewR", 0),
            ("SnocR", "ViewR", 2),
            ("Node", "Tree", 2),
            ("Proxy", "Proxy", 0),
            ("Refl", "EqType", 0),
            ("FZ", "Fin", 0),
            ("FS", "Fin", 1),
            ("Nil", "Vec", 0),
            ("Cons", "Vec", 2),
            ("SZ", "SNat", 0),
            ("SS", "SNat", 1),
            ("Down", "Down", 1),
            ("Sum", "Sum", 1),
            ("Product", "Product", 1),
            ("Generically", "Generically", 1),
        ]
        .into_iter()
        .enumerate()
        {
            ctor_order.push((None, cname.to_owned(), idx % 2));
            ctors.insert(
                cname.to_owned(),
                CtorDef {
                    type_name: Name::from(tname),
                    ctor_name: Name::from(cname),
                    type_module: None,
                    arity,
                    field_names: None,
                    fields: CtorFields::default(),
                },
            );
        }
        for name in crate::stdlib::TYPECLASSOPEDIA_MODULES {
            let Some(module) = crate::stdlib::parsed_stdlib_module(name) else {
                continue;
            };
            for decl in &module.decls {
                match &decl.node {
                    Decl::Data {
                        name,
                        params,
                        ctors: constructors,
                        ..
                    } => {
                        for (index, ctor) in constructors.iter().enumerate() {
                            let CtorKind::Positional(fields) = &ctor.node.kind else {
                                continue;
                            };
                            ctor_order.push((None, ctor.node.name.clone(), index));
                            ctors.insert(
                                ctor.node.name.clone(),
                                CtorDef {
                                    type_name: Name::from(name),
                                    ctor_name: Name::from(&*ctor.node.name),
                                    type_module: None,
                                    arity: fields.len(),
                                    field_names: None,
                                    fields: CtorFields::new(params, &ctor.node.kind),
                                },
                            );
                        }
                    }
                    Decl::Class {
                        params, methods, ..
                    } => {
                        let vars: Vec<_> = params.iter().map(|param| param.name.as_str()).collect();
                        for method in methods {
                            let Some(export) =
                                crate::stdlib::lookup_qualified(name, &method.node.name)
                            else {
                                continue;
                            };
                            class_methods.insert(
                                method.node.name.clone(),
                                ClassMethodDispatch {
                                    arity: export.arity,
                                    dispatch_arg_pos: find_class_param_arg_pos(
                                        &method.node.ty.node,
                                        &vars,
                                    ),
                                    instances: BTreeMap::new(),
                                    default_fn: None,
                                    builtin_canonical: Some(export.canonical),
                                },
                            );
                        }
                    }
                    _ => {}
                }
            }
        }

        for (idx, dep_ctor) in ["AllSucceed", "AllFinish"].iter().enumerate() {
            ctors.insert(
                (*dep_ctor).to_owned(),
                CtorDef {
                    type_name: Name::of(&"DependencyType"),
                    ctor_name: Name::from(*dep_ctor),
                    type_module: None,
                    arity: 0,
                    field_names: None,
                    fields: CtorFields::default(),
                },
            );
            ctor_order.push((None, (*dep_ctor).to_owned(), idx));
        }
        for (idx, del_ctor) in ["Never", "OnPass", "Always"].iter().enumerate() {
            ctors.insert(
                (*del_ctor).to_owned(),
                CtorDef {
                    type_name: Name::of(&"DeleteOutput"),
                    ctor_name: Name::from(*del_ctor),
                    type_module: None,
                    arity: 0,
                    field_names: None,
                    fields: CtorFields::default(),
                },
            );
            ctor_order.push((None, (*del_ctor).to_owned(), idx));
        }

        let mut std_unqualified = BTreeMap::new();
        for exp in crate::stdlib::prelude_exports() {
            std_unqualified.insert(exp.name.to_owned(), (exp.canonical, exp.arity));
        }

        let mut functions: BTreeMap<String, Rc<FnDef>> = BTreeMap::new();
        let mut qualified_functions_by_key: BTreeMap<String, BTreeMap<String, Rc<FnDef>>> =
            BTreeMap::new();
        let empty_indices: BTreeMap<String, usize> = BTreeMap::new();
        let empty_dep_builtins: BTreeMap<String, (String, usize)> = BTreeMap::new();
        let mut dep_fn_table: Vec<Rc<FnDef>> = Vec::new();
        let mut fn_ptr_to_idx: BTreeMap<usize, usize> = BTreeMap::new();

        for imp_mod in imported {
            let is_empty_only = imp_mod.aliases.is_empty()
                && !imp_mod.import_all
                && imp_mod.import_named.is_none()
                && !imp_mod.export_unqualified;
            if is_empty_only {
                continue;
            }
            let mut dep_sig_ret: BTreeMap<String, TypeExpr> = BTreeMap::new();
            let mut dep_pub_names = BTreeSet::new();
            let mut dep_eq_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
            let mut dep_pending_classes: Vec<PendingClassDecl> = Vec::new();
            let mut dep_pending_instances: Vec<(String, BTreeMap<String, Vec<FunEq>>)> = Vec::new();
            let mut dep_parent_bindings: BTreeMap<String, RuntimeVal> = BTreeMap::new();

            for exp in crate::stdlib::prelude_exports() {
                dep_parent_bindings.insert(
                    exp.name.to_owned(),
                    RuntimeVal::BuiltinFn {
                        name: Name::from(exp.canonical),
                        arity: exp.arity,
                        args: Fields::default(),
                    },
                );
            }

            if !imp_mod.resolved_imports.is_empty() {
                for rimp in &imp_mod.resolved_imports {
                    bind_resolved_eval_import(
                        &rimp.target_key,
                        &rimp.items,
                        &qualified_functions_by_key,
                        &qualified_host_functions,
                        &mut dep_parent_bindings,
                    );
                }
            } else {
                for decl in &imp_mod.module.decls {
                    if let Decl::Import {
                        target,
                        items,
                        empty: false,
                        ..
                    } = &decl.node
                    {
                        match target {
                            ImportTarget::RelativePath(rel) => {
                                let stem = std::path::Path::new(rel)
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or(rel);
                                if let Some(prev_fns) = qualified_functions.get(stem) {
                                    for (fname, fdef) in prev_fns {
                                        dep_parent_bindings.insert(
                                            fname.clone(),
                                            RuntimeVal::PartialFn {
                                                fn_def: Rc::clone(fdef),
                                                defining: None,
                                                args: Fields::default(),
                                            },
                                        );
                                    }
                                }
                            }
                            ImportTarget::ModulePath(segs) => {
                                if segs.first().is_some_and(|s| s == "std") && segs.len() > 1 {
                                    let key = segs.join("::");
                                    bind_resolved_eval_import(
                                        &key,
                                        items,
                                        &qualified_functions_by_key,
                                        &qualified_host_functions,
                                        &mut dep_parent_bindings,
                                    );
                                } else {
                                    let joined = segs.join("::");
                                    let last = segs.last().map(String::as_str).unwrap_or("");
                                    if let Some(h_fns) = qualified_host_functions
                                        .get(&joined)
                                        .or_else(|| qualified_host_functions.get(last))
                                    {
                                        for (fname, binding) in h_fns {
                                            if import_items_allows(items, fname) {
                                                dep_parent_bindings.insert(
                                                    fname.clone(),
                                                    RuntimeVal::BuiltinFn {
                                                        name: Name::from(&*binding.canonical_key),
                                                        arity: binding.arity,
                                                        args: Fields::default(),
                                                    },
                                                );
                                            }
                                        }
                                    } else if let Some(prev_fns) = qualified_functions
                                        .get(&joined)
                                        .or_else(|| qualified_functions.get(last))
                                    {
                                        for (fname, fdef) in prev_fns {
                                            if import_items_allows(items, fname) {
                                                dep_parent_bindings.insert(
                                                    fname.clone(),
                                                    RuntimeVal::PartialFn {
                                                        fn_def: Rc::clone(fdef),
                                                        defining: None,
                                                        args: Fields::default(),
                                                    },
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let mut dep_fn_indices: BTreeMap<String, usize> = BTreeMap::new();
            let mut dep_builtins: BTreeMap<String, (String, usize)> = BTreeMap::new();
            for (bname, bval) in &dep_parent_bindings {
                match bval {
                    RuntimeVal::PartialFn { fn_def, args, .. } if args.is_empty() => {
                        if let Some(&idx) = fn_ptr_to_idx.get(&(Rc::as_ptr(fn_def) as usize)) {
                            dep_fn_indices.insert(bname.clone(), idx);
                        }
                    }
                    RuntimeVal::BuiltinFn { name, arity, args } if args.is_empty() => {
                        dep_builtins.insert(bname.to_string(), (name.to_string(), *arity));
                    }
                    _ => {}
                }
            }

            let dep_map = Rc::new(RefCell::new(BTreeMap::new()));
            let dep_parent = Env::module_scope(dep_parent_bindings, imp_mod.module_key.clone());
            let dep_env = Env::module_where_frame(Rc::clone(&dep_map), Some(dep_parent));

            for decl in &imp_mod.module.decls {
                match &decl.node {
                    Decl::TypeSig { vis, name, ty, .. } => {
                        if *vis != crate::syntax::VisibilitySpec::Private {
                            dep_pub_names.insert(name.clone());
                        }
                        dep_sig_ret.insert(name.clone(), ty.node.clone());
                    }
                    Decl::Data {
                        vis,
                        name,
                        params,
                        ctors: cs,
                        ..
                    } if *vis != crate::syntax::VisibilitySpec::Private => {
                        for (ord_idx, cdef) in data_ctor_defs(name, params, cs, &imp_mod.module_key)
                            .into_iter()
                            .enumerate()
                        {
                            ctor_order.push((
                                cdef.type_module.map(|name| name.to_string()),
                                cdef.ctor_name.to_string(),
                                ord_idx,
                            ));
                            module_ctors
                                .entry(imp_mod.module_key.clone())
                                .or_default()
                                .insert(cdef.ctor_name.to_string(), cdef.clone());
                            ctors.insert(cdef.ctor_name.to_string(), cdef);
                        }
                    }
                    Decl::Class {
                        vis,
                        params,
                        methods,
                        defaults,
                        ..
                    } if *vis != crate::syntax::VisibilitySpec::Private => {
                        let class_param_names: Vec<&str> =
                            params.iter().map(|p| p.name.as_str()).collect();
                        let mut def_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
                        for d in defaults {
                            def_groups
                                .entry(d.node.name.clone())
                                .or_default()
                                .push(d.node.clone());
                        }
                        for m in methods {
                            let arity = count_type_arrows(&m.node.ty.node);
                            let dispatch_arg_pos =
                                find_class_param_arg_pos(&m.node.ty.node, &class_param_names);
                            dep_pending_classes.push(PendingClassDecl {
                                name: m.node.name.clone(),
                                arity,
                                dispatch_arg_pos,
                                default_eqs: def_groups.remove(&m.node.name),
                            });
                        }
                    }
                    Decl::Instance { args, methods, .. } => {
                        let head_name = args
                            .first()
                            .and_then(|a| type_expr_head_name(&a.node))
                            .unwrap_or_default();
                        let mut inst_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
                        for m in methods {
                            inst_groups
                                .entry(m.node.name.clone())
                                .or_default()
                                .push(m.node.clone());
                        }
                        dep_pending_instances.push((head_name, inst_groups));
                    }
                    Decl::Import {
                        target: ImportTarget::ModulePath(segs),
                        empty: false,
                        ..
                    } if segs.first().is_some_and(|s| s == "std") && segs.len() > 1 => {
                        let mod_name = segs[1..].join(".");
                        if crate::stdlib::normalize_module_name(&mod_name) == "Effect" {
                            register_std_effect_ops(&mut op_to_effect);
                        }
                    }
                    Decl::Effect { vis, name, ops, .. }
                        if *vis != crate::syntax::VisibilitySpec::Private =>
                    {
                        for op_sig in ops {
                            let entry = op_to_effect.entry(op_sig.node.name.clone()).or_default();
                            if !entry.contains(name) {
                                entry.push(name.clone());
                            }
                        }
                    }
                    Decl::FunEq(eq) => {
                        dep_eq_groups
                            .entry(eq.name.clone())
                            .or_default()
                            .push(eq.clone());
                    }
                    _ => {}
                }
            }

            for (next_dep_idx, name) in (dep_fn_table.len()..).zip(dep_eq_groups.keys()) {
                dep_fn_indices.insert(name.clone(), next_dep_idx);
            }

            let dep_ctx = LowerCtx {
                scope: None,
                class_sites: class_sites.and_then(|sites| sites.get(&imp_mod.module_key)),
                in_captured_module: true,
                fn_indices: &dep_fn_indices,
                dep_builtins: &dep_builtins,
                class_method_indices: &empty_indices,
                classes: &classes,
                std_unqualified: &std_unqualified,
                host_fn_indices: &empty_indices,
                op_to_effect: &op_to_effect,
                custom_host_effects: &custom_host_effects,
            };

            for pcls in dep_pending_classes {
                let PendingClassDecl {
                    name: mname,
                    arity,
                    dispatch_arg_pos,
                    default_eqs: opt_eqs,
                } = pcls;
                let default_fn = opt_eqs.map(|eqs| {
                    method_fn_def(mname.clone(), arity, eqs, &dep_ctx, Some(dep_env.clone()))
                });
                class_methods.insert(
                    mname,
                    ClassMethodDispatch {
                        arity,
                        dispatch_arg_pos,
                        instances: BTreeMap::new(),
                        default_fn,
                        builtin_canonical: None,
                    },
                );
            }

            for (head_name, inst_groups) in dep_pending_instances {
                for (mname, eqs) in inst_groups {
                    let arity = eqs.first().map_or(0, |e| e.params.len());
                    let name = format!("{mname}@{head_name}");
                    let fn_def = method_fn_def(name, arity, eqs, &dep_ctx, Some(dep_env.clone()));
                    if let Some(disp) = class_methods.get_mut(&mname) {
                        disp.add_instance(&head_name, fn_def);
                    }
                }
            }

            classes.define(
                &imp_mod.module_key,
                &imp_mod.module.decls,
                &dep_ctx,
                Some(&dep_env),
            );

            let mut dep_fns: BTreeMap<String, Rc<FnDef>> = BTreeMap::new();
            for (name, eqs) in dep_eq_groups {
                let sig = dep_sig_ret.get(&name);
                let fn_def = top_fn_def(&name, eqs, sig, &dep_ctx, Some(dep_env.clone()));
                let idx = dep_fn_table.len();
                fn_ptr_to_idx.insert(Rc::as_ptr(&fn_def) as usize, idx);
                dep_fn_table.push(Rc::clone(&fn_def));
                dep_map.borrow_mut().insert(
                    name.clone(),
                    RuntimeVal::PartialFn {
                        fn_def: Rc::clone(&fn_def),
                        defining: None,
                        args: Fields::default(),
                    },
                );
                dep_fns.insert(name, fn_def);
            }

            for pub_name in dep_pub_names {
                if let Some(fn_def) = dep_fns.get(&pub_name) {
                    qualified_functions_by_key
                        .entry(imp_mod.module_key.clone())
                        .or_default()
                        .insert(pub_name.clone(), Rc::clone(fn_def));
                    for alias in &imp_mod.aliases {
                        qualified_functions
                            .entry(alias.clone())
                            .or_default()
                            .insert(pub_name.clone(), Rc::clone(fn_def));
                    }
                    let expose_unqualified = imp_mod.export_unqualified
                        || imp_mod.import_all
                        || imp_mod
                            .import_named
                            .as_ref()
                            .is_some_and(|names| names.contains(&pub_name));
                    if expose_unqualified {
                        functions.insert(pub_name, Rc::clone(fn_def));
                    }
                }
            }
        }

        let mut eq_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
        let mut main_pending_classes: Vec<(String, usize, Option<Vec<FunEq>>)> = Vec::new();
        let mut main_pending_instances: Vec<(String, BTreeMap<String, Vec<FunEq>>)> = Vec::new();
        for decl in &main_module.decls {
            match &decl.node {
                Decl::Import {
                    target: ImportTarget::ModulePath(segs),
                    empty: false,
                    ..
                } if segs.first().is_some_and(|s| s == "std") && segs.len() > 1 => {
                    let mod_name = segs[1..].join(".");
                    if crate::stdlib::normalize_module_name(&mod_name) == "Effect" {
                        register_std_effect_ops(&mut op_to_effect);
                    }
                    for exp in crate::stdlib::module_exports(&mod_name) {
                        std_unqualified
                            .entry(exp.name.to_owned())
                            .or_insert((exp.canonical, exp.arity));
                    }
                }
                Decl::TypeSig { name, ty, .. } => {
                    sig_ret.insert(name.clone(), ty.node.clone());
                }
                Decl::Data {
                    name,
                    params,
                    ctors: cs,
                    deriving,
                    deriving_via,
                    ..
                } => {
                    for cls in deriving {
                        match cls.as_str() {
                            "Functor" => {
                                derived_functors.insert(name.clone());
                            }
                            "Foldable" => {
                                derived_foldables.insert(name.clone());
                            }
                            "Traversable" => {
                                derived_traversables.insert(name.clone());
                            }
                            _ => {}
                        }
                    }
                    for clause in deriving_via {
                        if let Some(via_head) = type_expr_head_con(&clause.via.node) {
                            for cls in &clause.classes {
                                derived_via.insert((cls.clone(), name.clone()), via_head.clone());
                            }
                        }
                    }
                    for (ord_idx, cdef) in data_ctor_defs(name, params, cs, entry_module_key)
                        .into_iter()
                        .enumerate()
                    {
                        ctor_order.push((
                            cdef.type_module.map(|name| name.to_string()),
                            cdef.ctor_name.to_string(),
                            ord_idx,
                        ));
                        module_ctors
                            .entry(entry_module_key.to_owned())
                            .or_default()
                            .insert(cdef.ctor_name.to_string(), cdef.clone());
                        ctors.insert(cdef.ctor_name.to_string(), cdef);
                    }
                }
                Decl::Class {
                    params,
                    methods,
                    defaults,
                    ..
                } => {
                    let class_param_names: Vec<&str> =
                        params.iter().map(|p| p.name.as_str()).collect();
                    let mut def_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
                    for d in defaults {
                        def_groups
                            .entry(d.node.name.clone())
                            .or_default()
                            .push(d.node.clone());
                    }
                    for m in methods {
                        let arity = count_type_arrows(&m.node.ty.node);
                        let dispatch_arg_pos =
                            find_class_param_arg_pos(&m.node.ty.node, &class_param_names);
                        main_pending_classes.push((
                            m.node.name.clone(),
                            arity,
                            def_groups.remove(&m.node.name),
                        ));
                        class_methods.insert(
                            m.node.name.clone(),
                            ClassMethodDispatch {
                                arity,
                                dispatch_arg_pos,
                                instances: BTreeMap::new(),
                                default_fn: None,
                                builtin_canonical: None,
                            },
                        );
                    }
                }
                Decl::Instance { args, methods, .. } => {
                    let head_name = args
                        .first()
                        .and_then(|a| type_expr_head_name(&a.node))
                        .unwrap_or_default();
                    let mut inst_groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
                    for m in methods {
                        inst_groups
                            .entry(m.node.name.clone())
                            .or_default()
                            .push(m.node.clone());
                    }
                    main_pending_instances.push((head_name, inst_groups));
                }
                Decl::FunEq(eq) => {
                    eq_groups
                        .entry(eq.name.clone())
                        .or_default()
                        .push(eq.clone());
                }
                Decl::Effect { name, ops, .. } => {
                    for op_sig in ops {
                        let entry = op_to_effect.entry(op_sig.node.name.clone()).or_default();
                        if !entry.contains(name) {
                            entry.push(name.clone());
                        }
                    }
                }
                _ => {}
            }
        }

        let mut fn_indices: BTreeMap<String, usize> = BTreeMap::new();
        let mut ordered_fn_names: Vec<String> = Vec::new();
        let main_fn_base = dep_fn_table.len();
        for name in functions.keys().chain(eq_groups.keys()) {
            if !fn_indices.contains_key(name) {
                let idx = main_fn_base + ordered_fn_names.len();
                fn_indices.insert(name.clone(), idx);
                ordered_fn_names.push(name.clone());
            }
        }

        let mut class_method_indices: BTreeMap<String, usize> = BTreeMap::new();
        let mut ordered_cm_names: Vec<String> = Vec::new();
        for name in class_methods.keys() {
            let idx = ordered_cm_names.len();
            class_method_indices.insert(name.clone(), idx);
            ordered_cm_names.push(name.clone());
        }

        let mut host_fn_indices: BTreeMap<String, usize> = BTreeMap::new();
        let mut host_fn_table: Vec<HostFnBinding> = Vec::new();
        for (name, binding) in &host_functions {
            let idx = host_fn_table.len();
            host_fn_indices.insert(name.clone(), idx);
            host_fn_table.push(binding.clone());
        }

        let main_ctx = LowerCtx {
            scope: None,
            class_sites: class_sites.and_then(|sites| sites.get(entry_module_key)),
            in_captured_module: false,
            fn_indices: &fn_indices,
            dep_builtins: &empty_dep_builtins,
            class_method_indices: &class_method_indices,
            classes: &classes,
            std_unqualified: &std_unqualified,
            host_fn_indices: &host_fn_indices,
            op_to_effect: &op_to_effect,
            custom_host_effects: &custom_host_effects,
        };

        for (mname, arity, opt_eqs) in main_pending_classes {
            if let Some(eqs) = opt_eqs
                && let Some(disp) = class_methods.get_mut(&mname)
            {
                disp.default_fn = Some(method_fn_def(mname, arity, eqs, &main_ctx, None));
            }
        }

        for (head_name, inst_groups) in main_pending_instances {
            for (mname, eqs) in inst_groups {
                let arity = eqs.first().map_or(0, |e| e.params.len());
                let name = format!("{mname}@{head_name}");
                let fn_def = method_fn_def(name, arity, eqs, &main_ctx, None);
                if let Some(disp) = class_methods.get_mut(&mname) {
                    disp.add_instance(&head_name, fn_def);
                }
            }
        }

        classes.define(entry_module_key, &main_module.decls, &main_ctx, None);

        for (name, eqs) in eq_groups {
            let fn_def = top_fn_def(&name, eqs, sig_ret.get(&name), &main_ctx, None);
            functions.insert(name, fn_def);
        }

        let mut fn_table = dep_fn_table;
        fn_table.extend(ordered_fn_names.iter().map(|n| Rc::clone(&functions[n])));
        let class_method_table: Vec<(Rc<str>, ClassMethodDispatch)> = ordered_cm_names
            .iter()
            .map(|n| (Rc::from(n.as_str()), class_methods[n].clone()))
            .collect();
        let cached_top_env = build_top_env(&functions, entry_module_key);

        Self {
            functions,
            fn_table,
            fn_indices,
            qualified_functions,
            ctors,
            module_ctors,
            ctor_order: unit::ctor_positions(ctor_order),
            derived_functors,
            derived_foldables,
            derived_traversables,
            derived_via,
            class_methods,
            class_method_table,
            class_method_indices,
            op_to_effect,
            std_unqualified,
            host_functions,
            host_fn_table,
            host_fn_indices,
            host_functions_by_key,
            qualified_host_functions,
            custom_host_effects,
            cached_top_env,
            scopes: BTreeMap::new(),
            fixed_params: class_sites
                .and_then(|sites| sites.get(entry_module_key))
                .map(|sites| sites.numbers.fixed_params.clone())
                .unwrap_or_default(),
            class_sites: Arc::default(),
            haskell_names: Arc::default(),
            classes,
        }
    }

    fn lookup_ctor(&self, env: &Env, name: &str) -> Option<&CtorDef> {
        env.defining_module()
            .and_then(|m| self.module_ctors.get(m).and_then(|map| map.get(name)))
            .or_else(|| self.ctors.get(name))
    }

    fn top_env(&self) -> Env {
        self.cached_top_env.clone()
    }
}

fn build_top_env(functions: &BTreeMap<String, Rc<FnDef>>, entry_module_key: &str) -> Env {
    let mut bindings = BTreeMap::new();
    for (name, fn_def) in functions {
        if fn_def.arity > 0 {
            bindings.insert(
                name.clone(),
                RuntimeVal::PartialFn {
                    fn_def: Rc::clone(fn_def),
                    defining: None,
                    args: Fields::default(),
                },
            );
        }
    }
    Env::module_scope(bindings, entry_module_key.to_owned())
}

/// The constructors that a `data` declaration of the module `module_key` defines.
fn data_ctor_defs(
    type_name: &str,
    params: &[TypeParam],
    ctors: &[Spanned<DataCtor>],
    module_key: &str,
) -> Vec<CtorDef> {
    ctors
        .iter()
        .map(|c| {
            let fields = CtorFields::new(params, &c.node.kind);
            let field_names = match &c.node.kind {
                CtorKind::Record(fields) => {
                    let names = fields.iter().map(|f| f.node.name.clone());
                    Some(Rc::new(names.collect()))
                }
                CtorKind::Positional(_) | CtorKind::Gadt(_) => None,
            };
            CtorDef {
                type_name: Name::from(type_name),
                ctor_name: Name::from(&*c.node.name),
                type_module: Some(Name::from(module_key)),
                arity: fields.field_types.len(),
                field_names,
                fields,
            }
        })
        .collect()
}

/// The top-level function `name` with the equations `eqs` and the signature `sig`.
fn top_fn_def(
    name: &str,
    eqs: Vec<FunEq>,
    sig: Option<&TypeExpr>,
    ctx: &LowerCtx<'_>,
    captured_env: Option<Env>,
) -> Rc<FnDef> {
    let arity = eqs.first().map_or(0, |e| e.params.len());
    let mut lazy_params = sig.map(extract_sig_laziness).unwrap_or_default();
    lazy_params.resize(arity, false);
    for eq in &eqs {
        for (i, p) in eq.params.iter().enumerate() {
            if matches!(p.node, Pattern::Lazy(_)) {
                lazy_params[i] = true;
            }
        }
    }
    let return_type = sig.map(|t| extract_ret_type(t, arity));
    Rc::new(FnDef {
        name: name.to_owned(),
        arity,
        lazy_params: Rc::from(lazy_params),
        return_type_hint: return_type.as_ref().and_then(type_expr_hint_from),
        return_type,
        is_caf: arity == 0
            && sig.is_some_and(|sig| ResolvedClassSites::is_caf(ctx.class_sites, name, sig)),
        equations: lower_fun_eqs(&eqs, &BTreeSet::new(), ctx),
        raw_equations: Rc::from(eqs),
        captured_env,
    })
}

/// The function of a class method: a default, or the definition of an instance.
fn method_fn_def(
    name: String,
    arity: usize,
    eqs: Vec<FunEq>,
    ctx: &LowerCtx<'_>,
    captured_env: Option<Env>,
) -> Rc<FnDef> {
    Rc::new(FnDef {
        name,
        arity,
        lazy_params: Rc::from(vec![false; arity]),
        return_type: None,
        return_type_hint: None,
        is_caf: false,
        equations: lower_fun_eqs(&eqs, &BTreeSet::new(), ctx),
        raw_equations: Rc::from(eqs),
        captured_env,
    })
}

struct LowerCtx<'a> {
    /// The scope of the module of an [`EvalUnit`] that wrote the expression.
    scope: Option<&'a unit::ModuleScope>,
    class_sites: Option<&'a ResolvedClassSites>,
    in_captured_module: bool,
    fn_indices: &'a BTreeMap<String, usize>,
    dep_builtins: &'a BTreeMap<String, (String, usize)>,
    class_method_indices: &'a BTreeMap<String, usize>,
    classes: &'a classes::ClassRuntime,
    std_unqualified: &'a BTreeMap<String, (&'static str, usize)>,
    host_fn_indices: &'a BTreeMap<String, usize>,
    op_to_effect: &'a BTreeMap<String, Vec<String>>,
    custom_host_effects: &'a BTreeSet<String>,
}

impl<'a> LowerCtx<'a> {
    fn from_program(program: &'a Program) -> Self {
        static EMPTY_DEP_BUILTINS: std::sync::OnceLock<BTreeMap<String, (String, usize)>> =
            std::sync::OnceLock::new();
        Self {
            scope: None,
            class_sites: None,
            in_captured_module: false,
            fn_indices: &program.fn_indices,
            dep_builtins: EMPTY_DEP_BUILTINS.get_or_init(BTreeMap::new),
            class_method_indices: &program.class_method_indices,
            classes: &program.classes,
            std_unqualified: &program.std_unqualified,
            host_fn_indices: &program.host_fn_indices,
            op_to_effect: &program.op_to_effect,
            custom_host_effects: &program.custom_host_effects,
        }
    }

    fn resolve_global_target(&self, name: &str) -> EvalGlobalTarget {
        if self.in_captured_module {
            if let Some(&idx) = self.fn_indices.get(name) {
                return EvalGlobalTarget::FnIdx(idx);
            }
            if let Some((canonical, arity)) = self.dep_builtins.get(name) {
                return EvalGlobalTarget::Builtin {
                    canonical: Name::from(canonical.as_str()),
                    arity: *arity,
                };
            }
            return EvalGlobalTarget::Unresolved;
        }
        if let Some(&idx) = self.fn_indices.get(name) {
            return EvalGlobalTarget::FnIdx(idx);
        }
        if self
            .scope
            .is_some_and(|scope| scope.is_haskell_function(name))
        {
            return EvalGlobalTarget::Missing;
        }
        if let Some(&idx) = self.class_method_indices.get(name) {
            return EvalGlobalTarget::ClassMethod {
                name: self.class_method_key(name),
                idx,
            };
        }
        if matches!(name, "show" | "eq" | "compare" | "not") {
            let arity = if name == "show" || name == "not" {
                1
            } else {
                2
            };
            return EvalGlobalTarget::Builtin {
                canonical: Name::from(name),
                arity,
            };
        }
        if let Some(&(canonical, arity)) = self.std_unqualified.get(name) {
            return EvalGlobalTarget::Builtin {
                canonical: Name::from(canonical),
                arity,
            };
        }
        if let Some(&idx) = self.host_fn_indices.get(name) {
            return EvalGlobalTarget::HostFnIdx(idx);
        }
        match self.scope {
            Some(_) => EvalGlobalTarget::Missing,
            None => EvalGlobalTarget::Unresolved,
        }
    }

    /// The name under which the program holds the class method that `name` refers to.
    fn class_method_key(&self, name: &str) -> Rc<str> {
        self.scope
            .and_then(|scope| scope.class_method_keys.get(name).cloned())
            .unwrap_or_else(|| Rc::from(name))
    }

    fn resolve_effect_name(&self, explicit: Option<&str>, op: &str) -> Option<Rc<str>> {
        if let Some(e) = explicit {
            return Some(Rc::from(e));
        }
        let candidates = self.op_to_effect.get(op)?;
        if candidates.len() == 1 {
            Some(Rc::from(candidates[0].as_str()))
        } else {
            None
        }
    }

    fn is_host_effect(&self, eff_name: &str) -> bool {
        is_protected_host_effect(eff_name) || self.custom_host_effects.contains(eff_name)
    }
}

fn lower_pattern(
    pat: &Pattern,
    locals: &mut BTreeSet<String>,
    binding_count: &mut usize,
) -> EvalPattern {
    match pat {
        Pattern::Wildcard => EvalPattern::Wildcard,
        Pattern::Var(name) => {
            locals.insert(name.clone());
            *binding_count += 1;
            EvalPattern::Var(Rc::from(name.as_str()))
        }
        Pattern::Lazy(inner) => {
            EvalPattern::Lazy(Box::new(lower_pattern(&inner.node, locals, binding_count)))
        }
        Pattern::Unit => EvalPattern::Unit,
        Pattern::Bool(b) => EvalPattern::Bool(*b),
        Pattern::Nat(n) => EvalPattern::Nat {
            nat: n.clone(),
            as_int: BigInt::from_nat(n.clone()),
        },
        Pattern::NegNat(n) => EvalPattern::NegNat(BigInt::from_nat(n.clone()).negate()),
        Pattern::Rat(r) => EvalPattern::Rat(r.clone()),
        Pattern::NegRat(r) => EvalPattern::NegRat(r.negate()),
        Pattern::Char(c) => EvalPattern::Char(*c),
        Pattern::String(s) => EvalPattern::String(s.clone()),
        Pattern::Symbol(s) => EvalPattern::Symbol(s.clone()),
        Pattern::Tuple(ps) => {
            let lowered: Vec<EvalPattern> = ps
                .iter()
                .map(|p| lower_pattern(&p.node, locals, binding_count))
                .collect();
            EvalPattern::Tuple(lowered.into_boxed_slice())
        }
        Pattern::List(ps) => {
            let lowered: Vec<EvalPattern> = ps
                .iter()
                .map(|p| lower_pattern(&p.node, locals, binding_count))
                .collect();
            EvalPattern::List(lowered.into_boxed_slice())
        }
        Pattern::Cons(h, t) => EvalPattern::Cons(
            Box::new(lower_pattern(&h.node, locals, binding_count)),
            Box::new(lower_pattern(&t.node, locals, binding_count)),
        ),
        Pattern::Con { name, args } => {
            let lowered: Vec<EvalPattern> = args
                .iter()
                .map(|p| lower_pattern(&p.node, locals, binding_count))
                .collect();
            EvalPattern::Con {
                name: Rc::from(name.as_str()),
                args: lowered.into_boxed_slice(),
            }
        }
        Pattern::Record { name, fields } => {
            let lowered: Vec<(Rc<str>, EvalPattern)> = fields
                .iter()
                .map(|(fname, fpat)| {
                    (
                        Rc::from(fname.as_str()),
                        lower_pattern(&fpat.node, locals, binding_count),
                    )
                })
                .collect();
            EvalPattern::Record {
                name: Rc::from(name.as_str()),
                fields: lowered.into_boxed_slice(),
            }
        }
        Pattern::Or(ps) => {
            let lowered: Vec<EvalPattern> = ps
                .iter()
                .map(|p| lower_pattern(&p.node, locals, binding_count))
                .collect();
            EvalPattern::Or(lowered.into_boxed_slice())
        }
        Pattern::AnonRecord { fields, rest } => {
            let lowered: Vec<(Rc<str>, EvalPattern)> = fields
                .iter()
                .map(|(fname, fpat)| {
                    (
                        Rc::from(fname.as_str()),
                        lower_pattern(&fpat.node, locals, binding_count),
                    )
                })
                .collect();
            let rest = rest.as_ref().map(|r| {
                locals.insert(r.clone());
                *binding_count += 1;
                Rc::from(r.as_str())
            });
            EvalPattern::AnonRecord {
                fields: lowered.into_boxed_slice(),
                rest,
            }
        }
    }
}

fn lower_eq_body(body: &EqBody, locals: &BTreeSet<String>, ctx: &LowerCtx<'_>) -> EvalEqBody {
    match body {
        EqBody::Simple(e) => EvalEqBody::Simple(lower_expr(e, locals, ctx)),
        EqBody::With {
            scrutinee,
            branches,
        } => {
            let fake_case = Spanned::new(
                Expr::Case {
                    scrutinee: scrutinee.clone(),
                    branches: branches.clone(),
                },
                scrutinee.span,
            );
            EvalEqBody::Simple(lower_expr(&fake_case, locals, ctx))
        }
        EqBody::Guarded(guards) => {
            let lowered: Vec<EvalGuardBranch> = guards
                .iter()
                .map(|g| {
                    let cond = match &g.node.cond.node {
                        GuardCond::Otherwise => EvalGuardCond::Otherwise,
                        GuardCond::Expr(e) => EvalGuardCond::Expr(lower_expr(e, locals, ctx)),
                    };
                    EvalGuardBranch {
                        cond,
                        body: lower_expr(&g.node.body, locals, ctx),
                    }
                })
                .collect();
            EvalEqBody::Guarded(Rc::from(lowered))
        }
    }
}

fn lower_where_template(
    last_eq: &FunEq,
    outer_locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> (Option<Rc<EvalWhereTemplate>>, BTreeSet<String>) {
    if last_eq.where_clauses.is_empty() {
        return (None, outer_locals.clone());
    }
    let mut where_eqs: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
    let mut where_sigs: BTreeMap<String, TypeExpr> = BTreeMap::new();
    for wc in &last_eq.where_clauses {
        for item in &wc.node {
            match &item.node {
                WhereItem::Eq(weq) => {
                    where_eqs
                        .entry(weq.name.clone())
                        .or_default()
                        .push(weq.clone());
                }
                WhereItem::Sig { name, ty, .. } => {
                    where_sigs.insert(name.clone(), ty.node.clone());
                }
            }
        }
    }
    if where_eqs.is_empty() {
        return (None, outer_locals.clone());
    }

    let mut where_locals = outer_locals.clone();
    for wname in where_eqs.keys() {
        where_locals.insert(wname.clone());
    }

    let mut thunks = Vec::new();
    let mut fns = Vec::new();
    for (wname, weqs) in where_eqs {
        let arity = weqs.first().map_or(0, |e| e.params.len());
        let sig_ty = where_sigs.get(&wname);
        if arity == 0
            && weqs.len() == 1
            && let EqBody::Simple(body_expr) = &weqs[0].body
        {
            thunks.push(EvalWhereThunkSpec {
                trace_name: Rc::from(format!("thunk:{wname}")),
                name: wname,
                expr: lower_expr(body_expr, &where_locals, ctx),
                type_hint: sig_ty.and_then(type_expr_hint_from),
                raw_expr: Rc::new(body_expr.clone()),
                raw_type: sig_ty.cloned(),
            });
        } else {
            let mut lazy_params = vec![false; arity];
            for eq in &weqs {
                for (i, p) in eq.params.iter().enumerate() {
                    if matches!(p.node, Pattern::Lazy(_)) {
                        lazy_params[i] = true;
                    }
                }
            }
            let return_type = sig_ty.map(|t| extract_ret_type(t, arity));
            let return_type_hint = return_type.as_ref().and_then(type_expr_hint_from);
            let lowered_weqs = lower_fun_eqs(&weqs, &where_locals, ctx);
            fns.push(EvalWhereFnSpec {
                name: wname.clone(),
                fn_def_template: Rc::new(FnDef {
                    name: wname,
                    arity,
                    lazy_params: Rc::from(lazy_params),
                    return_type,
                    return_type_hint,
                    is_caf: false,
                    equations: lowered_weqs,
                    raw_equations: Rc::from(weqs),
                    captured_env: None,
                }),
            });
        }
    }

    (
        Some(Rc::new(EvalWhereTemplate { thunks, fns })),
        where_locals,
    )
}

fn lower_fun_eqs(
    eqs: &[FunEq],
    outer_locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> Rc<[EvalFunEq]> {
    if eqs.is_empty() {
        return Rc::from([]);
    }
    let (where_template, fn_locals) = match eqs.last() {
        Some(last_eq) => lower_where_template(last_eq, outer_locals, ctx),
        None => (None, outer_locals.clone()),
    };
    let last_idx = eqs.len() - 1;
    let mut lowered = Vec::with_capacity(eqs.len());
    for (idx, eq) in eqs.iter().enumerate() {
        let mut eq_locals = fn_locals.clone();
        let mut binding_hint = 0usize;
        let params: Vec<EvalPattern> = eq
            .params
            .iter()
            .map(|p| lower_pattern(&p.node, &mut eq_locals, &mut binding_hint))
            .collect();
        let body = lower_eq_body(&eq.body, &eq_locals, ctx);
        lowered.push(EvalFunEq {
            params: Rc::from(params),
            binding_hint,
            body,
            where_template: if idx == last_idx {
                where_template.clone()
            } else {
                None
            },
        });
    }
    Rc::from(lowered)
}

/// The standard method `expr` names, before instance selection.
fn standard_canonical(
    expr: &Expr,
    locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> Option<Rc<str>> {
    match expr {
        Expr::Var(name) if !locals.contains(name) => match ctx.resolve_global_target(name) {
            EvalGlobalTarget::Builtin { canonical, .. } => Some(Rc::from(canonical.as_str())),
            EvalGlobalTarget::ClassMethod { .. } => {
                let &(canonical, _) = ctx.std_unqualified.get(name)?;
                Some(Rc::from(canonical))
            }
            _ => None,
        },
        Expr::Qualified(segments) => Some(Rc::from(
            crate::stdlib::lookup_qualified_segs(segments)?.canonical,
        )),
        Expr::FieldAccess { target, field } => {
            let (root, rest) = extract_field_chain(&target.node, field)?;
            if locals.contains(root) || ctx.fn_indices.contains_key(root) {
                return None;
            }
            let segments: Vec<String> = std::iter::once(root)
                .chain(rest)
                .map(str::to_owned)
                .collect();
            Some(Rc::from(
                crate::stdlib::lookup_qualified_segs(&segments)?.canonical,
            ))
        }
        _ => None,
    }
}

/// The builtin implementing the standard method `canonical` for the
/// instances in `classes`.
fn specialize_standard(
    canonical: &str,
    classes: &BTreeMap<String, &'static str>,
) -> Option<(&'static str, usize)> {
    match canonical {
        "Arrow.arr" => crate::stdlib::arrow_arr_target(classes).map(|target| (target, 1)),
        "ArrowApply.appA" => crate::stdlib::arrow_apply_target(classes),
        "ArrowZero.zeroArrow" => crate::stdlib::arrow_zero_target(classes),
        "Category.cid" => crate::stdlib::category_cid_target(classes).map(|target| (target, 0)),
        "Effect.runWriter" => match classes.get("Monoid").copied() {
            Some("String") => Some(("Effect.runWriter::String", 1)),
            Some("Text") => Some(("Effect.runWriter::Text", 1)),
            Some("ByteString") => Some(("Effect.runWriter::ByteString", 1)),
            Some("Bytes") => Some(("Effect.runWriter::Bytes", 1)),
            Some("Unit") => Some(("Effect.runWriter::Unit", 1)),
            Some("Ordering") => Some(("Effect.runWriter::Ordering", 1)),
            Some("Set") => Some(("Effect.runWriter::Set", 1)),
            Some("Map") => Some(("Effect.runWriter::Map", 1)),
            Some("IntSet") => Some(("Effect.runWriter::IntSet", 1)),
            Some("IntMap") => Some(("Effect.runWriter::IntMap", 1)),
            Some("Seq") => Some(("Effect.runWriter::Seq", 1)),
            _ => None,
        },
        "Effect.execWriter" => match classes.get("Monoid").copied() {
            Some("String") => Some(("Effect.execWriter::String", 1)),
            Some("Text") => Some(("Effect.execWriter::Text", 1)),
            Some("ByteString") => Some(("Effect.execWriter::ByteString", 1)),
            Some("Bytes") => Some(("Effect.execWriter::Bytes", 1)),
            Some("Unit") => Some(("Effect.execWriter::Unit", 1)),
            Some("Ordering") => Some(("Effect.execWriter::Ordering", 1)),
            Some("Set") => Some(("Effect.execWriter::Set", 1)),
            Some("Map") => Some(("Effect.execWriter::Map", 1)),
            Some("IntSet") => Some(("Effect.execWriter::IntSet", 1)),
            Some("IntMap") => Some(("Effect.execWriter::IntMap", 1)),
            Some("Seq") => Some(("Effect.execWriter::Seq", 1)),
            _ => None,
        },
        "Effect.listen" => match classes.get("Monoid").copied() {
            Some("String") => Some(("Effect.listen::String", 1)),
            Some("Text") => Some(("Effect.listen::Text", 1)),
            Some("ByteString") => Some(("Effect.listen::ByteString", 1)),
            Some("Bytes") => Some(("Effect.listen::Bytes", 1)),
            Some("Unit") => Some(("Effect.listen::Unit", 1)),
            Some("Ordering") => Some(("Effect.listen::Ordering", 1)),
            Some("Set") => Some(("Effect.listen::Set", 1)),
            Some("Map") => Some(("Effect.listen::Map", 1)),
            Some("IntSet") => Some(("Effect.listen::IntSet", 1)),
            Some("IntMap") => Some(("Effect.listen::IntMap", 1)),
            Some("Seq") => Some(("Effect.listen::Seq", 1)),
            _ => None,
        },
        "Monad.filterM" => match classes.get("Monad").copied() {
            Some("Maybe") => Some(("Monad.filterM::Maybe", 2)),
            Some("Either") => Some(("Monad.filterM::Either", 2)),
            Some("List") => Some(("Monad.filterM::List", 2)),
            Some("NonEmpty") => Some(("Monad.filterM::NonEmpty", 2)),
            Some("Identity") => Some(("Monad.filterM::Identity", 2)),
            _ => None,
        },
        "Monad.foldM" => match classes.get("Monad").copied() {
            Some("Maybe") => Some(("Monad.foldM::Maybe", 3)),
            Some("Either") => Some(("Monad.foldM::Either", 3)),
            Some("List") => Some(("Monad.foldM::List", 3)),
            Some("NonEmpty") => Some(("Monad.foldM::NonEmpty", 3)),
            Some("Identity") => Some(("Monad.foldM::Identity", 3)),
            _ => None,
        },
        _ => crate::stdlib::alternative_target(canonical, classes),
    }
}

fn typed_standard_target(
    expr: &Expr,
    locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
    classes: &BTreeMap<String, &'static str>,
) -> Option<(&'static str, usize)> {
    specialize_standard(&standard_canonical(expr, locals, ctx)?, classes)
}

fn lower_expr(expr: &Spanned<Expr>, locals: &BTreeSet<String>, ctx: &LowerCtx<'_>) -> EvalExprRef {
    integers::lower_numbers(expr, locals, ctx)
        .unwrap_or_else(|| lower_selected_expr(expr, locals, ctx))
}

/// The reference `expr` to a builtin that compares values by an instance of its signature.
fn comparison_ref(
    expr: &Spanned<Expr>,
    locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> Option<classes::ComparisonRef> {
    let is_joined = || {
        let sites = ctx.class_sites;
        sites.is_some_and(|sites| sites.numbers.is_joined(expr.span))
    };
    if !ctx.classes.has_written_comparison() && !is_joined() {
        return None;
    }
    let canonical = standard_canonical(&expr.node, locals, ctx)?;
    let builtin = crate::stdlib::lookup_by_canonical(&canonical)?;
    let (constraints, _) = builtin.signature.split_once("=>")?;
    let class = constraints
        .split(['(', ')', ',', ' '])
        .find(|word| matches!(*word, "Eq" | "Ord" | "Semigroup" | "Monoid"))?;
    ctx.classes.comparison_ref(
        ctx.class_sites,
        (canonical, builtin.arity),
        class,
        expr.span,
    )
}

/// Lowers an expression whose numbers are lowered (see [`integers::lower_numbers`]).
fn lower_selected_expr(
    expr: &Spanned<Expr>,
    locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> EvalExprRef {
    let comparison = comparison_ref(expr, locals, ctx).map(Rc::new);
    let joined = match comparison {
        Some(reference) if !reference.is_joined() => {
            return EvalExprRef::new(EvalExpr::Comparison(reference));
        }
        joined => joined,
    };
    if let Some(sites) = ctx.class_sites
        && let Some(canonical) = written_canonical(expr, locals, ctx)
        && let Some(reference) = ctx.classes.standard_ref(sites, &canonical, expr.span)
    {
        let fallback = lower_unwritten_expr(expr, locals, ctx);
        return ctx.classes.standard_expr(
            reference,
            joined.as_ref(),
            sites,
            &canonical,
            expr.span,
            fallback,
        );
    }
    let builtin = lower_unwritten_expr(expr, locals, ctx);
    classes::or_joined(joined.as_ref(), builtin)
}

/// The canonical name of the method or function of the standard library that `expr` names,
/// when the program writes an instance of a standard class (Emet ADR 0156).
fn written_canonical(
    expr: &Spanned<Expr>,
    locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> Option<Rc<str>> {
    if !ctx.classes.has_written_standard() {
        return None;
    }
    if let Some(canonical) = standard_canonical(&expr.node, locals, ctx) {
        return Some(canonical);
    }
    // A module that another one imports has no names for the methods of the standard library.
    let Expr::Var(name) = &expr.node else {
        return None;
    };
    if locals.contains(name)
        || !matches!(
            ctx.resolve_global_target(name),
            EvalGlobalTarget::Unresolved
        )
    {
        return None;
    }
    let &(canonical, _) = ctx.std_unqualified.get(name)?;
    crate::standard_classes::method_of(canonical)?;
    Some(Rc::from(canonical))
}

/// Lowers an expression that uses no written instance of a standard class.
fn lower_unwritten_expr(
    expr: &Spanned<Expr>,
    locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> EvalExprRef {
    if let Some(sites) = ctx.class_sites {
        if let Some(classes) = sites.concrete.get(&expr.span)
            && let Some((canonical, arity)) =
                typed_standard_target(&expr.node, locals, ctx, classes)
        {
            return EvalExprRef::new(EvalExpr::Qualified(EvalQualifiedTarget::Builtin {
                canonical: Name::from(canonical),
                arity,
            }));
        }
        if let Expr::Var(name) = &expr.node
            && !locals.contains(name)
            && let Some(method) = ctx.classes.method_ref(sites, name, expr.span)
        {
            let fallback = lower_expr_node(expr, locals, ctx);
            return EvalExprRef::new(EvalExpr::DeclaredMethod(Rc::new(method.or_else(fallback))));
        }
        // A standard method whose instance depends on the enclosing
        // function's evidence (Emet ADR 0054).
        let params = ctx.classes.standard_params(sites, expr.span);
        if !params.is_empty()
            && let Some(canonical) = standard_canonical(&expr.node, locals, ctx)
        {
            return EvalExprRef::new(EvalExpr::EvidenceMethod {
                canonical: Name::from(canonical),
                params: Rc::from(params),
                fallback: lower_expr_node(expr, locals, ctx),
            });
        }
        // A reference to a constrained function passes the evidence the
        // type checker resolved for it.
        if let Expr::Var(name) = &expr.node
            && !locals.contains(name)
            && let Some(evidence) = sites.calls.get(&expr.span)
            && let EvalGlobalTarget::FnIdx(fn_idx) = ctx.resolve_global_target(name)
        {
            return EvalExprRef::new(EvalExpr::EvidenceFn(Rc::new(ctx.classes.function_ref(
                fn_idx,
                evidence,
                (sites, expr.span),
            ))));
        }
        if ctx.scope.is_some()
            && matches!(expr.node, Expr::Qualified(_) | Expr::FieldAccess { .. })
            && let Some(evidence) = sites.calls.get(&expr.span)
            && let EvalExpr::Var {
                global_target: EvalGlobalTarget::FnIdx(fn_idx),
                ..
            } = &*lower_expr_node(expr, locals, ctx)
        {
            return EvalExprRef::new(EvalExpr::EvidenceFn(Rc::new(ctx.classes.function_ref(
                *fn_idx,
                evidence,
                (sites, expr.span),
            ))));
        }
    }
    lower_expr_node(expr, locals, ctx)
}

/// The function of one equation that a lambda stands for (Emet ADR 0079).
fn lower_lambda(
    params: &[Spanned<Pattern>],
    body: &Spanned<Expr>,
    locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> Rc<FnDef> {
    let mut lambda_locals = locals.clone();
    let mut binding_hint = 0usize;
    let patterns: Vec<EvalPattern> = params
        .iter()
        .map(|p| lower_pattern(&p.node, &mut lambda_locals, &mut binding_hint))
        .collect();
    let lazy_params: Vec<bool> = params
        .iter()
        .map(|p| matches!(p.node, Pattern::Lazy(_)))
        .collect();
    let raw = FunEq {
        annotations: Vec::new(),
        name: LAMBDA_NAME.to_owned(),
        is_lazy: false,
        params: params.to_vec(),
        body: EqBody::Simple(body.clone()),
        where_clauses: Vec::new(),
    };
    Rc::new(FnDef {
        name: LAMBDA_NAME.to_owned(),
        arity: params.len(),
        lazy_params: Rc::from(lazy_params),
        return_type: None,
        return_type_hint: None,
        is_caf: false,
        equations: Rc::from([EvalFunEq {
            params: Rc::from(patterns),
            binding_hint,
            body: EvalEqBody::Simple(lower_expr(body, &lambda_locals, ctx)),
            where_template: None,
        }]),
        raw_equations: Rc::from([raw]),
        captured_env: None,
    })
}

/// The name of the function of a lambda in traces and runtime diagnostics.
const LAMBDA_NAME: &str = "<lambda>";

fn lower_expr_node(
    expr: &Spanned<Expr>,
    locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> EvalExprRef {
    let lowered = match &expr.node {
        Expr::Unit => EvalExpr::Unit,
        Expr::Nat(n) => EvalExpr::Nat(n.clone()),
        Expr::Rat(r) => EvalExpr::Rat(r.clone()),
        Expr::Char(c) => EvalExpr::Char(*c),
        Expr::String(s) => EvalExpr::String(s.clone()),
        Expr::Symbol(s) => EvalExpr::Symbol(s.clone()),
        Expr::Con(name) => {
            if name == "True" {
                EvalExpr::Bool(true)
            } else if name == "False" {
                EvalExpr::Bool(false)
            } else {
                EvalExpr::Con(Rc::from(name.as_str()))
            }
        }
        Expr::Var(name) => {
            let is_local = locals.contains(name);
            let global_target = if is_local {
                EvalGlobalTarget::Unresolved
            } else {
                ctx.resolve_global_target(name)
            };
            EvalExpr::Var {
                name: Rc::from(name.as_str()),
                is_local,
                in_captured_module: ctx.in_captured_module,
                global_target,
            }
        }
        Expr::Qualified(segs) => {
            if let Some(spec) = crate::stdlib::lookup_qualified_segs(segs) {
                EvalExpr::Qualified(EvalQualifiedTarget::Builtin {
                    canonical: Name::from(spec.canonical),
                    arity: spec.arity,
                })
            } else if segs.len() >= 2
                && let Some(sym) = segs.last()
                && crate::stdlib::is_std_module(&segs[..segs.len() - 1])
                && sym.chars().next().is_some_and(char::is_uppercase)
            {
                EvalExpr::Con(Rc::from(sym.as_str()))
            } else if let Some(scope) = ctx.scope
                && let Some((sym, qualifier)) = segs.split_last()
            {
                scope.lower_qualified(&qualifier.join("::"), &segs[0], sym)
            } else {
                let len = segs.len();
                let mod_full: Rc<str> = if len >= 2 {
                    Rc::from(segs[..len - 1].join("::").as_str())
                } else {
                    Rc::from("")
                };
                let mod_prev: Option<Rc<str>> = if len >= 2 {
                    Some(Rc::from(segs[len - 2].as_str()))
                } else {
                    None
                };
                let mod_first: Rc<str> = segs
                    .first()
                    .map_or_else(|| Rc::from(""), |s| Rc::from(s.as_str()));
                let sym: Rc<str> = segs
                    .last()
                    .map_or_else(|| Rc::from(""), |s| Rc::from(s.as_str()));
                let joined_dot: Rc<str> = Rc::from(segs.join(".").as_str());
                EvalExpr::Qualified(EvalQualifiedTarget::Fallback {
                    mod_full,
                    mod_prev,
                    mod_first,
                    sym,
                    joined_dot,
                })
            }
        }
        Expr::Tuple(elems) => {
            if elems.is_empty() {
                EvalExpr::Unit
            } else {
                let lowered_elems: Vec<EvalExprRef> =
                    elems.iter().map(|e| lower_expr(e, locals, ctx)).collect();
                EvalExpr::Tuple(Rc::from(lowered_elems))
            }
        }
        Expr::List(elems) => {
            let lowered_elems: Vec<EvalExprRef> =
                elems.iter().map(|e| lower_expr(e, locals, ctx)).collect();
            EvalExpr::List(Rc::from(lowered_elems))
        }
        Expr::Record { name, fields } => {
            let lowered_fields: Vec<(Rc<str>, EvalExprRef)> = fields
                .iter()
                .map(|(k, v)| (Rc::from(k.as_str()), lower_expr(v, locals, ctx)))
                .collect();
            EvalExpr::Record {
                name: Rc::from(name.as_str()),
                fields: Rc::from(lowered_fields),
            }
        }
        Expr::AnonRecord { fields } => {
            let lowered_fields: Vec<(Rc<str>, EvalExprRef)> = fields
                .iter()
                .map(|(k, v)| (Rc::from(k.as_str()), lower_expr(v, locals, ctx)))
                .collect();
            EvalExpr::AnonRecord {
                fields: Rc::from(lowered_fields),
            }
        }
        Expr::RecordUpdate { base, ops } => {
            let lowered_base = lower_expr(base, locals, ctx);
            let lowered_ops: Vec<(Rc<str>, bool, EvalExprRef)> = ops
                .iter()
                .map(|op| {
                    (
                        Rc::from(op.field.as_str()),
                        op.is_update,
                        lower_expr(&op.value, locals, ctx),
                    )
                })
                .collect();
            EvalExpr::RecordUpdate {
                base: lowered_base,
                ops: Rc::from(lowered_ops),
            }
        }
        Expr::FieldAccess { target, field } => {
            if let Some(scope) = ctx.scope
                && let Some((root, rest)) = extract_field_chain(&target.node, field)
                && !locals.contains(root)
                && !scope.functions.contains_key(root)
                && let Some(qualified) = scope.lower_field_chain(root, &rest)
            {
                return EvalExprRef::new(qualified);
            }
            let lowered_target = lower_expr(target, locals, ctx);
            if let Some((root_var, rest_segs)) = extract_field_chain(&target.node, field) {
                let root_is_local = locals.contains(root_var);
                let (mod_key, sym) = match rest_segs.split_last() {
                    Some((last, prefix)) => {
                        let key = if prefix.is_empty() {
                            root_var.to_owned()
                        } else {
                            format!("{root_var}::{}", prefix.join("::"))
                        };
                        (key, *last)
                    }
                    None => (root_var.to_owned(), field.as_str()),
                };
                let fallback_mod_key = rest_segs
                    .len()
                    .checked_sub(2)
                    .map(|idx| Rc::from(rest_segs[idx]));
                EvalExpr::FieldChain {
                    root_var: Rc::from(root_var),
                    root_is_local,
                    in_captured_module: ctx.in_captured_module,
                    target: lowered_target,
                    field: Rc::from(field.as_str()),
                    mod_key: Rc::from(mod_key.as_str()),
                    fallback_mod_key,
                    sym: Rc::from(sym),
                }
            } else {
                EvalExpr::FieldAccess {
                    target: lowered_target,
                    field: Rc::from(field.as_str()),
                }
            }
        }
        Expr::Neg(inner) => EvalExpr::Neg(lower_expr(inner, locals, ctx)),
        Expr::Lazy(inner) => EvalExpr::Lazy(lower_expr(inner, locals, ctx)),
        Expr::App(first, _) => {
            let mut spine = Vec::new();
            let mut cur = expr;
            let mut range = first.span;
            while let Expr::App(f, a) = &cur.node {
                spine.push(lower_expr(a, locals, ctx));
                range = f.span;
                cur = f;
            }
            spine.reverse();
            EvalExpr::App {
                head: lower_expr(cur, locals, ctx),
                args: Rc::from(spine),
                range,
            }
        }
        Expr::BinOp { op, lhs, rhs } => {
            let l = lower_expr(lhs, locals, ctx);
            let r = lower_expr(rhs, locals, ctx);
            if let Some(name) = CompareOp::operator_name(*op)
                && let Some(reference) = ctx.classes.comparison_ref(
                    ctx.class_sites,
                    (Rc::from(name), 2),
                    CompareOp::Operator(*op).kind().class(),
                    expr.span,
                )
            {
                return EvalExprRef::new(EvalExpr::App {
                    head: EvalExprRef::new(EvalExpr::Comparison(Rc::new(reference))),
                    args: Rc::from([l, r]),
                    range: expr.span,
                });
            }
            match op {
                BinOp::And => EvalExpr::ShortCircuit {
                    is_or: false,
                    lhs: l,
                    rhs: r,
                },
                BinOp::Or => EvalExpr::ShortCircuit {
                    is_or: true,
                    lhs: l,
                    rhs: r,
                },
                other => EvalExpr::BinOp {
                    op: *other,
                    lhs: if *other == BinOp::Pow {
                        integers::power_base(l, expr.span, ctx)
                    } else {
                        l
                    },
                    rhs: r,
                    ty: integers::operator_ty(*other, expr.span, ctx),
                },
            }
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => EvalExpr::Ternary {
            cond: lower_expr(cond, locals, ctx),
            then_br: lower_expr(then_br, locals, ctx),
            else_br: lower_expr(else_br, locals, ctx),
        },
        Expr::Case {
            scrutinee,
            branches,
        } => {
            let lowered_branches: Vec<EvalCaseBranch> = branches
                .iter()
                .map(|b| {
                    let mut br_locals = locals.clone();
                    let mut binding_hint = 0usize;
                    let pat = lower_pattern(&b.node.pat.node, &mut br_locals, &mut binding_hint);
                    let body = lower_eq_body(&b.node.body, &br_locals, ctx);
                    EvalCaseBranch {
                        pat,
                        binding_hint,
                        body,
                    }
                })
                .collect();
            EvalExpr::Case {
                scrutinee: lower_expr(scrutinee, locals, ctx),
                branches: Rc::from(lowered_branches),
            }
        }
        Expr::Assume { cond, body } => EvalExpr::Assume {
            cond: lower_expr(cond, locals, ctx),
            body: lower_expr(body, locals, ctx),
        },
        Expr::Perform { effect, op, args } => {
            let lowered_args: Vec<EvalExprRef> =
                args.iter().map(|a| lower_expr(a, locals, ctx)).collect();
            EvalExpr::Perform {
                effect: effect.as_deref().map(Rc::from),
                op: Rc::from(op.as_str()),
                args: Rc::from(lowered_args),
            }
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            let too_many_returns = return_clauses.len() > 1;
            let return_clause = return_clauses.first().map(|rc| {
                let mut ret_locals = locals.clone();
                let mut binding_hint = 0usize;
                let pat = lower_pattern(&rc.node.pat.node, &mut ret_locals, &mut binding_hint);
                let rbody = lower_expr(&rc.node.body, &ret_locals, ctx);
                Rc::new(EvalReturnClause {
                    pat,
                    binding_hint,
                    body: rbody,
                })
            });
            let lowered_ops: Vec<EvalHandlerOp> = op_clauses
                .iter()
                .map(|oc| {
                    let mut op_locals = locals.clone();
                    op_locals.insert("__resume".to_owned());
                    let mut _hint = 0usize;
                    let params: Vec<EvalPattern> = oc
                        .node
                        .params
                        .iter()
                        .map(|p| lower_pattern(&p.node, &mut op_locals, &mut _hint))
                        .collect();
                    let kind = classify_handler_clause(&oc.node.body.node);
                    let tail_resume_arg = if matches!(kind, HandlerKind::TailResumptive)
                        && let Expr::App(callee, resume_arg) = &oc.node.body.node
                        && matches!(callee.node, Expr::Resume)
                    {
                        Some(lower_expr(resume_arg, &op_locals, ctx))
                    } else {
                        None
                    };
                    let resolved_eff =
                        ctx.resolve_effect_name(oc.node.effect.as_deref(), &oc.node.op);
                    let is_host_effect = resolved_eff
                        .as_deref()
                        .is_some_and(|e| ctx.is_host_effect(e));
                    EvalHandlerOp {
                        effect: resolved_eff,
                        is_host_effect,
                        op: Rc::from(oc.node.op.as_str()),
                        params: Rc::from(params),
                        kind,
                        body: lower_expr(&oc.node.body, &op_locals, ctx),
                        tail_resume_arg,
                    }
                })
                .collect();
            EvalExpr::Handle {
                body: lower_expr(body, locals, ctx),
                return_clause,
                op_clauses: Rc::from(lowered_ops),
                too_many_returns,
            }
        }
        Expr::Resume => EvalExpr::Resume,
        Expr::Lambda { params, body } => EvalExpr::Lambda(lower_lambda(params, body, locals, ctx)),
    };
    EvalExprRef::new(lowered)
}

fn import_items_allows(items: &crate::syntax::ImportItems, name: &str) -> bool {
    match items {
        crate::syntax::ImportItems::All => true,
        crate::syntax::ImportItems::Named(list) => list.iter().any(|n| n == name),
        crate::syntax::ImportItems::Module | crate::syntax::ImportItems::Empty => false,
    }
}

fn bind_resolved_eval_import(
    target_key: &str,
    items: &crate::syntax::ImportItems,
    qualified_functions_by_key: &BTreeMap<String, BTreeMap<String, Rc<FnDef>>>,
    qualified_host_functions: &BTreeMap<String, BTreeMap<String, HostFnBinding>>,
    dep_parent_bindings: &mut BTreeMap<String, RuntimeVal>,
) {
    if matches!(
        items,
        crate::syntax::ImportItems::Module | crate::syntax::ImportItems::Empty
    ) {
        return;
    }
    if let Some(rest) = target_key.strip_prefix("std::") {
        let mod_name = rest.replace("::", ".");
        for exp in crate::stdlib::module_exports(&mod_name) {
            if import_items_allows(items, exp.name) {
                dep_parent_bindings.insert(
                    exp.name.to_owned(),
                    RuntimeVal::BuiltinFn {
                        name: Name::from(exp.canonical),
                        arity: exp.arity,
                        args: Fields::default(),
                    },
                );
            }
        }
    } else if let Some(h_fns) = qualified_host_functions.get(target_key) {
        for (fname, binding) in h_fns {
            if import_items_allows(items, fname) {
                dep_parent_bindings.insert(
                    fname.clone(),
                    RuntimeVal::BuiltinFn {
                        name: Name::from(&*binding.canonical_key),
                        arity: binding.arity,
                        args: Fields::default(),
                    },
                );
            }
        }
    } else if let Some(prev_fns) = qualified_functions_by_key.get(target_key) {
        for (fname, fdef) in prev_fns {
            if import_items_allows(items, fname) {
                dep_parent_bindings.insert(
                    fname.clone(),
                    RuntimeVal::PartialFn {
                        fn_def: Rc::clone(fdef),
                        defining: None,
                        args: Fields::default(),
                    },
                );
            }
        }
    }
}

fn extract_gadt_field_types(mut ty: &TypeExpr) -> Vec<TypeExpr> {
    let mut fields = Vec::new();
    while let TypeExpr::Constrained { ty: inner, .. } = ty {
        ty = &inner.node;
    }
    while let TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } = ty {
        fields.push(param.node.clone());
        ty = &ret.node;
    }
    fields
}

fn count_type_arrows(mut ty: &TypeExpr) -> usize {
    while let TypeExpr::Constrained { ty: inner, .. } = ty {
        ty = &inner.node;
    }
    match ty {
        TypeExpr::Fun { ret, .. } | TypeExpr::DepFun { ret, .. } => {
            1 + count_type_arrows(&ret.node)
        }
        _ => 0,
    }
}

fn find_class_param_arg_pos(mut ty: &TypeExpr, class_params: &[&str]) -> Option<usize> {
    while let TypeExpr::Constrained { ty: inner, .. } = ty {
        ty = &inner.node;
    }
    let mut idx = 0usize;
    loop {
        match ty {
            TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
                if type_expr_mentions_any(&param.node, class_params) {
                    return Some(idx);
                }
                idx += 1;
                ty = &ret.node;
            }
            _ => return None,
        }
    }
}

fn type_expr_mentions_any(ty: &TypeExpr, names: &[&str]) -> bool {
    match ty {
        TypeExpr::Var(v) => names.contains(&v.as_str()),
        TypeExpr::App(f, a) => {
            type_expr_mentions_any(&f.node, names) || type_expr_mentions_any(&a.node, names)
        }
        TypeExpr::Lazy(inner) | TypeExpr::Refined { base: inner, .. } => {
            type_expr_mentions_any(&inner.node, names)
        }
        TypeExpr::Tuple(xs) => xs.iter().any(|x| type_expr_mentions_any(&x.node, names)),
        _ => false,
    }
}

fn type_expr_head_name(ty: &TypeExpr) -> Option<String> {
    match ty {
        TypeExpr::Lazy(inner) | TypeExpr::Refined { base: inner, .. } => {
            type_expr_head_name(&inner.node)
        }
        TypeExpr::Constrained { ty, .. } | TypeExpr::EffectAnnotated { ty, .. } => {
            type_expr_head_name(&ty.node)
        }
        TypeExpr::Unit => Some("Unit".to_owned()),
        TypeExpr::Tuple(items) if items.len() == 2 => Some("__Tuple2".to_owned()),
        TypeExpr::Tuple(_) => Some("Tuple".to_owned()),
        TypeExpr::Fun { .. } | TypeExpr::DepFun { .. } => Some("__Fun".to_owned()),
        TypeExpr::Con(n) => Some(n.clone()),
        TypeExpr::App(f, _) => type_expr_head_name(&f.node),
        _ => None,
    }
}

fn type_expr_hint_from(ty: &TypeExpr) -> Option<TypeHint> {
    let head = type_expr_head_name(ty)?;
    Some(Rc::new(HintedType {
        head,
        ty: unwrap_sig_wrappers(ty).clone(),
    }))
}

fn unwrap_sig_wrappers(mut ty: &TypeExpr) -> &TypeExpr {
    loop {
        match ty {
            TypeExpr::Constrained { ty: inner, .. }
            | TypeExpr::EffectAnnotated { ty: inner, .. } => ty = &inner.node,
            _ => return ty,
        }
    }
}

fn extract_sig_laziness(mut ty: &TypeExpr) -> Vec<bool> {
    let mut out = Vec::new();
    loop {
        ty = unwrap_sig_wrappers(ty);
        match ty {
            TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
                out.push(matches!(param.node, TypeExpr::Lazy(_)));
                ty = &ret.node;
            }
            _ => break,
        }
    }
    out
}

fn extract_ret_type(mut ty: &TypeExpr, arity: usize) -> TypeExpr {
    ty = unwrap_sig_wrappers(ty);
    for _ in 0..arity {
        match ty {
            TypeExpr::Fun { ret, .. } | TypeExpr::DepFun { ret, .. } => {
                ty = unwrap_sig_wrappers(&ret.node);
            }
            _ => break,
        }
    }
    unwrap_sig_wrappers(ty).clone()
}

/// The number types in a result: `val` with each `Nat` and `Int` in it as the type `ty` has it.
/// `ctor_fields` gives the fields of a constructor. The evaluator and the mSSA VM share this
/// function, so that they return the same value.
pub(crate) fn widen_value_for_type<'a>(
    val: Value,
    ty: Option<&TypeExpr>,
    ctor_fields: &impl Fn(&str) -> Option<&'a CtorFields>,
) -> Value {
    let Some(mut t) = ty else {
        return val;
    };
    while let TypeExpr::Refined { base, .. } | TypeExpr::EffectAnnotated { ty: base, .. } = t {
        t = &base.node;
    }
    match (val, t) {
        (Value::Nat(n), TypeExpr::Con(c)) if c == "Int" => Value::Int(BigInt::from_nat(n)),
        (Value::Nat(n), TypeExpr::Con(c)) if c == "Rat" => Value::Rat(BigRat::from_nat(n)),
        (Value::Int(i), TypeExpr::Con(c)) if c == "Rat" => Value::Rat(BigRat::from_int(i)),
        (Value::List(xs), TypeExpr::App(f, a)) if matches!(&f.node, TypeExpr::Con(c) if c == "List") => {
            Value::List(
                xs.into_iter()
                    .map(|x| widen_value_for_type(x, Some(&a.node), ctor_fields))
                    .collect(),
            )
        }
        (Value::Tuple(xs), TypeExpr::Tuple(ts)) if xs.len() == ts.len() => Value::Tuple(
            xs.into_iter()
                .zip(ts.iter())
                .map(|(x, ty_el)| widen_value_for_type(x, Some(&ty_el.node), ctor_fields))
                .collect(),
        ),
        (
            Value::Data {
                type_name,
                ctor_name,
                type_module,
                mut fields,
                field_names,
            },
            app_ty,
        ) => {
            let ty_args = collect_type_expr_args(app_ty);
            if type_name == "Map" && ty_args.len() == 2 && fields.len() == 1 {
                if let Value::List(entries) = std::mem::replace(&mut fields[0], Value::Unit) {
                    fields[0] = Value::List(
                        entries
                            .into_iter()
                            .map(|entry| match entry {
                                Value::Tuple(mut kv) if kv.len() == 2 => {
                                    let v = kv.pop().unwrap();
                                    let k = kv.pop().unwrap();
                                    Value::Tuple(vec![
                                        widen_value_for_type(k, Some(&ty_args[0]), ctor_fields),
                                        widen_value_for_type(v, Some(&ty_args[1]), ctor_fields),
                                    ])
                                }
                                other => other,
                            })
                            .collect(),
                    );
                }
            } else if type_name == "Set" && ty_args.len() == 1 && fields.len() == 1 {
                if let Value::List(items) = std::mem::replace(&mut fields[0], Value::Unit) {
                    fields[0] = Value::List(
                        items
                            .into_iter()
                            .map(|x| widen_value_for_type(x, Some(&ty_args[0]), ctor_fields))
                            .collect(),
                    );
                }
            } else if let Some(ctor) = ctor_fields(&ctor_name) {
                let map: BTreeMap<String, TypeExpr> =
                    ctor.type_params.iter().cloned().zip(ty_args).collect();
                for (fval, fty) in fields.iter_mut().zip(ctor.field_types.iter()) {
                    let whole = std::mem::replace(fval, Value::Unit);
                    *fval = if map.is_empty() {
                        widen_value_for_type(whole, Some(fty), ctor_fields)
                    } else {
                        let inst_fty = subst_type_expr(fty, &map);
                        widen_value_for_type(whole, Some(&inst_fty), ctor_fields)
                    };
                }
            }
            Value::Data {
                type_name,
                ctor_name,
                type_module,
                fields,
                field_names,
            }
        }
        (other, _) => other,
    }
}

fn collect_type_expr_args(ty: &TypeExpr) -> Vec<TypeExpr> {
    match ty {
        TypeExpr::App(f, a) => {
            let mut args = collect_type_expr_args(&f.node);
            args.push(a.node.clone());
            args
        }
        _ => Vec::new(),
    }
}

pub(crate) fn subst_type_expr(ty: &TypeExpr, map: &BTreeMap<String, TypeExpr>) -> TypeExpr {
    match ty {
        TypeExpr::Var(v) => map.get(v).cloned().unwrap_or_else(|| ty.clone()),
        TypeExpr::App(f, a) => TypeExpr::App(
            Box::new(crate::syntax::Spanned::new(
                subst_type_expr(&f.node, map),
                f.span,
            )),
            Box::new(crate::syntax::Spanned::new(
                subst_type_expr(&a.node, map),
                a.span,
            )),
        ),
        TypeExpr::Tuple(xs) => TypeExpr::Tuple(
            xs.iter()
                .map(|x| crate::syntax::Spanned::new(subst_type_expr(&x.node, map), x.span))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Runtime sandbox hook for protected host effects (`File`, `Net`, `Console`, `Clock`, `Process`)
/// (ADR 0004 §5, ADR 0008).
pub trait HostEffectHandler {
    /// Executes a host effect operation with evaluated arguments and returns a host [`Value`].
    #[allow(clippy::result_large_err)]
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        args: &[Value],
    ) -> Result<Value, Diagnostic>;
}

/// Parses, statically checks, and evaluates `fn_name(args)` in one step.
pub fn compile_and_eval(
    file: &str,
    source: &str,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
) -> Result<EvalResult, DiagnosticBag> {
    compile_and_eval_inner(file, source, fn_name, args, config, None).map(|o| o.result)
}

/// Parses, statically checks, and evaluates `fn_name(args)` using `host` for host effects.
pub fn compile_and_eval_with_host(
    file: &str,
    source: &str,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: &dyn HostEffectHandler,
) -> Result<EvalResult, DiagnosticBag> {
    compile_and_eval_inner(file, source, fn_name, args, config, Some(host)).map(|o| o.result)
}

/// Parses, statically checks, and evaluates `fn_name(args)`, propagating any structured `Exit.exitWith` code.
pub fn compile_and_eval_outcome(
    file: &str,
    source: &str,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<EvalOutcome, DiagnosticBag> {
    compile_and_eval_inner(file, source, fn_name, args, config, host)
}

fn compile_and_eval_inner(
    file: &str,
    source: &str,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<EvalOutcome, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let Some(module) = parse_module(file, source, &mut bag) else {
        return Err(bag);
    };
    let sites = check_module_for_lowering(file, source, &module, &mut bag, None);
    if bag.has_errors(false) {
        return Err(bag);
    }
    let class_sites = BTreeMap::from([("package".to_owned(), sites)]);
    eval_modules_with_host_and_entry(
        &module,
        "package",
        &[],
        &[],
        fn_name,
        args,
        config,
        host,
        Some(&class_sites),
        None,
    )
    .map_err(|diag| DiagnosticBag::new().with(locate_eval_span(diag, file, source)))
}

/// The file name of a run-time diagnostic whose source is not known.
const EVAL_FILE: &str = "<eval>";

/// Gives a run-time diagnostic that carries a source range of the entry
/// module the file name and the line and column (Emet ADR 0135).
fn locate_eval_span(diag: Diagnostic, file: &str, source: &str) -> Diagnostic {
    let span = diag.span();
    if span.file != EVAL_FILE || span.range.end == 0 || span.range.end > source.len() {
        return diag;
    }
    let located = Span::from_source(file, source, span.range.start, span.range.end);
    diag.with_span(located)
}

/// Evaluates `fn_name` with the given forced `args` against a parsed [`Module`].
#[allow(clippy::result_large_err)]
pub fn eval_function(
    module: &Module,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
) -> Result<EvalResult, Diagnostic> {
    eval_function_inner(module, fn_name, args, config, None).map(|o| o.result)
}

/// Evaluates `fn_name` against a parsed [`Module`] using `host` for host effects.
#[allow(clippy::result_large_err)]
pub fn eval_function_with_host(
    module: &Module,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: &dyn HostEffectHandler,
) -> Result<EvalResult, Diagnostic> {
    eval_function_inner(module, fn_name, args, config, Some(host)).map(|o| o.result)
}

/// Evaluates `fn_name` against a parsed [`Module`], returning [`EvalOutcome`] with optional exit code.
#[allow(clippy::result_large_err)]
pub fn eval_function_outcome(
    module: &Module,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<EvalOutcome, Diagnostic> {
    eval_function_inner(module, fn_name, args, config, host)
}

#[allow(clippy::result_large_err)]
fn eval_function_inner(
    module: &Module,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<EvalOutcome, Diagnostic> {
    eval_modules_with_host(module, &[], &[], fn_name, args, config, host)
}

#[allow(clippy::result_large_err)]
pub(crate) fn eval_modules_with_host(
    entry_module: &Module,
    imported: &[ImportedEvalModule],
    host_modules: &[HostModuleSpec],
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<EvalOutcome, Diagnostic> {
    eval_modules_with_host_and_entry(
        entry_module,
        "package",
        imported,
        host_modules,
        fn_name,
        args,
        config,
        host,
        None,
        None,
    )
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub(crate) fn eval_modules_with_host_and_entry(
    entry_module: &Module,
    entry_module_key: &str,
    imported: &[ImportedEvalModule],
    host_modules: &[HostModuleSpec],
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
    class_sites: Option<&BTreeMap<String, ResolvedClassSites>>,
    kept: Option<&KeptProgram>,
) -> Result<EvalOutcome, Diagnostic> {
    let program = kept.and_then(KeptProgram::take).unwrap_or_else(|| {
        Box::new(Program::from_modules_with_entry_and_host(
            entry_module,
            imported,
            host_modules,
            entry_module_key,
            class_sites,
        ))
    });
    let outcome = eval_program_function(&program, fn_name, args, config, host);
    if let Some(kept) = kept {
        kept.put_back(program);
    }
    outcome
}

/// The program of a loaded project between the calls of its functions, so that only the first
/// call lowers the modules. A call takes the program and puts it back, so a call that runs
/// inside another one, or beside it, lowers its own.
#[derive(Default)]
pub(crate) struct KeptProgram(Mutex<Option<MovedProgram>>);

/// A program that no run uses.
struct MovedProgram(Box<Program>);

// SAFETY: every `Rc` of a program is reachable only from the program. A run drops its values
// before the program is put back, and its result is a [`Value`], which has no `Rc`.
// [`KeptProgram::put_back`] empties `PENDING_THUNK`, the variable of the thread where a run
// can leave a thunk. The whole program therefore moves to another thread at once.
unsafe impl Send for MovedProgram {}

impl KeptProgram {
    fn slot(&self) -> MutexGuard<'_, Option<MovedProgram>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(&self) -> Option<Box<Program>> {
        self.slot().take().map(|kept| kept.0)
    }

    fn put_back(&self, program: Box<Program>) {
        program.classes.forget_calls();
        drop(take_pending_thunk());
        let replaced = self.slot().replace(MovedProgram(program));
        drop(replaced);
    }
}

/// A copy of a loaded project lowers its own program.
impl Clone for KeptProgram {
    fn clone(&self) -> Self {
        Self::default()
    }
}

#[allow(clippy::result_large_err)]
fn eval_program_function(
    program: &Program,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<EvalOutcome, Diagnostic> {
    let fn_def = if let Some(f) = program.functions.get(fn_name).cloned() {
        f
    } else if let Some((mod_part, sym)) = fn_name
        .rsplit_once("::")
        .or_else(|| fn_name.rsplit_once('.'))
        && let Some(f) = program
            .qualified_functions
            .get(mod_part)
            .and_then(|m| m.get(sym))
            .cloned()
    {
        f
    } else {
        return Err(Diagnostic::error(
            DiagnosticCode::from_static("E02102"),
            Span::new("<eval>", 1, 1, ByteRange::new(0, 0)),
            format!("undefined function `{fn_name}`"),
        ));
    };
    let runtime_args: Vec<RuntimeVal> = args.into_iter().map(value_to_runtime).collect();
    let ret_ty = fn_def.return_type.clone();
    let mut machine = Machine::new(program, config, host);
    let mut res = machine.run_function(fn_def, runtime_args).map_err(|b| *b)?;
    let exit_code = machine.exit_code;
    if exit_code.is_none() {
        res.value = widen_value_for_type(res.value, ret_ty.as_ref(), &|ctor| {
            program.ctors.get(ctor).map(|def| &def.fields)
        });
    }
    Ok(EvalOutcome {
        result: res,
        exit_code,
    })
}

fn value_to_runtime(val: Value) -> RuntimeVal {
    if let Some(bytes) = bytes_from_public_value(&val) {
        return RuntimeVal::Bytes(bytes);
    }
    match val {
        Value::Unit => RuntimeVal::Unit,
        Value::Bool(b) => RuntimeVal::Bool(b),
        Value::Nat(n) => RuntimeVal::Nat(n),
        Value::Int(i) => RuntimeVal::Int(i),
        Value::Rat(r) => RuntimeVal::Rat(r),
        Value::Float(x) => RuntimeVal::Floating(Floating::Float(x)),
        Value::Double(x) => RuntimeVal::Floating(Floating::Double(x)),
        Value::Char(c) => RuntimeVal::Char(c),
        Value::String(s) => RuntimeVal::String(s),
        Value::ByteString(bytes) => RuntimeVal::ByteString(ByteSlice::new(bytes)),
        Value::Text(text) => RuntimeVal::Text(TextSlice::new(text)),
        Value::Symbol(s) => RuntimeVal::Symbol(s),
        Value::Tuple(xs) => RuntimeVal::Tuple(xs.into_iter().map(value_to_runtime).collect()),
        Value::List(xs) => {
            let mut acc = Rc::new(ListCell::nil());
            for item in xs.into_iter().rev() {
                acc = Rc::new(ListCell::cons(value_to_runtime(item), acc));
            }
            RuntimeVal::List(acc)
        }
        Value::Data {
            type_name,
            ctor_name,
            type_module,
            fields,
            field_names,
        } => RuntimeVal::Data {
            type_name: Name::from(type_name),
            ctor_name: Name::from(ctor_name),
            type_module: type_module.map(Name::from),
            fields: fields.into_iter().map(value_to_runtime).collect(),
            field_names: field_names.map(Rc::new),
            test_registration: None,
        },
        Value::Function(name) => RuntimeVal::Symbol(name),
        Value::HostOpaque { type_tag, handle } => RuntimeVal::HostOpaque { type_tag, handle },
    }
}

/// Converts a value to the public [`Value`], which shares nothing. Each element
/// counts as a step (Emet ADR 0165).
fn runtime_to_value(val: &RuntimeVal, meter: &StepMeter) -> EvalRes<Value> {
    let elem = |val: &RuntimeVal| {
        meter.tick()?;
        runtime_to_value(val, meter)
    };
    let elems = |vals: &[RuntimeVal]| vals.iter().map(elem).collect::<EvalRes<Vec<_>>>();
    Ok(match val {
        RuntimeVal::Bytes(bytes) => crate::runtime::bytes_to_value(bytes.as_slice()),
        RuntimeVal::ByteString(bytes) => Value::ByteString(bytes.as_slice().to_vec()),
        RuntimeVal::Text(text) => Value::Text(text.as_str().to_owned()),
        RuntimeVal::MapTree(tree) => {
            let pairs = tree
                .to_vec()
                .into_iter()
                .map(|(k, v)| Ok(Value::Tuple(vec![elem(&k)?, elem(&v)?])))
                .collect::<EvalRes<_>>()?;
            Value::Data {
                type_name: "Map".to_owned(),
                ctor_name: "Map".to_owned(),
                type_module: None,
                fields: vec![Value::List(pairs)],
                field_names: None,
            }
        }
        RuntimeVal::SetTree(tree) => {
            let items = elems(&tree.to_vec())?;
            Value::Data {
                type_name: "Set".to_owned(),
                ctor_name: "Set".to_owned(),
                type_module: None,
                fields: vec![Value::List(items)],
                field_names: None,
            }
        }
        RuntimeVal::IntMapTree(tree) => {
            let pairs = tree
                .to_vec()
                .into_iter()
                .map(|(k, v)| {
                    meter.tick()?;
                    Ok(Value::Tuple(vec![
                        Value::Int(BigInt::from_i64(k)),
                        elem(&v)?,
                    ]))
                })
                .collect::<EvalRes<_>>()?;
            Value::Data {
                type_name: "IntMap".to_owned(),
                ctor_name: "IntMap".to_owned(),
                type_module: None,
                fields: vec![Value::List(pairs)],
                field_names: None,
            }
        }
        RuntimeVal::IntSetTree(tree) => {
            let items = tree
                .to_vec()
                .into_iter()
                .map(|x| Value::Int(BigInt::from_i64(x)))
                .collect();
            Value::Data {
                type_name: "IntSet".to_owned(),
                ctor_name: "IntSet".to_owned(),
                type_module: None,
                fields: vec![Value::List(items)],
                field_names: None,
            }
        }
        RuntimeVal::SeqTree(tree) => {
            let items = elems(&tree.to_vec())?;
            Value::Data {
                type_name: "Seq".to_owned(),
                ctor_name: "Seq".to_owned(),
                type_module: None,
                fields: vec![Value::List(items)],
                field_names: None,
            }
        }
        RuntimeVal::GraphVal(g) => {
            let edges = g
                .edge_list
                .iter()
                .map(|&(u, v)| {
                    Value::Tuple(vec![
                        Value::Int(BigInt::from_i64(u)),
                        Value::Int(BigInt::from_i64(v)),
                    ])
                })
                .collect();
            Value::Data {
                type_name: "Graph".to_owned(),
                ctor_name: "Graph".to_owned(),
                type_module: None,
                fields: vec![
                    Value::Tuple(vec![
                        Value::Int(BigInt::from_i64(g.bounds.0)),
                        Value::Int(BigInt::from_i64(g.bounds.1)),
                    ]),
                    Value::List(edges),
                ],
                field_names: None,
            }
        }
        RuntimeVal::ArrayVal(arr) => Value::Data {
            type_name: "Array".to_owned(),
            ctor_name: "Array".to_owned(),
            type_module: None,
            fields: vec![
                Value::Tuple(vec![elem(&arr.lo)?, elem(&arr.hi)?]),
                Value::List(elems(&arr.elems)?),
            ],
            field_names: None,
        },
        RuntimeVal::DenseArrayVal(items) => Value::Data {
            type_name: "DenseArray".to_owned(),
            ctor_name: "DenseArray".to_owned(),
            type_module: None,
            fields: vec![Value::List(elems(items)?)],
            field_names: None,
        },
        RuntimeVal::MutRefVal(cell) => Value::Data {
            type_name: "MutRef".to_owned(),
            ctor_name: "MutRef".to_owned(),
            type_module: None,
            fields: vec![elem(&cell.borrow())?],
            field_names: None,
        },
        RuntimeVal::MutArrayVal(arr) => {
            let arr = arr.borrow();
            Value::Data {
                type_name: "MutArray".to_owned(),
                ctor_name: "MutArray".to_owned(),
                type_module: None,
                fields: vec![
                    Value::Tuple(vec![elem(&arr.lo)?, elem(&arr.hi)?]),
                    Value::List(elems(&arr.elems)?),
                ],
                field_names: None,
            }
        }
        RuntimeVal::Unit => Value::Unit,
        RuntimeVal::Bool(b) => Value::Bool(*b),
        RuntimeVal::Nat(n) => Value::Nat(n.clone()),
        RuntimeVal::Int(i) => Value::Int(i.clone()),
        RuntimeVal::Rat(r) => Value::Rat(r.clone()),
        RuntimeVal::Floating(x) => (*x).into(),
        RuntimeVal::Char(c) => Value::Char(*c),
        RuntimeVal::String(s) => Value::String(s.clone()),
        RuntimeVal::Symbol(s) => Value::Symbol(s.clone()),
        RuntimeVal::Tuple(xs) => Value::Tuple(elems(xs)?),
        RuntimeVal::List(cell) => Value::List(elems(&list_cell_to_vec(cell))?),
        RuntimeVal::Data {
            type_name,
            ctor_name,
            type_module,
            fields,
            field_names,
            ..
        } => Value::Data {
            type_name: type_name.to_string(),
            ctor_name: ctor_name.to_string(),
            type_module: type_module.map(|name| name.to_string()),
            fields: elems(fields)?,
            field_names: field_names.as_deref().cloned(),
        },
        RuntimeVal::PartialFn { fn_def, .. } => Value::Function(fn_def.name.clone()),
        RuntimeVal::PartialCtor { ctor_name, .. } => Value::Function(ctor_name.to_string()),
        RuntimeVal::PartialClassMethod { name, .. } | RuntimeVal::BuiltinFn { name, .. } => {
            Value::Function(name.to_string())
        }
        RuntimeVal::Continuation(_) => Value::Function("<continuation>".to_owned()),
        RuntimeVal::Thunk(thunk) => thunk
            .map_done(|val| runtime_to_value(val, meter))
            .transpose()?
            .unwrap_or(Value::Unit),
        RuntimeVal::HostOpaque { type_tag, handle } => Value::HostOpaque {
            type_tag: type_tag.clone(),
            handle: *handle,
        },
    })
}

/// [`runtime_to_value`] without a step limit.
#[cfg(test)]
fn public_value(val: &RuntimeVal) -> Value {
    runtime_to_value(val, &StepMeter::new(u64::MAX, None)).unwrap()
}

enum Control {
    Eval {
        expr: EvalExprRef,
        env: Env,
        tail: bool,
    },
    ApplyVal {
        val: RuntimeVal,
        tail: bool,
    },
    InvokeFn {
        fn_def: Rc<FnDef>,
        defining: Option<Env>,
        args: Vec<RuntimeVal>,
        tail: bool,
    },
    MatchEqs {
        fn_def: Rc<FnDef>,
        eq_idx: usize,
        args: Vec<RuntimeVal>,
        fn_env: Env,
        tail: bool,
    },
    MatchCase {
        scrutinee: RuntimeVal,
        branches: Rc<[EvalCaseBranch]>,
        branch_idx: usize,
        env: Env,
        tail: bool,
    },
    /// A request for a cell that is marked as being evaluated. It is judged when the frames of
    /// the step are in place (Emet ADR 0190).
    JudgeBusy(Box<BusyRequest>),
    Exit(i64),
}

#[derive(Debug, Clone)]
struct GuardFallbackEq {
    fn_def: Rc<FnDef>,
    eq_idx: usize,
    args: Vec<RuntimeVal>,
    fn_env: Env,
}

#[derive(Debug, Clone)]
struct GuardFallbackCase {
    scrutinee: RuntimeVal,
    branches: Rc<[EvalCaseBranch]>,
    branch_idx: usize,
    env: Env,
}

#[derive(Debug, Clone)]
enum Frame {
    CallReturn {
        saved_hint_len: usize,
    },
    ForceThunk {
        update: ThunkUpdate,
        guard: Arc<ForceGuard>,
        saved_hint_len: usize,
        tail: bool,
    },
    UnaryNeg,
    /// Checks that the value fits in the type (Emet ADR 0144).
    InRange(FixedTy),
    /// Converts the number to `Rat` (Emet ADR 0186).
    ToRat,
    /// Gives a local function the types of its type variables (Emet ADR 0144).
    LocalEvidence(Rc<Evidence>),
    BinOpLhs {
        op: BinOp,
        rhs: EvalExprRef,
        env: Env,
        ty: Option<FixedTy>,
    },
    BinOpRhs {
        op: BinOp,
        lhs: RuntimeVal,
        ty: Option<FixedTy>,
    },
    /// Continues a comparison after evaluating the thunk that it reached
    /// (Emet ADR 0147).
    Compare(Box<ProgramComparison>),
    /// A frame of a builtin that compares by the plan (Emet ADR 0152).
    Planned(Planned, Box<Frame>),
    /// Runs a builtin again after forcing the `lazy` list tail that it
    /// reached (Emet ADR 0134).
    RetryBuiltin {
        range: Option<ByteRange>,
        name: String,
        args: Vec<RuntimeVal>,
        tail: bool,
        /// The compared pairs that already counted as steps.
        counted_pairs: u64,
    },
    ShortCircuit {
        is_or: bool,
        rhs: EvalExprRef,
        env: Env,
        tail: bool,
    },
    TernaryCond {
        then_br: EvalExprRef,
        else_br: EvalExprRef,
        env: Env,
        tail: bool,
    },
    AppHead {
        range: ByteRange,
        args: Rc<[EvalExprRef]>,
        env: Env,
        tail: bool,
    },
    AppArg {
        range: ByteRange,
        callee: RuntimeVal,
        evaluated: Vec<RuntimeVal>,
        args: Rc<[EvalExprRef]>,
        idx: usize,
        prev_len: usize,
        env: Env,
        tail: bool,
    },
    ApplyExcess {
        extra: Vec<RuntimeVal>,
        tail: bool,
    },
    MakeTuple {
        done: Vec<RuntimeVal>,
        elems: Rc<[EvalExprRef]>,
        idx: usize,
        env: Env,
    },
    MakeList {
        done: Vec<RuntimeVal>,
        elems: Rc<[EvalExprRef]>,
        idx: usize,
        env: Env,
    },
    MakeRecord {
        ctor_name: Rc<str>,
        current_field: Rc<str>,
        done: Vec<(Rc<str>, RuntimeVal)>,
        fields: Rc<[(Rc<str>, EvalExprRef)]>,
        idx: usize,
        env: Env,
    },
    MakeAnonRecord {
        current_field: Rc<str>,
        done: Vec<(Rc<str>, RuntimeVal)>,
        fields: Rc<[(Rc<str>, EvalExprRef)]>,
        idx: usize,
        env: Env,
    },
    RecordUpdateBase {
        ops: Rc<[(Rc<str>, bool, EvalExprRef)]>,
        env: Env,
    },
    RecordUpdateOp {
        base_fields: Vec<(String, RuntimeVal)>,
        current_field: Rc<str>,
        is_update: bool,
        done: Vec<(Rc<str>, bool, RuntimeVal)>,
        ops: Rc<[(Rc<str>, bool, EvalExprRef)]>,
        idx: usize,
        env: Env,
    },
    FieldAccess {
        field: Rc<str>,
    },
    CaseScrutinee {
        branches: Rc<[EvalCaseBranch]>,
        env: Env,
        tail: bool,
    },
    GuardCond {
        guards: Rc<[EvalGuardBranch]>,
        guard_idx: usize,
        pat_env: Env,
        fallback_eq: Option<Box<GuardFallbackEq>>,
        fallback_case: Option<Box<GuardFallbackCase>>,
        tail: bool,
    },
    AssumeCond {
        body: EvalExprRef,
        env: Env,
        tail: bool,
    },
    ResumeEqMatch {
        fn_def: Rc<FnDef>,
        eq_idx: usize,
        args: Vec<RuntimeVal>,
        arg_idx: usize,
        fn_env: Env,
        tail: bool,
    },
    ResumeCaseMatch {
        scrutinee: RuntimeVal,
        branches: Rc<[EvalCaseBranch]>,
        branch_idx: usize,
        env: Env,
        tail: bool,
    },
    Handle {
        handler: HandlerFrame,
        saved_hint_len: usize,
        tail: bool,
    },
    ResumeHandleReturn {
        handler: HandlerFrame,
        saved_hint_len: usize,
        tail: bool,
        val: RuntimeVal,
    },
    PerformArgs {
        effect: Option<Rc<str>>,
        op: Rc<str>,
        evaluated: Vec<RuntimeVal>,
        args: Rc<[EvalExprRef]>,
        idx: usize,
        env: Env,
        tail: bool,
    },
    PerformForceHostArgs {
        effect: String,
        op: String,
        args: Vec<RuntimeVal>,
        idx: usize,
        tail: bool,
    },
    ResumeOpMatch {
        handler: HandlerFrame,
        saved_hint_len: usize,
        handle_tail: bool,
        captured_frames: Vec<Frame>,
        call_return_count: usize,
        captured_hints: Vec<TypeHint>,
        resolved_effect: Option<Rc<str>>,
        op: Rc<str>,
        clauses: Rc<[EvalHandlerOp]>,
        clause_idx: usize,
        args: Vec<RuntimeVal>,
        arg_idx: usize,
        acc_bindings: Vec<(Rc<str>, RuntimeVal)>,
    },
    TailResumptiveResume {
        handler: HandlerFrame,
        handle_tail: bool,
        captured_frames: Vec<Frame>,
        call_return_count: usize,
        captured_hints: Vec<TypeHint>,
    },
    ForceBuiltinArgs {
        range: Option<ByteRange>,
        name: String,
        args: Vec<RuntimeVal>,
        idx: usize,
        tail: bool,
    },
    StdHo(StdHoState),
    StdEffectHandler {
        kind: StdEffectKind,
        saved_hint_len: usize,
        tail: bool,
    },
    SubcallStop,
    ForceTopResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StateHandlerMode {
    Run,
    Eval,
    Exec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriterHandlerMode {
    Run,
    Exec,
    Listen,
    /// Keeps the values in a list (Emet ADR 0156).
    Told,
    /// Also tells them to the handler around it.
    ToldAgain,
}

#[derive(Debug, Clone)]
enum StdEffectKind {
    Reader {
        val: RuntimeVal,
    },
    State {
        val: RuntimeVal,
        mode: StateHandlerMode,
    },
    Writer {
        acc: Option<RuntimeVal>,
        mempty_fallback: RuntimeVal,
        mode: WriterHandlerMode,
        /// How the handler joins the values, when the type tells.
        joined: Option<Planned>,
    },
    ExceptRun,
    ExceptCatch {
        handler: RuntimeVal,
    },
    BracketExcept {
        resource: RuntimeVal,
        release: RuntimeVal,
    },
}

impl StdEffectKind {
    fn matches_op(&self, effect: Option<&str>, op: &str) -> bool {
        match self {
            Self::Reader { .. } => matches!(effect, Some("Reader") | None) && op == "ask",
            Self::State { .. } => {
                matches!(effect, Some("State") | None) && matches!(op, "get" | "put")
            }
            Self::Writer { .. } => matches!(effect, Some("Writer") | None) && op == "tell",
            Self::ExceptRun | Self::ExceptCatch { .. } | Self::BracketExcept { .. } => {
                matches!(effect, Some("Except") | None) && op == "throwError"
            }
        }
    }
}

#[derive(Debug, Clone)]
enum TraverseKind {
    List,
    Identity,
    Maybe,
    NonEmpty,
    EitherRight,
    Map(Vec<RuntimeVal>),
    Array(Box<(RuntimeVal, RuntimeVal)>),
    DenseArray,
    DerivedData {
        type_name: Name,
        ctor_name: Name,
        type_module: Option<Name>,
        field_names: Option<Rc<Vec<String>>>,
    },
}

#[derive(Debug, Clone)]
struct ArrayData {
    lo: RuntimeVal,
    hi: RuntimeVal,
    elems: Rc<[RuntimeVal]>,
}

#[derive(Debug, Clone)]
struct MutArrayData {
    lo: RuntimeVal,
    hi: RuntimeVal,
    elems: Vec<RuntimeVal>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MapMUnitKind {
    Maybe,
    Either,
    List,
    NonEmpty,
}

#[derive(Debug, Clone)]
enum StdHoState {
    Typeclassopedia {
        next: Box<typeclassopedia::Continuation>,
        tail: bool,
    },
    ApplyOuter {
        outer: RuntimeVal,
        tail: bool,
    },
    OnStep1 {
        op: RuntimeVal,
        f: RuntimeVal,
        y: RuntimeVal,
        tail: bool,
    },
    OnStep2 {
        op: RuntimeVal,
        fx: RuntimeVal,
        tail: bool,
    },
    WrapJust,
    WrapJustTail {
        tail: bool,
    },
    WrapRightTail {
        tail: bool,
    },
    WrapDerivedDataTail {
        type_name: Name,
        ctor_name: Name,
        type_module: Option<Name>,
        prefix: Vec<RuntimeVal>,
        field_names: Option<Rc<Vec<String>>>,
        tail: bool,
    },
    WrapNonEmptyHead {
        f: RuntimeVal,
        tail_list: RuntimeVal,
        tail: bool,
    },
    MapIntoNonEmpty {
        head: RuntimeVal,
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    WrapTupleLast {
        prefix: Vec<RuntimeVal>,
        tail: bool,
    },
    FoldMap {
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Option<RuntimeVal>,
        tail: bool,
    },
    ListAp {
        fs: VecDeque<RuntimeVal>,
        orig_xs: Vec<RuntimeVal>,
        cur_f: RuntimeVal,
        rem_xs: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        is_non_empty: bool,
        tail: bool,
    },
    ListLiftA2 {
        f: RuntimeVal,
        rem_a: VecDeque<RuntimeVal>,
        orig_b: Vec<RuntimeVal>,
        cur_a: RuntimeVal,
        rem_b: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        is_non_empty: bool,
        tail: bool,
    },
    NonEmptyBind {
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    Traverse {
        f: RuntimeVal,
        kind: TraverseKind,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    Map {
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    StringMap {
        f: RuntimeVal,
        rem: VecDeque<char>,
        acc: String,
        tail: bool,
    },
    Foldl {
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        tail: bool,
    },
    Foldr {
        f: RuntimeVal,
        rem: Vec<RuntimeVal>,
        tail: bool,
    },
    Select {
        p: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    ConcatMap {
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    Any {
        p: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        tail: bool,
    },
    All {
        p: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        tail: bool,
    },
    Find {
        p: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        tail: bool,
    },
    TakeWhile {
        p: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    DropWhile {
        p: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        tail: bool,
    },
    ZipWith {
        f: RuntimeVal,
        rem_a: VecDeque<RuntimeVal>,
        rem_b: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    MapMap {
        f: RuntimeVal,
        cur_k: RuntimeVal,
        rem: VecDeque<(RuntimeVal, RuntimeVal)>,
        acc: Vec<(RuntimeVal, RuntimeVal)>,
        tail: bool,
    },
    UntilPred {
        p: RuntimeVal,
        f: RuntimeVal,
        cur: RuntimeVal,
        tail: bool,
    },
    UntilStep {
        p: RuntimeVal,
        f: RuntimeVal,
        tail: bool,
    },
    Scanl {
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    Scanr {
        f: RuntimeVal,
        rem: Vec<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    Span {
        p: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        invert: bool,
        tail: bool,
    },
    ZipWith3 {
        f: RuntimeVal,
        rem_a: VecDeque<RuntimeVal>,
        rem_b: VecDeque<RuntimeVal>,
        rem_c: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    MapM_ {
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        kind: Option<MapMUnitKind>,
        count: usize,
        tail: bool,
    },
    ReaderAsks {
        f: RuntimeVal,
        tail: bool,
    },
    ReaderLocal {
        thunk: RuntimeVal,
        tail: bool,
    },
    StateGets {
        f: RuntimeVal,
        tail: bool,
    },
    StateModifyApply {
        f: RuntimeVal,
        tail: bool,
    },
    StateModifyPut {
        tail: bool,
    },
    ComparingStep1 {
        f: RuntimeVal,
        y: RuntimeVal,
        tail: bool,
    },
    ComparingStep2 {
        fx: RuntimeVal,
        tail: bool,
    },
    MonadKleisli {
        g: RuntimeVal,
        tail: bool,
    },
    FilterMStep {
        p: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        monad_head: Option<String>,
        tail: bool,
    },
    FoldMStep {
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        monad_head: Option<String>,
        tail: bool,
    },
    Partition {
        p: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        trues: Vec<RuntimeVal>,
        falses: Vec<RuntimeVal>,
        tail: bool,
    },
    GroupBy {
        eq: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        cur_group: Vec<RuntimeVal>,
        groups: Vec<RuntimeVal>,
        tail: bool,
    },
    NubBy {
        eq: RuntimeVal,
        cur: RuntimeVal,
        check_idx: usize,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    DeleteBy {
        eq: RuntimeVal,
        target: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        prefix: Vec<RuntimeVal>,
        tail: bool,
    },
    UnionByNub {
        eq: RuntimeVal,
        xs: Vec<RuntimeVal>,
        cur: RuntimeVal,
        check_idx: usize,
        rem: VecDeque<RuntimeVal>,
        ys_nub: Vec<RuntimeVal>,
        tail: bool,
    },
    UnionByFilter {
        eq: RuntimeVal,
        xs: Vec<RuntimeVal>,
        cur_y: RuntimeVal,
        x_idx: usize,
        rem_y: VecDeque<RuntimeVal>,
        kept_y: Vec<RuntimeVal>,
        tail: bool,
    },
    IntersectBy {
        eq: RuntimeVal,
        ys: Vec<RuntimeVal>,
        cur_x: RuntimeVal,
        y_idx: usize,
        rem_x: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    InsertBy {
        cmp: RuntimeVal,
        elem: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        prefix: Vec<RuntimeVal>,
        tail: bool,
    },
    SortOn {
        f: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        pairs: Vec<(RuntimeVal, RuntimeVal)>,
        tail: bool,
    },
    FindIndex {
        p: RuntimeVal,
        idx: usize,
        rem: VecDeque<RuntimeVal>,
        tail: bool,
    },
    FindIndices {
        p: RuntimeVal,
        idx: usize,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    ExtremumBy {
        cmp: RuntimeVal,
        best: RuntimeVal,
        cur: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        find_max: bool,
        tail: bool,
    },
    Unfoldr {
        f: RuntimeVal,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    IterateN {
        f: RuntimeVal,
        rem_count: usize,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    MapMaybe {
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    VecMap {
        f: RuntimeVal,
        rem: VecDeque<RuntimeVal>,
        acc: Vec<RuntimeVal>,
        tail: bool,
    },
    EitherMapLeft {
        tail: bool,
    },
    BracketUse {
        release: RuntimeVal,
        use_fn: RuntimeVal,
        mode: BracketMode,
        tail: bool,
    },
    BracketRelease {
        resource: RuntimeVal,
        release: RuntimeVal,
        tail: bool,
    },
    BracketReturn {
        result: RuntimeVal,
        tail: bool,
    },
    BracketRethrow {
        err: RuntimeVal,
        tail: bool,
    },
    WithLinearUse {
        release: RuntimeVal,
        use_fn: RuntimeVal,
        either: bool,
        tail: bool,
    },
    WithLinearResult {
        release: RuntimeVal,
        either: bool,
        tail: bool,
    },
    WithLinearEitherPair {
        release: RuntimeVal,
        ctor_name: Name,
        tail: bool,
    },
}

impl StdHoState {
    /// Whether the builtin puts the result of a function in a field, or gives it to another
    /// function, without using its value.
    fn keeps_result(&self) -> bool {
        matches!(
            self,
            Self::Typeclassopedia { .. }
                | Self::ApplyOuter { .. }
                | Self::OnStep1 { .. }
                | Self::OnStep2 { .. }
                | Self::WrapJust
                | Self::WrapJustTail { .. }
                | Self::WrapRightTail { .. }
                | Self::WrapDerivedDataTail { .. }
                | Self::WrapNonEmptyHead { .. }
                | Self::MapIntoNonEmpty { .. }
                | Self::WrapTupleLast { .. }
                | Self::ListAp { .. }
                | Self::ListLiftA2 { .. }
                | Self::Map { .. }
                | Self::Foldl { .. }
                | Self::Foldr { .. }
                | Self::ZipWith { .. }
                | Self::ZipWith3 { .. }
                | Self::MapMap { .. }
                | Self::UntilStep { .. }
                | Self::Scanl { .. }
                | Self::Scanr { .. }
                | Self::ReaderAsks { .. }
                | Self::ReaderLocal { .. }
                | Self::StateGets { .. }
                | Self::StateModifyApply { .. }
                | Self::StateModifyPut { .. }
                | Self::ComparingStep1 { .. }
                | Self::IterateN { .. }
                | Self::VecMap { .. }
                | Self::EitherMapLeft { .. }
                | Self::BracketUse { .. }
                | Self::BracketRelease { .. }
                | Self::WithLinearUse { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BracketMode {
    Plain,
    Either,
    Except,
}

enum MatchIntoStep {
    Matched,
    Mismatch,
    NeedForce(ResolvedThunk),
}

#[derive(Clone)]
struct ReentrantBudget {
    remaining_steps: u64,
    steps_spent: u64,
    allowed_effects: Option<BTreeSet<String>>,
    max_return_spread: Option<u64>,
}

thread_local! {
    static REENTRANT_BUDGETS: RefCell<Vec<ReentrantBudget>> = const { RefCell::new(Vec::new()) };
}

struct ReentrantChildGuard {
    steps_cell: Rc<Cell<u64>>,
}

impl Drop for ReentrantChildGuard {
    fn drop(&mut self) {
        let spent = self.steps_cell.get();
        REENTRANT_BUDGETS.with(|cell| {
            if let Some(top) = cell.borrow_mut().last_mut() {
                top.steps_spent = top.steps_spent.saturating_add(spent);
            }
        });
    }
}

struct ReentrantHostGuard {
    active: bool,
}

impl ReentrantHostGuard {
    fn push(
        remaining_steps: u64,
        allowed_effects: Option<BTreeSet<String>>,
        max_return_spread: Option<u64>,
    ) -> Self {
        REENTRANT_BUDGETS.with(|cell| {
            cell.borrow_mut().push(ReentrantBudget {
                remaining_steps,
                steps_spent: 0,
                allowed_effects,
                max_return_spread,
            });
        });
        Self { active: true }
    }

    fn finish(mut self) -> u64 {
        self.active = false;
        REENTRANT_BUDGETS.with(|cell| {
            cell.borrow_mut()
                .pop()
                .map_or(0, |budget| budget.steps_spent)
        })
    }
}

impl Drop for ReentrantHostGuard {
    fn drop(&mut self) {
        if self.active {
            REENTRANT_BUDGETS.with(|cell| {
                let _ = cell.borrow_mut().pop();
            });
        }
    }
}

fn effective_eval_config(requested: &EvalConfig) -> (EvalConfig, Option<Rc<Cell<u64>>>) {
    let mut cfg = requested.clone();
    let mut has_parent = false;
    REENTRANT_BUDGETS.with(|cell| {
        if let Some(top) = cell.borrow().last() {
            has_parent = true;
            let parent_rem = top.remaining_steps.saturating_sub(top.steps_spent);
            cfg.step_limit = cfg.step_limit.min(parent_rem);
            if let Some(parent_spread) = top.max_return_spread {
                cfg.max_return_spread = Some(
                    cfg.max_return_spread
                        .map_or(parent_spread, |s| s.min(parent_spread)),
                );
            }
            if let Some(parent_allowed) = &top.allowed_effects {
                cfg.allowed_effects = Some(match &cfg.allowed_effects {
                    Some(req_set) => req_set.intersection(parent_allowed).cloned().collect(),
                    None => parent_allowed.clone(),
                });
            }
        }
    });
    let steps_cell = if has_parent {
        Some(Rc::new(Cell::new(0)))
    } else {
        None
    };
    (cfg, steps_cell)
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

struct ShadowFrame {
    fn_name: String,
    entered_at_us: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingInvokeMode {
    Initial,
    NonTail,
    Tail,
}

struct EvalProfilerState {
    base_timer: ProfileTimer,
    last_tick_us: u64,
    frames: Vec<ShadowFrame>,
    active_depth: BTreeMap<String, usize>,
    pending_mode: PendingInvokeMode,
    subcall_root_pending: bool,
    thunk_force_starts: Vec<(usize, u64)>,
    captured_cont_names: Vec<Vec<String>>,
    cont_frames_by_ptr: BTreeMap<usize, Vec<String>>,
    profile: EvalProfile,
}

impl EvalProfilerState {
    fn start() -> Self {
        Self {
            base_timer: ProfileTimer::start(),
            last_tick_us: 0,
            frames: Vec::new(),
            active_depth: BTreeMap::new(),
            pending_mode: PendingInvokeMode::Initial,
            subcall_root_pending: false,
            thunk_force_starts: Vec::new(),
            captured_cont_names: Vec::new(),
            cont_frames_by_ptr: BTreeMap::new(),
            profile: EvalProfile::default(),
        }
    }

    #[inline]
    fn now_us(&self) -> u64 {
        self.base_timer.elapsed_us().max(self.last_tick_us)
    }

    #[inline]
    fn charge_current(&mut self) -> u64 {
        let now = self.now_us();
        let delta = now - self.last_tick_us;
        self.last_tick_us = now;
        if delta > 0
            && let Some(top) = self.frames.last()
        {
            let entry = self
                .profile
                .functions
                .entry(top.fn_name.clone())
                .or_default();
            entry.self_us = entry.self_us.saturating_add(delta);
        }
        now
    }

    #[inline]
    fn advance_clock_without_self_charge(&mut self) -> u64 {
        let now = self.now_us();
        self.last_tick_us = now;
        now
    }

    fn push_frame(&mut self, fn_name: String, now: u64) {
        let depth = self.active_depth.entry(fn_name.clone()).or_insert(0);
        let entered_at_us = if *depth == 0 { Some(now) } else { None };
        *depth += 1;
        self.frames.push(ShadowFrame {
            fn_name,
            entered_at_us,
        });
    }

    fn pop_frame(&mut self, now: u64) -> Option<String> {
        let frame = self.frames.pop()?;
        if let Some(depth) = self.active_depth.get_mut(&frame.fn_name) {
            *depth = depth.saturating_sub(1);
            if *depth == 0 {
                self.active_depth.remove(&frame.fn_name);
                if let Some(enter_us) = frame.entered_at_us {
                    let entry = self
                        .profile
                        .functions
                        .entry(frame.fn_name.clone())
                        .or_default();
                    entry.total_us = entry.total_us.saturating_add(now.saturating_sub(enter_us));
                }
            }
        }
        Some(frame.fn_name)
    }

    fn prepare_tail_call(&mut self) {
        if self.subcall_root_pending {
            self.subcall_root_pending = false;
            self.pending_mode = PendingInvokeMode::NonTail;
        } else if !self.frames.is_empty() {
            self.pending_mode = PendingInvokeMode::Tail;
        }
    }

    fn prepare_non_tail_call(&mut self) {
        self.subcall_root_pending = false;
        self.pending_mode = PendingInvokeMode::NonTail;
    }

    fn on_invoke_fn(&mut self, fn_name: &str) {
        let now = self.charge_current();
        let mode = std::mem::replace(&mut self.pending_mode, PendingInvokeMode::Initial);
        match mode {
            PendingInvokeMode::Initial | PendingInvokeMode::NonTail => {
                let entry = self
                    .profile
                    .functions
                    .entry(fn_name.to_owned())
                    .or_default();
                entry.calls = entry.calls.saturating_add(1);
                self.push_frame(fn_name.to_owned(), now);
            }
            PendingInvokeMode::Tail => {
                let entry = self
                    .profile
                    .functions
                    .entry(fn_name.to_owned())
                    .or_default();
                entry.calls = entry.calls.saturating_add(1);
                entry.tail_calls = entry.tail_calls.saturating_add(1);
                if let Some(top) = self.frames.last()
                    && top.fn_name == fn_name
                {
                    return;
                }
                let _ = self.pop_frame(now);
                self.push_frame(fn_name.to_owned(), now);
            }
        }
    }

    fn on_call_return(&mut self) {
        let now = self.charge_current();
        let _ = self.pop_frame(now);
    }

    fn on_dispatch_perform_capture(&mut self, call_return_count: usize) {
        let now = self.charge_current();
        let mut popped = Vec::with_capacity(call_return_count);
        for _ in 0..call_return_count {
            if let Some(name) = self.pop_frame(now) {
                popped.push(name);
            }
        }
        popped.reverse();
        self.captured_cont_names.push(popped);
    }

    fn register_captured_cont(&mut self, cont_ptr: usize) {
        if let Some(names) = self.captured_cont_names.pop() {
            self.cont_frames_by_ptr.insert(cont_ptr, names);
        }
    }

    fn discard_captured_cont(&mut self) {
        let _ = self.captured_cont_names.pop();
    }

    fn on_resume_cont(&mut self, cont_ptr: Option<usize>, extra_non_tail: bool) {
        let now = self.charge_current();
        if extra_non_tail {
            let name = self
                .frames
                .last()
                .map_or_else(|| "<continuation>".to_owned(), |f| f.fn_name.clone());
            self.push_frame(name, now);
        }
        if let Some(ptr) = cont_ptr {
            if let Some(names) = self.cont_frames_by_ptr.get(&ptr).cloned() {
                for name in names {
                    self.push_frame(name, now);
                }
            }
        } else if let Some(names) = self.captured_cont_names.pop() {
            for name in names {
                self.push_frame(name, now);
            }
        }
    }

    fn pop_frames_down_to(&mut self, target_len: usize) {
        if self.frames.len() > target_len {
            let now = self.charge_current();
            while self.frames.len() > target_len {
                let _ = self.pop_frame(now);
            }
        }
    }

    #[inline]
    fn on_thunk_created(&mut self) {
        self.profile.thunks.created = self.profile.thunks.created.saturating_add(1);
    }

    #[inline]
    fn on_thunk_memo_hit(&mut self) {
        self.profile.thunks.memo_hits = self.profile.thunks.memo_hits.saturating_add(1);
    }

    fn on_thunk_force_start(&mut self, cell_ptr: usize) {
        let now = self.charge_current();
        self.profile.thunks.forced = self.profile.thunks.forced.saturating_add(1);
        self.thunk_force_starts.push((cell_ptr, now));
    }

    fn on_thunk_force_done(&mut self, cell_ptr: usize) {
        let now = self.charge_current();
        if let Some(pos) = self
            .thunk_force_starts
            .iter()
            .rposition(|(p, _)| *p == cell_ptr)
        {
            let (_, start_us) = self.thunk_force_starts.remove(pos);
            self.profile.thunks.force_us = self
                .profile
                .thunks
                .force_us
                .saturating_add(now.saturating_sub(start_us));
        }
    }

    fn record_effect(&mut self, key: &str, elapsed_us: u64) {
        let entry = self.profile.effects.entry(key.to_owned()).or_default();
        entry.count = entry.count.saturating_add(1);
        entry.total_us = entry.total_us.saturating_add(elapsed_us);
    }

    fn record_builtin(&mut self, key: &str, elapsed_us: u64) {
        let entry = self.profile.builtins.entry(key.to_owned()).or_default();
        entry.count = entry.count.saturating_add(1);
        entry.total_us = entry.total_us.saturating_add(elapsed_us);
    }

    fn finish(mut self) -> EvalProfile {
        let now = self.charge_current();
        while self.pop_frame(now).is_some() {}
        self.profile.total_eval_us = now;
        self.profile
    }
}

/// What [`Machine::direct`] reached.
enum Direct {
    Val(RuntimeVal),
    /// The next step of an evaluation that needs frames.
    Stuck(Control),
}

impl Direct {
    fn into_control(self) -> Control {
        match self {
            Self::Val(val) => Control::ApplyVal { val, tail: false },
            Self::Stuck(control) => control,
        }
    }
}

/// How deep [`Machine::direct`] goes into an expression, which uses the stack.
const MAX_DIRECT_DEPTH: usize = 16;

/// The field `field` of a record.
fn field_of(val: &RuntimeVal, field: &str) -> EvalRes<RuntimeVal> {
    if let RuntimeVal::Data {
        fields,
        field_names: Some(names),
        ..
    } = val
        && let Some(idx) = names.iter().position(|name| name == field)
    {
        return Ok(fields[idx].clone());
    }
    Err(Machine::err(
        "E02108",
        format!("field `{field}` not found on value"),
    ))
}

struct Machine<'a> {
    /// Tells the machines of a run apart (Emet ADR 0190).
    id: u64,
    /// Whether [`Machine::direct`] merges steps. The tests compare the runs that do not.
    #[cfg(test)]
    merges_steps: bool,
    program: &'a Program,
    config: &'a EvalConfig,
    effective_config: EvalConfig,
    host_handler: Option<&'a dyn HostEffectHandler>,
    rng: TestRng,
    stats: EvalStats,
    profiler: Option<EvalProfilerState>,
    /// Compares values, and counts the steps of this run.
    order: ValueOrder<'a>,
    _reentrant_guard: Option<ReentrantChildGuard>,
    non_tail_depth: usize,
    kont: Vec<Frame>,
    target_type_hints: Vec<TypeHint>,
    exit_code: Option<i64>,
    /// Memo cells of the top-level 0-arity bindings of this run, keyed by
    /// the address of their `FnDef` (Emet ADR 0134).
    cafs: Cafs,
}

fn next_machine_id() -> u64 {
    thread_local! {
        static NEXT: Cell<u64> = const { Cell::new(0) };
    }
    NEXT.replace(NEXT.get() + 1)
}

type Cafs = Rc<RefCell<BTreeMap<usize, ResolvedThunk>>>;

type EvalRes<T> = Result<T, Box<Diagnostic>>;

/// Counts the steps of a run, also where no [`Machine`] is at hand: while values
/// are compared or converted (Emet ADR 0165).
#[derive(Default)]
struct StepMeter {
    steps: Cell<u64>,
    limit: u64,
    /// Where the host function that started this run reads its steps.
    shared: Option<Rc<Cell<u64>>>,
    /// The pairs of elements that the running operator or builtin compared.
    pairs: Cell<u64>,
    /// The pairs that it already counted before it had to start again.
    counted_pairs: Cell<u64>,
    /// Whether what runs starts again when it reaches a `lazy` list tail.
    restarts: Cell<bool>,
}

impl StepMeter {
    fn new(limit: u64, shared: Option<Rc<Cell<u64>>>) -> Self {
        Self {
            limit,
            shared,
            ..Self::default()
        }
    }

    fn steps(&self) -> u64 {
        self.steps.get()
    }

    fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.steps())
    }

    fn set(&self, steps: u64) {
        self.steps.set(steps);
        if let Some(shared) = &self.shared {
            shared.set(steps);
        }
    }

    fn add(&self, steps: u64) -> EvalRes<()> {
        self.set(self.steps().saturating_add(steps));
        if self.steps() > self.limit {
            return Err(Machine::err("E04100", "evaluation step limit exceeded"));
        }
        Ok(())
    }

    fn tick(&self) -> EvalRes<()> {
        self.add(1)
    }

    /// Counts a pair of compared elements, unless the operator or builtin
    /// counted it before it started again. Once it has to start again, its
    /// result is not used, so the error only ends the comparison.
    fn tick_pair(&self) -> EvalRes<()> {
        if self.restarts.get() && has_pending_thunk() {
            return Err(Machine::err("E02101", "a `lazy` list tail is pending"));
        }
        self.add(self.uncounted_pairs(1))
    }

    /// The part of `steps` that the operator or builtin did not count before it started
    /// again.
    fn uncounted_pairs(&self, steps: u64) -> u64 {
        let pairs = self.pairs.get().saturating_add(steps);
        self.pairs.set(pairs);
        pairs.saturating_sub(self.counted_pairs.get()).min(steps)
    }

    /// Runs an operator or a builtin that counted `counted` pairs before it had
    /// to start again. Returns the pairs counted so far with the result.
    fn count_pairs_from<T>(&self, counted: u64, run: impl FnOnce() -> T) -> (T, u64) {
        // A builtin can run another one, which continues the count.
        let before = self.pairs.replace(0);
        let outer = self.counted_pairs.get();
        self.counted_pairs
            .set(counted.max(outer.saturating_sub(before)));
        let restarts = self.restarts.replace(true);
        let res = run();
        self.restarts.set(restarts);
        let pairs = self.pairs.get();
        self.pairs.set(before + pairs);
        self.counted_pairs.set(outer);
        (res, pairs.max(counted))
    }
}

/// Counts the calculations on large numbers (Emet ADR 0158).
impl WorkMeter for &StepMeter {
    fn charge(&mut self, steps: u64) -> Result<(), NumericError> {
        self.add(steps).map_err(|_| NumericError::WorkLimitExceeded)
    }
}

/// Counts the comparisons of large numbers with the pairs of elements.
struct ComparisonMeter<'a>(&'a StepMeter);

impl WorkMeter for ComparisonMeter<'_> {
    fn charge(&mut self, steps: u64) -> Result<(), NumericError> {
        let mut meter = self.0;
        meter.charge(meter.uncounted_pairs(steps))
    }
}

/// What [`compare_vals`] needs besides the values.
#[derive(Clone)]
struct ValueOrder<'a> {
    ctor_order: &'a BTreeMap<String, usize>,
    classes: &'a classes::ClassRuntime,
    /// How the running builtin compares, when a written instance decides (Emet ADR 0152).
    planned: Option<(Planned, Rc<comparison::Methods<'a>>)>,
    meter: Rc<StepMeter>,
}

impl<'a> Machine<'a> {
    /// Counts the calculations on large numbers as steps.
    fn work(&self) -> &StepMeter {
        &self.order.meter
    }

    fn new(
        program: &'a Program,
        config: &'a EvalConfig,
        host_handler: Option<&'a dyn HostEffectHandler>,
    ) -> Self {
        let (effective_config, steps_cell) = effective_eval_config(config);
        let reentrant_guard = steps_cell.as_ref().map(|c| ReentrantChildGuard {
            steps_cell: Rc::clone(c),
        });
        let meter = Rc::new(StepMeter::new(effective_config.step_limit, steps_cell));
        let order = ValueOrder::new(program, meter);
        let profiler = effective_config
            .enable_profiling
            .then(EvalProfilerState::start);
        Self {
            id: next_machine_id(),
            program,
            config,
            effective_config,
            host_handler,
            rng: TestRng::new(config.seed),
            stats: EvalStats::default(),
            profiler,
            #[cfg(test)]
            merges_steps: true,
            order,
            _reentrant_guard: reentrant_guard,
            non_tail_depth: 0,
            kont: Vec::new(),
            target_type_hints: Vec::new(),
            exit_code: None,
            cafs: Rc::default(),
        }
    }

    fn new_sub(&self, host_handler: Option<&'a dyn HostEffectHandler>) -> Self {
        Self {
            id: next_machine_id(),
            program: self.program,
            config: self.config,
            effective_config: self.effective_config.clone(),
            host_handler,
            rng: TestRng::new(self.config.seed),
            stats: EvalStats::default(),
            profiler: None,
            #[cfg(test)]
            merges_steps: self.merges_steps,
            order: ValueOrder::new(
                self.program,
                Rc::new(StepMeter::new(self.effective_config.step_limit, None)),
            ),
            _reentrant_guard: None,
            non_tail_depth: 0,
            kont: Vec::new(),
            target_type_hints: Vec::new(),
            exit_code: None,
            cafs: Rc::clone(&self.cafs),
        }
    }

    fn finalize_profiler(&mut self) {
        if let Some(p) = self.profiler.take() {
            self.stats.profile = Some(p.finish());
        }
    }

    fn finish_result(&mut self, value: Value) -> EvalResult {
        self.finalize_profiler();
        EvalResult {
            value,
            stats: self.run_stats(),
        }
    }

    /// The statistics with the steps, which [`StepMeter`] counts.
    fn run_stats(&self) -> EvalStats {
        EvalStats {
            steps: self.order.meter.steps(),
            ..self.stats.clone()
        }
    }

    fn invoke_fn_control(
        &mut self,
        fn_def: Rc<FnDef>,
        defining: Option<Env>,
        args: Vec<RuntimeVal>,
        caller_tail: bool,
    ) -> EvalRes<Control> {
        if caller_tail {
            self.stats.tail_calls += 1;
            if let Some(ref mut p) = self.profiler {
                p.prepare_tail_call();
            }
        } else {
            self.push_non_tail_call()?;
            if let Some(ref mut p) = self.profiler {
                p.prepare_non_tail_call();
            }
        }
        Ok(Control::InvokeFn {
            fn_def,
            defining,
            args,
            tail: true,
        })
    }

    fn err(code: &'static str, msg: impl Into<String>) -> Box<Diagnostic> {
        Box::new(Diagnostic::error(
            DiagnosticCode::from_static(code),
            Span::new("<eval>", 1, 1, ByteRange::new(0, 0)),
            msg,
        ))
    }

    fn tick(&mut self) -> EvalRes<()> {
        self.order.meter.tick()
    }

    fn push_non_tail_call(&mut self) -> EvalRes<()> {
        self.non_tail_depth += 1;
        if self.non_tail_depth > self.stats.max_non_tail_depth {
            self.stats.max_non_tail_depth = self.non_tail_depth;
        }
        if self.non_tail_depth > self.effective_config.max_non_tail_depth {
            Err(Self::err("E04101", "non-tail call depth limit exceeded"))
        } else {
            self.kont.push(Frame::CallReturn {
                saved_hint_len: self.target_type_hints.len(),
            });
            Ok(())
        }
    }

    fn run_function(&mut self, fn_def: Rc<FnDef>, args: Vec<RuntimeVal>) -> EvalRes<EvalResult> {
        if args.len() > fn_def.arity {
            return Err(Self::err("E02105", "too many arguments passed to function"));
        }
        if let Some(params) = self.program.fixed_params.get(&fn_def.name) {
            for (ty, arg) in params.iter().zip(&args) {
                integers::check_host_value(ty, arg)?;
            }
        }
        if args.len() < fn_def.arity {
            let val = RuntimeVal::PartialFn {
                fn_def,
                defining: None,
                args: args.into(),
            };
            check_runtime_spread(&val, self.effective_config.max_return_spread)?;
            let out_val = runtime_to_value(&val, &self.order.meter)?;
            return Ok(self.finish_result(out_val));
        }

        self.non_tail_depth = 1;
        self.stats.max_non_tail_depth = 1;
        self.kont.push(Frame::ForceTopResult);

        let mut control = Control::InvokeFn {
            fn_def,
            defining: None,
            args,
            tail: true,
        };

        loop {
            if self.exit_code.is_some() {
                return Ok(self.finish_result(Value::Unit));
            }
            self.tick()?;
            control = match control {
                Control::Exit(code) => {
                    self.exit_code = Some(code);
                    return Ok(self.finish_result(Value::Unit));
                }
                Control::Eval { expr, env, tail } => self.step_eval(expr, env, tail)?,
                Control::InvokeFn {
                    fn_def,
                    defining,
                    args,
                    tail,
                } => self.step_invoke_fn(fn_def, defining, args, tail)?,
                Control::MatchEqs {
                    fn_def,
                    eq_idx,
                    args,
                    fn_env,
                    tail,
                } => self.step_match_eqs(fn_def, eq_idx, args, fn_env, tail)?,
                Control::MatchCase {
                    scrutinee,
                    branches,
                    branch_idx,
                    env,
                    tail,
                } => self.step_match_case(scrutinee, branches, branch_idx, env, tail)?,
                Control::JudgeBusy(request) => self.judge_busy(*request)?,
                Control::ApplyVal { val, tail } => match self.kont.pop() {
                    None => {
                        let out_val = runtime_to_value(&val, &self.order.meter)?;
                        return Ok(self.finish_result(out_val));
                    }
                    Some(frame) => match self.step_frame(frame, val, tail)? {
                        StepResult::Next(next) => next,
                        StepResult::Done(final_val) => {
                            let out_val = runtime_to_value(&final_val, &self.order.meter)?;
                            return Ok(self.finish_result(out_val));
                        }
                    },
                },
            };
        }
    }

    fn force_or_continue(&mut self, val: RuntimeVal, tail: bool) -> EvalRes<Control> {
        if let RuntimeVal::Thunk(thunk) = &val {
            match thunk.start(self.id, None) {
                ThunkStart::Done(v) => {
                    if let Some(ref mut p) = self.profiler {
                        p.on_thunk_memo_hit();
                    }
                    return self.force_or_continue(v, tail);
                }
                ThunkStart::Cycle(site) => return Err(Self::cycle(site)),
                ThunkStart::Busy(cell) => {
                    let thunk = thunk.clone();
                    let request = BusyRequest { thunk, cell, tail };
                    return Ok(Control::JudgeBusy(Box::new(request)));
                }
                ThunkStart::Eval(eval) => return self.evaluate_thunk(eval, tail),
            }
        }
        Ok(Control::ApplyVal { val, tail })
    }

    /// The diagnostic of a cycle, with the binding and its right-hand side (Emet ADR 0135). The
    /// range is mapped to a line and column by the caller that knows the source; see
    /// `locate_eval_span`.
    fn cycle(site: Option<CycleSite>) -> Box<Diagnostic> {
        let Some(site) = site else {
            return Self::err(
                "E04102",
                "cyclic evaluation detected in `where` or `lazy` thunk",
            );
        };
        Box::new(Diagnostic::error(
            DiagnosticCode::from_static("E04102"),
            Span::new(EVAL_FILE, 1, 1, site.range),
            format!(
                "cyclic evaluation detected: `{}` is demanded while it is being evaluated",
                site.name
            ),
        ))
    }

    /// Starts the evaluation of `thunk` again when nothing that is left of the run can resume
    /// the one that `cell` marks. Otherwise the request is a cycle (Emet ADR 0190).
    fn judge_busy(&mut self, request: BusyRequest) -> EvalRes<Control> {
        let BusyRequest { thunk, cell, tail } = request;
        // The frames of another machine are out of sight.
        let is_ours = cell
            .guard
            .upgrade()
            .is_none_or(|guard| guard.machine == self.id);
        if !is_ours || self.can_still_finish(&thunk, cell.guard.as_ptr())? {
            return Err(Self::cycle(cell.site));
        }
        match thunk.start(self.id, Some(&cell.guard)) {
            ThunkStart::Done(val) => self.force_or_continue(val, tail),
            ThunkStart::Eval(eval) => self.evaluate_thunk(eval, tail),
            ThunkStart::Cycle(site) | ThunkStart::Busy(BusyCell { site, .. }) => {
                Err(Self::cycle(site))
            }
        }
    }

    fn evaluate_thunk(&mut self, eval: ThunkEval, tail: bool) -> EvalRes<Control> {
        let ThunkEval {
            code:
                ThunkCode {
                    trace_name,
                    body,
                    type_hint,
                },
            update,
            guard,
        } = eval;
        if let Some(ref mut p) = self.profiler {
            p.on_thunk_force_start(update.identity());
        }
        if self.config.record_trace
            && let Some(tname) = trace_name
        {
            self.stats.trace.push(tname.as_ref().to_owned());
        }
        let saved_hint_len = self.target_type_hints.len();
        if let Some(hint) = type_hint {
            self.target_type_hints.push(hint);
        }
        self.kont.push(Frame::ForceThunk {
            update,
            guard,
            saved_hint_len,
            tail,
        });
        match body {
            ThunkBody::Expr { expr, env } => Ok(Control::Eval {
                expr,
                env,
                tail: true,
            }),
            ThunkBody::Caf(fn_def) => self.invoke_fn_control(fn_def, None, Vec::new(), true),
        }
    }

    fn resolve_var_from_env_val(&mut self, val: RuntimeVal, tail: bool) -> EvalRes<Control> {
        if let RuntimeVal::PartialFn {
            fn_def,
            defining,
            args,
        } = &val
            && fn_def.arity == 0
            && args.is_empty()
        {
            return self.invoke_fn_control(Rc::clone(fn_def), defining.clone(), Vec::new(), tail);
        }
        if let RuntimeVal::BuiltinFn {
            name: bname,
            arity: 0,
            args,
        } = &val
            && args.is_empty()
        {
            if let Some(binding) = self
                .program
                .host_functions_by_key
                .get(bname.as_str())
                .cloned()
            {
                return self.eval_host_fn_control(&binding, Vec::new(), tail);
            }
            return self.eval_builtin_fn_control(bname, Vec::new(), tail);
        }
        Ok(Control::ApplyVal { val, tail })
    }

    fn resolve_global_by_name(&mut self, name: &str, tail: bool) -> EvalRes<Control> {
        if let Some(fn_def) = self.program.functions.get(name).cloned() {
            if fn_def.arity == 0 {
                self.invoke_top_level_zero_arity(fn_def, tail)
            } else {
                Ok(Control::ApplyVal {
                    val: RuntimeVal::PartialFn {
                        fn_def,
                        defining: None,
                        args: Fields::default(),
                    },
                    tail,
                })
            }
        } else if let Some(disp) = self.program.class_methods.get(name).cloned() {
            if disp.arity == 0 {
                self.dispatch_class_method_saturated(name, &disp, Vec::new(), tail)
            } else {
                Ok(Control::ApplyVal {
                    val: RuntimeVal::PartialClassMethod {
                        name: Name::from(name),
                        arity: disp.arity,
                        args: Fields::default(),
                    },
                    tail,
                })
            }
        } else if name == "show" || name == "eq" || name == "compare" || name == "not" {
            let arity = if name == "show" || name == "not" {
                1
            } else {
                2
            };
            Ok(Control::ApplyVal {
                val: RuntimeVal::BuiltinFn {
                    name: Name::from(name),
                    arity,
                    args: Fields::default(),
                },
                tail,
            })
        } else if let Some(&(canonical, arity)) = self.program.std_unqualified.get(name) {
            if arity == 0 {
                self.eval_builtin_fn_control(canonical, Vec::new(), tail)
            } else {
                Ok(Control::ApplyVal {
                    val: RuntimeVal::BuiltinFn {
                        name: Name::from(canonical),
                        arity,
                        args: Fields::default(),
                    },
                    tail,
                })
            }
        } else if let Some(binding) = self.program.host_functions.get(name).cloned() {
            if binding.arity == 0 {
                self.eval_host_fn_control(&binding, Vec::new(), tail)
            } else {
                Ok(Control::ApplyVal {
                    val: RuntimeVal::BuiltinFn {
                        name: Name::from(binding.canonical_key),
                        arity: binding.arity,
                        args: Fields::default(),
                    },
                    tail,
                })
            }
        } else {
            Err(Self::err("E02102", format!("unbound identifier `{name}`")))
        }
    }

    fn resolve_global_target(
        &mut self,
        name: &str,
        target: &EvalGlobalTarget,
        tail: bool,
    ) -> EvalRes<Control> {
        match target {
            EvalGlobalTarget::FnIdx(idx) => {
                let fn_def = Rc::clone(&self.program.fn_table[*idx]);
                self.invoke_or_partial_fn(fn_def, tail)
            }
            EvalGlobalTarget::ClassMethod { name: mname, idx } => {
                let (_, disp) = &self.program.class_method_table[*idx];
                if disp.arity == 0 {
                    let disp_clone = disp.clone();
                    self.dispatch_class_method_saturated(
                        mname.as_ref(),
                        &disp_clone,
                        Vec::new(),
                        tail,
                    )
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::PartialClassMethod {
                            name: Name::from(mname),
                            arity: disp.arity,
                            args: Fields::default(),
                        },
                        tail,
                    })
                }
            }
            EvalGlobalTarget::Builtin { canonical, arity } => {
                if *arity == 0 {
                    self.eval_builtin_fn_control(canonical.as_ref(), Vec::new(), tail)
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::BuiltinFn {
                            name: *canonical,
                            arity: *arity,
                            args: Fields::default(),
                        },
                        tail,
                    })
                }
            }
            EvalGlobalTarget::HostFnIdx(idx) => {
                let binding = self.program.host_fn_table[*idx].clone();
                if binding.arity == 0 {
                    self.eval_host_fn_control(&binding, Vec::new(), tail)
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::BuiltinFn {
                            name: Name::from(binding.canonical_key),
                            arity: binding.arity,
                            args: Fields::default(),
                        },
                        tail,
                    })
                }
            }
            EvalGlobalTarget::Unresolved => self.resolve_global_by_name(name, tail),
            EvalGlobalTarget::Missing => {
                Err(Self::err("E02102", format!("unbound identifier `{name}`")))
            }
        }
    }

    /// Evaluates `expr` as far as no other frame than those around it is needed. It makes the
    /// steps that [`Self::step_eval`] and [`Self::step_frame`] would make, and counts each of
    /// them. A caller that gets [`Direct::Stuck`] puts its own frame below those that were
    /// pushed since it called.
    fn direct(&mut self, expr: &EvalExprRef, env: &Env, depth: usize) -> EvalRes<Direct> {
        let stuck = || {
            Ok(Direct::Stuck(Control::Eval {
                expr: expr.clone(),
                env: env.clone(),
                tail: false,
            }))
        };
        #[cfg(test)]
        if !self.merges_steps {
            return stuck();
        }
        if depth == MAX_DIRECT_DEPTH {
            return stuck();
        }
        let val = match &**expr {
            EvalExpr::Unit => RuntimeVal::Unit,
            EvalExpr::Bool(b) => RuntimeVal::Bool(*b),
            EvalExpr::Nat(n) => RuntimeVal::Nat(n.clone()),
            EvalExpr::Rat(r) => RuntimeVal::Rat(r.clone()),
            EvalExpr::Floating(x) => RuntimeVal::Floating(*x),
            EvalExpr::Char(c) => RuntimeVal::Char(*c),
            EvalExpr::String(s) => RuntimeVal::String(s.clone()),
            EvalExpr::Symbol(s) => RuntimeVal::Symbol(s.clone()),
            EvalExpr::Var {
                name,
                is_local: true,
                ..
            } => match env.lookup(name) {
                Some(RuntimeVal::PartialFn { fn_def, args, .. })
                    if fn_def.arity == 0 && args.is_empty() =>
                {
                    return stuck();
                }
                Some(RuntimeVal::BuiltinFn { arity: 0, .. }) | None => return stuck(),
                Some(val) => val,
            },
            EvalExpr::Var {
                is_local: false,
                global_target: EvalGlobalTarget::FnIdx(idx),
                ..
            } if self.program.fn_table[*idx].arity > 0 => RuntimeVal::PartialFn {
                fn_def: Rc::clone(&self.program.fn_table[*idx]),
                defining: None,
                args: Fields::default(),
            },
            EvalExpr::Var {
                is_local: false,
                global_target: EvalGlobalTarget::Builtin { canonical, arity },
                ..
            }
            | EvalExpr::Qualified(EvalQualifiedTarget::Builtin { canonical, arity })
                if *arity > 0 =>
            {
                RuntimeVal::BuiltinFn {
                    name: *canonical,
                    arity: *arity,
                    args: Fields::default(),
                }
            }
            EvalExpr::Con(name) => match self.program.lookup_ctor(env, name) {
                Some(cdef) => cdef.value(),
                None => return stuck(),
            },
            EvalExpr::BinOp { op, lhs, rhs, ty } => {
                self.tick()?;
                let ty = ty
                    .as_ref()
                    .and_then(|ty| ty.resolve(env, &self.program.classes));
                return self.direct_binop(*op, ty, lhs, rhs, env, depth + 1);
            }
            EvalExpr::FieldAccess { target, field } => {
                self.tick()?;
                return self.direct_field(target, field, env, depth + 1);
            }
            _ => return stuck(),
        };
        self.tick()?;
        Ok(Direct::Val(val))
    }

    /// The value that a frame which needs an evaluated value receives after `val`, when that
    /// takes no evaluation. Counts the steps of the frame.
    fn direct_forced(&mut self, val: RuntimeVal) -> EvalRes<Result<RuntimeVal, RuntimeVal>> {
        self.tick()?;
        let RuntimeVal::Thunk(thunk) = &val else {
            return Ok(Ok(val));
        };
        match thunk.map_done(Clone::clone) {
            Some(done) if !matches!(done, RuntimeVal::Thunk(_)) => {
                if let Some(ref mut p) = self.profiler {
                    p.on_thunk_memo_hit();
                }
                self.tick()?;
                Ok(Ok(done))
            }
            _ => Ok(Err(val)),
        }
    }

    fn direct_binop(
        &mut self,
        op: BinOp,
        ty: Option<FixedTy>,
        lhs: &EvalExprRef,
        rhs: &EvalExprRef,
        env: &Env,
        depth: usize,
    ) -> EvalRes<Direct> {
        let base = self.kont.len();
        let frame = || Frame::BinOpLhs {
            op,
            ty,
            rhs: rhs.clone(),
            env: env.clone(),
        };
        let left = match self.direct(lhs, env, depth)? {
            Direct::Val(val) if keeps_lazy_operand(op, &val) => {
                self.tick()?;
                val
            }
            Direct::Val(val) => match self.direct_forced(val)? {
                Ok(val) => val,
                Err(thunk) => {
                    self.kont.push(frame());
                    return Ok(Direct::Stuck(self.force_or_continue(thunk, false)?));
                }
            },
            Direct::Stuck(control) => {
                self.kont.insert(base, frame());
                return Ok(Direct::Stuck(control));
            }
        };
        self.direct_right(op, ty, left, rhs, env, depth)
    }

    /// Continues a binary operator whose left operand is `lhs`.
    fn direct_right(
        &mut self,
        op: BinOp,
        ty: Option<FixedTy>,
        lhs: RuntimeVal,
        rhs: &EvalExprRef,
        env: &Env,
        depth: usize,
    ) -> EvalRes<Direct> {
        let base = self.kont.len();
        let control = match self.direct(rhs, env, depth)? {
            Direct::Val(val) if keeps_lazy_operand(op, &val) => {
                self.kont.push(Frame::BinOpRhs { op, lhs, ty });
                Control::ApplyVal { val, tail: false }
            }
            Direct::Val(val) => match self.direct_forced(val)? {
                Ok(rhs) => self.apply_binop(op, ty, lhs, rhs, false)?,
                Err(thunk) => {
                    self.kont.push(Frame::BinOpRhs { op, lhs, ty });
                    self.force_or_continue(thunk, false)?
                }
            },
            Direct::Stuck(control) => {
                self.kont.insert(base, Frame::BinOpRhs { op, lhs, ty });
                control
            }
        };
        Ok(match control {
            Control::ApplyVal { val, .. } if self.kont.len() == base => Direct::Val(val),
            control => Direct::Stuck(control),
        })
    }

    fn direct_field(
        &mut self,
        target: &EvalExprRef,
        field: &Rc<str>,
        env: &Env,
        depth: usize,
    ) -> EvalRes<Direct> {
        let base = self.kont.len();
        let frame = || Frame::FieldAccess {
            field: Rc::clone(field),
        };
        match self.direct(target, env, depth)? {
            Direct::Val(val) => match self.direct_forced(val)? {
                Ok(val) => field_of(&val, field).map(Direct::Val),
                Err(thunk) => {
                    self.kont.push(frame());
                    Ok(Direct::Stuck(self.force_or_continue(thunk, false)?))
                }
            },
            Direct::Stuck(control) => {
                self.kont.insert(base, frame());
                Ok(Direct::Stuck(control))
            }
        }
    }

    /// The value of a condition, or the control that evaluates it above `frame`.
    fn direct_condition(
        &mut self,
        cond: &EvalExprRef,
        env: &Env,
        frame: impl FnOnce() -> Frame,
    ) -> EvalRes<Direct> {
        let base = self.kont.len();
        match self.direct(cond, env, 0)? {
            Direct::Val(val) => match self.direct_forced(val)? {
                Ok(val) => Ok(Direct::Val(val)),
                Err(thunk) => {
                    self.kont.push(frame());
                    Ok(Direct::Stuck(self.force_or_continue(thunk, false)?))
                }
            },
            Direct::Stuck(control) => {
                self.kont.insert(base, frame());
                Ok(Direct::Stuck(control))
            }
        }
    }

    /// Evaluates the elements after those in `done` that need no frame. `Err` has the
    /// control that evaluates the element before `idx`, whose frame belongs at `base`.
    fn direct_elements<T>(
        &mut self,
        elems: &[T],
        expr_of: impl Fn(&T) -> &EvalExprRef,
        done: &mut Vec<RuntimeVal>,
        idx: &mut usize,
        env: &Env,
    ) -> EvalRes<Option<Control>> {
        while let Some(elem) = elems.get(*idx) {
            *idx += 1;
            match self.direct(expr_of(elem), env, 0)? {
                Direct::Val(val) => {
                    self.tick()?;
                    match bound_value(val) {
                        Ok(val) => done.push(val),
                        Err(thunk) => return self.force_or_continue(thunk, false).map(Some),
                    }
                }
                Direct::Stuck(control) => return Ok(Some(control)),
            }
        }
        Ok(None)
    }

    /// Evaluates the elements of a tuple from `idx`. The value of the last element comes with
    /// `tail` false, and so does the tuple.
    fn make_tuple(
        &mut self,
        mut done: Vec<RuntimeVal>,
        elems: Rc<[EvalExprRef]>,
        mut idx: usize,
        env: Env,
    ) -> EvalRes<Control> {
        let base = self.kont.len();
        if let Some(control) =
            self.direct_elements(&elems, |elem| elem, &mut done, &mut idx, &env)?
        {
            let frame = Frame::MakeTuple {
                done,
                elems,
                idx,
                env,
            };
            self.kont.insert(base, frame);
            return Ok(control);
        }
        Ok(Control::ApplyVal {
            val: RuntimeVal::Tuple(done.into()),
            tail: false,
        })
    }

    /// Evaluates the elements of a list from `idx`.
    fn make_list(
        &mut self,
        mut done: Vec<RuntimeVal>,
        elems: Rc<[EvalExprRef]>,
        mut idx: usize,
        env: Env,
    ) -> EvalRes<Control> {
        let base = self.kont.len();
        if let Some(control) =
            self.direct_elements(&elems, |elem| elem, &mut done, &mut idx, &env)?
        {
            let frame = Frame::MakeList {
                done,
                elems,
                idx,
                env,
            };
            self.kont.insert(base, frame);
            return Ok(control);
        }
        let mut acc = Rc::new(ListCell::nil());
        for item in done.into_iter().rev() {
            acc = Rc::new(ListCell::cons(item, acc));
        }
        Ok(Control::ApplyVal {
            val: RuntimeVal::List(acc),
            tail: false,
        })
    }

    fn step_eval(&mut self, expr: EvalExprRef, env: Env, tail: bool) -> EvalRes<Control> {
        match &*expr {
            EvalExpr::Unit => Ok(Control::ApplyVal {
                val: RuntimeVal::Unit,
                tail,
            }),
            EvalExpr::Bool(b) => Ok(Control::ApplyVal {
                val: RuntimeVal::Bool(*b),
                tail,
            }),
            EvalExpr::Nat(n) => Ok(Control::ApplyVal {
                val: RuntimeVal::Nat(n.clone()),
                tail,
            }),
            EvalExpr::Rat(r) => Ok(Control::ApplyVal {
                val: RuntimeVal::Rat(r.clone()),
                tail,
            }),
            EvalExpr::Floating(x) => Ok(Control::ApplyVal {
                val: RuntimeVal::Floating(*x),
                tail,
            }),
            EvalExpr::Char(c) => Ok(Control::ApplyVal {
                val: RuntimeVal::Char(*c),
                tail,
            }),
            EvalExpr::String(s) => Ok(Control::ApplyVal {
                val: RuntimeVal::String(s.clone()),
                tail,
            }),
            EvalExpr::Symbol(s) => Ok(Control::ApplyVal {
                val: RuntimeVal::Symbol(s.clone()),
                tail,
            }),
            EvalExpr::Lazy(inner) => {
                if let Some(ref mut p) = self.profiler {
                    p.on_thunk_created();
                }
                let thunk = ResolvedThunk::lazy(inner.clone(), env);
                Ok(Control::ApplyVal {
                    val: RuntimeVal::Thunk(thunk),
                    tail,
                })
            }
            EvalExpr::Var {
                name,
                is_local,
                in_captured_module,
                global_target,
            } => {
                if *is_local {
                    if let Some(val) = env.lookup(name) {
                        return self.resolve_var_from_env_val(val, tail);
                    }
                } else if *in_captured_module
                    && matches!(global_target, EvalGlobalTarget::Unresolved)
                    && let Some(val) = env.lookup_module_env(name)
                {
                    return self.resolve_var_from_env_val(val, tail);
                }
                if matches!(global_target, EvalGlobalTarget::Missing)
                    && let Some(diagnostic) = self.program.haskell_failure(&env, name)
                {
                    return Err(diagnostic);
                }
                self.resolve_global_target(name, global_target, tail)
            }
            EvalExpr::Con(name) => {
                let Some(cdef) = self.program.lookup_ctor(&env, name) else {
                    if let Some(diagnostic) = self.program.haskell_failure(&env, name) {
                        return Err(diagnostic);
                    }
                    return Err(Self::err("E02102", format!("unbound constructor `{name}`")));
                };
                Ok(Control::ApplyVal {
                    val: cdef.value(),
                    tail,
                })
            }
            EvalExpr::Neg(inner) => {
                self.kont.push(Frame::UnaryNeg);
                Ok(Control::Eval {
                    expr: inner.clone(),
                    env,
                    tail: false,
                })
            }
            EvalExpr::ShortCircuit { is_or, lhs, rhs } => {
                let left = self.direct_condition(lhs, &env, || Frame::ShortCircuit {
                    is_or: *is_or,
                    rhs: rhs.clone(),
                    env: env.clone(),
                    tail,
                })?;
                match left {
                    Direct::Stuck(control) => Ok(control),
                    Direct::Val(RuntimeVal::Bool(b)) if b == *is_or => Ok(Control::ApplyVal {
                        val: RuntimeVal::Bool(b),
                        tail,
                    }),
                    Direct::Val(RuntimeVal::Bool(_)) => Ok(Control::Eval {
                        expr: rhs.clone(),
                        env,
                        tail,
                    }),
                    Direct::Val(_) => Err(Self::err("E02101", "logical operator requires `Bool`")),
                }
            }
            EvalExpr::InRange { value, ty } => {
                let ty = ty.resolve(&env, &self.program.classes);
                if let Some(ty) = ty {
                    self.kont.push(Frame::InRange(ty));
                }
                Ok(Control::Eval {
                    expr: value.clone(),
                    env,
                    tail: tail && ty.is_none(),
                })
            }
            EvalExpr::ToRat { value, when } => {
                let applies = when.applies(&env, &self.program.classes);
                if applies {
                    self.kont.push(Frame::ToRat);
                }
                Ok(Control::Eval {
                    expr: value.clone(),
                    env,
                    tail: tail && !applies,
                })
            }
            EvalExpr::OpenLiteral {
                ty,
                float,
                double,
                exact,
            } => match ty.width(&env, &self.program.classes) {
                Some(width) => Ok(Control::ApplyVal {
                    val: RuntimeVal::Floating(match width {
                        FloatWidth::F32 => *float,
                        FloatWidth::F64 => *double,
                    }),
                    tail,
                }),
                None => Ok(Control::Eval {
                    expr: exact.clone(),
                    env,
                    tail,
                }),
            },
            EvalExpr::NumberMethod {
                canonical,
                arity,
                ty,
                fallback,
            } => match ty.method(canonical, &env, &self.program.classes) {
                Some(name) if *arity == 0 => self.eval_builtin_fn_control(&name, Vec::new(), tail),
                Some(name) => Ok(Control::ApplyVal {
                    val: RuntimeVal::BuiltinFn {
                        name: Name::from(name),
                        arity: *arity,
                        args: Fields::default(),
                    },
                    tail,
                }),
                None => Ok(Control::Eval {
                    expr: fallback.clone(),
                    env,
                    tail,
                }),
            },
            EvalExpr::LocalEvidence { function, types } => {
                let evidence = self.program.classes.local_evidence(types, env.evidence());
                self.kont.push(Frame::LocalEvidence(evidence));
                Ok(Control::Eval {
                    expr: function.clone(),
                    env,
                    tail: false,
                })
            }
            EvalExpr::BinOp { op, lhs, rhs, ty } => {
                let ty = ty
                    .as_ref()
                    .and_then(|ty| ty.resolve(&env, &self.program.classes));
                self.direct_binop(*op, ty, lhs, rhs, &env, 0)
                    .map(Direct::into_control)
            }
            EvalExpr::Ternary {
                cond,
                then_br,
                else_br,
            } => {
                let cond = self.direct_condition(cond, &env, || Frame::TernaryCond {
                    then_br: then_br.clone(),
                    else_br: else_br.clone(),
                    env: env.clone(),
                    tail,
                })?;
                match cond {
                    Direct::Stuck(control) => Ok(control),
                    Direct::Val(RuntimeVal::Bool(b)) => Ok(Control::Eval {
                        expr: if b { then_br } else { else_br }.clone(),
                        env,
                        tail,
                    }),
                    Direct::Val(_) => Err(Self::err("E02101", "ternary condition must be `Bool`")),
                }
            }
            EvalExpr::App { head, args, range } => {
                if let EvalExpr::Var {
                    is_local: false,
                    global_target: EvalGlobalTarget::FnIdx(idx),
                    ..
                } = &**head
                {
                    let fn_def = Rc::clone(&self.program.fn_table[*idx]);
                    if fn_def.arity > 0 {
                        let callee = RuntimeVal::PartialFn {
                            fn_def,
                            defining: None,
                            args: Fields::default(),
                        };
                        let evaluated = Vec::with_capacity(args.len());
                        return match self.advance_app_args(
                            *range,
                            callee,
                            evaluated,
                            Rc::clone(args),
                            0,
                            0,
                            env,
                            tail,
                        )? {
                            StepResult::Next(ctrl) => Ok(ctrl),
                            StepResult::Done(val) => Ok(Control::ApplyVal { val, tail }),
                        };
                    }
                }
                let callee = self.direct_condition(head, &env, || Frame::AppHead {
                    range: *range,
                    args: Rc::clone(args),
                    env: env.clone(),
                    tail,
                })?;
                let callee = match callee {
                    Direct::Stuck(control) => return Ok(control),
                    Direct::Val(callee) => callee,
                };
                let prev_len = match &callee {
                    RuntimeVal::PartialFn { args: prev, .. } => prev.len(),
                    _ => 0,
                };
                let evaluated = Vec::with_capacity(args.len());
                let args = Rc::clone(args);
                match self
                    .advance_app_args(*range, callee, evaluated, args, 0, prev_len, env, tail)?
                {
                    StepResult::Next(ctrl) => Ok(ctrl),
                    StepResult::Done(val) => Ok(Control::ApplyVal { val, tail }),
                }
            }
            EvalExpr::Tuple(elems) => {
                if !elems.is_empty() {
                    let done = Vec::with_capacity(elems.len());
                    self.make_tuple(done, Rc::clone(elems), 0, env)
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Unit,
                        tail,
                    })
                }
            }
            EvalExpr::List(elems) => {
                if !elems.is_empty() {
                    let done = Vec::with_capacity(elems.len());
                    self.make_list(done, Rc::clone(elems), 0, env)
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::List(Rc::new(ListCell::nil())),
                        tail,
                    })
                }
            }
            EvalExpr::Record { name, fields } => {
                if let Some((fname, fexpr)) = fields.first() {
                    self.kont.push(Frame::MakeRecord {
                        ctor_name: Rc::clone(name),
                        current_field: Rc::clone(fname),
                        done: Vec::with_capacity(fields.len()),
                        fields: Rc::clone(fields),
                        idx: 1,
                        env: env.clone(),
                    });
                    Ok(Control::Eval {
                        expr: fexpr.clone(),
                        env,
                        tail: false,
                    })
                } else {
                    Err(Self::err("E01011", "empty record literal"))
                }
            }
            EvalExpr::AnonRecord { fields } => {
                if let Some((fname, fexpr)) = fields.first() {
                    self.kont.push(Frame::MakeAnonRecord {
                        current_field: Rc::clone(fname),
                        done: Vec::with_capacity(fields.len()),
                        fields: Rc::clone(fields),
                        idx: 1,
                        env: env.clone(),
                    });
                    Ok(Control::Eval {
                        expr: fexpr.clone(),
                        env,
                        tail: false,
                    })
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name: Name::of(&"Record"),
                            ctor_name: Name::of(&"__Record"),
                            type_module: None,
                            fields: Fields::default(),
                            field_names: Some(Rc::new(Vec::new())),
                            test_registration: None,
                        },
                        tail,
                    })
                }
            }
            EvalExpr::RecordUpdate { base, ops } => {
                self.kont.push(Frame::RecordUpdateBase {
                    ops: Rc::clone(ops),
                    env: env.clone(),
                });
                Ok(Control::Eval {
                    expr: base.clone(),
                    env,
                    tail: false,
                })
            }
            EvalExpr::FieldAccess { target, field } => self
                .direct_field(target, field, &env, 0)
                .map(Direct::into_control),
            EvalExpr::FieldChain {
                root_var,
                root_is_local,
                in_captured_module,
                target,
                field,
                mod_key,
                fallback_mod_key,
                sym,
            } => {
                let shadowed_by_env = if *root_is_local {
                    env.contains(root_var, false)
                } else if *in_captured_module {
                    env.contains(root_var, true)
                } else {
                    false
                };
                if !shadowed_by_env && !self.program.functions.contains_key(root_var.as_ref()) {
                    if let Some(mod_fns) = self
                        .program
                        .qualified_functions
                        .get(mod_key.as_ref())
                        .or_else(|| {
                            fallback_mod_key
                                .as_ref()
                                .and_then(|fk| self.program.qualified_functions.get(fk.as_ref()))
                        })
                    {
                        if let Some(fn_def) = mod_fns.get(sym.as_ref()).cloned() {
                            return self.invoke_or_partial_fn(fn_def, tail);
                        }
                        return Err(Self::err(
                            "E02102",
                            format!("unbound qualified symbol `{mod_key}.{sym}`"),
                        ));
                    } else if let Some(mod_fns) = self
                        .program
                        .qualified_host_functions
                        .get(mod_key.as_ref())
                        .or_else(|| {
                            fallback_mod_key.as_ref().and_then(|fk| {
                                self.program.qualified_host_functions.get(fk.as_ref())
                            })
                        })
                        && let Some(binding) = mod_fns.get(sym.as_ref()).cloned()
                    {
                        if binding.arity == 0 {
                            return self.eval_host_fn_control(&binding, Vec::new(), tail);
                        }
                        return Ok(Control::ApplyVal {
                            val: RuntimeVal::BuiltinFn {
                                name: Name::from(binding.canonical_key),
                                arity: binding.arity,
                                args: Fields::default(),
                            },
                            tail,
                        });
                    }
                }
                self.direct_field(target, field, &env, 0)
                    .map(Direct::into_control)
            }
            EvalExpr::Case {
                scrutinee,
                branches,
            } => {
                let base = self.kont.len();
                match self.direct(scrutinee, &env, 0)? {
                    Direct::Val(val) => {
                        self.tick()?;
                        self.tick()?;
                        self.step_match_case(val, Rc::clone(branches), 0, env, tail)
                    }
                    Direct::Stuck(control) => {
                        let frame = Frame::CaseScrutinee {
                            branches: Rc::clone(branches),
                            env,
                            tail,
                        };
                        self.kont.insert(base, frame);
                        Ok(control)
                    }
                }
            }
            EvalExpr::Assume { cond, body } => match self.config.assume_mode {
                AssumeMode::Trust => Ok(Control::Eval {
                    expr: body.clone(),
                    env,
                    tail,
                }),
                AssumeMode::Check => {
                    self.kont.push(Frame::AssumeCond {
                        body: body.clone(),
                        env: env.clone(),
                        tail,
                    });
                    Ok(Control::Eval {
                        expr: cond.clone(),
                        env,
                        tail: false,
                    })
                }
            },
            EvalExpr::Perform { effect, op, args } => {
                if let Some(first) = args.first() {
                    self.kont.push(Frame::PerformArgs {
                        effect: effect.clone(),
                        op: Rc::clone(op),
                        evaluated: Vec::with_capacity(args.len()),
                        args: Rc::clone(args),
                        idx: 1,
                        env: env.clone(),
                        tail,
                    });
                    Ok(Control::Eval {
                        expr: first.clone(),
                        env,
                        tail: false,
                    })
                } else {
                    self.dispatch_perform(effect.as_deref(), op, Vec::new(), tail)
                }
            }
            EvalExpr::Handle {
                body,
                return_clause,
                op_clauses,
                too_many_returns,
            } => {
                if *too_many_returns {
                    return Err(Self::err(
                        "E04005",
                        "multiple `return` clauses in `handle` block",
                    ));
                }
                for oc in op_clauses.iter() {
                    if oc.is_host_effect {
                        return Err(Self::err(
                            "E04006",
                            format!(
                                "cannot handle protected host effect `{}`",
                                oc.effect.as_deref().unwrap_or("")
                            ),
                        ));
                    }
                }
                let handler = HandlerFrame {
                    return_clause: return_clause.clone(),
                    op_clauses: Rc::clone(op_clauses),
                    env: env.clone(),
                };
                self.kont.push(Frame::Handle {
                    handler,
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                Ok(Control::Eval {
                    expr: body.clone(),
                    env,
                    tail: true,
                })
            }
            EvalExpr::Lambda(fn_def) => Ok(Control::ApplyVal {
                val: RuntimeVal::PartialFn {
                    fn_def: Rc::clone(fn_def),
                    defining: Some(env),
                    args: Fields::default(),
                },
                tail,
            }),
            EvalExpr::Resume => {
                let Some(val) = env.lookup("__resume") else {
                    return Err(Self::err(
                        "E04007",
                        "`resume` used outside a handler operation clause",
                    ));
                };
                Ok(Control::ApplyVal { val, tail })
            }
            EvalExpr::EvidenceMethod {
                canonical,
                params,
                fallback,
            } => {
                let target = env.evidence().and_then(|evidence| {
                    let classes = self.program.classes.standard_instances(params, evidence);
                    specialize_standard(canonical, &classes)
                });
                match target {
                    Some((canonical, 0)) => {
                        self.eval_builtin_fn_control(canonical, Vec::new(), tail)
                    }
                    Some((canonical, arity)) => Ok(Control::ApplyVal {
                        val: RuntimeVal::BuiltinFn {
                            name: Name::from(canonical),
                            arity,
                            args: Fields::default(),
                        },
                        tail,
                    }),
                    None => Ok(Control::Eval {
                        expr: fallback.clone(),
                        env,
                        tail,
                    }),
                }
            }
            EvalExpr::Comparison(reference) => Ok(Control::ApplyVal {
                val: self
                    .program
                    .classes
                    .planned_comparison(reference, env.evidence()),
                tail,
            }),
            EvalExpr::Joined(reference, builtin) => {
                let classes = &self.program.classes;
                Ok(match classes.planned_joining(reference, env.evidence()) {
                    Some(val) => Control::ApplyVal { val, tail },
                    None => Control::Eval {
                        expr: builtin.clone(),
                        env,
                        tail,
                    },
                })
            }
            EvalExpr::DeclaredMethod(method) => {
                match self.program.classes.select(method, env.evidence()) {
                    classes::Selected::Function(fn_def, Some(evidence)) => {
                        self.invoke_with_evidence(fn_def, evidence, tail)
                    }
                    classes::Selected::Function(fn_def, None) => {
                        self.invoke_or_partial_fn(fn_def, tail)
                    }
                    classes::Selected::Lacking => {
                        let classes = &self.program.classes;
                        Err(Box::new(classes.lacking(method, env.evidence())))
                    }
                    classes::Selected::Builtin => Ok(Control::Eval {
                        expr: method.builtin(),
                        env,
                        tail,
                    }),
                    classes::Selected::Open => Ok(Control::Eval {
                        expr: method.fallback(),
                        env,
                        tail,
                    }),
                }
            }
            EvalExpr::EvidenceFn(function) => {
                let evidence = self.program.classes.evidence(function, env.evidence());
                let fn_def = Rc::clone(&self.program.fn_table[function.fn_idx]);
                self.invoke_with_evidence(fn_def, evidence, tail)
            }
            EvalExpr::Qualified(qtarget) => match qtarget {
                EvalQualifiedTarget::Builtin { canonical, arity } => {
                    if *arity == 0 {
                        self.eval_builtin_fn_control(canonical.as_ref(), Vec::new(), tail)
                    } else {
                        Ok(Control::ApplyVal {
                            val: RuntimeVal::BuiltinFn {
                                name: *canonical,
                                arity: *arity,
                                args: Fields::default(),
                            },
                            tail,
                        })
                    }
                }
                EvalQualifiedTarget::Fallback {
                    mod_full,
                    mod_prev,
                    mod_first,
                    sym,
                    joined_dot,
                } => {
                    if let Some(mod_prev_s) = mod_prev.as_deref()
                        && let Some(mod_fns) = self
                            .program
                            .qualified_functions
                            .get(mod_full.as_ref())
                            .or_else(|| self.program.qualified_functions.get(mod_prev_s))
                            .or_else(|| self.program.qualified_functions.get(mod_first.as_ref()))
                        && let Some(fn_def) = mod_fns.get(sym.as_ref()).cloned()
                    {
                        self.invoke_or_partial_fn(fn_def, tail)
                    } else if let Some(mod_prev_s) = mod_prev.as_deref()
                        && let Some(mod_fns) = self
                            .program
                            .qualified_host_functions
                            .get(mod_full.as_ref())
                            .or_else(|| self.program.qualified_host_functions.get(mod_prev_s))
                            .or_else(|| {
                                self.program
                                    .qualified_host_functions
                                    .get(mod_first.as_ref())
                            })
                        && let Some(binding) = mod_fns.get(sym.as_ref()).cloned()
                    {
                        if binding.arity == 0 {
                            self.eval_host_fn_control(&binding, Vec::new(), tail)
                        } else {
                            Ok(Control::ApplyVal {
                                val: RuntimeVal::BuiltinFn {
                                    name: Name::from(binding.canonical_key),
                                    arity: binding.arity,
                                    args: Fields::default(),
                                },
                                tail,
                            })
                        }
                    } else {
                        Err(Self::err(
                            "E02101",
                            format!("unsupported qualified symbol `{joined_dot}`"),
                        ))
                    }
                }
            },
        }
    }

    /// Evaluates a reference to a top-level 0-arity binding. A binding whose
    /// declared type is a plain value type is a CAF: it is evaluated once per
    /// run, and requesting it while it is evaluated is `E04102` (Emet ADR
    /// 0134). Other 0-arity bindings (effectful, constrained, or polymorphic
    /// ones, or ones without a signature) are evaluated at each reference.
    fn invoke_top_level_zero_arity(&mut self, fn_def: Rc<FnDef>, tail: bool) -> EvalRes<Control> {
        if !fn_def.is_caf {
            return self.invoke_fn_control(fn_def, None, Vec::new(), tail);
        }
        let key = Rc::as_ptr(&fn_def) as usize;
        let thunk = self
            .cafs
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| {
                ResolvedThunk::Lazy(MemoCellInner::new_cell(ThunkState::Pending(LazySpec::Caf(
                    Rc::clone(&fn_def),
                ))))
            })
            .clone();
        self.force_or_continue(RuntimeVal::Thunk(thunk), tail)
    }

    /// Calls or returns `fn_def` with `evidence` for the type variables of its body.
    fn invoke_with_evidence(
        &mut self,
        fn_def: Rc<FnDef>,
        evidence: Rc<Evidence>,
        tail: bool,
    ) -> EvalRes<Control> {
        let base = fn_def
            .captured_env
            .clone()
            .unwrap_or_else(|| self.program.top_env());
        let defining = Some(Env::with_evidence(evidence, base));
        if fn_def.arity == 0 {
            self.invoke_fn_control(fn_def, defining, Vec::new(), tail)
        } else {
            Ok(Control::ApplyVal {
                val: RuntimeVal::PartialFn {
                    fn_def,
                    defining,
                    args: Fields::default(),
                },
                tail,
            })
        }
    }

    fn invoke_or_partial_fn(&mut self, fn_def: Rc<FnDef>, tail: bool) -> EvalRes<Control> {
        if fn_def.arity == 0 {
            self.invoke_top_level_zero_arity(fn_def, tail)
        } else {
            Ok(Control::ApplyVal {
                val: RuntimeVal::PartialFn {
                    fn_def,
                    defining: None,
                    args: Fields::default(),
                },
                tail,
            })
        }
    }

    fn resolve_effect_name(&self, explicit: Option<&str>, op: &str) -> Option<String> {
        if let Some(e) = explicit {
            return Some(e.to_owned());
        }
        let candidates = self.program.op_to_effect.get(op)?;
        if candidates.len() == 1 {
            Some(candidates[0].clone())
        } else {
            None
        }
    }

    fn is_host_effect(&self, eff_name: &str) -> bool {
        is_protected_host_effect(eff_name) || self.program.custom_host_effects.contains(eff_name)
    }

    fn invoke_host_effect(
        &mut self,
        effect: &str,
        op: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        if let Some(allowed) = &self.effective_config.allowed_effects
            && !allowed.contains(effect)
        {
            return Err(Self::err(
                "E04001",
                format!("host effect `{effect}.{op}` is not permitted by allowed_effects"),
            ));
        }
        let Some(host) = self.host_handler else {
            return Err(Self::err(
                "E04001",
                format!("unhandled host effect `{effect}.{op}`"),
            ));
        };
        let host_args = args
            .iter()
            .map(|arg| runtime_to_value(arg, &self.order.meter))
            .collect::<EvalRes<Vec<_>>>()?;
        let remaining = self.order.meter.remaining();
        let guard = ReentrantHostGuard::push(
            remaining,
            self.effective_config.allowed_effects.clone(),
            self.effective_config.max_return_spread,
        );
        let eff_start_us = self.profiler.as_mut().map(|p| p.charge_current());
        let call_res = catch_unwind(AssertUnwindSafe(|| {
            host.handle_host_effect(effect, op, &host_args)
                .map_err(Box::new)
        }));
        let spent = guard.finish();
        if let (Some(start_us), Some(p)) = (eff_start_us, self.profiler.as_mut()) {
            let end_us = p.advance_clock_without_self_charge();
            let eff_key = format!("{effect}.{op}");
            p.record_effect(&eff_key, end_us.saturating_sub(start_us));
        }
        self.order.meter.add(spent)?;
        let ret = match call_res {
            Ok(Ok(v)) => v,
            Ok(Err(diag)) => return Err(diag),
            Err(payload) => {
                let msg = panic_payload_message(payload);
                return Err(Self::err(
                    "E04100",
                    format!("host effect `{effect}.{op}` panicked: {msg}"),
                ));
            }
        };
        if effect == "Exit" && op == "exitWith" {
            let code = value_to_i64_host(host_args.first())?;
            self.exit_code = Some(code);
            return Ok(Control::Exit(code));
        }
        Ok(Control::ApplyVal {
            val: value_to_runtime(ret),
            tail,
        })
    }

    fn dispatch_perform(
        &mut self,
        effect: Option<&str>,
        op: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        let resolved_effect = self.resolve_effect_name(effect, op);
        if let Some(ref eff_name) = resolved_effect
            && self.is_host_effect(eff_name)
        {
            if let Some(thunk_idx) = args.iter().position(|a| matches!(a, RuntimeVal::Thunk(_))) {
                let thunk = args[thunk_idx].clone();
                self.kont.push(Frame::PerformForceHostArgs {
                    effect: eff_name.clone(),
                    op: op.to_owned(),
                    args,
                    idx: thunk_idx,
                    tail,
                });
                return self.force_or_continue(thunk, false);
            }
            return self.invoke_host_effect(eff_name, op, args, tail);
        }

        let Some(handler_idx) = self.kont.iter().rposition(|frame| match frame {
            Frame::Handle { handler, .. } => handler.matches_op(resolved_effect.as_deref(), op),
            Frame::StdEffectHandler { kind, .. } => kind.matches_op(resolved_effect.as_deref(), op),
            _ => false,
        }) else {
            if let Some(ref eff_name) = resolved_effect
                && matches!(eff_name.as_str(), "Fail" | "Rand" | "Trace")
            {
                let mut forced_args = Vec::with_capacity(args.len());
                for a in args {
                    forced_args.push(self.deep_force_runtime(a)?);
                }
                return self.invoke_test_effect(eff_name, op, forced_args, tail);
            }
            let label = match resolved_effect {
                Some(e) => format!("{e}.{op}"),
                None => op.to_owned(),
            };
            return Err(Self::err(
                "E04001",
                format!("unhandled effect operation `{label}`"),
            ));
        };

        if matches!(self.kont[handler_idx], Frame::StdEffectHandler { .. }) {
            return self.dispatch_std_effect_handler(handler_idx, op, args, tail);
        }

        let captured_frames: Vec<Frame> = self.kont.drain(handler_idx + 1..).collect();
        let Some(Frame::Handle {
            handler,
            saved_hint_len,
            tail: handle_tail,
        }) = self.kont.pop()
        else {
            unreachable!("handler_idx pointed to Frame::Handle");
        };

        let call_return_count = captured_frames
            .iter()
            .filter(|f| matches!(f, Frame::CallReturn { .. }))
            .count();
        self.non_tail_depth = self.non_tail_depth.saturating_sub(call_return_count);
        let captured_hints = if saved_hint_len <= self.target_type_hints.len() {
            self.target_type_hints.split_off(saved_hint_len)
        } else {
            Vec::new()
        };

        let clauses = Rc::clone(&handler.op_clauses);
        let resolved_eff_rc = resolved_effect.as_deref().map(Rc::from);
        let op_rc: Rc<str> = Rc::from(op);

        let eff_start_us = if let Some(ref mut p) = self.profiler {
            p.on_dispatch_perform_capture(call_return_count);
            Some(p.now_us())
        } else {
            None
        };
        let eff_key = if eff_start_us.is_some() {
            match &resolved_effect {
                Some(e) => format!("{e}.{op}"),
                None => op.to_owned(),
            }
        } else {
            String::new()
        };

        let res = self.step_match_op_clauses(
            handler,
            saved_hint_len,
            handle_tail,
            captured_frames,
            call_return_count,
            captured_hints,
            resolved_eff_rc,
            op_rc,
            clauses,
            0,
            args,
            0,
            Vec::new(),
        );
        if let (Some(start_us), Some(p)) = (eff_start_us, self.profiler.as_mut()) {
            let now = p.charge_current();
            p.record_effect(&eff_key, now.saturating_sub(start_us));
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn step_match_op_clauses(
        &mut self,
        handler: HandlerFrame,
        saved_hint_len: usize,
        handle_tail: bool,
        captured_frames: Vec<Frame>,
        call_return_count: usize,
        captured_hints: Vec<TypeHint>,
        resolved_effect: Option<Rc<str>>,
        op: Rc<str>,
        clauses: Rc<[EvalHandlerOp]>,
        mut clause_idx: usize,
        args: Vec<RuntimeVal>,
        mut arg_idx: usize,
        mut acc_bindings: Vec<(Rc<str>, RuntimeVal)>,
    ) -> EvalRes<Control> {
        while clause_idx < clauses.len() {
            let clause = &clauses[clause_idx];
            if !clause.matches_op(resolved_effect.as_deref(), op.as_ref())
                || clause.params.len() != args.len()
            {
                clause_idx += 1;
                arg_idx = 0;
                acc_bindings.clear();
                continue;
            }
            let mut matched = true;
            while arg_idx < args.len() {
                let saved_len = acc_bindings.len();
                match try_match_pattern_into(
                    &clause.params[arg_idx],
                    &args[arg_idx],
                    &mut acc_bindings,
                    self.work(),
                ) {
                    MatchIntoStep::Matched => {
                        arg_idx += 1;
                    }
                    MatchIntoStep::Mismatch => {
                        acc_bindings.truncate(saved_len);
                        matched = false;
                        break;
                    }
                    MatchIntoStep::NeedForce(cell) => {
                        acc_bindings.truncate(saved_len);
                        self.kont.push(Frame::ResumeOpMatch {
                            handler,
                            saved_hint_len,
                            handle_tail,
                            captured_frames,
                            call_return_count,
                            captured_hints,
                            resolved_effect,
                            op,
                            clauses,
                            clause_idx,
                            args,
                            arg_idx,
                            acc_bindings,
                        });
                        return self.force_or_continue(RuntimeVal::Thunk(cell), false);
                    }
                }
            }
            if matched {
                if let Some(resume_arg_expr) = &clause.tail_resume_arg {
                    let clause_env = Env::extend_from_vec(handler.env.clone(), acc_bindings);
                    let resume_arg_expr = resume_arg_expr.clone();
                    self.kont.push(Frame::TailResumptiveResume {
                        handler,
                        handle_tail,
                        captured_frames,
                        call_return_count,
                        captured_hints,
                    });
                    return Ok(Control::Eval {
                        expr: resume_arg_expr,
                        env: clause_env,
                        tail: false,
                    });
                }

                let body = clause.body.clone();
                if !matches!(clause.kind, HandlerKind::Abortive) {
                    let cont = Rc::new(CapturedCont {
                        handler: handler.clone(),
                        handle_tail,
                        frames: captured_frames,
                        call_return_count,
                        hints: captured_hints,
                    });
                    if let Some(ref mut p) = self.profiler {
                        p.register_captured_cont(Rc::as_ptr(&cont) as usize);
                    }
                    acc_bindings.push((Rc::from("__resume"), RuntimeVal::Continuation(cont)));
                } else if let Some(ref mut p) = self.profiler {
                    p.discard_captured_cont();
                }
                let clause_env = Env::extend_from_vec(handler.env.clone(), acc_bindings);
                return Ok(Control::Eval {
                    expr: body,
                    env: clause_env,
                    tail: handle_tail,
                });
            }
            clause_idx += 1;
            arg_idx = 0;
            acc_bindings.clear();
        }
        Err(Self::err(
            "E04105",
            "non-exhaustive pattern match in effect handler clause",
        ))
    }

    fn finish_handle_return(
        &mut self,
        handler: HandlerFrame,
        saved_hint_len: usize,
        handle_tail: bool,
        val: RuntimeVal,
    ) -> EvalRes<Control> {
        self.target_type_hints.truncate(saved_hint_len);
        let Some(ret_clause) = handler.return_clause.clone() else {
            return Ok(Control::ApplyVal {
                val,
                tail: handle_tail,
            });
        };
        let mut bindings = if ret_clause.binding_hint > 0 {
            Vec::with_capacity(ret_clause.binding_hint)
        } else {
            Vec::new()
        };
        match try_match_pattern_into(&ret_clause.pat, &val, &mut bindings, self.work()) {
            MatchIntoStep::Matched => {
                let ret_env = Env::extend_from_vec(handler.env, bindings);
                Ok(Control::Eval {
                    expr: ret_clause.body.clone(),
                    env: ret_env,
                    tail: handle_tail,
                })
            }
            MatchIntoStep::Mismatch => Err(Self::err(
                "E04105",
                "non-exhaustive pattern match in `handle` return clause",
            )),
            MatchIntoStep::NeedForce(cell) => {
                self.kont.push(Frame::ResumeHandleReturn {
                    handler,
                    saved_hint_len,
                    tail: handle_tail,
                    val,
                });
                self.force_or_continue(RuntimeVal::Thunk(cell), false)
            }
        }
    }

    fn finish_std_effect_return(
        &mut self,
        kind: StdEffectKind,
        saved_hint_len: usize,
        handle_tail: bool,
        val: RuntimeVal,
    ) -> EvalRes<Control> {
        self.target_type_hints.truncate(saved_hint_len);
        match kind {
            StdEffectKind::Reader { .. } | StdEffectKind::ExceptCatch { .. } => {
                Ok(Control::ApplyVal {
                    val,
                    tail: handle_tail,
                })
            }
            StdEffectKind::State { val: final_s, mode } => {
                let out = match mode {
                    StateHandlerMode::Run => RuntimeVal::Tuple(fields![val, final_s]),
                    StateHandlerMode::Eval => val,
                    StateHandlerMode::Exec => final_s,
                };
                Ok(Control::ApplyVal {
                    val: out,
                    tail: handle_tail,
                })
            }
            StdEffectKind::Writer {
                acc,
                mempty_fallback,
                mode,
                ..
            } => {
                let w_final = acc.unwrap_or(mempty_fallback);
                let out = match mode {
                    WriterHandlerMode::Run
                    | WriterHandlerMode::Listen
                    | WriterHandlerMode::Told
                    | WriterHandlerMode::ToldAgain => RuntimeVal::Tuple(fields![val, w_final]),
                    WriterHandlerMode::Exec => w_final,
                };
                Ok(Control::ApplyVal {
                    val: out,
                    tail: handle_tail,
                })
            }
            StdEffectKind::ExceptRun => Ok(Control::ApplyVal {
                val: make_right(val),
                tail: handle_tail,
            }),
            StdEffectKind::BracketExcept { resource, release } => {
                self.kont.push(Frame::StdHo(StdHoState::BracketReturn {
                    result: val,
                    tail: handle_tail,
                }));
                self.apply_saturated_ctrl(release, vec![resource], false)
            }
        }
    }

    fn dispatch_std_effect_handler(
        &mut self,
        handler_idx: usize,
        op: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        match op {
            "ask" => {
                let Frame::StdEffectHandler {
                    kind: StdEffectKind::Reader { val },
                    ..
                } = &self.kont[handler_idx]
                else {
                    unreachable!("matched Reader frame");
                };
                Ok(Control::ApplyVal {
                    val: val.clone(),
                    tail,
                })
            }
            "get" => {
                let Frame::StdEffectHandler {
                    kind: StdEffectKind::State { val, .. },
                    ..
                } = &self.kont[handler_idx]
                else {
                    unreachable!("matched State frame");
                };
                Ok(Control::ApplyVal {
                    val: val.clone(),
                    tail,
                })
            }
            "put" => {
                let new_s = args.into_iter().next().unwrap_or(RuntimeVal::Unit);
                let Frame::StdEffectHandler {
                    kind: StdEffectKind::State { val, .. },
                    ..
                } = &mut self.kont[handler_idx]
                else {
                    unreachable!("matched State frame");
                };
                *val = new_s;
                Ok(Control::ApplyVal {
                    val: RuntimeVal::Unit,
                    tail,
                })
            }
            "tell" => {
                let w = args.into_iter().next().unwrap_or(RuntimeVal::Unit);
                let mut cur_idx = handler_idx;
                loop {
                    let joined = match &self.kont[cur_idx] {
                        Frame::StdEffectHandler {
                            kind: StdEffectKind::Writer { joined, .. },
                            ..
                        } => *joined,
                        _ => None,
                    };
                    let order = self.joined_order_by(joined);
                    let is_listen = match &mut self.kont[cur_idx] {
                        Frame::StdEffectHandler {
                            kind: StdEffectKind::Writer { acc, mode, .. },
                            ..
                        } => {
                            let is_told = matches!(
                                mode,
                                WriterHandlerMode::Told | WriterHandlerMode::ToldAgain
                            );
                            let told = if is_told {
                                vec_to_list_val(vec![w.clone()])
                            } else {
                                w.clone()
                            };
                            *acc = match acc.take() {
                                None => Some(told),
                                Some(prev) => Some(semigroup_append_vals(
                                    prev,
                                    told,
                                    &order,
                                    &self.program.derived_via,
                                )?),
                            };
                            matches!(
                                mode,
                                WriterHandlerMode::Listen | WriterHandlerMode::ToldAgain
                            )
                        }
                        _ => false,
                    };
                    if !is_listen {
                        break;
                    }
                    let Some(next_idx) =
                        self.kont[..cur_idx].iter().rposition(|frame| match frame {
                            Frame::StdEffectHandler { kind, .. } => {
                                kind.matches_op(Some("Writer"), "tell")
                            }
                            _ => false,
                        })
                    else {
                        break;
                    };
                    cur_idx = next_idx;
                }
                Ok(Control::ApplyVal {
                    val: RuntimeVal::Unit,
                    tail,
                })
            }
            "throwError" => {
                let err = args.into_iter().next().unwrap_or(RuntimeVal::Unit);
                let drained = self.kont.drain(handler_idx + 1..).collect::<Vec<_>>();
                let call_return_count = drained
                    .iter()
                    .filter(|f| matches!(f, Frame::CallReturn { .. }))
                    .count();
                self.non_tail_depth = self.non_tail_depth.saturating_sub(call_return_count);
                let Some(Frame::StdEffectHandler {
                    kind,
                    saved_hint_len,
                    tail: handle_tail,
                }) = self.kont.pop()
                else {
                    unreachable!("matched Except frame");
                };
                self.target_type_hints.truncate(saved_hint_len);
                match kind {
                    StdEffectKind::ExceptRun => Ok(Control::ApplyVal {
                        val: make_left(err),
                        tail: handle_tail,
                    }),
                    StdEffectKind::ExceptCatch { handler } => {
                        self.apply_saturated_ctrl(handler, vec![err], handle_tail)
                    }
                    StdEffectKind::BracketExcept { resource, release } => {
                        self.kont.push(Frame::StdHo(StdHoState::BracketRethrow {
                            err,
                            tail: handle_tail,
                        }));
                        self.apply_saturated_ctrl(release, vec![resource], false)
                    }
                    _ => unreachable!("non-Except frame matched throwError"),
                }
            }
            _ => Err(Self::err(
                "E04001",
                format!("unexpected std effect operation `{op}`"),
            )),
        }
    }

    fn resume_captured_cont(
        &mut self,
        cont: &CapturedCont,
        val: RuntimeVal,
        tail: bool,
        extra_args: Vec<RuntimeVal>,
    ) -> EvalRes<Control> {
        let mut extra_non_tail = false;
        let handle_tail = if !extra_args.is_empty() {
            self.kont.push(Frame::ApplyExcess {
                extra: extra_args,
                tail,
            });
            self.push_non_tail_call()?;
            extra_non_tail = true;
            true
        } else if tail {
            cont.handle_tail
        } else {
            self.push_non_tail_call()?;
            extra_non_tail = true;
            true
        };
        if let Some(ref mut p) = self.profiler {
            p.on_resume_cont(Some(std::ptr::from_ref(cont) as usize), extra_non_tail);
        }
        self.kont.push(Frame::Handle {
            handler: cont.handler.clone(),
            saved_hint_len: self.target_type_hints.len(),
            tail: handle_tail,
        });
        self.target_type_hints.extend(cont.hints.iter().cloned());
        if cont.call_return_count > 0 {
            self.non_tail_depth += cont.call_return_count;
            if self.non_tail_depth > self.stats.max_non_tail_depth {
                self.stats.max_non_tail_depth = self.non_tail_depth;
            }
            if self.non_tail_depth > self.config.max_non_tail_depth {
                return Err(Self::err("E04101", "non-tail call depth limit exceeded"));
            }
        }
        self.kont.extend(cont.frames.iter().cloned());
        Ok(Control::ApplyVal { val, tail: true })
    }

    /// Drops the hints of the functions that a tail call has left, down to
    /// where the frame on top returns, so that a tail call takes no memory.
    /// Only the last hint is read before that frame cuts them all.
    fn drop_hints_of_finished_callers(&mut self) {
        let base = match self.kont.last() {
            Some(
                Frame::CallReturn { saved_hint_len }
                | Frame::ForceThunk { saved_hint_len, .. }
                | Frame::Handle { saved_hint_len, .. }
                | Frame::StdEffectHandler { saved_hint_len, .. },
            ) => *saved_hint_len,
            // the bottom of a run, where no frame waits for a hint
            None | Some(Frame::ForceTopResult | Frame::SubcallStop) => 0,
            _ => return,
        };
        self.target_type_hints.truncate(base);
    }

    fn step_invoke_fn(
        &mut self,
        fn_def: Rc<FnDef>,
        defining: Option<Env>,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        if let Some(ref mut p) = self.profiler {
            p.on_invoke_fn(&fn_def.name);
        }
        if self.config.record_trace {
            self.stats.trace.push(format!("call:{}", fn_def.name));
        }
        if let Some(ref hint) = fn_def.return_type_hint {
            self.drop_hints_of_finished_callers();
            self.target_type_hints.push(hint.clone());
        }
        let base_env = defining.unwrap_or_else(|| {
            fn_def
                .captured_env
                .clone()
                .unwrap_or_else(|| self.program.top_env())
        });
        let fn_env = self.build_where_env(&fn_def, base_env);
        Ok(Control::MatchEqs {
            fn_def,
            eq_idx: 0,
            args,
            fn_env,
            tail,
        })
    }

    fn build_where_env(&mut self, fn_def: &FnDef, base_env: Env) -> Env {
        let Some(tmpl) = fn_def
            .equations
            .last()
            .and_then(|eq| eq.where_template.as_ref())
        else {
            return base_env;
        };
        let mut bindings = BTreeMap::new();
        for spec in &tmpl.thunks {
            if let Some(ref mut p) = self.profiler {
                p.on_thunk_created();
            }
            let cell = MemoCellInner::new_cell(ThunkState::Pending(spec.clone()));
            bindings.insert(spec.name.clone(), LocalBinding::Delayed(cell));
        }
        for spec in &tmpl.fns {
            bindings.insert(
                spec.name.clone(),
                LocalBinding::Function(Rc::clone(&spec.fn_def_template)),
            );
        }
        let where_env = Env::local_frame(bindings, base_env);
        #[cfg(test)]
        where_lifetime_tests::record_local_frame(&where_env);
        where_env
    }

    fn step_match_eqs(
        &mut self,
        fn_def: Rc<FnDef>,
        eq_idx: usize,
        args: Vec<RuntimeVal>,
        fn_env: Env,
        tail: bool,
    ) -> EvalRes<Control> {
        if eq_idx >= fn_def.equations.len() {
            return Err(Self::err(
                "E04105",
                format!("non-exhaustive pattern match in `{}`", fn_def.name),
            ));
        }
        let eq = &fn_def.equations[eq_idx];
        let mut combined_bindings = if eq.binding_hint > 0 {
            Vec::with_capacity(eq.binding_hint)
        } else {
            Vec::new()
        };
        for (arg_idx, (pat, val)) in eq.params.iter().zip(args.iter()).enumerate() {
            match try_match_pattern_into(pat, val, &mut combined_bindings, self.work()) {
                MatchIntoStep::Matched => {}
                MatchIntoStep::Mismatch => {
                    return Ok(Control::MatchEqs {
                        fn_def,
                        eq_idx: eq_idx + 1,
                        args,
                        fn_env,
                        tail,
                    });
                }
                MatchIntoStep::NeedForce(cell) => {
                    self.kont.push(Frame::ResumeEqMatch {
                        fn_def,
                        eq_idx,
                        args,
                        arg_idx,
                        fn_env,
                        tail,
                    });
                    return self.force_or_continue(RuntimeVal::Thunk(cell), false);
                }
            }
        }

        let body_env = Env::extend_from_vec(fn_env.clone(), combined_bindings);
        match &eq.body {
            EvalEqBody::Simple(e) => Ok(Control::Eval {
                expr: e.clone(),
                env: body_env,
                tail,
            }),
            EvalEqBody::Guarded(guards) => self.eval_guard_at(
                Rc::clone(guards),
                0,
                body_env,
                Some(Box::new(GuardFallbackEq {
                    fn_def,
                    eq_idx,
                    args,
                    fn_env,
                })),
                None,
                tail,
            ),
        }
    }

    fn step_match_case(
        &mut self,
        scrutinee: RuntimeVal,
        branches: Rc<[EvalCaseBranch]>,
        branch_idx: usize,
        env: Env,
        tail: bool,
    ) -> EvalRes<Control> {
        if branch_idx >= branches.len() {
            return Err(Self::err(
                "E04105",
                "non-exhaustive pattern match in `case` expression",
            ));
        }
        let branch = &branches[branch_idx];
        let mut bindings = if branch.binding_hint > 0 {
            Vec::with_capacity(branch.binding_hint)
        } else {
            Vec::new()
        };
        match try_match_pattern_into(&branch.pat, &scrutinee, &mut bindings, self.work()) {
            MatchIntoStep::Matched => {
                let branch_env = Env::extend_from_vec(env.clone(), bindings);
                match &branch.body {
                    EvalEqBody::Simple(e) => Ok(Control::Eval {
                        expr: e.clone(),
                        env: branch_env,
                        tail,
                    }),
                    EvalEqBody::Guarded(guards) => self.eval_guard_at(
                        Rc::clone(guards),
                        0,
                        branch_env,
                        None,
                        Some(Box::new(GuardFallbackCase {
                            scrutinee,
                            branches,
                            branch_idx,
                            env,
                        })),
                        tail,
                    ),
                }
            }
            MatchIntoStep::Mismatch => Ok(Control::MatchCase {
                scrutinee,
                branches,
                branch_idx: branch_idx + 1,
                env,
                tail,
            }),
            MatchIntoStep::NeedForce(cell) => {
                self.kont.push(Frame::ResumeCaseMatch {
                    scrutinee,
                    branches,
                    branch_idx,
                    env,
                    tail,
                });
                self.force_or_continue(RuntimeVal::Thunk(cell), false)
            }
        }
    }

    fn eval_guard_at(
        &mut self,
        guards: Rc<[EvalGuardBranch]>,
        guard_idx: usize,
        pat_env: Env,
        fallback_eq: Option<Box<GuardFallbackEq>>,
        fallback_case: Option<Box<GuardFallbackCase>>,
        tail: bool,
    ) -> EvalRes<Control> {
        if guard_idx >= guards.len() {
            if let Some(fb) = fallback_eq {
                return Ok(Control::MatchEqs {
                    fn_def: fb.fn_def,
                    eq_idx: fb.eq_idx + 1,
                    args: fb.args,
                    fn_env: fb.fn_env,
                    tail,
                });
            }
            if let Some(fb) = fallback_case {
                return Ok(Control::MatchCase {
                    scrutinee: fb.scrutinee,
                    branches: fb.branches,
                    branch_idx: fb.branch_idx + 1,
                    env: fb.env,
                    tail,
                });
            }
            return Err(Self::err("E04105", "guard chain exhausted"));
        }

        let g = &guards[guard_idx];
        match &g.cond {
            EvalGuardCond::Otherwise => Ok(Control::Eval {
                expr: g.body.clone(),
                env: pat_env,
                tail,
            }),
            EvalGuardCond::Expr(cond_e) => {
                let cond_expr = cond_e.clone();
                self.kont.push(Frame::GuardCond {
                    guards,
                    guard_idx,
                    pat_env: pat_env.clone(),
                    fallback_eq,
                    fallback_case,
                    tail,
                });
                Ok(Control::Eval {
                    expr: cond_expr,
                    env: pat_env,
                    tail: false,
                })
            }
        }
    }

    fn step_frame(&mut self, frame: Frame, val: RuntimeVal, tail: bool) -> EvalRes<StepResult> {
        let val = if stores_value(&frame) {
            match bound_value(val) {
                Ok(val) => val,
                Err(thunk) => {
                    self.kont.push(frame);
                    return Ok(StepResult::Next(self.force_or_continue(thunk, false)?));
                }
            }
        } else {
            val
        };
        match frame {
            Frame::ForceTopResult => {
                let forced =
                    self.deep_force_and_check_spread(val, self.effective_config.max_return_spread)?;
                Ok(StepResult::Done(forced))
            }
            Frame::CallReturn { saved_hint_len } => {
                self.non_tail_depth = self.non_tail_depth.saturating_sub(1);
                self.target_type_hints.truncate(saved_hint_len);
                if let Some(ref mut p) = self.profiler {
                    p.on_call_return();
                }
                Ok(StepResult::Next(Control::ApplyVal { val, tail }))
            }
            Frame::ForceThunk {
                update,
                guard,
                saved_hint_len,
                tail: outer_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::ForceThunk {
                        update,
                        guard,
                        saved_hint_len,
                        tail: outer_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, true)?));
                }
                self.target_type_hints.truncate(saved_hint_len);
                if let Some(ref mut p) = self.profiler {
                    p.on_thunk_force_done(update.identity());
                }
                update.complete(val.clone());
                // The writer frame is gone with the value written; dropping
                // the guard wakes any waiter (Emet ADR 0081).
                drop(guard);
                Ok(StepResult::Next(Control::ApplyVal {
                    val,
                    tail: outer_tail,
                }))
            }
            Frame::UnaryNeg => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::UnaryNeg);
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let negated = match val {
                    RuntimeVal::Nat(n) => RuntimeVal::Int(BigInt::from_nat(n).negate()),
                    RuntimeVal::Int(i) => RuntimeVal::Int(i.negate()),
                    RuntimeVal::Rat(r) => RuntimeVal::Rat(r.negate()),
                    RuntimeVal::Floating(x) => RuntimeVal::Floating(x.negate()),
                    _ => return Err(Self::err("E02101", "unary `-` requires numeric operand")),
                };
                Ok(StepResult::Next(Control::ApplyVal { val: negated, tail }))
            }
            Frame::InRange(ty) => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::InRange(ty));
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let val = integers::in_range(ty, val)?;
                Ok(StepResult::Next(Control::ApplyVal { val, tail }))
            }
            Frame::ToRat => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::ToRat);
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let val = integers::to_rat(val);
                Ok(StepResult::Next(Control::ApplyVal { val, tail }))
            }
            Frame::LocalEvidence(evidence) => {
                let val = integers::with_local_evidence(val, evidence);
                Ok(StepResult::Next(Control::ApplyVal { val, tail }))
            }
            Frame::BinOpLhs { op, rhs, env, ty } => {
                if matches!(val, RuntimeVal::Thunk(_)) && !keeps_lazy_operand(op, &val) {
                    self.kont.push(Frame::BinOpLhs { op, rhs, env, ty });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                self.direct_right(op, ty, val, &rhs, &env, 0)
                    .map(|next| StepResult::Next(next.into_control()))
            }
            Frame::BinOpRhs { op, lhs, ty } => {
                if let RuntimeVal::Thunk(thunk) = &val
                    && keeps_lazy_operand(op, &val)
                {
                    // `x : lazy xs` keeps the explicit thunk as the tail
                    // (Emet ADR 0134).
                    let rest = match resolve_lazy_list(thunk) {
                        Ok(cell) => cell,
                        Err(thunk) => Rc::new(ListCell::lazy(thunk)),
                    };
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::List(Rc::new(ListCell::cons(lhs, rest))),
                        tail,
                    }));
                }
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::BinOpRhs { op, lhs, ty });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                Ok(StepResult::Next(self.apply_binop(op, ty, lhs, val, tail)?))
            }
            Frame::Compare(comparison) => {
                Ok(StepResult::Next(self.resume_comparison(comparison, val)?))
            }
            Frame::Planned(plan, frame) => {
                self.with_plan(plan, |machine| machine.step_frame(*frame, val, tail))
            }
            Frame::RetryBuiltin {
                range,
                name,
                args,
                tail: b_tail,
                counted_pairs,
            } => Ok(StepResult::Next(self.eval_builtin_fn_control_from(
                &name,
                args,
                b_tail,
                range,
                counted_pairs,
            )?)),
            Frame::ShortCircuit {
                is_or,
                rhs,
                env,
                tail: sc_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::ShortCircuit {
                        is_or,
                        rhs,
                        env,
                        tail: sc_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let RuntimeVal::Bool(b) = val else {
                    return Err(Self::err("E02101", "logical operator requires `Bool`"));
                };
                if is_or && b {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Bool(true),
                        tail: sc_tail,
                    }))
                } else if !is_or && !b {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Bool(false),
                        tail: sc_tail,
                    }))
                } else {
                    Ok(StepResult::Next(Control::Eval {
                        expr: rhs,
                        env,
                        tail: sc_tail,
                    }))
                }
            }
            Frame::TernaryCond {
                then_br,
                else_br,
                env,
                tail: tern_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::TernaryCond {
                        then_br,
                        else_br,
                        env,
                        tail: tern_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let RuntimeVal::Bool(b) = val else {
                    return Err(Self::err("E02101", "ternary condition must be `Bool`"));
                };
                Ok(StepResult::Next(Control::Eval {
                    expr: if b { then_br } else { else_br },
                    env,
                    tail: tern_tail,
                }))
            }
            Frame::AppHead {
                range,
                args,
                env,
                tail: app_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::AppHead {
                        range,
                        args,
                        env,
                        tail: app_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let prev_len = match &val {
                    RuntimeVal::PartialFn { args: prev, .. } => prev.len(),
                    _ => 0,
                };
                let evaluated = Vec::with_capacity(args.len());
                self.advance_app_args(range, val, evaluated, args, 0, prev_len, env, app_tail)
            }
            Frame::AppArg {
                range,
                callee,
                mut evaluated,
                args,
                idx,
                prev_len,
                env,
                tail: app_tail,
            } => {
                evaluated.push(val);
                self.advance_app_args(range, callee, evaluated, args, idx, prev_len, env, app_tail)
            }
            Frame::ApplyExcess {
                extra,
                tail: ex_tail,
            } => self.apply_saturated(val, extra, ex_tail),
            Frame::MakeTuple {
                mut done,
                elems,
                idx,
                env,
            } => {
                done.push(val);
                self.make_tuple(done, elems, idx, env).map(StepResult::Next)
            }
            Frame::MakeList {
                mut done,
                elems,
                idx,
                env,
            } => {
                done.push(val);
                self.make_list(done, elems, idx, env).map(StepResult::Next)
            }
            Frame::MakeRecord {
                ctor_name,
                current_field,
                mut done,
                fields,
                idx,
                env,
            } => {
                done.push((current_field, val));
                if let Some((next_field, next_expr)) = fields.get(idx) {
                    let next_field = Rc::clone(next_field);
                    let next_expr = next_expr.clone();
                    self.kont.push(Frame::MakeRecord {
                        ctor_name,
                        current_field: next_field,
                        done,
                        fields,
                        idx: idx + 1,
                        env: env.clone(),
                    });
                    Ok(StepResult::Next(Control::Eval {
                        expr: next_expr,
                        env,
                        tail: false,
                    }))
                } else {
                    let Some(cdef) = self.program.lookup_ctor(&env, ctor_name.as_ref()) else {
                        if let Some(diagnostic) = self.program.haskell_failure(&env, &ctor_name) {
                            return Err(diagnostic);
                        }
                        return Err(Self::err(
                            "E02102",
                            format!("unbound record constructor `{ctor_name}`"),
                        ));
                    };
                    let Some(ordered_names) = &cdef.field_names else {
                        return Err(Self::err(
                            "E02108",
                            format!("constructor `{ctor_name}` is not a record"),
                        ));
                    };
                    let mut ordered_vals = Vec::with_capacity(ordered_names.len());
                    for req in ordered_names.iter() {
                        let Some((_, v)) = done.iter().find(|(k, _)| k.as_ref() == req.as_str())
                        else {
                            return Err(Self::err(
                                "E02108",
                                format!("missing field `{req}` in record `{ctor_name}`"),
                            ));
                        };
                        ordered_vals.push(v.clone());
                    }
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name: cdef.type_name,
                            ctor_name: Name::from(ctor_name),
                            type_module: cdef.type_module,
                            fields: ordered_vals.into(),
                            field_names: Some(ordered_names.clone()),
                            test_registration: None,
                        },
                        tail,
                    }))
                }
            }
            Frame::MakeAnonRecord {
                current_field,
                mut done,
                fields,
                idx,
                env,
            } => {
                done.push((current_field, val));
                if let Some((next_field, next_expr)) = fields.get(idx) {
                    let next_field = Rc::clone(next_field);
                    let next_expr = next_expr.clone();
                    self.kont.push(Frame::MakeAnonRecord {
                        current_field: next_field,
                        done,
                        fields,
                        idx: idx + 1,
                        env: env.clone(),
                    });
                    Ok(StepResult::Next(Control::Eval {
                        expr: next_expr,
                        env,
                        tail: false,
                    }))
                } else {
                    let mut pairs: Vec<(String, RuntimeVal)> = done
                        .into_iter()
                        .map(|(k, v)| (k.as_ref().to_owned(), v))
                        .collect();
                    pairs.sort_by(|a, b| a.0.cmp(&b.0));
                    let (names, vals): (Vec<String>, Vec<RuntimeVal>) = pairs.into_iter().unzip();
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name: Name::of(&"Record"),
                            ctor_name: Name::of(&"__Record"),
                            type_module: None,
                            fields: vals.into(),
                            field_names: Some(Rc::new(names)),
                            test_registration: None,
                        },
                        tail,
                    }))
                }
            }
            Frame::RecordUpdateBase { ops, env } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::RecordUpdateBase { ops, env });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let RuntimeVal::Data {
                    fields,
                    field_names: Some(names),
                    ..
                } = val
                else {
                    return Err(Self::err("E02108", "record update target is not a record"));
                };
                let base_fields: Vec<(String, RuntimeVal)> =
                    names.iter().cloned().zip(fields).collect();
                if let Some((fname, is_upd, fexpr)) = ops.first() {
                    self.kont.push(Frame::RecordUpdateOp {
                        base_fields,
                        current_field: Rc::clone(fname),
                        is_update: *is_upd,
                        done: Vec::with_capacity(ops.len()),
                        ops: Rc::clone(&ops),
                        idx: 1,
                        env: env.clone(),
                    });
                    Ok(StepResult::Next(Control::Eval {
                        expr: fexpr.clone(),
                        env,
                        tail: false,
                    }))
                } else {
                    let mut pairs = base_fields;
                    pairs.sort_by(|a, b| a.0.cmp(&b.0));
                    let (names, vals): (Vec<String>, Vec<RuntimeVal>) = pairs.into_iter().unzip();
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name: Name::of(&"Record"),
                            ctor_name: Name::of(&"__Record"),
                            type_module: None,
                            fields: vals.into(),
                            field_names: Some(Rc::new(names)),
                            test_registration: None,
                        },
                        tail,
                    }))
                }
            }
            Frame::RecordUpdateOp {
                mut base_fields,
                current_field,
                is_update,
                mut done,
                ops,
                idx,
                env,
            } => {
                done.push((current_field, is_update, val));
                if let Some((next_field, next_upd, next_expr)) = ops.get(idx) {
                    let next_field = Rc::clone(next_field);
                    let next_upd = *next_upd;
                    let next_expr = next_expr.clone();
                    self.kont.push(Frame::RecordUpdateOp {
                        base_fields,
                        current_field: next_field,
                        is_update: next_upd,
                        done,
                        ops,
                        idx: idx + 1,
                        env: env.clone(),
                    });
                    Ok(StepResult::Next(Control::Eval {
                        expr: next_expr,
                        env,
                        tail: false,
                    }))
                } else {
                    for (fname, is_upd, fval) in done {
                        if let Some(pos) = base_fields.iter().position(|(k, _)| k == fname.as_ref())
                        {
                            if is_upd {
                                base_fields[pos].1 = fval;
                            } else {
                                return Err(Self::err(
                                    "E02108",
                                    format!("duplicate field `{fname}` in record extension"),
                                ));
                            }
                        } else if is_upd {
                            return Err(Self::err(
                                "E02108",
                                format!("missing field `{fname}` in record update"),
                            ));
                        } else {
                            base_fields.push((fname.as_ref().to_owned(), fval));
                        }
                    }
                    base_fields.sort_by(|a, b| a.0.cmp(&b.0));
                    let (names, vals): (Vec<String>, Vec<RuntimeVal>) =
                        base_fields.into_iter().unzip();
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name: Name::of(&"Record"),
                            ctor_name: Name::of(&"__Record"),
                            type_module: None,
                            fields: vals.into(),
                            field_names: Some(Rc::new(names)),
                            test_registration: None,
                        },
                        tail,
                    }))
                }
            }
            Frame::FieldAccess { field } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::FieldAccess { field });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let val = field_of(&val, &field)?;
                Ok(StepResult::Next(Control::ApplyVal { val, tail }))
            }
            Frame::CaseScrutinee {
                branches,
                env,
                tail: case_tail,
            } => Ok(StepResult::Next(Control::MatchCase {
                scrutinee: val,
                branches,
                branch_idx: 0,
                env,
                tail: case_tail,
            })),
            Frame::GuardCond {
                guards,
                guard_idx,
                pat_env,
                fallback_eq,
                fallback_case,
                tail: guard_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::GuardCond {
                        guards,
                        guard_idx,
                        pat_env,
                        fallback_eq,
                        fallback_case,
                        tail: guard_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                let RuntimeVal::Bool(b) = val else {
                    return Err(Self::err(
                        "E02101",
                        "guard condition must evaluate to `Bool`",
                    ));
                };
                if b {
                    Ok(StepResult::Next(Control::Eval {
                        expr: guards[guard_idx].body.clone(),
                        env: pat_env,
                        tail: guard_tail,
                    }))
                } else {
                    Ok(StepResult::Next(self.eval_guard_at(
                        guards,
                        guard_idx + 1,
                        pat_env,
                        fallback_eq,
                        fallback_case,
                        guard_tail,
                    )?))
                }
            }
            Frame::AssumeCond {
                body,
                env,
                tail: assume_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::AssumeCond {
                        body,
                        env,
                        tail: assume_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                match val {
                    RuntimeVal::Bool(true) => Ok(StepResult::Next(Control::Eval {
                        expr: body,
                        env,
                        tail: assume_tail,
                    })),
                    RuntimeVal::Bool(false) => Err(Self::err(
                        "E04106",
                        "runtime `assume` predicate evaluated to `False`",
                    )),
                    _ => Err(Self::err(
                        "E02101",
                        "`assume` predicate must evaluate to `Bool`",
                    )),
                }
            }
            Frame::ResumeEqMatch {
                fn_def,
                eq_idx,
                mut args,
                arg_idx,
                fn_env,
                tail: eq_tail,
            } => {
                args[arg_idx] =
                    value_after_force(std::mem::replace(&mut args[arg_idx], RuntimeVal::Unit));
                Ok(StepResult::Next(Control::MatchEqs {
                    fn_def,
                    eq_idx,
                    args,
                    fn_env,
                    tail: eq_tail,
                }))
            }
            Frame::ResumeCaseMatch {
                scrutinee,
                branches,
                branch_idx,
                env,
                tail: case_tail,
            } => Ok(StepResult::Next(Control::MatchCase {
                scrutinee: value_after_force(scrutinee),
                branches,
                branch_idx,
                env,
                tail: case_tail,
            })),
            Frame::Handle {
                handler,
                saved_hint_len,
                tail: handle_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::Handle {
                        handler,
                        saved_hint_len,
                        tail: handle_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, true)?));
                }
                Ok(StepResult::Next(self.finish_handle_return(
                    handler,
                    saved_hint_len,
                    handle_tail,
                    val,
                )?))
            }
            Frame::StdEffectHandler {
                kind,
                saved_hint_len,
                tail: handle_tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::StdEffectHandler {
                        kind,
                        saved_hint_len,
                        tail: handle_tail,
                    });
                    return Ok(StepResult::Next(self.force_or_continue(val, true)?));
                }
                Ok(StepResult::Next(self.finish_std_effect_return(
                    kind,
                    saved_hint_len,
                    handle_tail,
                    val,
                )?))
            }
            Frame::ResumeHandleReturn {
                handler,
                saved_hint_len,
                tail: handle_tail,
                val: matched,
            } => Ok(StepResult::Next(self.finish_handle_return(
                handler,
                saved_hint_len,
                handle_tail,
                value_after_force(matched),
            )?)),
            Frame::PerformArgs {
                effect,
                op,
                mut evaluated,
                args,
                idx,
                env,
                tail: perf_tail,
            } => {
                evaluated.push(val);
                if let Some(next_expr) = args.get(idx) {
                    let next_expr = next_expr.clone();
                    self.kont.push(Frame::PerformArgs {
                        effect,
                        op,
                        evaluated,
                        args,
                        idx: idx + 1,
                        env: env.clone(),
                        tail: perf_tail,
                    });
                    Ok(StepResult::Next(Control::Eval {
                        expr: next_expr,
                        env,
                        tail: false,
                    }))
                } else {
                    Ok(StepResult::Next(self.dispatch_perform(
                        effect.as_deref(),
                        &op,
                        evaluated,
                        perf_tail,
                    )?))
                }
            }
            Frame::PerformForceHostArgs {
                effect,
                op,
                mut args,
                idx,
                tail: perf_tail,
            } => {
                args[idx] = val;
                if let Some(next_idx) = args
                    .iter()
                    .enumerate()
                    .skip(idx + 1)
                    .find_map(|(i, a)| matches!(a, RuntimeVal::Thunk(_)).then_some(i))
                {
                    let thunk = args[next_idx].clone();
                    self.kont.push(Frame::PerformForceHostArgs {
                        effect,
                        op,
                        args,
                        idx: next_idx,
                        tail: perf_tail,
                    });
                    Ok(StepResult::Next(self.force_or_continue(thunk, false)?))
                } else {
                    Ok(StepResult::Next(
                        self.invoke_host_effect(&effect, &op, args, perf_tail)?,
                    ))
                }
            }
            Frame::ResumeOpMatch {
                handler,
                saved_hint_len,
                handle_tail,
                captured_frames,
                call_return_count,
                captured_hints,
                resolved_effect,
                op,
                clauses,
                clause_idx,
                mut args,
                arg_idx,
                acc_bindings,
            } => {
                args[arg_idx] =
                    value_after_force(std::mem::replace(&mut args[arg_idx], RuntimeVal::Unit));
                Ok(StepResult::Next(self.step_match_op_clauses(
                    handler,
                    saved_hint_len,
                    handle_tail,
                    captured_frames,
                    call_return_count,
                    captured_hints,
                    resolved_effect,
                    op,
                    clauses,
                    clause_idx,
                    args,
                    arg_idx,
                    acc_bindings,
                )?))
            }
            Frame::TailResumptiveResume {
                handler,
                handle_tail,
                captured_frames,
                call_return_count,
                captured_hints,
            } => {
                let cont = CapturedCont {
                    handler,
                    handle_tail,
                    frames: captured_frames,
                    call_return_count,
                    hints: captured_hints,
                };
                Ok(StepResult::Next(self.resume_captured_cont(
                    &cont,
                    val,
                    true,
                    Vec::new(),
                )?))
            }
            Frame::ForceBuiltinArgs {
                range,
                name,
                mut args,
                idx,
                tail: b_tail,
            } => {
                args[idx] = val;
                if let Some(next_idx) = args
                    .iter()
                    .enumerate()
                    .skip(idx + 1)
                    .find_map(|(i, a)| matches!(a, RuntimeVal::Thunk(_)).then_some(i))
                {
                    let thunk = args[next_idx].clone();
                    self.kont.push(Frame::ForceBuiltinArgs {
                        range,
                        name,
                        args,
                        idx: next_idx,
                        tail: b_tail,
                    });
                    Ok(StepResult::Next(self.force_or_continue(thunk, false)?))
                } else {
                    Ok(StepResult::Next(
                        self.eval_builtin_fn_control_at(&name, args, b_tail, range)?,
                    ))
                }
            }
            Frame::StdHo(state) if matches!(val, RuntimeVal::Thunk(_)) => {
                self.step_std_ho_with_thunk(state, val)
            }
            Frame::StdHo(state) => self.step_std_ho(state, val),
            Frame::SubcallStop => Ok(StepResult::Done(val)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_app_args(
        &mut self,
        range: ByteRange,
        callee: RuntimeVal,
        mut evaluated: Vec<RuntimeVal>,
        args: Rc<[EvalExprRef]>,
        mut idx: usize,
        prev_len: usize,
        env: Env,
        tail: bool,
    ) -> EvalRes<StepResult> {
        while idx < args.len() {
            let is_lazy = match &callee {
                RuntimeVal::PartialFn { fn_def, .. } => fn_def
                    .lazy_params
                    .get(prev_len + idx)
                    .copied()
                    .unwrap_or(false),
                _ => false,
            };
            let arg_expr = args[idx].clone();
            idx += 1;
            if is_lazy {
                if let Some(ref mut p) = self.profiler {
                    p.on_thunk_created();
                }
                let thunk = ResolvedThunk::lazy(arg_expr, env.clone());
                evaluated.push(RuntimeVal::Thunk(thunk));
            } else {
                let base = self.kont.len();
                let next = match self.direct(&arg_expr, &env, 0)? {
                    Direct::Val(val) => {
                        self.tick()?;
                        match bound_value(val) {
                            Ok(val) => Direct::Val(val),
                            Err(thunk) => Direct::Stuck(self.force_or_continue(thunk, false)?),
                        }
                    }
                    stuck => stuck,
                };
                match next {
                    Direct::Val(val) => evaluated.push(val),
                    Direct::Stuck(control) => {
                        let frame = Frame::AppArg {
                            range,
                            callee,
                            evaluated,
                            args,
                            idx,
                            prev_len,
                            env,
                            tail,
                        };
                        self.kont.insert(base, frame);
                        return Ok(StepResult::Next(control));
                    }
                }
            }
        }

        self.apply_saturated_at(callee, evaluated, tail, Some(range))
            .map_err(|mut diagnostic| {
                diagnostic.add_test_range(range);
                diagnostic
            })
    }

    fn apply_saturated(
        &mut self,
        callee: RuntimeVal,
        new_args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<StepResult> {
        self.apply_saturated_at(callee, new_args, tail, None)
    }

    fn apply_saturated_at(
        &mut self,
        callee: RuntimeVal,
        new_args: Vec<RuntimeVal>,
        tail: bool,
        range: Option<ByteRange>,
    ) -> EvalRes<StepResult> {
        match callee {
            RuntimeVal::PartialFn {
                fn_def,
                defining,
                mut args,
            } => {
                if args.is_empty() {
                    args = new_args.into();
                } else {
                    args.extend(new_args);
                }
                if args.len() < fn_def.arity {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::PartialFn {
                            fn_def,
                            defining,
                            args,
                        },
                        tail,
                    }))
                } else if args.len() == fn_def.arity {
                    Ok(StepResult::Next(self.invoke_fn_control(
                        fn_def,
                        defining,
                        args.into_vec(),
                        tail,
                    )?))
                } else {
                    let rest = args.split_off(fn_def.arity);
                    self.kont.push(Frame::ApplyExcess { extra: rest, tail });
                    Ok(StepResult::Next(self.invoke_fn_control(
                        fn_def,
                        defining,
                        args.into_vec(),
                        false,
                    )?))
                }
            }
            RuntimeVal::PartialCtor {
                type_name,
                ctor_name,
                type_module,
                arity,
                field_names,
                mut args,
            } => {
                if args.is_empty() {
                    args = new_args.into();
                } else {
                    args.extend(new_args);
                }
                if args.len() < arity {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::PartialCtor {
                            type_name,
                            ctor_name,
                            type_module,
                            arity,
                            field_names,
                            args,
                        },
                        tail,
                    }))
                } else if args.len() == arity {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name,
                            ctor_name,
                            type_module,
                            fields: args,
                            field_names,
                            test_registration: None,
                        },
                        tail,
                    }))
                } else {
                    Err(Self::err(
                        "E02105",
                        format!("too many arguments to constructor `{ctor_name}`"),
                    ))
                }
            }
            RuntimeVal::PartialClassMethod {
                name,
                arity,
                mut args,
            } => {
                if args.is_empty() {
                    args = new_args.into();
                } else {
                    args.extend(new_args);
                }
                if args.len() < arity {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::PartialClassMethod { name, arity, args },
                        tail,
                    }))
                } else {
                    let rest = if args.len() > arity {
                        args.split_off(arity)
                    } else {
                        Vec::new()
                    };
                    let Some(disp) = self.program.class_methods.get(name.as_str()).cloned() else {
                        return Err(Self::err(
                            "E02102",
                            format!("unknown class method `{name}`"),
                        ));
                    };
                    if !rest.is_empty() {
                        self.kont.push(Frame::ApplyExcess { extra: rest, tail });
                        Ok(StepResult::Next(self.dispatch_class_method_saturated(
                            &name,
                            &disp,
                            args.into_vec(),
                            false,
                        )?))
                    } else {
                        Ok(StepResult::Next(self.dispatch_class_method_saturated(
                            &name,
                            &disp,
                            args.into_vec(),
                            tail,
                        )?))
                    }
                }
            }
            RuntimeVal::BuiltinFn {
                name,
                arity,
                mut args,
            } => {
                if args.is_empty() {
                    args = new_args.into();
                } else {
                    args.extend(new_args);
                }
                if args.len() < arity {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::BuiltinFn { name, arity, args },
                        tail,
                    }))
                } else if args.len() == arity {
                    Ok(StepResult::Next(self.eval_applied_builtin(
                        &name,
                        args.into_vec(),
                        tail,
                        range,
                    )?))
                } else {
                    let rest = args.split_off(arity);
                    self.kont.push(Frame::ApplyExcess { extra: rest, tail });
                    Ok(StepResult::Next(self.eval_applied_builtin(
                        &name,
                        args.into_vec(),
                        false,
                        range,
                    )?))
                }
            }
            RuntimeVal::Continuation(cont) => {
                let mut iter = new_args.into_iter();
                let Some(first) = iter.next() else {
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Continuation(cont),
                        tail,
                    }));
                };
                let extra: Vec<RuntimeVal> = iter.collect();
                Ok(StepResult::Next(
                    self.resume_captured_cont(&cont, first, tail, extra)?,
                ))
            }
            _ => Err(Self::err("E02101", "attempted to call non-function value")),
        }
    }

    fn dispatch_class_method_saturated(
        &mut self,
        name: &str,
        disp: &ClassMethodDispatch,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        if let Some(fn_def) = self.try_resolve_class_method_fn(name, disp, &args)? {
            return self.invoke_fn_control(fn_def, None, args, tail);
        }
        if let Some(canonical) = disp.builtin_canonical {
            return self.eval_builtin_fn_control(canonical, args, tail);
        }
        Err(Self::err(
            "E02114",
            format!(
                "could not resolve instance for class method `{}`",
                name.rsplit("::").next().unwrap_or(name)
            ),
        ))
    }

    /// The method of the instance for the type constructor of an argument, for a reference
    /// whose types are not known. Two instances for the constructor are an error, since the
    /// constructor alone does not select one (Emet ADR 0155).
    fn try_resolve_class_method_fn(
        &self,
        name: &str,
        disp: &ClassMethodDispatch,
        args: &[RuntimeVal],
    ) -> EvalRes<Option<Rc<FnDef>>> {
        let heads = [
            disp.dispatch_arg_pos
                .and_then(|pos| runtime_val_type_name(args.get(pos)?)),
            self.target_type_hints.last().map(|hint| hint.head.as_str()),
        ];
        for head in heads.into_iter().flatten() {
            match disp.instances.get(head).map(Vec::as_slice) {
                Some([fn_def]) => return Ok(Some(Rc::clone(fn_def))),
                // The instances of the standard classes are not selected by type yet.
                Some([.., fn_def]) if disp.builtin_canonical.is_some() => {
                    return Ok(Some(Rc::clone(fn_def)));
                }
                Some([_, _, ..]) => {
                    return Err(Self::err(
                        "E02114",
                        format!(
                            "more than one instance for `{head}` has the class method `{}`, and the type of this reference is not known",
                            name.rsplit("::").next().unwrap_or(name)
                        ),
                    ));
                }
                _ => {}
            }
        }
        if let Some(default_fn) = &disp.default_fn {
            return Ok(Some(Rc::clone(default_fn)));
        }
        if disp.builtin_canonical.is_none()
            && let [fn_defs] = disp.instances.values().collect::<Vec<_>>().as_slice()
            && let [fn_def] = fn_defs.as_slice()
        {
            return Ok(Some(Rc::clone(fn_def)));
        }
        Ok(None)
    }

    fn apply_saturated_ctrl(
        &mut self,
        callee: RuntimeVal,
        new_args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        match self.apply_saturated(callee, new_args, tail)? {
            StepResult::Next(ctrl) => Ok(ctrl),
            StepResult::Done(val) => Ok(Control::ApplyVal { val, tail }),
        }
    }

    fn invoke_test_effect(
        &mut self,
        effect: &str,
        op: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        let start_us = self.profiler.as_mut().map(|p| p.charge_current());
        let res = match (effect, op, args.as_slice()) {
            ("Fail", "fail", [RuntimeVal::String(msg)]) => Err(Self::err("E08001", msg.clone())),
            ("Rand", "nextInt", [lo_v, hi_v]) => {
                let lo = runtime_to_i64(lo_v)?;
                let hi = runtime_to_i64(hi_v)?;
                let val = self.rng.next_int(lo, hi);
                Ok(Control::ApplyVal {
                    val: RuntimeVal::Int(BigInt::from_i64(val)),
                    tail,
                })
            }
            ("Rand", "nextNat", [bound_v]) => {
                let bound = runtime_to_u64(bound_v)?;
                let val = self.rng.next_nat(bound);
                Ok(Control::ApplyVal {
                    val: RuntimeVal::Nat(BigNat::from_u64(val)),
                    tail,
                })
            }
            ("Rand", "nextBool", [RuntimeVal::Unit]) => Ok(Control::ApplyVal {
                val: RuntimeVal::Bool(self.rng.next_bool()),
                tail,
            }),
            ("Trace", "trace", [RuntimeVal::String(msg)]) => {
                self.stats.trace.push(msg.clone());
                Ok(Control::ApplyVal {
                    val: RuntimeVal::Unit,
                    tail,
                })
            }
            _ => Err(Self::err(
                "E04001",
                format!("unhandled test effect `{effect}.{op}`"),
            )),
        };
        if let (Some(s_us), Some(p)) = (start_us, self.profiler.as_mut()) {
            let now = p.charge_current();
            let eff_key = format!("{effect}.{op}");
            p.record_effect(&eff_key, now.saturating_sub(s_us));
        }
        res
    }

    fn eval_unfold_tree(&mut self, f: RuntimeVal, seed: RuntimeVal) -> EvalRes<RuntimeVal> {
        let pair = self.eval_demanded_subcall(f.clone(), vec![seed])?;
        let RuntimeVal::Tuple(mut elems) = pair else {
            return Err(Self::err("E02101", "Tree.unfoldTree expects (a, List b)"));
        };
        if elems.len() != 2 {
            return Err(Self::err("E02101", "Tree.unfoldTree expects 2-tuple"));
        }
        let seeds_val = self.force_single_thunk(elems.pop().unwrap())?;
        let label = elems.pop().unwrap();
        let RuntimeVal::List(cell) = seeds_val else {
            return Err(Self::err("E02101", "Tree.unfoldTree expects List b"));
        };
        let mut children = Vec::new();
        for s in list_cell_to_vec(&cell) {
            children.push(self.eval_unfold_tree(f.clone(), s)?);
        }
        Ok(RuntimeVal::Data {
            type_name: Name::of(&"Tree"),
            ctor_name: Name::of(&"Node"),
            type_module: None,
            fields: fields![label, vec_to_list_val(children)],
            field_names: None,
            test_registration: None,
        })
    }

    fn eval_pure_subcall(
        &mut self,
        fn_val: RuntimeVal,
        args: Vec<RuntimeVal>,
    ) -> EvalRes<RuntimeVal> {
        let val = self.eval_subcall_with_host(fn_val, args, self.host_handler)?;
        bound_value(val).or_else(|thunk| self.force_single_thunk(thunk))
    }

    /// The result of a function that the builtin needs to continue, such as that of a predicate.
    fn eval_demanded_subcall(
        &mut self,
        fn_val: RuntimeVal,
        args: Vec<RuntimeVal>,
    ) -> EvalRes<RuntimeVal> {
        let val = self.eval_pure_subcall(fn_val, args)?;
        self.force_single_thunk(val)
    }

    /// Runs `compare`, which compares results of functions, and runs it again after forcing a
    /// thunk that it reached. The builtin itself cannot start again, since the functions would
    /// give new thunks.
    fn compare_results<T>(
        &mut self,
        mut compare: impl FnMut(&ValueOrder<'a>) -> EvalRes<T>,
    ) -> EvalRes<T> {
        loop {
            drop(take_pending_thunk());
            let res = compare(&self.order);
            match take_pending_thunk() {
                Some(thunk) if res.is_err() => {
                    self.force_single_thunk(RuntimeVal::Thunk(thunk))?;
                }
                _ => return res,
            }
        }
    }

    fn eval_subcall_with_host(
        &mut self,
        fn_val: RuntimeVal,
        args: Vec<RuntimeVal>,
        host_handler: Option<&dyn HostEffectHandler>,
    ) -> EvalRes<RuntimeVal> {
        let mut sub = self.new_sub(host_handler);
        sub.rng = TestRng::new(self.rng.split_seed());
        sub.order.meter.set(self.order.meter.steps());
        sub.non_tail_depth = self.non_tail_depth + 1;
        sub.kont.push(Frame::SubcallStop);
        let saved_frame_len = if let Some(mut p) = self.profiler.take() {
            let _ = p.charge_current();
            let len = p.frames.len();
            p.subcall_root_pending = true;
            sub.profiler = Some(p);
            Some(len)
        } else {
            None
        };
        let control = match sub.apply_saturated_ctrl(fn_val, args, true) {
            Ok(c) => c,
            Err(e) => {
                if let (Some(len), Some(mut p)) = (saved_frame_len, sub.profiler.take()) {
                    p.pop_frames_down_to(len);
                    self.profiler = Some(p);
                }
                return Err(e);
            }
        };
        let res = sub.run_to_value(control);
        if let (Some(len), Some(mut p)) = (saved_frame_len, sub.profiler.take()) {
            p.pop_frames_down_to(len);
            p.subcall_root_pending = false;
            self.profiler = Some(p);
        }
        self.order.meter.set(sub.order.meter.steps());
        self.stats.trace.extend(sub.stats.trace);
        if sub.exit_code.is_some() {
            self.exit_code = sub.exit_code;
        }
        res
    }

    /// Runs until the frame [`Frame::SubcallStop`] receives a value.
    fn run_to_value(&mut self, mut control: Control) -> EvalRes<RuntimeVal> {
        loop {
            if self.exit_code.is_some() {
                break Ok(RuntimeVal::Unit);
            }
            if let Err(e) = self.tick() {
                break Err(e);
            }
            control = match control {
                Control::Exit(code) => {
                    self.exit_code = Some(code);
                    break Ok(RuntimeVal::Unit);
                }
                Control::Eval { expr, env, tail } => match self.step_eval(expr, env, tail) {
                    Ok(c) => c,
                    Err(e) => break Err(e),
                },
                Control::InvokeFn {
                    fn_def,
                    defining,
                    args,
                    tail,
                } => match self.step_invoke_fn(fn_def, defining, args, tail) {
                    Ok(c) => c,
                    Err(e) => break Err(e),
                },
                Control::MatchEqs {
                    fn_def,
                    eq_idx,
                    args,
                    fn_env,
                    tail,
                } => match self.step_match_eqs(fn_def, eq_idx, args, fn_env, tail) {
                    Ok(c) => c,
                    Err(e) => break Err(e),
                },
                Control::MatchCase {
                    scrutinee,
                    branches,
                    branch_idx,
                    env,
                    tail,
                } => match self.step_match_case(scrutinee, branches, branch_idx, env, tail) {
                    Ok(c) => c,
                    Err(e) => break Err(e),
                },
                Control::JudgeBusy(request) => match self.judge_busy(*request) {
                    Ok(c) => c,
                    Err(e) => break Err(e),
                },
                Control::ApplyVal { val, tail } => match self.kont.pop() {
                    None => break Ok(val),
                    Some(frame) => match self.step_frame(frame, val, tail) {
                        Ok(StepResult::Next(next)) => next,
                        Ok(StepResult::Done(final_val)) => break Ok(final_val),
                        Err(e) => break Err(e),
                    },
                },
            };
        }
    }

    fn force_single_thunk(&mut self, val: RuntimeVal) -> EvalRes<RuntimeVal> {
        if !matches!(val, RuntimeVal::Thunk(_)) {
            return Ok(val);
        }
        let mut sub = self.new_sub(self.host_handler);
        sub.order.meter.set(self.order.meter.steps());
        sub.non_tail_depth = self.non_tail_depth + 1;
        sub.kont.push(Frame::SubcallStop);
        let saved_frame_len = if let Some(mut p) = self.profiler.take() {
            let _ = p.charge_current();
            let len = p.frames.len();
            sub.profiler = Some(p);
            Some(len)
        } else {
            None
        };
        let control = match sub.force_or_continue(val, true) {
            Ok(c) => c,
            Err(e) => {
                if let (Some(len), Some(mut p)) = (saved_frame_len, sub.profiler.take()) {
                    p.pop_frames_down_to(len);
                    self.profiler = Some(p);
                }
                return Err(e);
            }
        };
        let res = sub.run_to_value(control);
        if let (Some(len), Some(mut p)) = (saved_frame_len, sub.profiler.take()) {
            p.pop_frames_down_to(len);
            self.profiler = Some(p);
        }
        self.order.meter.set(sub.order.meter.steps());
        self.stats.trace.extend(sub.stats.trace);
        if sub.exit_code.is_some() {
            self.exit_code = sub.exit_code;
        }
        res
    }

    /// Applies a strict operator.
    fn apply_binop(
        &mut self,
        op: BinOp,
        ty: Option<FixedTy>,
        lhs: RuntimeVal,
        rhs: RuntimeVal,
        tail: bool,
    ) -> EvalRes<Control> {
        let val = if let Some(ty) = ty {
            integers::arithmetic(op, ty, &lhs, &rhs)?
        } else if let Some(op) = CompareOp::operator(op) {
            return self.compare(op, lhs, rhs, tail, None);
        } else {
            eval_binop(
                op,
                lhs,
                rhs,
                self.effective_config.max_return_spread,
                &mut self.work(),
            )?
        };
        Ok(Control::ApplyVal { val, tail })
    }

    fn deep_force_runtime(&mut self, val: RuntimeVal) -> EvalRes<RuntimeVal> {
        self.deep_force_and_check_spread(val, None)
    }

    /// Evaluates the whole value. Each element counts as a step (Emet ADR 0165).
    fn deep_force_and_check_spread(
        &mut self,
        val: RuntimeVal,
        max_spread: Option<u64>,
    ) -> EvalRes<RuntimeVal> {
        let mut budget = max_spread;
        let charge = |b: &mut Option<u64>, cost: u64| -> EvalRes<()> {
            if let Some(rem) = b.as_mut() {
                if cost > *rem {
                    return Err(Self::err(
                        "E04107",
                        "return value spread exceeds configured max_return_spread limit",
                    ));
                }
                *rem -= cost;
            }
            Ok(())
        };

        enum Work {
            Val(RuntimeVal),
            List(Rc<ListCell>),
        }

        let root = self.force_single_thunk(val)?;
        let mut work = vec![Work::Val(root.clone())];
        while let Some(item) = work.pop() {
            match item {
                Work::Val(v) => {
                    let forced = self.force_single_thunk(v)?;
                    match forced {
                        RuntimeVal::String(s) => {
                            charge(&mut budget, 1_u64.saturating_add(s.len() as u64))?;
                        }
                        RuntimeVal::Bytes(bytes) => {
                            charge(&mut budget, bytes_value_spread(&bytes))?
                        }
                        RuntimeVal::ByteString(bytes) => charge(
                            &mut budget,
                            1_u64.saturating_add(bytes.as_slice().len() as u64),
                        )?,
                        RuntimeVal::Text(text) => charge(
                            &mut budget,
                            1_u64.saturating_add(text.as_str().len() as u64),
                        )?,
                        RuntimeVal::Tuple(xs) => {
                            charge(&mut budget, 1)?;
                            for x in xs.into_iter().rev() {
                                self.tick()?;
                                work.push(Work::Val(x));
                            }
                        }
                        RuntimeVal::Data { fields, .. } => {
                            charge(&mut budget, 1)?;
                            for f in fields.into_iter().rev() {
                                self.tick()?;
                                work.push(Work::Val(f));
                            }
                        }
                        RuntimeVal::List(cell) => {
                            charge(&mut budget, 1)?;
                            work.push(Work::List(cell));
                        }
                        _ => {
                            charge(&mut budget, 1)?;
                        }
                    }
                }
                Work::List(cell) => match &cell.0 {
                    ListCellInner::Nil => {}
                    ListCellInner::Lazy(thunk) => {
                        // Deep forcing demands the whole list, including a
                        // `lazy` tail (Emet ADR 0134). Each tail costs a step,
                        // so a cyclic stream stops at the step limit.
                        self.tick()?;
                        match self.force_single_thunk(RuntimeVal::Thunk(thunk.clone()))? {
                            RuntimeVal::List(rest) => work.push(Work::List(rest)),
                            other => work.push(Work::Val(other)),
                        }
                    }
                    ListCellInner::Cons(h, t) => {
                        charge(&mut budget, 1)?;
                        self.tick()?;
                        work.push(Work::List(Rc::clone(t)));
                        work.push(Work::Val(h.clone()));
                    }
                    ListCellInner::Append(l, r) => {
                        work.push(Work::List(Rc::clone(r)));
                        work.push(Work::List(Rc::clone(l)));
                    }
                },
            }
        }
        Ok(root)
    }

    fn eval_host_fn_control(
        &mut self,
        binding: &HostFnBinding,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        if let Some(req_eff) = &binding.required_effect
            && let Some(allowed) = &self.effective_config.allowed_effects
            && !allowed.contains(req_eff)
        {
            return Err(Self::err(
                "E04001",
                format!(
                    "host function `{}` requires effect `{req_eff}` which is not in allowed_effects",
                    binding.canonical_key
                ),
            ));
        }

        let host_args = args
            .iter()
            .map(|arg| runtime_to_value(arg, &self.order.meter))
            .collect::<EvalRes<Vec<_>>>()?;
        let remaining = self.order.meter.remaining();
        let guard = ReentrantHostGuard::push(
            remaining,
            self.effective_config.allowed_effects.clone(),
            self.effective_config.max_return_spread,
        );
        let host_start_us = self.profiler.as_mut().map(|p| p.charge_current());
        let mut child_profiles: Vec<EvalProfile> = Vec::new();
        let program = self.program;
        let eff_cfg = &self.effective_config;
        let host_handler = self.host_handler;
        let mut invoker = |fn_name: &str,
                           call_args: Vec<Value>|
         -> Result<EvalResult, DiagnosticBag> {
            let fn_def = program.functions.get(fn_name).cloned().ok_or_else(|| {
                DiagnosticBag::new().with(Diagnostic::error(
                    DiagnosticCode::from_static("E02102"),
                    Span::new("<eval>", 1, 1, ByteRange::new(0, 0)),
                    format!("undefined function `{fn_name}`"),
                ))
            })?;
            let rt_args: Vec<RuntimeVal> = call_args.into_iter().map(value_to_runtime).collect();
            let ret_ty = fn_def.return_type.clone();
            let mut m = Machine::new(program, eff_cfg, host_handler);
            let mut res = m
                .run_function(fn_def, rt_args)
                .map_err(|b| DiagnosticBag::new().with(*b))?;
            if m.exit_code.is_none() {
                res.value = widen_value_for_type(res.value, ret_ty.as_ref(), &|ctor| {
                    program.ctors.get(ctor).map(|def| &def.fields)
                });
            }
            if let Some(cp) = res.stats.profile.clone() {
                child_profiles.push(cp);
            }
            Ok(res)
        };

        let call_res = catch_unwind(AssertUnwindSafe(|| {
            let mut ctx = HostCallContext::new(remaining, &mut invoker);
            (binding.callback)(&mut ctx, &host_args)
        }));
        let spent = guard.finish();
        if let (Some(start_us), Some(p)) = (host_start_us, self.profiler.as_mut()) {
            let end_us = p.advance_clock_without_self_charge();
            let host_elapsed = end_us.saturating_sub(start_us);
            p.record_effect(&binding.canonical_key, host_elapsed);
            for cp in child_profiles {
                p.profile.merge_from(&cp);
                // Re-anchor total_eval_us and clamp child self/total to preserve parent monotonic ceiling.
                p.profile.total_eval_us = end_us;
            }
        }
        self.order.meter.add(spent)?;
        let ret = match call_res {
            Ok(Ok(v)) => v,
            Ok(Err(diag)) => return Err(diag),
            Err(payload) => {
                let msg = panic_payload_message(payload);
                return Err(Self::err(
                    "E04100",
                    format!("host function panicked: {msg}"),
                ));
            }
        };
        let val = value_to_runtime(ret);
        if let Some(ty) = &binding.fixed_result {
            integers::check_host_value(ty, &val)?;
        }
        Ok(Control::ApplyVal { val, tail })
    }

    fn eval_builtin_fn_control(
        &mut self,
        name: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        self.eval_builtin_fn_control_at(name, args, tail, None)
    }

    /// Runs a builtin that is a value of the program. It does not compare by the plan of the
    /// builtin that called it.
    fn eval_applied_builtin(
        &mut self,
        name: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
        range: Option<ByteRange>,
    ) -> EvalRes<Control> {
        let planned = self.order.planned.take();
        let result = self.eval_builtin_fn_control_at(name, args, tail, range);
        self.order.planned = planned;
        result
    }

    fn eval_builtin_fn_control_at(
        &mut self,
        name: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
        range: Option<ByteRange>,
    ) -> EvalRes<Control> {
        self.eval_builtin_fn_control_from(name, args, tail, range, 0)
    }

    fn eval_builtin_fn_control_from(
        &mut self,
        name: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
        range: Option<ByteRange>,
        counted_pairs: u64,
    ) -> EvalRes<Control> {
        let result = self.eval_builtin_fn_control_impl(name, args, tail, range, counted_pairs);
        let Some(range) = range else { return result };
        let mut control = result.map_err(|mut diagnostic| {
            diagnostic.add_test_range(range);
            diagnostic
        })?;
        if let Control::ApplyVal {
            val:
                RuntimeVal::Data {
                    type_name,
                    test_registration,
                    ..
                },
            ..
        } = &mut control
            && type_name == "TestTree"
        {
            *test_registration = Some(Rc::new(range));
        }
        Ok(control)
    }

    fn eval_builtin_fn_control_impl(
        &mut self,
        name: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
        range: Option<ByteRange>,
        counted_pairs: u64,
    ) -> EvalRes<Control> {
        if let Some(diagnostic) = std_haskell_failure(name) {
            return Err(diagnostic);
        }
        if let Some(thunk_idx) = args.iter().position(|a| matches!(a, RuntimeVal::Thunk(_))) {
            let thunk = args[thunk_idx].clone();
            self.kont.push(Frame::ForceBuiltinArgs {
                range,
                name: name.to_owned(),
                args,
                idx: thunk_idx,
                tail,
            });
            return self.force_or_continue(thunk, false);
        }

        if let Some(binding) = self.program.host_functions_by_key.get(name).cloned() {
            return self.eval_host_fn_control(&binding, args, tail);
        }

        if let Some((eff, op)) = name.split_once('.')
            && self.is_host_effect(eff)
        {
            return self.dispatch_perform(Some(eff), op, args, tail);
        }

        let b_start_us = self.profiler.as_mut().map(|p| p.charge_current());
        let planned_name = match args.get(1) {
            Some(RuntimeVal::String(planned)) if name == PLANNED && self.profiler.is_some() => {
                Some(planned.clone())
            }
            _ => None,
        };
        let res = if let Some(op) = CompareOp::method(name)
            && args.len() == 2
        {
            let mut args = args.into_iter();
            let (lhs, rhs) = (args.next().unwrap(), args.next().unwrap());
            self.compare(op, lhs, rhs, tail, range)
        } else if lazy_values_stored() {
            self.eval_builtin_retrying_lazy_values(range, name, args, tail, counted_pairs)
        } else if name == PLANNED {
            self.run_planned(args, tail, range)
        } else {
            self.eval_builtin_fn_control_inner(name, args, tail)
        };
        if let (Some(start_us), Some(p)) = (b_start_us, self.profiler.as_mut()) {
            let end_us = p.charge_current();
            let name = planned_name.as_deref().unwrap_or(name);
            p.record_builtin(name, end_us.saturating_sub(start_us));
        }
        res
    }

    /// Runs a builtin, and runs it again after forcing a thunk that it
    /// reached: a `lazy` list tail, a value that it compares or shows, or the
    /// element that gave it a value of another type (Emet ADR 0134). The
    /// frames that the first run pushed are dropped; the builtins do not
    /// perform effects before they return.
    fn eval_builtin_retrying_lazy_values(
        &mut self,
        range: Option<ByteRange>,
        name: &str,
        mut args: Vec<RuntimeVal>,
        tail: bool,
        mut counted_pairs: u64,
    ) -> EvalRes<Control> {
        let _ = take_pending_thunk();
        let kont_len = self.kont.len();
        let trace_len = self.stats.trace.len();
        let meter = Rc::clone(&self.order.meter);
        let thunk = loop {
            let (res, pairs) = meter.count_pairs_from(counted_pairs, || {
                if name == PLANNED {
                    self.run_planned(args.clone(), tail, range)
                } else {
                    self.eval_builtin_fn_control_inner(name, args.clone(), tail)
                }
            });
            counted_pairs = pairs;
            let demanded = take_pending_thunk();
            if demanded.is_none() && !is_type_error(&res) {
                return res;
            }
            self.kont.truncate(kont_len);
            self.stats.trace.truncate(trace_len);
            if let Some(thunk) = demanded {
                break thunk;
            }
            let mut settled = Settled::default();
            let vals = args.iter().map(|arg| settled.settle(arg, 0)).collect();
            match settled.first_pending {
                _ if settled.replaced => args = vals,
                Some((_, thunk)) => break thunk,
                None => return res,
            }
        };
        self.kont.push(Frame::RetryBuiltin {
            range,
            name: name.to_owned(),
            args,
            tail,
            counted_pairs,
        });
        self.force_or_continue(RuntimeVal::Thunk(thunk), false)
    }

    fn eval_builtin_fn_control_inner(
        &mut self,
        name: &str,
        mut args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        if name.starts_with("ByteString.") || name.starts_with("Text.") {
            let args = args
                .into_iter()
                .map(|value| self.deep_force_runtime(value))
                .collect::<EvalRes<Vec<_>>>()?;
            if name == "ByteString.fromBytes"
                && let [value] = args.as_slice()
                && !matches!(value, RuntimeVal::Bytes(_))
            {
                let val = RuntimeVal::ByteString(ByteSlice::new(unpack_bytes(value)?.into_owned()));
                return Ok(Control::ApplyVal { val, tail });
            }
            let meter = Rc::clone(&self.order.meter);
            let val = dispatch_packed_builtin(name, &args, &mut &*meter, |callback, values| {
                self.eval_demanded_subcall(callback.clone(), values)
            })
            .ok_or_else(|| Self::err("E02102", format!("unknown packed builtin `{name}`")))??;
            return Ok(Control::ApplyVal { val, tail });
        }

        if let Some(result) = self.eval_typeclassopedia(name, &args, tail) {
            return result;
        }
        match (names::find(name), args.as_slice()) {
            (names::MAYBE_BIND, [_, _]) => {
                let f = args.pop().unwrap();
                let m = args.pop().unwrap();
                match m {
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    } if ctor_name == "Nothing" && fields.is_empty() => Ok(Control::ApplyVal {
                        val: make_nothing(),
                        tail,
                    }),
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Just" && fields.len() == 1 => {
                        let x = fields.pop().unwrap();
                        self.apply_saturated_ctrl(f, vec![x], tail)
                    }
                    _ => Err(Self::err("E02101", "Maybe.bind expects Maybe")),
                }
            }
            (names::FUNCTOR_FMAP, [_, _]) => {
                let x = args.pop().unwrap();
                let f = args.pop().unwrap();
                match x {
                    RuntimeVal::List(_) => {
                        self.eval_builtin_fn_control("List.map", vec![f, x], tail)
                    }
                    RuntimeVal::MapTree(_) => {
                        self.eval_builtin_fn_control("Map.map", vec![f, x], tail)
                    }
                    RuntimeVal::Data { ref type_name, .. } if type_name == "Map" => {
                        self.eval_builtin_fn_control("Map.map", vec![f, x], tail)
                    }
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    } if ctor_name == "Nothing" && fields.is_empty() => Ok(Control::ApplyVal {
                        val: make_nothing(),
                        tail,
                    }),
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Just" && fields.len() == 1 => {
                        let v = fields.pop().unwrap();
                        self.kont
                            .push(Frame::StdHo(StdHoState::WrapJustTail { tail }));
                        self.apply_saturated_ctrl(f, vec![v], false)
                    }
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    } if ctor_name == "Left" && fields.len() == 1 => Ok(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name: Name::of(&"Either"),
                            ctor_name: Name::of(&"Left"),
                            type_module: None,
                            fields,
                            field_names: None,
                            test_registration: None,
                        },
                        tail,
                    }),
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Right" && fields.len() == 1 => {
                        let v = fields.pop().unwrap();
                        self.kont
                            .push(Frame::StdHo(StdHoState::WrapRightTail { tail }));
                        self.apply_saturated_ctrl(f, vec![v], false)
                    }
                    RuntimeVal::Data {
                        type_name,
                        mut fields,
                        ..
                    } if type_name == "NonEmpty" && fields.len() == 2 => {
                        let t = fields.pop().unwrap();
                        let h = fields.pop().unwrap();
                        self.kont.push(Frame::StdHo(StdHoState::WrapNonEmptyHead {
                            f: f.clone(),
                            tail_list: t,
                            tail,
                        }));
                        self.apply_saturated_ctrl(f, vec![h], false)
                    }
                    RuntimeVal::Data {
                        type_name, fields, ..
                    } if type_name == "Identity" => {
                        self.push_identity_wrapper(tail);
                        self.apply_saturated_ctrl(f, fields.into_vec(), false)
                    }
                    callable if runtime_val_type_name(&callable) == Some("__Fun") => {
                        self.compose_reader(f, callable, tail)
                    }
                    RuntimeVal::Tuple(mut elems) if !elems.is_empty() => {
                        let last = elems.pop().unwrap();
                        self.kont.push(Frame::StdHo(StdHoState::WrapTupleLast {
                            prefix: elems.into_vec(),
                            tail,
                        }));
                        self.apply_saturated_ctrl(f, vec![last], false)
                    }
                    RuntimeVal::Data {
                        type_name,
                        ctor_name,
                        type_module,
                        mut fields,
                        field_names,
                        ..
                    } if self.program.derived_functors.contains(type_name.as_str()) => {
                        if let Some(last) = fields.pop() {
                            self.kont
                                .push(Frame::StdHo(StdHoState::WrapDerivedDataTail {
                                    type_name,
                                    ctor_name,
                                    type_module,
                                    prefix: fields.into_vec(),
                                    field_names,
                                    tail,
                                }));
                            self.apply_saturated_ctrl(f, vec![last], false)
                        } else {
                            Ok(Control::ApplyVal {
                                val: RuntimeVal::Data {
                                    type_name,
                                    ctor_name,
                                    type_module,
                                    fields,
                                    field_names,
                                    test_registration: None,
                                },
                                tail,
                            })
                        }
                    }
                    _ => Err(Self::err("E02114", "no Functor instance for runtime value")),
                }
            }
            (names::FUNCTOR_MAP_CONST, [_, _]) => {
                let fb = args.pop().unwrap();
                let a = args.pop().unwrap();
                Ok(Control::ApplyVal {
                    val: map_const_val(&a, &fb)?,
                    tail,
                })
            }
            (names::APPLICATIVE_PURE, [_]) => {
                let x = args.pop().unwrap();
                let head = self.target_type_hints.last().map(|h| h.head.as_str());
                Ok(Control::ApplyVal {
                    val: applicative_pure_for_head(x, head),
                    tail,
                })
            }
            (names::APPLICATIVE_AP, [_, _]) => {
                let ma = args.pop().unwrap();
                let mf = args.pop().unwrap();
                match (mf, ma) {
                    (
                        RuntimeVal::Data {
                            type_name: ftype,
                            fields: mut functions,
                            ..
                        },
                        RuntimeVal::Data {
                            type_name: atype,
                            fields,
                            ..
                        },
                    ) if ftype == "Identity" && atype == "Identity" && functions.len() == 1 => {
                        self.push_identity_wrapper(tail);
                        self.apply_saturated_ctrl(
                            functions.pop().unwrap(),
                            fields.into_vec(),
                            false,
                        )
                    }
                    (RuntimeVal::Data { ctor_name: c1, .. }, _) if c1 == "Nothing" => {
                        Ok(Control::ApplyVal {
                            val: make_nothing(),
                            tail,
                        })
                    }
                    (_, RuntimeVal::Data { ctor_name: c2, .. }) if c2 == "Nothing" => {
                        Ok(Control::ApplyVal {
                            val: make_nothing(),
                            tail,
                        })
                    }
                    (
                        RuntimeVal::Data {
                            ctor_name: c1,
                            fields: mut f1,
                            ..
                        },
                        RuntimeVal::Data {
                            ctor_name: c2,
                            fields: mut f2,
                            ..
                        },
                    ) if c1 == "Just" && f1.len() == 1 && c2 == "Just" && f2.len() == 1 => {
                        let f = f1.pop().unwrap();
                        let a = f2.pop().unwrap();
                        self.kont
                            .push(Frame::StdHo(StdHoState::WrapJustTail { tail }));
                        self.apply_saturated_ctrl(f, vec![a], false)
                    }
                    (
                        ref e @ RuntimeVal::Data {
                            ctor_name: ref c1, ..
                        },
                        _,
                    ) if c1 == "Left" => Ok(Control::ApplyVal {
                        val: e.clone(),
                        tail,
                    }),
                    (
                        _,
                        ref e @ RuntimeVal::Data {
                            ctor_name: ref c2, ..
                        },
                    ) if c2 == "Left" => Ok(Control::ApplyVal {
                        val: e.clone(),
                        tail,
                    }),
                    (
                        RuntimeVal::Data {
                            ctor_name: c1,
                            fields: mut f1,
                            ..
                        },
                        RuntimeVal::Data {
                            ctor_name: c2,
                            fields: mut f2,
                            ..
                        },
                    ) if c1 == "Right" && f1.len() == 1 && c2 == "Right" && f2.len() == 1 => {
                        let f = f1.pop().unwrap();
                        let a = f2.pop().unwrap();
                        self.kont
                            .push(Frame::StdHo(StdHoState::WrapRightTail { tail }));
                        self.apply_saturated_ctrl(f, vec![a], false)
                    }
                    (RuntimeVal::List(cf), RuntimeVal::List(cx)) => {
                        let mut fs: VecDeque<RuntimeVal> = list_cell_to_vec(&cf).into();
                        let xs = list_cell_to_vec(&cx);
                        if let Some(cur_f) = fs.pop_front() {
                            let mut rem_xs: VecDeque<RuntimeVal> = xs.clone().into();
                            if let Some(first_x) = rem_xs.pop_front() {
                                self.kont.push(Frame::StdHo(StdHoState::ListAp {
                                    fs,
                                    orig_xs: xs,
                                    cur_f: cur_f.clone(),
                                    rem_xs,
                                    acc: Vec::new(),
                                    is_non_empty: false,
                                    tail,
                                }));
                                self.apply_saturated_ctrl(cur_f, vec![first_x], false)
                            } else {
                                Ok(Control::ApplyVal {
                                    val: vec_to_list_val(Vec::new()),
                                    tail,
                                })
                            }
                        } else {
                            Ok(Control::ApplyVal {
                                val: vec_to_list_val(Vec::new()),
                                tail,
                            })
                        }
                    }
                    (
                        ref a @ RuntimeVal::Data {
                            type_name: ref t1, ..
                        },
                        ref b @ RuntimeVal::Data {
                            type_name: ref t2, ..
                        },
                    ) if t1 == "NonEmpty" && t2 == "NonEmpty" => {
                        let mut fs: VecDeque<RuntimeVal> = unpack_non_empty(a)?.into();
                        let xs = unpack_non_empty(b)?;
                        let cur_f = fs.pop_front().unwrap();
                        let mut rem_xs: VecDeque<RuntimeVal> = xs.clone().into();
                        let first_x = rem_xs.pop_front().unwrap();
                        self.kont.push(Frame::StdHo(StdHoState::ListAp {
                            fs,
                            orig_xs: xs,
                            cur_f: cur_f.clone(),
                            rem_xs,
                            acc: Vec::new(),
                            is_non_empty: true,
                            tail,
                        }));
                        self.apply_saturated_ctrl(cur_f, vec![first_x], false)
                    }
                    _ => Err(Self::err(
                        "E02114",
                        "no Applicative instance for runtime value",
                    )),
                }
            }
            (names::APPLICATIVE_LIFT_A2, [_, _, _]) => {
                let mb = args.pop().unwrap();
                let ma = args.pop().unwrap();
                let f = args.pop().unwrap();
                match (ma, mb) {
                    (
                        RuntimeVal::Data {
                            type_name: a,
                            fields: mut left,
                            ..
                        },
                        RuntimeVal::Data {
                            type_name: b,
                            fields: mut right,
                            ..
                        },
                    ) if a == "Identity"
                        && b == "Identity"
                        && left.len() == 1
                        && right.len() == 1 =>
                    {
                        self.push_identity_wrapper(tail);
                        self.apply_saturated_ctrl(
                            f,
                            vec![left.pop().unwrap(), right.pop().unwrap()],
                            false,
                        )
                    }
                    (RuntimeVal::Data { ctor_name: c1, .. }, _) if c1 == "Nothing" => {
                        Ok(Control::ApplyVal {
                            val: make_nothing(),
                            tail,
                        })
                    }
                    (_, RuntimeVal::Data { ctor_name: c2, .. }) if c2 == "Nothing" => {
                        Ok(Control::ApplyVal {
                            val: make_nothing(),
                            tail,
                        })
                    }
                    (
                        RuntimeVal::Data {
                            ctor_name: c1,
                            fields: mut f1,
                            ..
                        },
                        RuntimeVal::Data {
                            ctor_name: c2,
                            fields: mut f2,
                            ..
                        },
                    ) if c1 == "Just" && f1.len() == 1 && c2 == "Just" && f2.len() == 1 => {
                        let a = f1.pop().unwrap();
                        let b = f2.pop().unwrap();
                        self.kont
                            .push(Frame::StdHo(StdHoState::WrapJustTail { tail }));
                        self.apply_saturated_ctrl(f, vec![a, b], false)
                    }
                    (
                        ref e @ RuntimeVal::Data {
                            ctor_name: ref c1, ..
                        },
                        _,
                    ) if c1 == "Left" => Ok(Control::ApplyVal {
                        val: e.clone(),
                        tail,
                    }),
                    (
                        _,
                        ref e @ RuntimeVal::Data {
                            ctor_name: ref c2, ..
                        },
                    ) if c2 == "Left" => Ok(Control::ApplyVal {
                        val: e.clone(),
                        tail,
                    }),
                    (
                        RuntimeVal::Data {
                            ctor_name: c1,
                            fields: mut f1,
                            ..
                        },
                        RuntimeVal::Data {
                            ctor_name: c2,
                            fields: mut f2,
                            ..
                        },
                    ) if c1 == "Right" && f1.len() == 1 && c2 == "Right" && f2.len() == 1 => {
                        let a = f1.pop().unwrap();
                        let b = f2.pop().unwrap();
                        self.kont
                            .push(Frame::StdHo(StdHoState::WrapRightTail { tail }));
                        self.apply_saturated_ctrl(f, vec![a, b], false)
                    }
                    (RuntimeVal::List(ca), RuntimeVal::List(cb)) => {
                        let mut rem_a: VecDeque<RuntimeVal> = list_cell_to_vec(&ca).into();
                        let orig_b = list_cell_to_vec(&cb);
                        if let Some(cur_a) = rem_a.pop_front() {
                            let mut rem_b: VecDeque<RuntimeVal> = orig_b.clone().into();
                            if let Some(first_b) = rem_b.pop_front() {
                                self.kont.push(Frame::StdHo(StdHoState::ListLiftA2 {
                                    f: f.clone(),
                                    rem_a,
                                    orig_b,
                                    cur_a: cur_a.clone(),
                                    rem_b,
                                    acc: Vec::new(),
                                    is_non_empty: false,
                                    tail,
                                }));
                                self.apply_saturated_ctrl(f, vec![cur_a, first_b], false)
                            } else {
                                Ok(Control::ApplyVal {
                                    val: vec_to_list_val(Vec::new()),
                                    tail,
                                })
                            }
                        } else {
                            Ok(Control::ApplyVal {
                                val: vec_to_list_val(Vec::new()),
                                tail,
                            })
                        }
                    }
                    (
                        ref a @ RuntimeVal::Data {
                            type_name: ref t1, ..
                        },
                        ref b @ RuntimeVal::Data {
                            type_name: ref t2, ..
                        },
                    ) if t1 == "NonEmpty" && t2 == "NonEmpty" => {
                        let mut rem_a: VecDeque<RuntimeVal> = unpack_non_empty(a)?.into();
                        let orig_b = unpack_non_empty(b)?;
                        let cur_a = rem_a.pop_front().unwrap();
                        let mut rem_b: VecDeque<RuntimeVal> = orig_b.clone().into();
                        let first_b = rem_b.pop_front().unwrap();
                        self.kont.push(Frame::StdHo(StdHoState::ListLiftA2 {
                            f: f.clone(),
                            rem_a,
                            orig_b,
                            cur_a: cur_a.clone(),
                            rem_b,
                            acc: Vec::new(),
                            is_non_empty: true,
                            tail,
                        }));
                        self.apply_saturated_ctrl(f, vec![cur_a, first_b], false)
                    }
                    _ => Err(Self::err(
                        "E02114",
                        "no Applicative instance for runtime value",
                    )),
                }
            }
            (names::MONAD_BIND, [_, _]) => {
                let f = args.pop().unwrap();
                let m = args.pop().unwrap();
                match m {
                    RuntimeVal::Data {
                        type_name, fields, ..
                    } if type_name == "Identity" => {
                        self.apply_saturated_ctrl(f, fields.into_vec(), tail)
                    }
                    callable if runtime_val_type_name(&callable) == Some("__Fun") => {
                        self.bind_reader(callable, f, tail)
                    }
                    RuntimeVal::Data { ref type_name, .. } if type_name == "Maybe" => {
                        self.eval_builtin_fn_control("Maybe.bind", vec![m, f], tail)
                    }
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    } if ctor_name == "Left" && fields.len() == 1 => Ok(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name: Name::of(&"Either"),
                            ctor_name: Name::of(&"Left"),
                            type_module: None,
                            fields,
                            field_names: None,
                            test_registration: None,
                        },
                        tail,
                    }),
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Right" && fields.len() == 1 => {
                        let x = fields.pop().unwrap();
                        self.apply_saturated_ctrl(f, vec![x], tail)
                    }
                    RuntimeVal::List(_) => {
                        self.eval_builtin_fn_control("List.concatMap", vec![f, m], tail)
                    }
                    RuntimeVal::Data { ref type_name, .. } if type_name == "NonEmpty" => {
                        let mut rem: VecDeque<RuntimeVal> = unpack_non_empty(&m)?.into();
                        let first = rem.pop_front().unwrap();
                        self.kont.push(Frame::StdHo(StdHoState::NonEmptyBind {
                            f: f.clone(),
                            rem,
                            acc: Vec::new(),
                            tail,
                        }));
                        self.apply_saturated_ctrl(f, vec![first], false)
                    }
                    _ => Err(Self::err("E02114", "no Monad instance for runtime value")),
                }
            }
            (names::MONAD_SEQ, [_, _]) => {
                let mb = args.pop().unwrap();
                let ma = args.pop().unwrap();
                match ma {
                    RuntimeVal::Data { type_name, .. } if type_name == "Identity" => {
                        Ok(Control::ApplyVal { val: mb, tail })
                    }
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => {
                        Ok(Control::ApplyVal {
                            val: make_nothing(),
                            tail,
                        })
                    }
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Just" => {
                        Ok(Control::ApplyVal { val: mb, tail })
                    }
                    RuntimeVal::Data { ref ctor_name, .. } if ctor_name == "Left" => {
                        Ok(Control::ApplyVal { val: ma, tail })
                    }
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Right" => {
                        Ok(Control::ApplyVal { val: mb, tail })
                    }
                    RuntimeVal::List(ca) => {
                        let xs = list_cell_to_vec(&ca);
                        let ys = match mb {
                            RuntimeVal::List(cb) => list_cell_to_vec(&cb),
                            _ => return Err(Self::err("E02101", "Monad.seq expects List")),
                        };
                        let mut out = Vec::with_capacity(xs.len() * ys.len());
                        for _ in xs {
                            out.extend(ys.iter().cloned());
                        }
                        Ok(Control::ApplyVal {
                            val: vec_to_list_val(out),
                            tail,
                        })
                    }
                    RuntimeVal::Data { ref type_name, .. } if type_name == "NonEmpty" => {
                        let xs = unpack_non_empty(&ma)?;
                        let ys = unpack_non_empty(&mb)?;
                        let mut out = Vec::with_capacity(xs.len() * ys.len());
                        for _ in xs {
                            out.extend(ys.iter().cloned());
                        }
                        Ok(Control::ApplyVal {
                            val: pack_non_empty(out)?,
                            tail,
                        })
                    }
                    _ => Err(Self::err("E02114", "no Monad instance for runtime value")),
                }
            }
            (names::MONAD_FAIL_FAIL, [RuntimeVal::String(_)]) => {
                let head = self.target_type_hints.last().map(|h| h.head.as_str());
                let val = match head {
                    Some("List") => vec_to_list_val(Vec::new()),
                    _ => make_nothing(),
                };
                Ok(Control::ApplyVal { val, tail })
            }
            (names::FOLDABLE_FOLD_MAP, [_, _]) => {
                let container = args.pop().unwrap();
                let f = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> =
                    extract_foldable_elems_with(&container, &self.program.derived_foldables)?
                        .into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::FoldMap {
                        f: f.clone(),
                        rem,
                        acc: None,
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![first], false)
                } else {
                    let hint = self.target_type_hints.last().map(|h| &h.ty);
                    Ok(Control::ApplyVal {
                        val: mempty_for_type_expr(hint),
                        tail,
                    })
                }
            }
            (names::FOLDABLE_FOLDR, [_, _, _]) => {
                let container = args.pop().unwrap();
                let init = args.pop().unwrap();
                let f = args.pop().unwrap();
                let mut rem =
                    extract_foldable_elems_with(&container, &self.program.derived_foldables)?;
                if let Some(last) = rem.pop() {
                    self.kont.push(Frame::StdHo(StdHoState::Foldr {
                        f: f.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![last, init], false)
                } else {
                    Ok(Control::ApplyVal { val: init, tail })
                }
            }
            (names::FOLDABLE_FOLDL_PRIME, [_, _, _]) => {
                let container = args.pop().unwrap();
                let init = args.pop().unwrap();
                let f = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> =
                    extract_foldable_elems_with(&container, &self.program.derived_foldables)?
                        .into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Foldl {
                        f: f.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![init, first], false)
                } else {
                    Ok(Control::ApplyVal { val: init, tail })
                }
            }
            (names::TRAVERSABLE_TRAVERSE | names::TRAVERSABLE_MAP_M, [_, _]) => {
                let container = args.pop().unwrap();
                let f = args.pop().unwrap();
                let head = self.target_type_hints.last().map(|h| h.head.as_str());
                match container {
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => {
                        Ok(Control::ApplyVal {
                            val: applicative_pure_for_head(make_nothing(), head),
                            tail,
                        })
                    }
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    } if ctor_name == "Left" => Ok(Control::ApplyVal {
                        val: applicative_pure_for_head(
                            RuntimeVal::Data {
                                type_name: Name::of(&"Either"),
                                ctor_name: Name::of(&"Left"),
                                type_module: None,
                                fields,
                                field_names: None,
                                test_registration: None,
                            },
                            head,
                        ),
                        tail,
                    }),
                    _ => {
                        let (kind, elems) = unpack_traversable_with(
                            &container,
                            &self.program.derived_traversables,
                        )?;
                        let mut rem: VecDeque<RuntimeVal> = elems.into();
                        if let Some(first) = rem.pop_front() {
                            self.kont.push(Frame::StdHo(StdHoState::Traverse {
                                f: f.clone(),
                                kind,
                                rem,
                                acc: Vec::new(),
                                tail,
                            }));
                            self.apply_saturated_ctrl(f, vec![first], false)
                        } else {
                            let empty_c = wrap_traversable_container(Vec::new(), &kind)?;
                            Ok(Control::ApplyVal {
                                val: applicative_pure_for_head(empty_c, head),
                                tail,
                            })
                        }
                    }
                }
            }
            (names::TRAVERSABLE_SEQUENCE_A | names::TRAVERSABLE_SEQUENCE, [_]) => {
                let container = args.pop().unwrap();
                let head = self.target_type_hints.last().map(|h| h.head.clone());
                match container {
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => {
                        Ok(Control::ApplyVal {
                            val: applicative_pure_for_head(make_nothing(), head.as_deref()),
                            tail,
                        })
                    }
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    } if ctor_name == "Left" => Ok(Control::ApplyVal {
                        val: applicative_pure_for_head(
                            RuntimeVal::Data {
                                type_name: Name::of(&"Either"),
                                ctor_name: Name::of(&"Left"),
                                type_module: None,
                                fields,
                                field_names: None,
                                test_registration: None,
                            },
                            head.as_deref(),
                        ),
                        tail,
                    }),
                    _ => {
                        let (kind, elems) = unpack_traversable_with(
                            &container,
                            &self.program.derived_traversables,
                        )?;
                        let val = if elems.is_empty() {
                            let empty_c = wrap_traversable_container(Vec::new(), &kind)?;
                            applicative_pure_for_head(empty_c, head.as_deref())
                        } else {
                            let mut forced = Vec::with_capacity(elems.len());
                            for el in elems {
                                forced.push(self.force_single_thunk(el)?);
                            }
                            combine_traversable(&forced, &kind, head.as_deref())?
                        };
                        Ok(Control::ApplyVal { val, tail })
                    }
                }
            }
            (names::FOLDABLE_MAP_M_, [_, _]) => {
                let container = args.pop().unwrap();
                let f = args.pop().unwrap();
                let head = self.target_type_hints.last().map(|h| h.head.as_str());
                let mut rem: VecDeque<RuntimeVal> =
                    extract_foldable_elems_with(&container, &self.program.derived_foldables)?
                        .into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::MapM_ {
                        f: f.clone(),
                        rem,
                        kind: None,
                        count: 1,
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: applicative_pure_for_head(RuntimeVal::Unit, head),
                        tail,
                    })
                }
            }
            (names::FOLDABLE_SEQUENCE_, [_]) => {
                let container = args.pop().unwrap();
                let head = self.target_type_hints.last().map(|h| h.head.clone());
                let elems =
                    extract_foldable_elems_with(&container, &self.program.derived_foldables)?;
                let val = if elems.is_empty() {
                    applicative_pure_for_head(RuntimeVal::Unit, head.as_deref())
                } else {
                    let mut forced = Vec::with_capacity(elems.len());
                    for el in elems {
                        forced.push(self.force_single_thunk(el)?);
                    }
                    let remaining = self.order.meter.remaining();
                    combine_foldable_unit(&forced, remaining)?
                };
                Ok(Control::ApplyVal { val, tail })
            }
            (names::FUNCTION_UNTIL, [_, _, _]) => {
                let x = args.pop().unwrap();
                let f = args.pop().unwrap();
                let p = args.pop().unwrap();
                self.kont.push(Frame::StdHo(StdHoState::UntilPred {
                    p: p.clone(),
                    f,
                    cur: x.clone(),
                    tail,
                }));
                self.apply_saturated_ctrl(p, vec![x], false)
            }
            (names::FUNCTION_APPLY, [_, _]) => {
                let x = args.pop().unwrap();
                let f = args.pop().unwrap();
                self.apply_saturated_ctrl(f, vec![x], tail)
            }
            (names::FUNCTION_COMPOSE, [_, _, _]) => {
                let x = args.pop().unwrap();
                let g = args.pop().unwrap();
                let f = args.pop().unwrap();
                self.kont
                    .push(Frame::StdHo(StdHoState::ApplyOuter { outer: f, tail }));
                self.apply_saturated_ctrl(g, vec![x], false)
            }
            (names::FUNCTION_FLIP, [_, _, _]) => {
                let a = args.pop().unwrap();
                let b = args.pop().unwrap();
                let f = args.pop().unwrap();
                self.apply_saturated_ctrl(f, vec![a, b], tail)
            }
            (names::FUNCTION_ON, [_, _, _, _]) => {
                let y = args.pop().unwrap();
                let x = args.pop().unwrap();
                let f = args.pop().unwrap();
                let op = args.pop().unwrap();
                self.kont.push(Frame::StdHo(StdHoState::OnStep1 {
                    op,
                    f: f.clone(),
                    y,
                    tail,
                }));
                self.apply_saturated_ctrl(f, vec![x], false)
            }
            (names::TUPLE_CURRY, [_, _, _]) => {
                let b = args.pop().unwrap();
                let a = args.pop().unwrap();
                let f = args.pop().unwrap();
                self.apply_saturated_ctrl(f, vec![RuntimeVal::Tuple(fields![a, b])], tail)
            }
            (names::TUPLE_UNCURRY, [_, RuntimeVal::Tuple(_)]) => {
                let tup = args.pop().unwrap();
                let f = args.pop().unwrap();
                let RuntimeVal::Tuple(elems) = tup else {
                    unreachable!();
                };
                self.apply_saturated_ctrl(f, elems.into_vec(), tail)
            }
            (names::MAYBE_MAYBE, [_, _, _]) => {
                let m = args.pop().unwrap();
                let f = args.pop().unwrap();
                let def = args.pop().unwrap();
                match m {
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    } if ctor_name == "Nothing" && fields.is_empty() => {
                        Ok(Control::ApplyVal { val: def, tail })
                    }
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Just" && fields.len() == 1 => {
                        let x = fields.pop().unwrap();
                        self.apply_saturated_ctrl(f, vec![x], tail)
                    }
                    _ => Err(Self::err("E02101", "Maybe.maybe expects Maybe")),
                }
            }
            (names::MAYBE_MAP, [_, _]) => {
                let m = args.pop().unwrap();
                let f = args.pop().unwrap();
                match m {
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    } if ctor_name == "Nothing" && fields.is_empty() => Ok(Control::ApplyVal {
                        val: make_nothing(),
                        tail,
                    }),
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Just" && fields.len() == 1 => {
                        let x = fields.pop().unwrap();
                        self.kont.push(Frame::StdHo(StdHoState::WrapJust));
                        self.apply_saturated_ctrl(f, vec![x], false)
                    }
                    _ => Err(Self::err("E02101", "Maybe.map expects Maybe")),
                }
            }
            (names::EITHER_EITHER, [_, _, _]) => {
                let e = args.pop().unwrap();
                let fr = args.pop().unwrap();
                let fl = args.pop().unwrap();
                match e {
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Left" && fields.len() == 1 => {
                        let x = fields.pop().unwrap();
                        self.apply_saturated_ctrl(fl, vec![x], tail)
                    }
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Right" && fields.len() == 1 => {
                        let x = fields.pop().unwrap();
                        self.apply_saturated_ctrl(fr, vec![x], tail)
                    }
                    _ => Err(Self::err("E02101", "Either.either expects Either")),
                }
            }
            (names::LIST_MAP, [_, RuntimeVal::List(_)]) => {
                let xs = pop_list_vec(&mut args);
                let f = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> = xs.into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Map {
                        f: f.clone(),
                        rem,
                        acc: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::STRING_MAP, [_, RuntimeVal::String(_)]) => {
                let Some(RuntimeVal::String(s)) = args.pop() else {
                    unreachable!();
                };
                let f = args.pop().unwrap();
                let mut rem: VecDeque<char> = s.chars().collect();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::StringMap {
                        f: f.clone(),
                        rem,
                        acc: String::with_capacity(s.len()),
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![RuntimeVal::Char(first)], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::String(String::new()),
                        tail,
                    })
                }
            }
            (names::LIST_FOLDL_PRIME, [_, _, RuntimeVal::List(_)]) => {
                let xs = pop_list_vec(&mut args);
                let init = args.pop().unwrap();
                let f = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> = xs.into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Foldl {
                        f: f.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![init, first], false)
                } else {
                    Ok(Control::ApplyVal { val: init, tail })
                }
            }
            (names::LIST_FOLDR, [_, _, RuntimeVal::List(_)]) => {
                let mut rem = pop_list_vec(&mut args);
                let init = args.pop().unwrap();
                let f = args.pop().unwrap();
                if let Some(last) = rem.pop() {
                    self.kont.push(Frame::StdHo(StdHoState::Foldr {
                        f: f.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![last, init], false)
                } else {
                    Ok(Control::ApplyVal { val: init, tail })
                }
            }
            (names::LIST_SELECT, [_, RuntimeVal::List(_)]) => {
                let xs = pop_list_vec(&mut args);
                let p = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> = xs.into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Select {
                        p: p.clone(),
                        cur: first.clone(),
                        rem,
                        acc: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(p, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_CONCAT_MAP, [_, RuntimeVal::List(_)]) => {
                let xs = pop_list_vec(&mut args);
                let f = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> = xs.into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::ConcatMap {
                        f: f.clone(),
                        rem,
                        acc: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_ANY, [_, RuntimeVal::List(_)])
            | (names::STRING_ANY, [_, RuntimeVal::String(_)]) => {
                let mut rem = pop_items(&mut args);
                let p = args.pop().unwrap();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Any {
                        p: p.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(p, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Bool(false),
                        tail,
                    })
                }
            }
            (names::LIST_ALL, [_, RuntimeVal::List(_)])
            | (names::STRING_ALL, [_, RuntimeVal::String(_)]) => {
                let mut rem = pop_items(&mut args);
                let p = args.pop().unwrap();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::All {
                        p: p.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(p, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Bool(true),
                        tail,
                    })
                }
            }
            (names::LIST_FIND, [_, RuntimeVal::List(_)]) => {
                let xs = pop_list_vec(&mut args);
                let p = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> = xs.into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Find {
                        p: p.clone(),
                        cur: first.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(p, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: make_nothing(),
                        tail,
                    })
                }
            }
            (names::LIST_TAKE_WHILE, [_, RuntimeVal::List(_)]) => {
                let xs = pop_list_vec(&mut args);
                let p = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> = xs.into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::TakeWhile {
                        p: p.clone(),
                        cur: first.clone(),
                        rem,
                        acc: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(p, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_DROP_WHILE, [_, RuntimeVal::List(_)]) => {
                let xs = pop_list_vec(&mut args);
                let p = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> = xs.into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::DropWhile {
                        p: p.clone(),
                        cur: first.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(p, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_ZIP_WITH, [_, RuntimeVal::List(_), RuntimeVal::List(_)]) => {
                let ys = pop_list_vec(&mut args);
                let xs = pop_list_vec(&mut args);
                let f = args.pop().unwrap();
                let mut rem_a: VecDeque<RuntimeVal> = xs.into();
                let mut rem_b: VecDeque<RuntimeVal> = ys.into();
                if let (Some(a), Some(b)) = (rem_a.pop_front(), rem_b.pop_front()) {
                    self.kont.push(Frame::StdHo(StdHoState::ZipWith {
                        f: f.clone(),
                        rem_a,
                        rem_b,
                        acc: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![a, b], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_SCANL, [_, _, RuntimeVal::List(_)]) => {
                let xs = pop_list_vec(&mut args);
                let init = args.pop().unwrap();
                let f = args.pop().unwrap();
                let acc = vec![init.clone()];
                let mut rem: VecDeque<RuntimeVal> = xs.into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Scanl {
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![init, first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    })
                }
            }
            (names::LIST_SCANL1, [_, RuntimeVal::List(_)]) => {
                let xs = pop_list_vec(&mut args);
                let f = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> = xs.into();
                if let Some(first) = rem.pop_front() {
                    let acc = vec![first.clone()];
                    if let Some(second) = rem.pop_front() {
                        self.kont.push(Frame::StdHo(StdHoState::Scanl {
                            f: f.clone(),
                            rem,
                            acc,
                            tail,
                        }));
                        self.apply_saturated_ctrl(f, vec![first, second], false)
                    } else {
                        Ok(Control::ApplyVal {
                            val: vec_to_list_val(acc),
                            tail,
                        })
                    }
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_SCANR, [_, _, RuntimeVal::List(_)]) => {
                let mut rem = pop_list_vec(&mut args);
                let init = args.pop().unwrap();
                let f = args.pop().unwrap();
                let acc = vec![init.clone()];
                if let Some(last) = rem.pop() {
                    self.kont.push(Frame::StdHo(StdHoState::Scanr {
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![last, init], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    })
                }
            }
            (names::LIST_SCANR1, [_, RuntimeVal::List(_)]) => {
                let mut rem = pop_list_vec(&mut args);
                let f = args.pop().unwrap();
                if let Some(last) = rem.pop() {
                    let acc = vec![last.clone()];
                    if let Some(prev) = rem.pop() {
                        self.kont.push(Frame::StdHo(StdHoState::Scanr {
                            f: f.clone(),
                            rem,
                            acc,
                            tail,
                        }));
                        self.apply_saturated_ctrl(f, vec![prev, last], false)
                    } else {
                        Ok(Control::ApplyVal {
                            val: vec_to_list_val(acc),
                            tail,
                        })
                    }
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_SPAN | names::LIST_BREAK, [_, RuntimeVal::List(_)]) => {
                let invert = name == "List.break";
                let xs = pop_list_vec(&mut args);
                let p = args.pop().unwrap();
                let mut rem: VecDeque<RuntimeVal> = xs.into();
                if let Some(first) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Span {
                        p: p.clone(),
                        cur: first.clone(),
                        rem,
                        acc: Vec::new(),
                        invert,
                        tail,
                    }));
                    self.apply_saturated_ctrl(p, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Tuple(fields![
                            vec_to_list_val(Vec::new()),
                            vec_to_list_val(Vec::new()),
                        ]),
                        tail,
                    })
                }
            }
            (
                names::LIST_ZIP_WITH3,
                [
                    _,
                    RuntimeVal::List(_),
                    RuntimeVal::List(_),
                    RuntimeVal::List(_),
                ],
            ) => {
                let zs = pop_list_vec(&mut args);
                let ys = pop_list_vec(&mut args);
                let xs = pop_list_vec(&mut args);
                let f = args.pop().unwrap();
                let mut rem_a: VecDeque<RuntimeVal> = xs.into();
                let mut rem_b: VecDeque<RuntimeVal> = ys.into();
                let mut rem_c: VecDeque<RuntimeVal> = zs.into();
                if let (Some(a), Some(b), Some(c)) =
                    (rem_a.pop_front(), rem_b.pop_front(), rem_c.pop_front())
                {
                    self.kont.push(Frame::StdHo(StdHoState::ZipWith3 {
                        f: f.clone(),
                        rem_a,
                        rem_b,
                        rem_c,
                        acc: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![a, b, c], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::ST_RUN_ST, [_]) | (names::MUT_RUN_MUT, [_]) => {
                let f = args.pop().unwrap();
                self.apply_saturated_ctrl(f, vec![RuntimeVal::Unit], tail)
            }
            (names::MAP_MAP, [_, _]) => {
                let m = args.pop().unwrap();
                let f = args.pop().unwrap();
                let mut rem: VecDeque<(RuntimeVal, RuntimeVal)> = unpack_map_entries(&m)?.into();
                if let Some((k, v)) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::MapMap {
                        f: f.clone(),
                        cur_k: k,
                        rem,
                        acc: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(f, vec![v], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: pack_map_entries(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_SORT_BY, [_, RuntimeVal::List(_)]) => {
                let mut xs = pop_list_vec(&mut args);
                let cmp = args.pop().unwrap();
                xs = merge_sort(xs, &mut |a, b| {
                    let val =
                        self.eval_demanded_subcall(cmp.clone(), vec![a.clone(), b.clone()])?;
                    let order = to_numeric(&val).and_then(|n| n.widen_to_int());
                    let Some(order) = order else {
                        return Err(Self::err(
                            "E02101",
                            "List.sortBy comparator must return Int",
                        ));
                    };
                    Ok(if order.is_neg() {
                        Ordering::Less
                    } else if order.is_zero() {
                        Ordering::Equal
                    } else {
                        Ordering::Greater
                    })
                })?;
                Ok(Control::ApplyVal {
                    val: vec_to_list_val(xs),
                    tail,
                })
            }
            (names::EFFECT_RUN_READER, [r_val, thunk]) => {
                let r = r_val.clone();
                let f = thunk.clone();
                self.kont.push(Frame::StdEffectHandler {
                    kind: StdEffectKind::Reader { val: r },
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                self.apply_saturated_ctrl(f, vec![RuntimeVal::Unit], false)
            }
            (names::EFFECT_ASKS, [f]) => {
                let func = f.clone();
                self.kont
                    .push(Frame::StdHo(StdHoState::ReaderAsks { f: func, tail }));
                self.dispatch_perform(Some("Reader"), "ask", vec![RuntimeVal::Unit], false)
            }
            (names::EFFECT_LOCAL, [f, thunk]) => {
                let func = f.clone();
                let thk = thunk.clone();
                self.kont
                    .push(Frame::StdHo(StdHoState::ReaderLocal { thunk: thk, tail }));
                self.kont.push(Frame::StdHo(StdHoState::ApplyOuter {
                    outer: func,
                    tail: false,
                }));
                self.dispatch_perform(Some("Reader"), "ask", vec![RuntimeVal::Unit], false)
            }
            (names::EFFECT_RUN_STATE, [s_val, thunk]) => {
                let s = s_val.clone();
                let f = thunk.clone();
                self.kont.push(Frame::StdEffectHandler {
                    kind: StdEffectKind::State {
                        val: s,
                        mode: StateHandlerMode::Run,
                    },
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                self.apply_saturated_ctrl(f, vec![RuntimeVal::Unit], false)
            }
            (names::EFFECT_EVAL_STATE, [s_val, thunk]) => {
                let s = s_val.clone();
                let f = thunk.clone();
                self.kont.push(Frame::StdEffectHandler {
                    kind: StdEffectKind::State {
                        val: s,
                        mode: StateHandlerMode::Eval,
                    },
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                self.apply_saturated_ctrl(f, vec![RuntimeVal::Unit], false)
            }
            (names::EFFECT_EXEC_STATE, [s_val, thunk]) => {
                let s = s_val.clone();
                let f = thunk.clone();
                self.kont.push(Frame::StdEffectHandler {
                    kind: StdEffectKind::State {
                        val: s,
                        mode: StateHandlerMode::Exec,
                    },
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                self.apply_saturated_ctrl(f, vec![RuntimeVal::Unit], false)
            }
            (names::EFFECT_GETS, [f]) => {
                let func = f.clone();
                self.kont
                    .push(Frame::StdHo(StdHoState::StateGets { f: func, tail }));
                self.dispatch_perform(Some("State"), "get", vec![RuntimeVal::Unit], false)
            }
            (names::EFFECT_MODIFY, [f]) => {
                let func = f.clone();
                self.kont
                    .push(Frame::StdHo(StdHoState::StateModifyApply { f: func, tail }));
                self.dispatch_perform(Some("State"), "get", vec![RuntimeVal::Unit], false)
            }
            (_, [thunk])
                if name == "Effect.runWriter"
                    || name.starts_with("Effect.runWriter::")
                    || name == "Effect.execWriter"
                    || name.starts_with("Effect.execWriter::")
                    || name == "Effect.listen"
                    || name.starts_with("Effect.listen::") =>
            {
                let mode = if name.starts_with("Effect.execWriter") {
                    WriterHandlerMode::Exec
                } else if name.starts_with("Effect.listen") {
                    WriterHandlerMode::Listen
                } else {
                    WriterHandlerMode::Run
                };
                let mempty_fallback = if let Some((_, head)) = name.split_once("::") {
                    mempty_for_head_name(head)
                } else {
                    let hint = self.target_type_hints.last().map(|h| &h.ty);
                    mempty_for_writer(hint, mode != WriterHandlerMode::Exec)
                };
                let f = thunk.clone();
                self.kont.push(Frame::StdEffectHandler {
                    kind: StdEffectKind::Writer {
                        acc: None,
                        mempty_fallback,
                        mode,
                        joined: self.order.planned.as_ref().map(|(planned, _)| *planned),
                    },
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                self.apply_saturated_ctrl(f, vec![RuntimeVal::Unit], false)
            }
            (names::BUILTIN_TOLD | names::BUILTIN_TOLD_AGAIN, [thunk]) => {
                let mode = if name == "builtin.told" {
                    WriterHandlerMode::Told
                } else {
                    WriterHandlerMode::ToldAgain
                };
                self.kont.push(Frame::StdEffectHandler {
                    kind: StdEffectKind::Writer {
                        acc: None,
                        mempty_fallback: vec_to_list_val(Vec::new()),
                        mode,
                        joined: None,
                    },
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                self.apply_saturated_ctrl(thunk.clone(), vec![RuntimeVal::Unit], false)
            }
            (names::EFFECT_RUN_EXCEPT, [thunk]) => {
                let f = thunk.clone();
                self.kont.push(Frame::StdEffectHandler {
                    kind: StdEffectKind::ExceptRun,
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                self.apply_saturated_ctrl(f, vec![RuntimeVal::Unit], false)
            }
            (names::EFFECT_CATCH_ERROR, [thunk, handler]) => {
                let f = thunk.clone();
                let h = handler.clone();
                self.kont.push(Frame::StdEffectHandler {
                    kind: StdEffectKind::ExceptCatch { handler: h },
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                self.apply_saturated_ctrl(f, vec![RuntimeVal::Unit], false)
            }
            (names::EFFECT_RETHROW_EITHER, [either_val]) => match either_val {
                RuntimeVal::Data {
                    ctor_name, fields, ..
                } if ctor_name == "Left" && fields.len() == 1 => self.dispatch_perform(
                    Some("Except"),
                    "throwError",
                    vec![fields[0].clone()],
                    tail,
                ),
                RuntimeVal::Data {
                    ctor_name, fields, ..
                } if ctor_name == "Right" && fields.len() == 1 => Ok(Control::ApplyVal {
                    val: fields[0].clone(),
                    tail,
                }),
                _ => Err(Self::err("E02101", "Effect.rethrowEither expects Either")),
            },
            (names::FUNCTOR_VOID, [fa]) => {
                let c_unit = RuntimeVal::BuiltinFn {
                    name: Name::of(&"Function.const"),
                    arity: 2,
                    args: fields![RuntimeVal::Unit],
                };
                self.eval_builtin_fn_control("Functor.fmap", vec![c_unit, fa.clone()], tail)
            }
            (names::FUNCTOR_REPLACE, [a, fb]) => {
                let c_a = RuntimeVal::BuiltinFn {
                    name: Name::of(&"Function.const"),
                    arity: 2,
                    args: fields![a.clone()],
                };
                self.eval_builtin_fn_control("Functor.fmap", vec![c_a, fb.clone()], tail)
            }
            (names::APPLICATIVE_WHEN, [RuntimeVal::Bool(cond), act]) => {
                if *cond {
                    Ok(Control::ApplyVal {
                        val: act.clone(),
                        tail,
                    })
                } else {
                    let head = runtime_val_type_name(act)
                        .or_else(|| self.target_type_hints.last().map(|h| h.head.as_str()));
                    Ok(Control::ApplyVal {
                        val: applicative_pure_for_head(RuntimeVal::Unit, head),
                        tail,
                    })
                }
            }
            (names::APPLICATIVE_UNLESS, [RuntimeVal::Bool(cond), act]) => {
                if !*cond {
                    Ok(Control::ApplyVal {
                        val: act.clone(),
                        tail,
                    })
                } else {
                    let head = runtime_val_type_name(act)
                        .or_else(|| self.target_type_hints.last().map(|h| h.head.as_str()));
                    Ok(Control::ApplyVal {
                        val: applicative_pure_for_head(RuntimeVal::Unit, head),
                        tail,
                    })
                }
            }
            (names::MONAD_JOIN, [mma]) => {
                let id_fn = RuntimeVal::BuiltinFn {
                    name: Name::of(&"Function.id"),
                    arity: 1,
                    args: Fields::default(),
                };
                self.eval_builtin_fn_control("Monad.bind", vec![mma.clone(), id_fn], tail)
            }
            (names::MONAD_BIND_FLIP, [f, ma]) => {
                self.eval_builtin_fn_control("Monad.bind", vec![ma.clone(), f.clone()], tail)
            }
            (names::MONAD_KLEISLI, [f, g, x]) => {
                let g_cl = g.clone();
                let f_cl = f.clone();
                let x_cl = x.clone();
                self.kont
                    .push(Frame::StdHo(StdHoState::MonadKleisli { g: g_cl, tail }));
                self.apply_saturated_ctrl(f_cl, vec![x_cl], false)
            }
            (_, [p, RuntimeVal::List(c)])
                if name == "Monad.filterM" || name.starts_with("Monad.filterM::") =>
            {
                let monad_head = name
                    .split_once("::")
                    .map(|(_, h)| h.to_string())
                    .or_else(|| self.target_type_hints.last().map(|h| h.head.clone()));
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                if let Some(first) = rem.pop_front() {
                    let p_cl = p.clone();
                    self.kont.push(Frame::StdHo(StdHoState::FilterMStep {
                        p: p_cl.clone(),
                        cur: first.clone(),
                        rem,
                        acc: Vec::new(),
                        monad_head,
                        tail,
                    }));
                    self.apply_saturated_ctrl(p_cl, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: applicative_pure_for_head(
                            vec_to_list_val(Vec::new()),
                            monad_head.as_deref(),
                        ),
                        tail,
                    })
                }
            }
            (_, [f, acc, RuntimeVal::List(c)])
                if name == "Monad.foldM" || name.starts_with("Monad.foldM::") =>
            {
                let monad_head = name
                    .split_once("::")
                    .map(|(_, h)| h.to_string())
                    .or_else(|| self.target_type_hints.last().map(|h| h.head.clone()));
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                if let Some(first) = rem.pop_front() {
                    let f_cl = f.clone();
                    let acc_cl = acc.clone();
                    self.kont.push(Frame::StdHo(StdHoState::FoldMStep {
                        f: f_cl.clone(),
                        rem,
                        monad_head,
                        tail,
                    }));
                    self.apply_saturated_ctrl(f_cl, vec![acc_cl, first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: applicative_pure_for_head(acc.clone(), monad_head.as_deref()),
                        tail,
                    })
                }
            }
            (names::MONAD_REPLICATE_M, [n, ma]) => {
                let count = runtime_int_to_length(n)?;
                if count == 0 {
                    let head = runtime_val_type_name(ma)
                        .or_else(|| self.target_type_hints.last().map(|h| h.head.as_str()));
                    return Ok(Control::ApplyVal {
                        val: applicative_pure_for_head(vec_to_list_val(Vec::new()), head),
                        tail,
                    });
                }
                let list_of_ma = vec_to_list_val(vec![ma.clone(); count]);
                self.eval_builtin_fn_control("Traversable.sequence", vec![list_of_ma], tail)
            }
            (names::MONAD_FOR_M, [ta, f]) | (names::TRAVERSABLE_FOR, [ta, f]) => self
                .eval_builtin_fn_control("Traversable.traverse", vec![f.clone(), ta.clone()], tail),
            (names::FOLDABLE_TRAVERSE_, [f, ta]) => {
                self.eval_builtin_fn_control("Foldable.mapM_", vec![f.clone(), ta.clone()], tail)
            }
            (names::FOLDABLE_FOR_, [ta, f]) => {
                self.eval_builtin_fn_control("Foldable.mapM_", vec![f.clone(), ta.clone()], tail)
            }
            (names::FOLDABLE_SEQUENCE_A_, [tfa]) => {
                self.eval_builtin_fn_control("Foldable.sequence_", vec![tfa.clone()], tail)
            }
            (names::ORD_COMPARING, [f, x, y]) => {
                let func = f.clone();
                let x_cl = x.clone();
                let y_cl = y.clone();
                self.kont.push(Frame::StdHo(StdHoState::ComparingStep1 {
                    f: func.clone(),
                    y: y_cl,
                    tail,
                }));
                self.apply_saturated_ctrl(func, vec![x_cl], false)
            }
            (names::LIST_PARTITION, [p, RuntimeVal::List(c)]) => {
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                if let Some(first) = rem.pop_front() {
                    let pred = p.clone();
                    self.kont.push(Frame::StdHo(StdHoState::Partition {
                        p: pred.clone(),
                        cur: first.clone(),
                        rem,
                        trues: Vec::new(),
                        falses: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(pred, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Tuple(fields![
                            vec_to_list_val(Vec::new()),
                            vec_to_list_val(Vec::new()),
                        ]),
                        tail,
                    })
                }
            }
            (names::LIST_GROUP_BY, [eq, RuntimeVal::List(c)]) => {
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                let Some(first) = rem.pop_front() else {
                    return Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    });
                };
                if let Some(second) = rem.pop_front() {
                    let eq_fn = eq.clone();
                    self.kont.push(Frame::StdHo(StdHoState::GroupBy {
                        eq: eq_fn.clone(),
                        cur: second.clone(),
                        rem,
                        cur_group: vec![first.clone()],
                        groups: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(eq_fn, vec![first, second], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(vec![vec_to_list_val(vec![first])]),
                        tail,
                    })
                }
            }
            (names::LIST_NUB_BY, [eq, RuntimeVal::List(c)]) => {
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                let Some(first) = rem.pop_front() else {
                    return Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    });
                };
                let acc = vec![first.clone()];
                if let Some(second) = rem.pop_front() {
                    let eq_fn = eq.clone();
                    self.kont.push(Frame::StdHo(StdHoState::NubBy {
                        eq: eq_fn.clone(),
                        cur: second.clone(),
                        check_idx: 0,
                        rem,
                        acc,
                        tail,
                    }));
                    self.apply_saturated_ctrl(eq_fn, vec![first, second], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    })
                }
            }
            (names::LIST_DELETE_BY, [eq, target, RuntimeVal::List(c)]) => {
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                if let Some(first) = rem.pop_front() {
                    let eq_fn = eq.clone();
                    let t_cl = target.clone();
                    self.kont.push(Frame::StdHo(StdHoState::DeleteBy {
                        eq: eq_fn.clone(),
                        target: t_cl.clone(),
                        cur: first.clone(),
                        rem,
                        prefix: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(eq_fn, vec![t_cl, first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_UNION_BY, [eq, RuntimeVal::List(cx), RuntimeVal::List(cy)]) => {
                let xs = list_cell_to_vec(cx);
                let mut rem_y: VecDeque<RuntimeVal> = list_cell_to_vec(cy).into();
                let Some(first_y) = rem_y.pop_front() else {
                    return Ok(Control::ApplyVal {
                        val: vec_to_list_val(xs),
                        tail,
                    });
                };
                let ys_nub = vec![first_y.clone()];
                if let Some(second_y) = rem_y.pop_front() {
                    let eq_fn = eq.clone();
                    self.kont.push(Frame::StdHo(StdHoState::UnionByNub {
                        eq: eq_fn.clone(),
                        xs,
                        cur: second_y.clone(),
                        check_idx: 0,
                        rem: rem_y,
                        ys_nub,
                        tail,
                    }));
                    self.apply_saturated_ctrl(eq_fn, vec![first_y, second_y], false)
                } else if xs.is_empty() {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(ys_nub),
                        tail,
                    })
                } else {
                    let eq_fn = eq.clone();
                    let cur_x = xs[0].clone();
                    self.kont.push(Frame::StdHo(StdHoState::UnionByFilter {
                        eq: eq_fn.clone(),
                        xs,
                        cur_y: first_y.clone(),
                        x_idx: 0,
                        rem_y: VecDeque::new(),
                        kept_y: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(eq_fn, vec![cur_x, first_y], false)
                }
            }
            (names::LIST_INTERSECT_BY, [eq, RuntimeVal::List(cx), RuntimeVal::List(cy)]) => {
                let ys = list_cell_to_vec(cy);
                let mut rem_x: VecDeque<RuntimeVal> = list_cell_to_vec(cx).into();
                if ys.is_empty() || rem_x.is_empty() {
                    return Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    });
                }
                let first_x = rem_x.pop_front().unwrap();
                let eq_fn = eq.clone();
                let first_y = ys[0].clone();
                self.kont.push(Frame::StdHo(StdHoState::IntersectBy {
                    eq: eq_fn.clone(),
                    ys,
                    cur_x: first_x.clone(),
                    y_idx: 0,
                    rem_x,
                    acc: Vec::new(),
                    tail,
                }));
                self.apply_saturated_ctrl(eq_fn, vec![first_x, first_y], false)
            }
            (names::LIST_INSERT_BY, [cmp, elem, RuntimeVal::List(c)]) => {
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                if let Some(first) = rem.pop_front() {
                    let cmp_fn = cmp.clone();
                    let el = elem.clone();
                    self.kont.push(Frame::StdHo(StdHoState::InsertBy {
                        cmp: cmp_fn.clone(),
                        elem: el.clone(),
                        cur: first.clone(),
                        rem,
                        prefix: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(cmp_fn, vec![el, first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(vec![elem.clone()]),
                        tail,
                    })
                }
            }
            (names::LIST_SORT_ON, [f, RuntimeVal::List(c)]) => {
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                if let Some(first) = rem.pop_front() {
                    let func = f.clone();
                    self.kont.push(Frame::StdHo(StdHoState::SortOn {
                        f: func.clone(),
                        cur: first.clone(),
                        rem,
                        pairs: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(func, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_FIND_INDEX, [p, RuntimeVal::List(c)]) => {
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                if let Some(first) = rem.pop_front() {
                    let pred = p.clone();
                    self.kont.push(Frame::StdHo(StdHoState::FindIndex {
                        p: pred.clone(),
                        idx: 0,
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(pred, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: make_nothing(),
                        tail,
                    })
                }
            }
            (names::LIST_FIND_INDICES, [p, RuntimeVal::List(c)]) => {
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                if let Some(first) = rem.pop_front() {
                    let pred = p.clone();
                    self.kont.push(Frame::StdHo(StdHoState::FindIndices {
                        p: pred.clone(),
                        idx: 0,
                        rem,
                        acc: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(pred, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::LIST_MINIMUM_BY, [cmp, RuntimeVal::List(c)])
            | (names::LIST_MAXIMUM_BY, [cmp, RuntimeVal::List(c)]) => {
                let find_max = name == "List.maximumBy";
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                let Some(best) = rem.pop_front() else {
                    return Ok(Control::ApplyVal {
                        val: make_nothing(),
                        tail,
                    });
                };
                if let Some(second) = rem.pop_front() {
                    let cmp_fn = cmp.clone();
                    self.kont.push(Frame::StdHo(StdHoState::ExtremumBy {
                        cmp: cmp_fn.clone(),
                        best: best.clone(),
                        cur: second.clone(),
                        rem,
                        find_max,
                        tail,
                    }));
                    self.apply_saturated_ctrl(cmp_fn, vec![best, second], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: make_just(best),
                        tail,
                    })
                }
            }
            (names::LIST_UNFOLDR, [f, seed]) => {
                let func = f.clone();
                let sd = seed.clone();
                self.kont.push(Frame::StdHo(StdHoState::Unfoldr {
                    f: func.clone(),
                    acc: Vec::new(),
                    tail,
                }));
                self.apply_saturated_ctrl(func, vec![sd], false)
            }
            (names::LIST_ITERATE_N, [n_val, f, x]) => {
                let n = expect_int(n_val)?;
                if n <= BigInt::zero() {
                    return Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    });
                }
                let remaining = self.order.meter.remaining();
                let Some(count_u64) = n.magnitude().to_u64() else {
                    return Err(Self::err(
                        "E04100",
                        "List.iterateN count exceeds evaluation step limit",
                    ));
                };
                if count_u64 > remaining {
                    return Err(Self::err(
                        "E04100",
                        "List.iterateN count exceeds evaluation step limit",
                    ));
                }
                let count = count_u64 as usize;
                let acc = vec![x.clone()];
                if count == 1 {
                    return Ok(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    });
                }
                let func = f.clone();
                let cur = x.clone();
                self.kont.push(Frame::StdHo(StdHoState::IterateN {
                    f: func.clone(),
                    rem_count: count - 1,
                    acc,
                    tail,
                }));
                self.apply_saturated_ctrl(func, vec![cur], false)
            }
            (names::LIST_MAP_MAYBE, [f, RuntimeVal::List(c)]) => {
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(c).into();
                if let Some(first) = rem.pop_front() {
                    let func = f.clone();
                    self.kont.push(Frame::StdHo(StdHoState::MapMaybe {
                        f: func.clone(),
                        rem,
                        acc: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(func, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    })
                }
            }
            (names::NON_EMPTY_MAP, [f, ne]) => {
                let elems = unpack_non_empty(ne)?;
                let mut rem: VecDeque<RuntimeVal> = elems.into();
                let head = rem.pop_front().unwrap();
                let func = f.clone();
                self.kont.push(Frame::StdHo(StdHoState::WrapNonEmptyHead {
                    f: func.clone(),
                    tail_list: vec_to_list_val(rem.into()),
                    tail,
                }));
                self.apply_saturated_ctrl(func, vec![head], false)
            }
            (names::NON_EMPTY_FOLDL1, [f, ne]) => {
                let elems = unpack_non_empty(ne)?;
                let mut rem: VecDeque<RuntimeVal> = elems.into();
                let head = rem.pop_front().unwrap();
                if let Some(second) = rem.pop_front() {
                    let func = f.clone();
                    self.kont.push(Frame::StdHo(StdHoState::Foldl {
                        f: func.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(func, vec![head, second], false)
                } else {
                    Ok(Control::ApplyVal { val: head, tail })
                }
            }
            (names::NON_EMPTY_FOLDR1, [f, ne]) => {
                let mut elems = unpack_non_empty(ne)?;
                let init = elems.pop().unwrap();
                if let Some(prev) = elems.pop() {
                    let func = f.clone();
                    self.kont.push(Frame::StdHo(StdHoState::Foldr {
                        f: func.clone(),
                        rem: elems,
                        tail,
                    }));
                    self.apply_saturated_ctrl(func, vec![prev, init], false)
                } else {
                    Ok(Control::ApplyVal { val: init, tail })
                }
            }
            (names::VEC_MAP, [f, vec_val]) => {
                let mut rem: VecDeque<RuntimeVal> = unpack_vec_elems(vec_val)?.into();
                if let Some(first) = rem.pop_front() {
                    let func = f.clone();
                    self.kont.push(Frame::StdHo(StdHoState::VecMap {
                        f: func.clone(),
                        rem,
                        acc: Vec::new(),
                        tail,
                    }));
                    self.apply_saturated_ctrl(func, vec![first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: pack_vec_elems(Vec::new()),
                        tail,
                    })
                }
            }
            (names::VEC_FOLDL, [f, init, vec_val]) => {
                let mut rem: VecDeque<RuntimeVal> = unpack_vec_elems(vec_val)?.into();
                if let Some(first) = rem.pop_front() {
                    let func = f.clone();
                    let acc = init.clone();
                    self.kont.push(Frame::StdHo(StdHoState::Foldl {
                        f: func.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(func, vec![acc, first], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: init.clone(),
                        tail,
                    })
                }
            }
            (names::VEC_FOLDR, [f, init, vec_val]) => {
                let mut rem = unpack_vec_elems(vec_val)?;
                if let Some(last) = rem.pop() {
                    let func = f.clone();
                    let acc = init.clone();
                    self.kont.push(Frame::StdHo(StdHoState::Foldr {
                        f: func.clone(),
                        rem,
                        tail,
                    }));
                    self.apply_saturated_ctrl(func, vec![last, acc], false)
                } else {
                    Ok(Control::ApplyVal {
                        val: init.clone(),
                        tail,
                    })
                }
            }
            (names::VEC_WITH_REPLICATE, [n_val, elem, cb]) => {
                let n = expect_int(n_val)?;
                if n.is_neg() {
                    return Ok(Control::ApplyVal {
                        val: make_nothing(),
                        tail,
                    });
                }
                let remaining = self.order.meter.remaining();
                let Some(count_u64) = n.magnitude().to_u64() else {
                    return Err(Self::err(
                        "E04100",
                        "Vec.withReplicate length exceeds evaluation step limit",
                    ));
                };
                if count_u64 > remaining {
                    return Err(Self::err(
                        "E04100",
                        "Vec.withReplicate length exceeds evaluation step limit",
                    ));
                }
                let v = pack_vec_elems(vec![elem.clone(); count_u64 as usize]);
                let cb_fn = cb.clone();
                self.kont
                    .push(Frame::StdHo(StdHoState::WrapJustTail { tail }));
                self.apply_saturated_ctrl(cb_fn, vec![v], false)
            }
            (names::EITHER_MAP_LEFT, [f, either_val]) => match either_val {
                RuntimeVal::Data {
                    ctor_name, fields, ..
                } if ctor_name == "Left" && fields.len() == 1 => {
                    let func = f.clone();
                    let x = fields[0].clone();
                    self.kont
                        .push(Frame::StdHo(StdHoState::EitherMapLeft { tail }));
                    self.apply_saturated_ctrl(func, vec![x], false)
                }
                RuntimeVal::Data {
                    ctor_name, fields, ..
                } if ctor_name == "Right" && fields.len() == 1 => Ok(Control::ApplyVal {
                    val: either_val.clone(),
                    tail,
                }),
                _ => Err(Self::err("E02101", "Either.mapLeft expects Either")),
            },
            (names::EITHER_FROM_LEFT_WITH, [f, either_val]) => match either_val {
                RuntimeVal::Data {
                    ctor_name, fields, ..
                } if ctor_name == "Left" && fields.len() == 1 => Ok(Control::ApplyVal {
                    val: fields[0].clone(),
                    tail,
                }),
                RuntimeVal::Data {
                    ctor_name, fields, ..
                } if ctor_name == "Right" && fields.len() == 1 => {
                    self.apply_saturated_ctrl(f.clone(), vec![fields[0].clone()], tail)
                }
                _ => Err(Self::err("E02101", "Either.fromLeftWith expects Either")),
            },
            (names::EITHER_FROM_RIGHT_WITH, [f, either_val]) => match either_val {
                RuntimeVal::Data {
                    ctor_name, fields, ..
                } if ctor_name == "Right" && fields.len() == 1 => Ok(Control::ApplyVal {
                    val: fields[0].clone(),
                    tail,
                }),
                RuntimeVal::Data {
                    ctor_name, fields, ..
                } if ctor_name == "Left" && fields.len() == 1 => {
                    self.apply_saturated_ctrl(f.clone(), vec![fields[0].clone()], tail)
                }
                _ => Err(Self::err("E02101", "Either.fromRightWith expects Either")),
            },
            (names::VOID_VACUOUS, [fv]) => {
                let abs = RuntimeVal::BuiltinFn {
                    name: Name::of(&"Void.absurd"),
                    arity: 1,
                    args: Fields::default(),
                };
                self.eval_builtin_fn_control("Functor.fmap", vec![abs, fv.clone()], tail)
            }
            (names::FUNCTION_PIPE, [x, f]) => {
                self.apply_saturated_ctrl(f.clone(), vec![x.clone()], tail)
            }
            (names::FUNCTION_FIX, [f, x]) => {
                let fix_f = RuntimeVal::BuiltinFn {
                    name: Name::of(&"Function.fix"),
                    arity: 2,
                    args: fields![f.clone()],
                };
                self.apply_saturated_ctrl(f.clone(), vec![fix_f, x.clone()], tail)
            }
            (names::FUNCTION_BRACKET, [acquire, release, use_fn]) => {
                let acq = acquire.clone();
                let rel = release.clone();
                let usef = use_fn.clone();
                self.kont.push(Frame::StdHo(StdHoState::BracketUse {
                    release: rel,
                    use_fn: usef,
                    mode: BracketMode::Plain,
                    tail,
                }));
                self.apply_saturated_ctrl(acq, vec![RuntimeVal::Unit], false)
            }
            (names::FUNCTION_BRACKET_EITHER, [acquire, release, use_fn]) => {
                let acq = acquire.clone();
                let rel = release.clone();
                let usef = use_fn.clone();
                self.kont.push(Frame::StdHo(StdHoState::BracketUse {
                    release: rel,
                    use_fn: usef,
                    mode: BracketMode::Either,
                    tail,
                }));
                self.apply_saturated_ctrl(acq, vec![RuntimeVal::Unit], false)
            }
            (names::FUNCTION_BRACKET_EXCEPT, [acquire, release, use_fn]) => {
                let acq = acquire.clone();
                let rel = release.clone();
                let usef = use_fn.clone();
                self.kont.push(Frame::StdHo(StdHoState::BracketUse {
                    release: rel,
                    use_fn: usef,
                    mode: BracketMode::Except,
                    tail,
                }));
                self.apply_saturated_ctrl(acq, vec![RuntimeVal::Unit], false)
            }
            (names::FUNCTION_WITH_LINEAR, [acquire, release, use_fn]) => {
                let acq = acquire.clone();
                let rel = release.clone();
                let usef = use_fn.clone();
                self.kont.push(Frame::StdHo(StdHoState::WithLinearUse {
                    release: rel,
                    use_fn: usef,
                    either: false,
                    tail,
                }));
                self.apply_saturated_ctrl(acq, vec![RuntimeVal::Unit], false)
            }
            (names::FUNCTION_WITH_LINEAR_EITHER, [acquire, release, use_fn]) => {
                let acq = acquire.clone();
                let rel = release.clone();
                let usef = use_fn.clone();
                self.kont.push(Frame::StdHo(StdHoState::WithLinearUse {
                    release: rel,
                    use_fn: usef,
                    either: true,
                    tail,
                }));
                self.apply_saturated_ctrl(acq, vec![RuntimeVal::Unit], false)
            }
            _ if name.starts_with("Test.") => self.eval_test_builtin_control(name, args, tail),
            _ => {
                let res = self.eval_builtin_fn(name, &args)?;
                Ok(Control::ApplyVal { val: res, tail })
            }
        }
    }

    /// Continues a builtin with the thunk that a function gave it. Forces the thunk unless the
    /// builtin only keeps it (Emet ADR 0134).
    fn step_std_ho_with_thunk(
        &mut self,
        state: StdHoState,
        thunk: RuntimeVal,
    ) -> EvalRes<StepResult> {
        if state.keeps_result() {
            let kont_len = self.kont.len();
            let res = self.step_std_ho(state.clone(), thunk.clone());
            if !is_type_error(&res) {
                return res;
            }
            self.kont.truncate(kont_len);
        }
        self.kont.push(Frame::StdHo(state));
        Ok(StepResult::Next(self.force_or_continue(thunk, false)?))
    }

    fn step_std_ho(&mut self, state: StdHoState, val: RuntimeVal) -> EvalRes<StepResult> {
        match state {
            StdHoState::Typeclassopedia { next, tail } => {
                self.step_typeclassopedia(*next, val, tail)
            }
            StdHoState::ApplyOuter { outer, tail } => Ok(StepResult::Next(
                self.apply_saturated_ctrl(outer, vec![val], tail)?,
            )),
            StdHoState::OnStep1 { op, f, y, tail } => {
                self.kont
                    .push(Frame::StdHo(StdHoState::OnStep2 { op, fx: val, tail }));
                Ok(StepResult::Next(self.apply_saturated_ctrl(
                    f,
                    vec![y],
                    false,
                )?))
            }
            StdHoState::OnStep2 { op, fx, tail } => Ok(StepResult::Next(
                self.apply_saturated_ctrl(op, vec![fx, val], tail)?,
            )),
            StdHoState::WrapJust => Ok(StepResult::Next(Control::ApplyVal {
                val: make_just(val),
                tail: false,
            })),
            StdHoState::WrapJustTail { tail } => Ok(StepResult::Next(Control::ApplyVal {
                val: make_just(val),
                tail,
            })),
            StdHoState::WrapRightTail { tail } => Ok(StepResult::Next(Control::ApplyVal {
                val: RuntimeVal::Data {
                    type_name: Name::of(&"Either"),
                    ctor_name: Name::of(&"Right"),
                    type_module: None,
                    fields: fields![val],
                    field_names: None,
                    test_registration: None,
                },
                tail,
            })),
            StdHoState::WrapDerivedDataTail {
                type_name,
                ctor_name,
                type_module,
                mut prefix,
                field_names,
                tail,
            } => {
                prefix.push(val);
                Ok(StepResult::Next(Control::ApplyVal {
                    val: RuntimeVal::Data {
                        type_name,
                        ctor_name,
                        type_module,
                        fields: prefix.into(),
                        field_names,
                        test_registration: None,
                    },
                    tail,
                }))
            }
            StdHoState::WrapNonEmptyHead { f, tail_list, tail } => {
                let RuntimeVal::List(cell) = tail_list else {
                    return Err(Self::err("E02101", "corrupt NonEmpty tail"));
                };
                let mut rem: VecDeque<RuntimeVal> = list_cell_to_vec(&cell).into();
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::MapIntoNonEmpty {
                        head: val,
                        f: f.clone(),
                        rem,
                        acc: Vec::new(),
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name: Name::of(&"NonEmpty"),
                            ctor_name: Name::of(&"NonEmpty"),
                            type_module: None,
                            fields: fields![val, vec_to_list_val(Vec::new())],
                            field_names: None,
                            test_registration: None,
                        },
                        tail,
                    }))
                }
            }
            StdHoState::MapIntoNonEmpty {
                head,
                f,
                mut rem,
                mut acc,
                tail,
            } => {
                acc.push(val);
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::MapIntoNonEmpty {
                        head,
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Data {
                            type_name: Name::of(&"NonEmpty"),
                            ctor_name: Name::of(&"NonEmpty"),
                            type_module: None,
                            fields: fields![head, vec_to_list_val(acc)],
                            field_names: None,
                            test_registration: None,
                        },
                        tail,
                    }))
                }
            }
            StdHoState::WrapTupleLast { mut prefix, tail } => {
                prefix.push(val);
                Ok(StepResult::Next(Control::ApplyVal {
                    val: RuntimeVal::Tuple(prefix.into()),
                    tail,
                }))
            }
            StdHoState::FoldMap {
                f,
                mut rem,
                acc,
                tail,
            } => {
                let next_acc = match acc {
                    None => val,
                    Some(prev) => semigroup_append_vals(
                        prev,
                        val,
                        &self.joined_order(),
                        &self.program.derived_via,
                    )?,
                };
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::FoldMap {
                        f: f.clone(),
                        rem,
                        acc: Some(next_acc),
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: next_acc,
                        tail,
                    }))
                }
            }
            StdHoState::ListAp {
                mut fs,
                orig_xs,
                mut cur_f,
                mut rem_xs,
                mut acc,
                is_non_empty,
                tail,
            } => {
                acc.push(val);
                if let Some(nx) = rem_xs.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::ListAp {
                        fs,
                        orig_xs,
                        cur_f: cur_f.clone(),
                        rem_xs,
                        acc,
                        is_non_empty,
                        tail,
                    }));
                    return Ok(StepResult::Next(self.apply_saturated_ctrl(
                        cur_f,
                        vec![nx],
                        false,
                    )?));
                }
                while let Some(nf) = fs.pop_front() {
                    let mut nrem: VecDeque<RuntimeVal> = orig_xs.clone().into();
                    if let Some(nx) = nrem.pop_front() {
                        cur_f = nf;
                        self.kont.push(Frame::StdHo(StdHoState::ListAp {
                            fs,
                            orig_xs,
                            cur_f: cur_f.clone(),
                            rem_xs: nrem,
                            acc,
                            is_non_empty,
                            tail,
                        }));
                        return Ok(StepResult::Next(self.apply_saturated_ctrl(
                            cur_f,
                            vec![nx],
                            false,
                        )?));
                    }
                }
                let out = if is_non_empty {
                    pack_non_empty(acc)?
                } else {
                    vec_to_list_val(acc)
                };
                Ok(StepResult::Next(Control::ApplyVal { val: out, tail }))
            }
            StdHoState::ListLiftA2 {
                f,
                mut rem_a,
                orig_b,
                mut cur_a,
                mut rem_b,
                mut acc,
                is_non_empty,
                tail,
            } => {
                acc.push(val);
                if let Some(nb) = rem_b.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::ListLiftA2 {
                        f: f.clone(),
                        rem_a,
                        orig_b,
                        cur_a: cur_a.clone(),
                        rem_b,
                        acc,
                        is_non_empty,
                        tail,
                    }));
                    return Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![cur_a, nb],
                        false,
                    )?));
                }
                while let Some(na) = rem_a.pop_front() {
                    let mut nrem_b: VecDeque<RuntimeVal> = orig_b.clone().into();
                    if let Some(nb) = nrem_b.pop_front() {
                        cur_a = na;
                        self.kont.push(Frame::StdHo(StdHoState::ListLiftA2 {
                            f: f.clone(),
                            rem_a,
                            orig_b,
                            cur_a: cur_a.clone(),
                            rem_b: nrem_b,
                            acc,
                            is_non_empty,
                            tail,
                        }));
                        return Ok(StepResult::Next(self.apply_saturated_ctrl(
                            f,
                            vec![cur_a, nb],
                            false,
                        )?));
                    }
                }
                let out = if is_non_empty {
                    pack_non_empty(acc)?
                } else {
                    vec_to_list_val(acc)
                };
                Ok(StepResult::Next(Control::ApplyVal { val: out, tail }))
            }
            StdHoState::NonEmptyBind {
                f,
                mut rem,
                mut acc,
                tail,
            } => {
                acc.extend(unpack_non_empty(&val)?);
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::NonEmptyBind {
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: pack_non_empty(acc)?,
                        tail,
                    }))
                }
            }
            StdHoState::Traverse {
                f,
                kind,
                mut rem,
                mut acc,
                tail,
            } => {
                acc.push(val);
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Traverse {
                        f: f.clone(),
                        kind,
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    let head = self.target_type_hints.last().map(|h| h.head.as_str());
                    let combined = combine_traversable(&acc, &kind, head)?;
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: combined,
                        tail,
                    }))
                }
            }
            StdHoState::Map {
                f,
                mut rem,
                mut acc,
                tail,
            } => {
                acc.push(val);
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Map {
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::StringMap {
                f,
                mut rem,
                mut acc,
                tail,
            } => {
                let RuntimeVal::Char(ch) = val else {
                    return Err(Self::err("E02101", "String.map callback must return Char"));
                };
                acc.push(ch);
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::StringMap {
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![RuntimeVal::Char(next)],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::String(acc),
                        tail,
                    }))
                }
            }
            StdHoState::Foldl { f, mut rem, tail } => {
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Foldl {
                        f: f.clone(),
                        rem,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![val, next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal { val, tail }))
                }
            }
            StdHoState::Foldr { f, mut rem, tail } => {
                if let Some(next) = rem.pop() {
                    self.kont.push(Frame::StdHo(StdHoState::Foldr {
                        f: f.clone(),
                        rem,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next, val],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal { val, tail }))
                }
            }
            StdHoState::Select {
                p,
                cur,
                mut rem,
                mut acc,
                tail,
            } => {
                if matches!(val, RuntimeVal::Bool(true)) {
                    acc.push(cur);
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Select {
                        p: p.clone(),
                        cur: next.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::ConcatMap {
                f,
                mut rem,
                mut acc,
                tail,
            } => {
                let RuntimeVal::List(cell) = val else {
                    return Err(Self::err(
                        "E02101",
                        "List.concatMap callback must return List",
                    ));
                };
                acc.extend(list_cell_to_vec(&cell));
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::ConcatMap {
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::Any { p, mut rem, tail } => {
                if matches!(val, RuntimeVal::Bool(true)) {
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Bool(true),
                        tail,
                    }));
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Any {
                        p: p.clone(),
                        rem,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Bool(false),
                        tail,
                    }))
                }
            }
            StdHoState::All { p, mut rem, tail } => {
                if matches!(val, RuntimeVal::Bool(false)) {
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Bool(false),
                        tail,
                    }));
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::All {
                        p: p.clone(),
                        rem,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Bool(true),
                        tail,
                    }))
                }
            }
            StdHoState::Find {
                p,
                cur,
                mut rem,
                tail,
            } => {
                if matches!(val, RuntimeVal::Bool(true)) {
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: make_just(cur),
                        tail,
                    }));
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Find {
                        p: p.clone(),
                        cur: next.clone(),
                        rem,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: make_nothing(),
                        tail,
                    }))
                }
            }
            StdHoState::TakeWhile {
                p,
                cur,
                mut rem,
                mut acc,
                tail,
            } => {
                if !matches!(val, RuntimeVal::Bool(true)) {
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }));
                }
                acc.push(cur);
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::TakeWhile {
                        p: p.clone(),
                        cur: next.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::DropWhile {
                p,
                cur,
                mut rem,
                tail,
            } => {
                if !matches!(val, RuntimeVal::Bool(true)) {
                    let mut out = Vec::with_capacity(1 + rem.len());
                    out.push(cur);
                    out.extend(rem);
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(out),
                        tail,
                    }));
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::DropWhile {
                        p: p.clone(),
                        cur: next.clone(),
                        rem,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(Vec::new()),
                        tail,
                    }))
                }
            }
            StdHoState::ZipWith {
                f,
                mut rem_a,
                mut rem_b,
                mut acc,
                tail,
            } => {
                acc.push(val);
                if let (Some(a), Some(b)) = (rem_a.pop_front(), rem_b.pop_front()) {
                    self.kont.push(Frame::StdHo(StdHoState::ZipWith {
                        f: f.clone(),
                        rem_a,
                        rem_b,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![a, b],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::MapMap {
                f,
                cur_k,
                mut rem,
                mut acc,
                tail,
            } => {
                acc.push((cur_k, val));
                if let Some((nk, nv)) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::MapMap {
                        f: f.clone(),
                        cur_k: nk,
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![nv],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: pack_map_entries(acc),
                        tail,
                    }))
                }
            }
            StdHoState::UntilPred { p, f, cur, tail } => match val {
                RuntimeVal::Bool(true) => {
                    Ok(StepResult::Next(Control::ApplyVal { val: cur, tail }))
                }
                RuntimeVal::Bool(false) => {
                    self.kont.push(Frame::StdHo(StdHoState::UntilStep {
                        p,
                        f: f.clone(),
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![cur],
                        false,
                    )?))
                }
                _ => Err(Self::err(
                    "E02101",
                    "Function.until predicate must return Bool",
                )),
            },
            StdHoState::UntilStep { p, f, tail } => {
                self.kont.push(Frame::StdHo(StdHoState::UntilPred {
                    p: p.clone(),
                    f,
                    cur: val.clone(),
                    tail,
                }));
                Ok(StepResult::Next(self.apply_saturated_ctrl(
                    p,
                    vec![val],
                    false,
                )?))
            }
            StdHoState::Scanl {
                f,
                mut rem,
                mut acc,
                tail,
            } => {
                acc.push(val.clone());
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Scanl {
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![val, next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::Scanr {
                f,
                mut rem,
                mut acc,
                tail,
            } => {
                acc.push(val.clone());
                if let Some(next) = rem.pop() {
                    self.kont.push(Frame::StdHo(StdHoState::Scanr {
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next, val],
                        false,
                    )?))
                } else {
                    acc.reverse();
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::Span {
                p,
                cur,
                mut rem,
                mut acc,
                invert,
                tail,
            } => {
                let RuntimeVal::Bool(b) = val else {
                    return Err(Self::err(
                        "E02101",
                        "List.span/break predicate must return Bool",
                    ));
                };
                let keep = if invert { !b } else { b };
                if !keep {
                    let mut rest = Vec::with_capacity(1 + rem.len());
                    rest.push(cur);
                    rest.extend(rem);
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Tuple(fields![
                            vec_to_list_val(acc),
                            vec_to_list_val(rest)
                        ]),
                        tail,
                    }));
                }
                acc.push(cur);
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Span {
                        p: p.clone(),
                        cur: next.clone(),
                        rem,
                        acc,
                        invert,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Tuple(fields![
                            vec_to_list_val(acc),
                            vec_to_list_val(Vec::new()),
                        ]),
                        tail,
                    }))
                }
            }
            StdHoState::ZipWith3 {
                f,
                mut rem_a,
                mut rem_b,
                mut rem_c,
                mut acc,
                tail,
            } => {
                acc.push(val);
                if let (Some(a), Some(b), Some(c)) =
                    (rem_a.pop_front(), rem_b.pop_front(), rem_c.pop_front())
                {
                    self.kont.push(Frame::StdHo(StdHoState::ZipWith3 {
                        f: f.clone(),
                        rem_a,
                        rem_b,
                        rem_c,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![a, b, c],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::MapM_ {
                f,
                mut rem,
                mut kind,
                mut count,
                tail,
            } => {
                let forced = self.force_single_thunk(val)?;
                let remaining = self.order.meter.remaining();
                if let Some(short_circuit) =
                    step_foldable_unit_acc(&mut kind, &mut count, forced, remaining)?
                {
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: short_circuit,
                        tail,
                    }));
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::MapM_ {
                        f: f.clone(),
                        rem,
                        kind,
                        count,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: finish_foldable_unit(kind, count)?,
                        tail,
                    }))
                }
            }
            StdHoState::ReaderAsks { f, tail } => Ok(StepResult::Next(self.apply_saturated_ctrl(
                f,
                vec![val],
                tail,
            )?)),
            StdHoState::ReaderLocal { thunk, tail } => {
                self.kont.push(Frame::StdEffectHandler {
                    kind: StdEffectKind::Reader { val },
                    saved_hint_len: self.target_type_hints.len(),
                    tail,
                });
                Ok(StepResult::Next(self.apply_saturated_ctrl(
                    thunk,
                    vec![RuntimeVal::Unit],
                    false,
                )?))
            }
            StdHoState::StateGets { f, tail } => Ok(StepResult::Next(self.apply_saturated_ctrl(
                f,
                vec![val],
                tail,
            )?)),
            StdHoState::StateModifyApply { f, tail } => {
                self.kont
                    .push(Frame::StdHo(StdHoState::StateModifyPut { tail }));
                Ok(StepResult::Next(self.apply_saturated_ctrl(
                    f,
                    vec![val],
                    false,
                )?))
            }
            StdHoState::StateModifyPut { tail } => Ok(StepResult::Next(self.dispatch_perform(
                Some("State"),
                "put",
                vec![val],
                tail,
            )?)),
            StdHoState::ComparingStep1 { f, y, tail } => {
                self.kont
                    .push(Frame::StdHo(StdHoState::ComparingStep2 { fx: val, tail }));
                Ok(StepResult::Next(self.apply_saturated_ctrl(
                    f,
                    vec![y],
                    false,
                )?))
            }
            StdHoState::ComparingStep2 { fx, tail } => {
                let ord = self.compare_results(|order| compare_vals(&fx, &val, order))?;
                Ok(StepResult::Next(Control::ApplyVal {
                    val: make_ordering_from_ord(ord),
                    tail,
                }))
            }
            StdHoState::MonadKleisli { g, tail } => Ok(StepResult::Next(
                self.eval_builtin_fn_control("Monad.bind", vec![val, g], tail)?,
            )),
            StdHoState::FilterMStep {
                p,
                cur,
                mut rem,
                mut acc,
                monad_head,
                tail,
            } => {
                let forced = self.force_single_thunk(val)?;
                let (keep, wrapper) = match forced {
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => {
                        return Ok(StepResult::Next(Control::ApplyVal {
                            val: make_nothing(),
                            tail,
                        }));
                    }
                    RuntimeVal::Data { ref ctor_name, .. } if ctor_name == "Left" => {
                        return Ok(StepResult::Next(Control::ApplyVal { val: forced, tail }));
                    }
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Just" && fields.len() == 1 => {
                        (fields.pop().unwrap(), "Maybe")
                    }
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Right" && fields.len() == 1 => {
                        (fields.pop().unwrap(), "Either")
                    }
                    RuntimeVal::Data {
                        type_name,
                        mut fields,
                        ..
                    } if type_name == "Identity" && fields.len() == 1 => {
                        (fields.pop().unwrap(), "Identity")
                    }
                    _ => return Err(Self::err("E02114", "unsupported Monad in filterM")),
                };
                if matches!(keep, RuntimeVal::Bool(true)) {
                    acc.push(cur);
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::FilterMStep {
                        p: p.clone(),
                        cur: next.clone(),
                        rem,
                        acc,
                        monad_head: monad_head.or_else(|| Some(wrapper.to_string())),
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: applicative_pure_for_head(
                            vec_to_list_val(acc),
                            monad_head.as_deref().or(Some(wrapper)),
                        ),
                        tail,
                    }))
                }
            }
            StdHoState::FoldMStep {
                f,
                mut rem,
                monad_head,
                tail,
            } => {
                let forced = self.force_single_thunk(val)?;
                let (next_acc, wrapper) = match forced {
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => {
                        return Ok(StepResult::Next(Control::ApplyVal {
                            val: make_nothing(),
                            tail,
                        }));
                    }
                    RuntimeVal::Data { ref ctor_name, .. } if ctor_name == "Left" => {
                        return Ok(StepResult::Next(Control::ApplyVal { val: forced, tail }));
                    }
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Just" && fields.len() == 1 => {
                        (fields.pop().unwrap(), "Maybe")
                    }
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Right" && fields.len() == 1 => {
                        (fields.pop().unwrap(), "Either")
                    }
                    RuntimeVal::Data {
                        type_name,
                        mut fields,
                        ..
                    } if type_name == "Identity" && fields.len() == 1 => {
                        (fields.pop().unwrap(), "Identity")
                    }
                    _ => return Err(Self::err("E02114", "unsupported Monad in foldM")),
                };
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::FoldMStep {
                        f: f.clone(),
                        rem,
                        monad_head: monad_head.or_else(|| Some(wrapper.to_string())),
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next_acc, next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: applicative_pure_for_head(
                            next_acc,
                            monad_head.as_deref().or(Some(wrapper)),
                        ),
                        tail,
                    }))
                }
            }
            StdHoState::Partition {
                p,
                cur,
                mut rem,
                mut trues,
                mut falses,
                tail,
            } => {
                let RuntimeVal::Bool(b) = self.force_single_thunk(val)? else {
                    return Err(Self::err(
                        "E02101",
                        "List.partition predicate must return Bool",
                    ));
                };
                if b {
                    trues.push(cur);
                } else {
                    falses.push(cur);
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::Partition {
                        p: p.clone(),
                        cur: next.clone(),
                        rem,
                        trues,
                        falses,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: RuntimeVal::Tuple(fields![
                            vec_to_list_val(trues),
                            vec_to_list_val(falses),
                        ]),
                        tail,
                    }))
                }
            }
            StdHoState::GroupBy {
                eq,
                cur,
                mut rem,
                mut cur_group,
                mut groups,
                tail,
            } => {
                let RuntimeVal::Bool(b) = self.force_single_thunk(val)? else {
                    return Err(Self::err(
                        "E02101",
                        "List.groupBy predicate must return Bool",
                    ));
                };
                if b {
                    cur_group.push(cur);
                } else {
                    groups.push(vec_to_list_val(cur_group));
                    cur_group = vec![cur];
                }
                if let Some(next) = rem.pop_front() {
                    let group_head = cur_group[0].clone();
                    self.kont.push(Frame::StdHo(StdHoState::GroupBy {
                        eq: eq.clone(),
                        cur: next.clone(),
                        rem,
                        cur_group,
                        groups,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        eq,
                        vec![group_head, next],
                        false,
                    )?))
                } else {
                    groups.push(vec_to_list_val(cur_group));
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(groups),
                        tail,
                    }))
                }
            }
            StdHoState::NubBy {
                eq,
                cur,
                check_idx,
                mut rem,
                mut acc,
                tail,
            } => {
                let RuntimeVal::Bool(matched) = self.force_single_thunk(val)? else {
                    return Err(Self::err("E02101", "List.nubBy predicate must return Bool"));
                };
                let advance_elem = if matched {
                    true
                } else if check_idx + 1 < acc.len() {
                    let next_existing = acc[check_idx + 1].clone();
                    let cur_cl = cur.clone();
                    self.kont.push(Frame::StdHo(StdHoState::NubBy {
                        eq: eq.clone(),
                        cur,
                        check_idx: check_idx + 1,
                        rem,
                        acc,
                        tail,
                    }));
                    return Ok(StepResult::Next(self.apply_saturated_ctrl(
                        eq,
                        vec![next_existing, cur_cl],
                        false,
                    )?));
                } else {
                    acc.push(cur);
                    true
                };
                if advance_elem && let Some(next) = rem.pop_front() {
                    let first_existing = acc[0].clone();
                    self.kont.push(Frame::StdHo(StdHoState::NubBy {
                        eq: eq.clone(),
                        cur: next.clone(),
                        check_idx: 0,
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        eq,
                        vec![first_existing, next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::DeleteBy {
                eq,
                target,
                cur,
                mut rem,
                mut prefix,
                tail,
            } => {
                let RuntimeVal::Bool(matched) = self.force_single_thunk(val)? else {
                    return Err(Self::err(
                        "E02101",
                        "List.deleteBy predicate must return Bool",
                    ));
                };
                if matched {
                    prefix.extend(rem);
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(prefix),
                        tail,
                    }));
                }
                prefix.push(cur);
                if let Some(next) = rem.pop_front() {
                    let t_cl = target.clone();
                    self.kont.push(Frame::StdHo(StdHoState::DeleteBy {
                        eq: eq.clone(),
                        target,
                        cur: next.clone(),
                        rem,
                        prefix,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        eq,
                        vec![t_cl, next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(prefix),
                        tail,
                    }))
                }
            }
            StdHoState::UnionByNub {
                eq,
                xs,
                cur,
                check_idx,
                mut rem,
                mut ys_nub,
                tail,
            } => {
                let RuntimeVal::Bool(matched) = self.force_single_thunk(val)? else {
                    return Err(Self::err(
                        "E02101",
                        "List.unionBy predicate must return Bool",
                    ));
                };
                if !matched {
                    if check_idx + 1 < ys_nub.len() {
                        let next_existing = ys_nub[check_idx + 1].clone();
                        let cur_cl = cur.clone();
                        self.kont.push(Frame::StdHo(StdHoState::UnionByNub {
                            eq: eq.clone(),
                            xs,
                            cur,
                            check_idx: check_idx + 1,
                            rem,
                            ys_nub,
                            tail,
                        }));
                        return Ok(StepResult::Next(self.apply_saturated_ctrl(
                            eq,
                            vec![next_existing, cur_cl],
                            false,
                        )?));
                    }
                    ys_nub.push(cur);
                }
                if let Some(next) = rem.pop_front() {
                    let first_existing = ys_nub[0].clone();
                    self.kont.push(Frame::StdHo(StdHoState::UnionByNub {
                        eq: eq.clone(),
                        xs,
                        cur: next.clone(),
                        check_idx: 0,
                        rem,
                        ys_nub,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        eq,
                        vec![first_existing, next],
                        false,
                    )?))
                } else if xs.is_empty() {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(ys_nub),
                        tail,
                    }))
                } else {
                    let mut rem_y: VecDeque<RuntimeVal> = ys_nub.into();
                    let cur_y = rem_y.pop_front().unwrap();
                    let first_x = xs[0].clone();
                    self.kont.push(Frame::StdHo(StdHoState::UnionByFilter {
                        eq: eq.clone(),
                        xs,
                        cur_y: cur_y.clone(),
                        x_idx: 0,
                        rem_y,
                        kept_y: Vec::new(),
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        eq,
                        vec![first_x, cur_y],
                        false,
                    )?))
                }
            }
            StdHoState::UnionByFilter {
                eq,
                xs,
                cur_y,
                x_idx,
                mut rem_y,
                mut kept_y,
                tail,
            } => {
                let RuntimeVal::Bool(matched) = self.force_single_thunk(val)? else {
                    return Err(Self::err(
                        "E02101",
                        "List.unionBy predicate must return Bool",
                    ));
                };
                if !matched {
                    if x_idx + 1 < xs.len() {
                        let next_x = xs[x_idx + 1].clone();
                        let cur_y_cl = cur_y.clone();
                        self.kont.push(Frame::StdHo(StdHoState::UnionByFilter {
                            eq: eq.clone(),
                            xs,
                            cur_y,
                            x_idx: x_idx + 1,
                            rem_y,
                            kept_y,
                            tail,
                        }));
                        return Ok(StepResult::Next(self.apply_saturated_ctrl(
                            eq,
                            vec![next_x, cur_y_cl],
                            false,
                        )?));
                    }
                    kept_y.push(cur_y);
                }
                if let Some(next_y) = rem_y.pop_front() {
                    let first_x = xs[0].clone();
                    self.kont.push(Frame::StdHo(StdHoState::UnionByFilter {
                        eq: eq.clone(),
                        xs,
                        cur_y: next_y.clone(),
                        x_idx: 0,
                        rem_y,
                        kept_y,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        eq,
                        vec![first_x, next_y],
                        false,
                    )?))
                } else {
                    let mut out = xs;
                    out.extend(kept_y);
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(out),
                        tail,
                    }))
                }
            }
            StdHoState::IntersectBy {
                eq,
                ys,
                cur_x,
                y_idx,
                mut rem_x,
                mut acc,
                tail,
            } => {
                let RuntimeVal::Bool(matched) = self.force_single_thunk(val)? else {
                    return Err(Self::err(
                        "E02101",
                        "List.intersectBy predicate must return Bool",
                    ));
                };
                if matched {
                    acc.push(cur_x);
                } else if y_idx + 1 < ys.len() {
                    let next_y = ys[y_idx + 1].clone();
                    let cur_x_cl = cur_x.clone();
                    self.kont.push(Frame::StdHo(StdHoState::IntersectBy {
                        eq: eq.clone(),
                        ys,
                        cur_x,
                        y_idx: y_idx + 1,
                        rem_x,
                        acc,
                        tail,
                    }));
                    return Ok(StepResult::Next(self.apply_saturated_ctrl(
                        eq,
                        vec![cur_x_cl, next_y],
                        false,
                    )?));
                }
                if let Some(next_x) = rem_x.pop_front() {
                    let first_y = ys[0].clone();
                    self.kont.push(Frame::StdHo(StdHoState::IntersectBy {
                        eq: eq.clone(),
                        ys,
                        cur_x: next_x.clone(),
                        y_idx: 0,
                        rem_x,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        eq,
                        vec![next_x, first_y],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::InsertBy {
                cmp,
                elem,
                cur,
                mut rem,
                mut prefix,
                tail,
            } => {
                let ord = expect_ordering(&self.force_single_thunk(val)?)?;
                if ord != Ordering::Greater {
                    prefix.push(elem);
                    prefix.push(cur);
                    prefix.extend(rem);
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(prefix),
                        tail,
                    }));
                }
                prefix.push(cur);
                if let Some(next) = rem.pop_front() {
                    let el_cl = elem.clone();
                    self.kont.push(Frame::StdHo(StdHoState::InsertBy {
                        cmp: cmp.clone(),
                        elem,
                        cur: next.clone(),
                        rem,
                        prefix,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        cmp,
                        vec![el_cl, next],
                        false,
                    )?))
                } else {
                    prefix.push(elem);
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(prefix),
                        tail,
                    }))
                }
            }
            StdHoState::SortOn {
                f,
                cur,
                mut rem,
                mut pairs,
                tail,
            } => {
                let key = self.force_single_thunk(val)?;
                pairs.push((key, cur));
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::SortOn {
                        f: f.clone(),
                        cur: next.clone(),
                        rem,
                        pairs,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    let sorted = self.compare_results(|order| {
                        merge_sort(pairs.iter().collect(), &mut |(a, _), (b, _)| {
                            compare_vals(a, b, order)
                        })
                    })?;
                    let sorted = sorted.into_iter().map(|(_, item)| item.clone()).collect();
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(sorted),
                        tail,
                    }))
                }
            }
            StdHoState::FindIndex {
                p,
                idx,
                mut rem,
                tail,
            } => {
                let RuntimeVal::Bool(matched) = self.force_single_thunk(val)? else {
                    return Err(Self::err(
                        "E02101",
                        "List.findIndex predicate must return Bool",
                    ));
                };
                if matched {
                    return Ok(StepResult::Next(Control::ApplyVal {
                        val: make_just(RuntimeVal::Int(BigInt::from_i64(idx as i64))),
                        tail,
                    }));
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::FindIndex {
                        p: p.clone(),
                        idx: idx + 1,
                        rem,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: make_nothing(),
                        tail,
                    }))
                }
            }
            StdHoState::FindIndices {
                p,
                idx,
                mut rem,
                mut acc,
                tail,
            } => {
                let RuntimeVal::Bool(matched) = self.force_single_thunk(val)? else {
                    return Err(Self::err(
                        "E02101",
                        "List.findIndices predicate must return Bool",
                    ));
                };
                if matched {
                    acc.push(RuntimeVal::Int(BigInt::from_i64(idx as i64)));
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::FindIndices {
                        p: p.clone(),
                        idx: idx + 1,
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        p,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::ExtremumBy {
                cmp,
                mut best,
                cur,
                mut rem,
                find_max,
                tail,
            } => {
                let ord = expect_ordering(&self.force_single_thunk(val)?)?;
                let replace = if find_max {
                    ord == Ordering::Less
                } else {
                    ord == Ordering::Greater
                };
                if replace {
                    best = cur;
                }
                if let Some(next) = rem.pop_front() {
                    let best_cl = best.clone();
                    self.kont.push(Frame::StdHo(StdHoState::ExtremumBy {
                        cmp: cmp.clone(),
                        best,
                        cur: next.clone(),
                        rem,
                        find_max,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        cmp,
                        vec![best_cl, next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: make_just(best),
                        tail,
                    }))
                }
            }
            StdHoState::Unfoldr { f, mut acc, tail } => {
                let forced = self.force_single_thunk(val)?;
                match forced {
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => {
                        Ok(StepResult::Next(Control::ApplyVal {
                            val: vec_to_list_val(acc),
                            tail,
                        }))
                    }
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Just" && fields.len() == 1 => {
                        let pair = self.force_single_thunk(fields.pop().unwrap())?;
                        let RuntimeVal::Tuple(mut elems) = pair else {
                            return Err(Self::err(
                                "E02101",
                                "List.unfoldr generator must return Maybe (a, b)",
                            ));
                        };
                        if elems.len() != 2 {
                            return Err(Self::err(
                                "E02101",
                                "List.unfoldr generator must return Maybe (a, b)",
                            ));
                        }
                        let next_seed = elems.pop().unwrap();
                        let item = elems.pop().unwrap();
                        acc.push(item);
                        self.kont.push(Frame::StdHo(StdHoState::Unfoldr {
                            f: f.clone(),
                            acc,
                            tail,
                        }));
                        Ok(StepResult::Next(self.apply_saturated_ctrl(
                            f,
                            vec![next_seed],
                            false,
                        )?))
                    }
                    _ => Err(Self::err(
                        "E02101",
                        "List.unfoldr generator must return Maybe (a, b)",
                    )),
                }
            }
            StdHoState::IterateN {
                f,
                rem_count,
                mut acc,
                tail,
            } => {
                acc.push(val.clone());
                if rem_count > 1 {
                    self.kont.push(Frame::StdHo(StdHoState::IterateN {
                        f: f.clone(),
                        rem_count: rem_count - 1,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![val],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::MapMaybe {
                f,
                mut rem,
                mut acc,
                tail,
            } => {
                let forced = self.force_single_thunk(val)?;
                match forced {
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => {}
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Just" && fields.len() == 1 => {
                        acc.push(fields.pop().unwrap());
                    }
                    _ => return Err(Self::err("E02101", "List.mapMaybe expects Maybe")),
                }
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::MapMaybe {
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: vec_to_list_val(acc),
                        tail,
                    }))
                }
            }
            StdHoState::VecMap {
                f,
                mut rem,
                mut acc,
                tail,
            } => {
                acc.push(val);
                if let Some(next) = rem.pop_front() {
                    self.kont.push(Frame::StdHo(StdHoState::VecMap {
                        f: f.clone(),
                        rem,
                        acc,
                        tail,
                    }));
                    Ok(StepResult::Next(self.apply_saturated_ctrl(
                        f,
                        vec![next],
                        false,
                    )?))
                } else {
                    Ok(StepResult::Next(Control::ApplyVal {
                        val: pack_vec_elems(acc),
                        tail,
                    }))
                }
            }
            StdHoState::EitherMapLeft { tail } => Ok(StepResult::Next(Control::ApplyVal {
                val: make_left(val),
                tail,
            })),
            StdHoState::BracketUse {
                release,
                use_fn,
                mode,
                tail,
            } => {
                let resource = val;
                match mode {
                    BracketMode::Plain | BracketMode::Either => {
                        self.kont.push(Frame::StdHo(StdHoState::BracketRelease {
                            resource: resource.clone(),
                            release,
                            tail,
                        }));
                    }
                    BracketMode::Except => {
                        self.kont.push(Frame::StdEffectHandler {
                            kind: StdEffectKind::BracketExcept {
                                resource: resource.clone(),
                                release,
                            },
                            saved_hint_len: self.target_type_hints.len(),
                            tail,
                        });
                    }
                }
                Ok(StepResult::Next(self.apply_saturated_ctrl(
                    use_fn,
                    vec![resource],
                    false,
                )?))
            }
            StdHoState::BracketRelease {
                resource,
                release,
                tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::StdHo(StdHoState::BracketRelease {
                        resource,
                        release,
                        tail,
                    }));
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                self.kont.push(Frame::StdHo(StdHoState::BracketReturn {
                    result: val,
                    tail,
                }));
                Ok(StepResult::Next(self.apply_saturated_ctrl(
                    release,
                    vec![resource],
                    false,
                )?))
            }
            StdHoState::BracketReturn { result, tail } => {
                Ok(StepResult::Next(Control::ApplyVal { val: result, tail }))
            }
            StdHoState::BracketRethrow { err, tail } => Ok(StepResult::Next(
                self.dispatch_perform(Some("Except"), "throwError", vec![err], tail)?,
            )),
            StdHoState::WithLinearUse {
                release,
                use_fn,
                either,
                tail,
            } => {
                self.kont.push(Frame::StdHo(StdHoState::WithLinearResult {
                    release,
                    either,
                    tail,
                }));
                Ok(StepResult::Next(self.apply_saturated_ctrl(
                    use_fn,
                    vec![val],
                    false,
                )?))
            }
            StdHoState::WithLinearResult {
                release,
                either,
                tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont.push(Frame::StdHo(StdHoState::WithLinearResult {
                        release,
                        either,
                        tail,
                    }));
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                if !either {
                    let RuntimeVal::Tuple(mut items) = val else {
                        return Err(Self::err(
                            "E02101",
                            "Function.withLinear `use` callback must return `(r, a)`",
                        ));
                    };
                    if items.len() != 2 {
                        return Err(Self::err(
                            "E02101",
                            "Function.withLinear `use` callback must return a 2-tuple",
                        ));
                    }
                    let result = items.pop().expect("2-tuple second element");
                    let resource = items.pop().expect("2-tuple first element");
                    self.kont
                        .push(Frame::StdHo(StdHoState::BracketReturn { result, tail }));
                    return Ok(StepResult::Next(self.apply_saturated_ctrl(
                        release,
                        vec![resource],
                        false,
                    )?));
                }
                let RuntimeVal::Data {
                    ctor_name,
                    mut fields,
                    ..
                } = val
                else {
                    return Err(Self::err(
                        "E02101",
                        "Function.withLinearEither `use` callback must return `Either`",
                    ));
                };
                if fields.len() != 1 || (ctor_name != "Left" && ctor_name != "Right") {
                    return Err(Self::err(
                        "E02101",
                        "Function.withLinearEither `use` callback must return `Left (r, b)` or `Right (r, a)`",
                    ));
                }
                let pair = fields.pop().expect("Either payload");
                if matches!(pair, RuntimeVal::Thunk(_)) {
                    self.kont
                        .push(Frame::StdHo(StdHoState::WithLinearEitherPair {
                            release,
                            ctor_name,
                            tail,
                        }));
                    return Ok(StepResult::Next(self.force_or_continue(pair, false)?));
                }
                self.finish_with_linear_either_pair(pair, release, &ctor_name, tail)
            }
            StdHoState::WithLinearEitherPair {
                release,
                ctor_name,
                tail,
            } => {
                if matches!(val, RuntimeVal::Thunk(_)) {
                    self.kont
                        .push(Frame::StdHo(StdHoState::WithLinearEitherPair {
                            release,
                            ctor_name,
                            tail,
                        }));
                    return Ok(StepResult::Next(self.force_or_continue(val, false)?));
                }
                self.finish_with_linear_either_pair(val, release, &ctor_name, tail)
            }
        }
    }

    fn finish_with_linear_either_pair(
        &mut self,
        pair: RuntimeVal,
        release: RuntimeVal,
        ctor_name: &str,
        tail: bool,
    ) -> EvalRes<StepResult> {
        let RuntimeVal::Tuple(mut items) = pair else {
            return Err(Self::err(
                "E02101",
                "Function.withLinearEither branch payload must be `(r, v)`",
            ));
        };
        if items.len() != 2 {
            return Err(Self::err(
                "E02101",
                "Function.withLinearEither branch payload must be a 2-tuple",
            ));
        }
        let payload = items.pop().expect("2-tuple second element");
        let resource = items.pop().expect("2-tuple first element");
        let result = if ctor_name == "Left" {
            make_left(payload)
        } else {
            make_right(payload)
        };
        self.kont
            .push(Frame::StdHo(StdHoState::BracketReturn { result, tail }));
        Ok(StepResult::Next(self.apply_saturated_ctrl(
            release,
            vec![resource],
            false,
        )?))
    }

    fn eval_rat_function(&self, name: &str, args: &[RuntimeVal]) -> EvalRes<RuntimeVal> {
        let args = args.iter().map(expect_rat).collect::<EvalRes<Vec<_>>>()?;
        let result = RatFunction::from_name(name)
            .and_then(|function| function.apply(&args, &mut self.work()))
            .ok_or_else(|| Self::err("E02101", format!("invalid builtin call `{name}`")))?
            .map_err(|err| Self::err(err.code(), err.to_string()))?;
        Ok(match result {
            RatResult::Rat(x) => RuntimeVal::Rat(x),
            RatResult::Int(n) => RuntimeVal::Int(n),
            RatResult::Maybe(x) => x.map_or_else(make_nothing, |x| make_just(RuntimeVal::Rat(x))),
            RatResult::Split(n, x) => {
                RuntimeVal::Tuple(fields![RuntimeVal::Int(n), RuntimeVal::Rat(x)])
            }
            RatResult::Text(text) => RuntimeVal::String(text),
        })
    }

    fn eval_builtin_fn(&mut self, name: &str, args: &[RuntimeVal]) -> EvalRes<RuntimeVal> {
        if let Some(result) = integers::call(name, args) {
            return result;
        }
        // The type of a method is known from its first argument too, except for `realToFrac`,
        // whose result is a `Rat` when the type checker found no floating-point type for it.
        let method = match args.first() {
            Some(RuntimeVal::Floating(x)) if name != "Fractional.realToFrac" => {
                floating::method_name(name, x.width())
            }
            _ => None,
        };
        if let Some(result) =
            integers::call_floating(method.as_deref().unwrap_or(name), args, &mut self.work())
        {
            return result;
        }
        if let Some((method, ty)) = integers::split_typed_name(name) {
            if let Some(result) = integers::from_type(method, ty, args) {
                return result;
            }
            let val = self.eval_builtin_fn(method, args)?;
            return integers::in_range(ty, val);
        }
        match (names::find(name), args) {
            (names::SHOW, [v]) => show_metered(v, &mut self.work())
                .map(RuntimeVal::String)
                .map_err(map_num_err),
            (names::NOT, [RuntimeVal::Bool(b)]) => Ok(RuntimeVal::Bool(!b)),
            (names::BUILTIN_ENCLOSE, [value, RuntimeVal::String(shown)]) => {
                let shown = if is_compound(value) {
                    format!("({shown})")
                } else {
                    shown.to_string()
                };
                Ok(RuntimeVal::String(shown))
            }
            (
                names::EQ
                | names::EQ_NEQ
                | names::COMPARE
                | names::ORD_ORDERING
                | names::ORD_MIN
                | names::ORD_MAX,
                [a, b],
            ) => {
                let op = CompareOp::method(name).expect("a method that compares");
                self.order.choose(op, a.clone(), b.clone())
            }
            (
                names::ORD_GET_DOWN,
                [
                    RuntimeVal::Data {
                        type_name, fields, ..
                    },
                ],
            ) if type_name == "Down" && fields.len() == 1 => Ok(fields[0].clone()),
            (names::BOOL_BOOL, [f_val, t_val, RuntimeVal::Bool(cond)]) => {
                Ok(if *cond { t_val } else { f_val }.clone())
            }
            (names::VOID_ABSURD, [_]) => Err(Self::err(
                "E02101",
                "Void.absurd called on uninhabited Void",
            )),
            (names::FUNCTION_ID, [x]) => Ok(x.clone()),
            (names::FUNCTION_CONST, [a, _]) => Ok(a.clone()),
            (names::FUNCTION_AS_TYPE_OF, [x, _]) => Ok(x.clone()),
            (names::TUPLE_FST, [RuntimeVal::Tuple(xs)]) if xs.len() >= 2 => Ok(xs[0].clone()),
            (names::TUPLE_SND, [RuntimeVal::Tuple(xs)]) if xs.len() >= 2 => Ok(xs[1].clone()),
            (names::TUPLE_SWAP, [RuntimeVal::Tuple(xs)]) if xs.len() == 2 => {
                Ok(RuntimeVal::Tuple(fields![xs[1].clone(), xs[0].clone()]))
            }
            (
                names::MAYBE_FROM_MAYBE,
                [
                    def,
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) => {
                if ctor_name == "Just" && fields.len() == 1 {
                    Ok(fields[0].clone())
                } else {
                    Ok(def.clone())
                }
            }
            (names::MAYBE_IS_JUST, [RuntimeVal::Data { ctor_name, .. }]) => {
                Ok(RuntimeVal::Bool(ctor_name == "Just"))
            }
            (names::MAYBE_IS_NOTHING, [RuntimeVal::Data { ctor_name, .. }]) => {
                Ok(RuntimeVal::Bool(ctor_name == "Nothing"))
            }
            (names::MAYBE_CAT_MAYBES, [RuntimeVal::List(c)]) => {
                constructor_fields(c, "Just").map(vec_to_list_val)
            }
            (
                names::MAYBE_MAYBE_TO_LIST,
                [
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) => {
                if ctor_name == "Just" && fields.len() == 1 {
                    Ok(vec_to_list_val(vec![fields[0].clone()]))
                } else {
                    Ok(vec_to_list_val(Vec::new()))
                }
            }
            (names::MAYBE_PURE, [x]) => Ok(make_just(x.clone())),
            (names::MAYBE_FAIL, [_]) => Ok(make_nothing()),
            (names::EITHER_IS_LEFT, [RuntimeVal::Data { ctor_name, .. }]) => {
                Ok(RuntimeVal::Bool(ctor_name == "Left"))
            }
            (names::EITHER_IS_RIGHT, [RuntimeVal::Data { ctor_name, .. }]) => {
                Ok(RuntimeVal::Bool(ctor_name == "Right"))
            }
            (
                names::EITHER_FROM_LEFT,
                [
                    def,
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) => {
                if ctor_name == "Left" && fields.len() == 1 {
                    Ok(fields[0].clone())
                } else {
                    Ok(def.clone())
                }
            }
            (
                names::EITHER_FROM_RIGHT,
                [
                    def,
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) => {
                if ctor_name == "Right" && fields.len() == 1 {
                    Ok(fields[0].clone())
                } else {
                    Ok(def.clone())
                }
            }
            (names::EITHER_LEFTS, [RuntimeVal::List(c)]) => {
                constructor_fields(c, "Left").map(vec_to_list_val)
            }
            (names::EITHER_RIGHTS, [RuntimeVal::List(c)]) => {
                constructor_fields(c, "Right").map(vec_to_list_val)
            }
            (names::EITHER_PARTITION_EITHERS, [RuntimeVal::List(c)]) => {
                let mut lefts = Vec::new();
                let mut rights = Vec::new();
                for v in list_cell_to_vec(c) {
                    match v {
                        RuntimeVal::Data {
                            ctor_name,
                            mut fields,
                            ..
                        } if ctor_name == "Left" && fields.len() == 1 => {
                            lefts.push(fields.pop().unwrap());
                        }
                        RuntimeVal::Data {
                            ctor_name,
                            mut fields,
                            ..
                        } if ctor_name == "Right" && fields.len() == 1 => {
                            rights.push(fields.pop().unwrap());
                        }
                        _ => {
                            return Err(Self::err(
                                "E02101",
                                "Either.partitionEithers expects Either",
                            ));
                        }
                    }
                }
                Ok(RuntimeVal::Tuple(fields![
                    vec_to_list_val(lefts),
                    vec_to_list_val(rights),
                ]))
            }
            (names::LIST_EMPTY, []) => Ok(vec_to_list_val(Vec::new())),
            (names::LIST_LENGTH, [RuntimeVal::List(c)]) => {
                let len = list_cell_to_vec(c).len() as u64;
                Ok(RuntimeVal::Nat(BigNat::from_u64(len)))
            }
            (names::LIST_NULL | names::LIST_IS_EMPTY, [RuntimeVal::List(c)]) => {
                Ok(RuntimeVal::Bool(list_uncons(c).is_none()))
            }
            (names::LIST_AT, [idx, RuntimeVal::List(c)]) => {
                let nat_idx = match idx {
                    RuntimeVal::Nat(n) => Some(n.clone()),
                    RuntimeVal::Int(i) if !i.is_neg() => Some(i.magnitude().clone()),
                    RuntimeVal::Int(_) => return Ok(make_nothing()),
                    _ => return Err(Self::err("E02101", "List.at expects Nat index")),
                };
                let Some(idx_usize) = nat_idx
                    .as_ref()
                    .and_then(BigNat::to_u64)
                    .and_then(|u| usize::try_from(u).ok())
                else {
                    return Ok(make_nothing());
                };
                let mut cur = Rc::clone(c);
                for _ in 0..idx_usize {
                    let Some((_, t)) = list_uncons(&cur) else {
                        return Ok(make_nothing());
                    };
                    cur = t;
                }
                Ok(match list_uncons(&cur) {
                    None => make_nothing(),
                    Some((h, _)) => make_just(h),
                })
            }
            (names::LIST_RANGE, [start_v, end_v]) => {
                let start = expect_int(start_v)?;
                let end = expect_int(end_v)?;
                if start > end {
                    return Ok(vec_to_list_val(Vec::new()));
                }
                let count_nat = end
                    .checked_sub(&start, &mut self.work())
                    .and_then(|n| n.checked_add(&BigInt::one(), &mut self.work()))
                    .map_err(map_num_err)?
                    .abs();
                let remaining = self.order.meter.remaining();
                let Some(count_u64) = count_nat.to_u64() else {
                    return Err(Self::err(
                        "E04100",
                        "List.range length exceeds evaluation step limit",
                    ));
                };
                if count_u64 > remaining {
                    return Err(Self::err(
                        "E04100",
                        "List.range length exceeds evaluation step limit",
                    ));
                }
                let Ok(count) = usize::try_from(count_u64) else {
                    return Err(Self::err(
                        "E04100",
                        "List.range length exceeds evaluation step limit",
                    ));
                };
                let mut out = Vec::with_capacity(count);
                let mut cur = start;
                for _ in 0..count {
                    out.push(RuntimeVal::Int(cur.clone()));
                    cur = cur
                        .checked_add(&BigInt::one(), &mut self.work())
                        .map_err(map_num_err)?;
                }
                Ok(vec_to_list_val(out))
            }
            (names::LIST_HEAD, [RuntimeVal::List(c)]) => match list_uncons(c) {
                None => Ok(make_nothing()),
                Some((h, _)) => Ok(make_just(h)),
            },
            (names::LIST_TAIL, [RuntimeVal::List(c)]) => match list_uncons(c) {
                None => Ok(make_nothing()),
                Some((_, t)) => Ok(make_just(RuntimeVal::List(t))),
            },
            (names::LIST_LAST, [RuntimeVal::List(c)]) => {
                let xs = list_cell_to_vec(c);
                Ok(xs.last().cloned().map_or_else(make_nothing, make_just))
            }
            (names::LIST_INIT, [RuntimeVal::List(c)]) => {
                let mut xs = list_cell_to_vec(c);
                if xs.is_empty() {
                    Ok(make_nothing())
                } else {
                    xs.pop();
                    Ok(make_just(vec_to_list_val(xs)))
                }
            }
            (names::LIST_REVERSE, [RuntimeVal::List(c)]) => {
                let mut xs = list_cell_to_vec(c);
                xs.reverse();
                Ok(vec_to_list_val(xs))
            }
            (names::LIST_CONCAT, [RuntimeVal::List(c)]) => {
                let mut out = Vec::new();
                for inner in list_cell_to_vec(c) {
                    let RuntimeVal::List(ic) = inner else {
                        return Err(Self::err("E02101", "List.concat expects List (List a)"));
                    };
                    out.extend(list_cell_to_vec(&ic));
                }
                Ok(vec_to_list_val(out))
            }
            (names::LIST_APPEND, [RuntimeVal::List(a), RuntimeVal::List(b)]) => {
                let mut out = list_cell_to_vec(a);
                out.extend(list_cell_to_vec(b));
                Ok(vec_to_list_val(out))
            }
            (names::LIST_TAKE, [n, RuntimeVal::List(c)]) => {
                let count = runtime_int_to_usize(n);
                let mut xs = Vec::with_capacity(count.min(1024));
                let mut cur = Rc::clone(c);
                for _ in 0..count {
                    let Some((h, t)) = list_uncons(&cur) else {
                        break;
                    };
                    xs.push(h);
                    cur = t;
                }
                Ok(vec_to_list_val(xs))
            }
            (names::LIST_DROP, [n, RuntimeVal::List(c)]) => {
                let count = runtime_int_to_usize(n);
                let mut cur = Rc::clone(c);
                for _ in 0..count {
                    let Some((_, t)) = list_uncons(&cur) else {
                        return Ok(RuntimeVal::List(Rc::new(ListCell::nil())));
                    };
                    cur = t;
                }
                Ok(RuntimeVal::List(cur))
            }
            (names::LIST_ELEM, [needle, RuntimeVal::List(c)]) => {
                for item in list_cell_to_vec(c) {
                    if compare_vals(needle, &item, &self.order)? == Ordering::Equal {
                        return Ok(RuntimeVal::Bool(true));
                    }
                }
                Ok(RuntimeVal::Bool(false))
            }
            (names::LIST_NOT_ELEM, [needle, RuntimeVal::List(c)]) => {
                for item in list_cell_to_vec(c) {
                    if compare_vals(needle, &item, &self.order)? == Ordering::Equal {
                        return Ok(RuntimeVal::Bool(false));
                    }
                }
                Ok(RuntimeVal::Bool(true))
            }
            (names::LIST_LOOKUP, [needle, RuntimeVal::List(c)]) => {
                for item in list_cell_to_vec(c) {
                    let RuntimeVal::Tuple(mut pair) = item else {
                        return Err(Self::err("E02101", "List.lookup expects list of pairs"));
                    };
                    if pair.len() != 2 {
                        return Err(Self::err("E02101", "List.lookup expects 2-tuples"));
                    }
                    let v = pair.pop().unwrap();
                    let k = pair.pop().unwrap();
                    if compare_vals(needle, &k, &self.order)? == Ordering::Equal {
                        return Ok(make_just(v));
                    }
                }
                Ok(make_nothing())
            }
            (names::LIST_SPLIT_AT, [n, RuntimeVal::List(c)]) => {
                let xs = list_cell_to_vec(c);
                let i = expect_int(n)?;
                let split_idx = if i <= BigInt::zero() {
                    0
                } else {
                    match i.magnitude().to_u64().and_then(|u| usize::try_from(u).ok()) {
                        Some(u) => u.min(xs.len()),
                        None => xs.len(),
                    }
                };
                let left = xs[..split_idx].to_vec();
                let right = xs[split_idx..].to_vec();
                Ok(RuntimeVal::Tuple(fields![
                    vec_to_list_val(left),
                    vec_to_list_val(right),
                ]))
            }
            (names::LIST_ZIP, [RuntimeVal::List(a), RuntimeVal::List(b)]) => {
                let xs = list_cell_to_vec(a);
                let ys = list_cell_to_vec(b);
                let zipped = xs
                    .into_iter()
                    .zip(ys)
                    .map(|(x, y)| RuntimeVal::Tuple(fields![x, y]))
                    .collect();
                Ok(vec_to_list_val(zipped))
            }
            (
                names::LIST_ZIP3,
                [
                    RuntimeVal::List(a),
                    RuntimeVal::List(b),
                    RuntimeVal::List(c),
                ],
            ) => {
                let xs = list_cell_to_vec(a);
                let ys = list_cell_to_vec(b);
                let zs = list_cell_to_vec(c);
                let zipped = xs
                    .into_iter()
                    .zip(ys)
                    .zip(zs)
                    .map(|((x, y), z)| RuntimeVal::Tuple(fields![x, y, z]))
                    .collect();
                Ok(vec_to_list_val(zipped))
            }
            (names::LIST_UNZIP, [RuntimeVal::List(c)]) => {
                let mut lefts = Vec::new();
                let mut rights = Vec::new();
                for item in list_cell_to_vec(c) {
                    let RuntimeVal::Tuple(mut pair) = item else {
                        return Err(Self::err("E02101", "List.unzip expects tuples"));
                    };
                    if pair.len() != 2 {
                        return Err(Self::err("E02101", "List.unzip expects 2-tuples"));
                    }
                    rights.push(pair.pop().unwrap());
                    lefts.push(pair.pop().unwrap());
                }
                Ok(RuntimeVal::Tuple(fields![
                    vec_to_list_val(lefts),
                    vec_to_list_val(rights),
                ]))
            }
            (names::LIST_UNZIP3, [RuntimeVal::List(c)]) => {
                let mut as_ = Vec::new();
                let mut bs = Vec::new();
                let mut cs = Vec::new();
                for item in list_cell_to_vec(c) {
                    let RuntimeVal::Tuple(mut triple) = item else {
                        return Err(Self::err("E02101", "List.unzip3 expects tuples"));
                    };
                    if triple.len() != 3 {
                        return Err(Self::err("E02101", "List.unzip3 expects 3-tuples"));
                    }
                    cs.push(triple.pop().unwrap());
                    bs.push(triple.pop().unwrap());
                    as_.push(triple.pop().unwrap());
                }
                Ok(RuntimeVal::Tuple(fields![
                    vec_to_list_val(as_),
                    vec_to_list_val(bs),
                    vec_to_list_val(cs),
                ]))
            }
            (names::LIST_MINIMUM, [RuntimeVal::List(c)]) => {
                list_extremum(c, CompareOp::Min, &self.order)
            }
            (names::LIST_MAXIMUM, [RuntimeVal::List(c)]) => {
                list_extremum(c, CompareOp::Max, &self.order)
            }
            (names::LIST_SUM, [RuntimeVal::List(c)]) => {
                let mut acc = BigInt::from_i64(0);
                for item in list_cell_to_vec(c) {
                    let Some(i) = to_numeric(&item).and_then(|n| n.widen_to_int()) else {
                        return Err(Self::err("E02101", "List.sum expects integers"));
                    };
                    acc = acc.checked_add(&i, &mut self.work()).map_err(map_num_err)?;
                }
                Ok(RuntimeVal::Int(acc))
            }
            (names::LIST_PRODUCT, [RuntimeVal::List(c)]) => {
                let mut acc = BigInt::from_i64(1);
                for item in list_cell_to_vec(c) {
                    let Some(i) = to_numeric(&item).and_then(|n| n.widen_to_int()) else {
                        return Err(Self::err("E02101", "List.product expects integers"));
                    };
                    acc = acc.checked_mul(&i, &mut self.work()).map_err(map_num_err)?;
                }
                Ok(RuntimeVal::Int(acc))
            }
            (names::LIST_AND, [RuntimeVal::List(c)]) => {
                find_bool(c, false).map(|found| RuntimeVal::Bool(!found))
            }
            (names::LIST_OR, [RuntimeVal::List(c)]) => find_bool(c, true).map(RuntimeVal::Bool),
            (names::LIST_SORT, [RuntimeVal::List(c)]) => {
                let mut xs = list_cell_to_vec(c);
                xs = merge_sort(xs, &mut |a, b| compare_vals(a, b, &self.order))?;
                Ok(vec_to_list_val(xs))
            }
            (names::LIST_NUB, [RuntimeVal::List(c)]) => {
                let mut out: Vec<RuntimeVal> = Vec::new();
                for item in list_cell_to_vec(c) {
                    let mut seen = false;
                    for existing in &out {
                        if compare_vals(&item, existing, &self.order)? == Ordering::Equal {
                            seen = true;
                            break;
                        }
                    }
                    if !seen {
                        out.push(item);
                    }
                }
                Ok(vec_to_list_val(out))
            }
            (names::LIST_INTERSPERSE, [sep, RuntimeVal::List(c)]) => {
                let xs = list_cell_to_vec(c);
                let mut out = Vec::new();
                for (i, item) in xs.into_iter().enumerate() {
                    if i > 0 {
                        out.push(sep.clone());
                    }
                    out.push(item);
                }
                Ok(vec_to_list_val(out))
            }
            (names::LIST_INTERCALATE, [RuntimeVal::List(sep_c), RuntimeVal::List(c)]) => {
                let sep = list_cell_to_vec(sep_c);
                let mut out = Vec::new();
                for (i, inner) in list_cell_to_vec(c).into_iter().enumerate() {
                    if i > 0 {
                        out.extend(sep.clone());
                    }
                    let RuntimeVal::List(ic) = inner else {
                        return Err(Self::err(
                            "E02101",
                            "List.intercalate expects List (List a)",
                        ));
                    };
                    out.extend(list_cell_to_vec(&ic));
                }
                Ok(vec_to_list_val(out))
            }
            (names::LIST_REPLICATE, [n, elem]) => {
                let count = runtime_int_to_length(n)?;
                Ok(vec_to_list_val(vec![elem.clone(); count]))
            }
            (names::LIST_GROUP, [RuntimeVal::List(c)]) => {
                eval_list_group(&list_cell_to_vec(c), &self.order)
            }
            (names::LIST_INITS, [RuntimeVal::List(c)]) => Ok(eval_list_inits(&list_cell_to_vec(c))),
            (names::LIST_TAILS, [RuntimeVal::List(c)]) => Ok(eval_list_tails(&list_cell_to_vec(c))),
            (names::LIST_IS_PREFIX_OF, [RuntimeVal::List(p), RuntimeVal::List(xs)]) => {
                Ok(RuntimeVal::Bool(eval_list_is_prefix(
                    &list_cell_to_vec(p),
                    &list_cell_to_vec(xs),
                    &self.order,
                )?))
            }
            (names::LIST_IS_SUFFIX_OF, [RuntimeVal::List(s), RuntimeVal::List(xs)]) => {
                Ok(RuntimeVal::Bool(eval_list_is_suffix(
                    &list_cell_to_vec(s),
                    &list_cell_to_vec(xs),
                    &self.order,
                )?))
            }
            (names::LIST_IS_INFIX_OF, [RuntimeVal::List(sub), RuntimeVal::List(xs)]) => {
                Ok(RuntimeVal::Bool(eval_list_is_infix(
                    &list_cell_to_vec(sub),
                    &list_cell_to_vec(xs),
                    &self.order,
                )?))
            }
            (names::LIST_STRIP_PREFIX, [RuntimeVal::List(p), RuntimeVal::List(xs)]) => {
                eval_list_strip_prefix(&list_cell_to_vec(p), &list_cell_to_vec(xs), &self.order)
            }
            (names::LIST_DELETE, [target, RuntimeVal::List(c)]) => {
                eval_list_delete(target, list_cell_to_vec(c), &self.order)
            }
            (names::LIST_UNION, [RuntimeVal::List(a), RuntimeVal::List(b)]) => {
                eval_list_union(list_cell_to_vec(a), list_cell_to_vec(b), &self.order)
            }
            (names::LIST_INTERSECT, [RuntimeVal::List(a), RuntimeVal::List(b)]) => {
                eval_list_intersect(list_cell_to_vec(a), &list_cell_to_vec(b), &self.order)
            }
            (names::LIST_INSERT, [elem, RuntimeVal::List(c)]) => {
                eval_list_insert(elem, list_cell_to_vec(c), &self.order)
            }
            (names::LIST_ELEM_INDEX, [target, RuntimeVal::List(c)]) => {
                eval_list_elem_index(target, &list_cell_to_vec(c), &self.order)
            }
            (names::LIST_ELEM_INDICES, [target, RuntimeVal::List(c)]) => {
                eval_list_elem_indices(target, &list_cell_to_vec(c), &self.order)
            }
            (names::NON_EMPTY_FROM_LIST, [RuntimeVal::List(c)]) => match list_uncons(c) {
                None => Ok(make_nothing()),
                Some((h, t)) => Ok(make_just(RuntimeVal::Data {
                    type_name: Name::of(&"NonEmpty"),
                    ctor_name: Name::of(&"NonEmpty"),
                    type_module: None,
                    fields: fields![h, RuntimeVal::List(t)],
                    field_names: None,
                    test_registration: None,
                })),
            },
            (
                names::NON_EMPTY_TO_LIST,
                [
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) if ctor_name == "NonEmpty" && fields.len() == 2 => {
                let RuntimeVal::List(tail) = &fields[1] else {
                    return Err(Self::err("E02101", "invalid NonEmpty tail"));
                };
                Ok(RuntimeVal::List(Rc::new(ListCell::cons(
                    fields[0].clone(),
                    Rc::clone(tail),
                ))))
            }
            (
                names::NON_EMPTY_HEAD,
                [
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) if ctor_name == "NonEmpty" && fields.len() == 2 => Ok(fields[0].clone()),
            (
                names::NON_EMPTY_TAIL,
                [
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) if ctor_name == "NonEmpty" && fields.len() == 2 => Ok(fields[1].clone()),
            (names::NON_EMPTY_LAST, [ne]) => {
                let elems = unpack_non_empty(ne)?;
                Ok(elems.into_iter().last().unwrap())
            }
            (names::NON_EMPTY_INIT, [ne]) => {
                let mut elems = unpack_non_empty(ne)?;
                elems.pop();
                Ok(vec_to_list_val(elems))
            }
            (names::NON_EMPTY_LENGTH, [ne]) => {
                let elems = unpack_non_empty(ne)?;
                Ok(RuntimeVal::Int(BigInt::from_i64(elems.len() as i64)))
            }
            (names::NON_EMPTY_REVERSE, [ne]) => {
                let mut elems = unpack_non_empty(ne)?;
                elems.reverse();
                pack_non_empty(elems)
            }
            (names::NON_EMPTY_MINIMUM, [ne]) => {
                let elems = unpack_non_empty(ne)?;
                let mut iter = elems.into_iter();
                let first = iter.next().unwrap();
                iter.try_fold(first, |best, item| {
                    self.order.choose(CompareOp::Min, best, item)
                })
            }
            (names::NON_EMPTY_MAXIMUM, [ne]) => {
                let elems = unpack_non_empty(ne)?;
                let mut iter = elems.into_iter();
                let first = iter.next().unwrap();
                iter.try_fold(first, |best, item| {
                    self.order.choose(CompareOp::Max, best, item)
                })
            }
            (names::NON_EMPTY_CONS, [x, ne]) => {
                let mut elems = vec![x.clone()];
                elems.extend(unpack_non_empty(ne)?);
                pack_non_empty(elems)
            }
            (names::NON_EMPTY_UNCONS, [ne]) => {
                let mut elems = unpack_non_empty(ne)?;
                let head = elems.remove(0);
                let tail_opt = if elems.is_empty() {
                    make_nothing()
                } else {
                    make_just(pack_non_empty(elems)?)
                };
                Ok(RuntimeVal::Tuple(fields![head, tail_opt]))
            }
            (names::NON_EMPTY_APPEND, [ne1, ne2]) => {
                let mut elems = unpack_non_empty(ne1)?;
                elems.extend(unpack_non_empty(ne2)?);
                pack_non_empty(elems)
            }
            (names::NON_EMPTY_SORT1, [ne]) => {
                let mut elems = unpack_non_empty(ne)?;
                elems = merge_sort(elems, &mut |a, b| compare_vals(a, b, &self.order))?;
                pack_non_empty(elems)
            }
            (names::NON_EMPTY_GROUP1, [ne]) => {
                eval_nonempty_group1(&unpack_non_empty(ne)?, &self.order)
            }
            _ if is_evaluator_builtin(name) => {
                let meter = Rc::clone(&self.order.meter);
                dispatch_packed_builtin(name, args, &mut &*meter, |callback, values| {
                    self.eval_demanded_subcall(callback.clone(), values)
                })
                .ok_or_else(|| Self::err("E02102", format!("unknown builtin `{name}`")))?
            }
            (names::CHAR_IS_ALPHA, [RuntimeVal::Char(c)]) => {
                Ok(RuntimeVal::Bool(c.is_alphabetic()))
            }
            (names::CHAR_IS_ALPHA_NUM, [RuntimeVal::Char(c)]) => {
                Ok(RuntimeVal::Bool(c.is_alphanumeric()))
            }
            (names::CHAR_IS_SPACE, [RuntimeVal::Char(c)]) => {
                Ok(RuntimeVal::Bool(c.is_whitespace()))
            }
            (names::CHAR_IS_UPPER, [RuntimeVal::Char(c)]) => Ok(RuntimeVal::Bool(c.is_uppercase())),
            (names::CHAR_IS_LOWER, [RuntimeVal::Char(c)]) => Ok(RuntimeVal::Bool(c.is_lowercase())),
            (names::CHAR_TO_UPPER, [RuntimeVal::Char(c)]) => {
                Ok(RuntimeVal::Char(c.to_uppercase().next().unwrap_or(*c)))
            }
            (names::CHAR_TO_LOWER, [RuntimeVal::Char(c)]) => {
                Ok(RuntimeVal::Char(c.to_lowercase().next().unwrap_or(*c)))
            }
            (names::CHAR_IS_CONTROL, [RuntimeVal::Char(c)]) => Ok(RuntimeVal::Bool(c.is_control())),
            (names::CHAR_IS_PRINT, [RuntimeVal::Char(c)]) => Ok(RuntimeVal::Bool(!c.is_control())),
            (names::STRING_TO_UPPER, [RuntimeVal::String(s)]) => {
                Ok(RuntimeVal::String(s.to_uppercase()))
            }
            (names::STRING_TO_LOWER, [RuntimeVal::String(s)]) => {
                Ok(RuntimeVal::String(s.to_lowercase()))
            }
            (names::STRING_FROM_INT, [v]) => expect_int(v)?
                .to_decimal(&mut self.work())
                .map(RuntimeVal::String)
                .map_err(map_num_err),
            (names::STRING_FROM_NAT, [v]) => match v {
                RuntimeVal::Nat(n) => n.to_decimal(&mut self.work()),
                RuntimeVal::Int(i) if !i.is_neg() => i.to_decimal(&mut self.work()),
                _ => return Err(Self::err("E02101", "String.fromNat expects Nat")),
            }
            .map(RuntimeVal::String)
            .map_err(map_num_err),
            (names::STRING_FROM_RAT, args) => self.eval_rat_function(name, args),
            (names::STRING_TO_NAT, [RuntimeVal::String(s)]) => {
                if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                    Ok(make_nothing())
                } else {
                    match BigNat::from_decimal(s, &mut self.work()) {
                        Ok(n) => Ok(make_just(RuntimeVal::Nat(n))),
                        Err(NumericError::InvalidLiteral(_)) => Ok(make_nothing()),
                        Err(e) => Err(map_num_err(e)),
                    }
                }
            }
            (names::STRING_TO_INT, [RuntimeVal::String(s)]) => {
                read_number(BigInt::from_decimal(s, &mut self.work()), RuntimeVal::Int)
            }
            (names::BYTES_EMPTY, []) => Ok(pack_bytes(&[][..])),
            (names::BYTES_SINGLETON, [b]) => {
                let byte = runtime_int_to_u8(b)?;
                Ok(pack_bytes(&[byte][..]))
            }
            (names::BYTES_FROM_LIST, [RuntimeVal::List(c)]) => {
                let bytes = list_cell_to_vec(c)
                    .iter()
                    .map(runtime_int_to_u8)
                    .collect::<EvalRes<Vec<_>>>()?;
                Ok(pack_bytes(bytes))
            }
            (names::BYTES_TO_LIST, [b]) => Ok(bytes_runtime_list(&unpack_bytes(b)?)),
            (names::BYTES_FROM_STRING, [RuntimeVal::String(s)]) => Ok(pack_bytes(s.as_bytes())),
            (names::BYTES_TO_STRING, [b]) => {
                let bytes = unpack_bytes(b)?;
                match std::str::from_utf8(&bytes) {
                    Ok(s) => Ok(make_just(RuntimeVal::String(s.to_owned()))),
                    Err(_) => Ok(make_nothing()),
                }
            }
            (names::BYTES_LENGTH, [b]) => {
                let bytes = unpack_bytes(b)?;
                Ok(RuntimeVal::Int(BigInt::from_i64(bytes.len() as i64)))
            }
            (names::BYTES_NULL, [b]) => {
                let bytes = unpack_bytes(b)?;
                Ok(RuntimeVal::Bool(bytes.is_empty()))
            }
            (names::BYTES_CONCAT, [a, b]) => concat_bytes(a, b),
            (names::BYTES_CONCAT_LIST, [RuntimeVal::List(c)]) => {
                let mut out = Vec::new();
                for item in list_cell_to_vec(c) {
                    out.extend_from_slice(&unpack_bytes(&item)?);
                }
                Ok(pack_bytes(out))
            }
            (names::BYTES_SLICE, [start, end, b]) => {
                let start = runtime_int_to_usize(start);
                let end = runtime_int_to_usize(end);
                let slice = match b {
                    RuntimeVal::Bytes(bytes) => bytes.slice(start, end),
                    _ => ByteSlice::new(unpack_bytes(b)?.into_owned()).slice(start, end),
                };
                Ok(RuntimeVal::Bytes(slice))
            }
            (names::BYTES_INDEX, [b, idx]) => {
                let bytes = unpack_bytes(b)?;
                let Some(raw) = runtime_int_to_i64(idx) else {
                    return Ok(make_nothing());
                };
                if raw < 0 {
                    return Ok(make_nothing());
                }
                Ok(bytes.get(raw as usize).map_or_else(make_nothing, |&byte| {
                    make_just(RuntimeVal::Nat(BigNat::from_u64(u64::from(byte))))
                }))
            }
            (names::BYTES_SHA256, [b]) => {
                let bytes = unpack_bytes(b)?;
                let digest = crate::runtime::crypto::Sha256::digest(&bytes);
                Ok(pack_bytes(digest.as_slice()))
            }
            (names::MAP_EMPTY, []) => {
                Ok(RuntimeVal::MapTree(crate::containers::AvlMapNode::empty()))
            }
            (names::MAP_SINGLETON, [k, v]) => Ok(RuntimeVal::MapTree(
                crate::containers::AvlMapNode::singleton(k.clone(), v.clone()),
            )),
            (names::MAP_INSERT, [k, v, m]) => {
                let tree = unpack_map_tree(m)?;
                let updated = crate::containers::AvlMapNode::insert(
                    &tree,
                    k.clone(),
                    v.clone(),
                    &mut |x, y| compare_vals(x, y, &self.order),
                )?;
                Ok(RuntimeVal::MapTree(updated))
            }
            (names::MAP_LOOKUP, [k, m]) => {
                let tree = unpack_map_tree(m)?;
                match crate::containers::AvlMapNode::lookup(&tree, k, &mut |x, y| {
                    compare_vals(x, y, &self.order)
                })? {
                    Some(v) => Ok(make_just(v)),
                    None => Ok(make_nothing()),
                }
            }
            (names::MAP_DELETE, [k, m]) => {
                let tree = unpack_map_tree(m)?;
                let updated = crate::containers::AvlMapNode::delete(&tree, k, &mut |x, y| {
                    compare_vals(x, y, &self.order)
                })?;
                Ok(RuntimeVal::MapTree(updated))
            }
            (names::MAP_MEMBER, [k, m]) => {
                let tree = unpack_map_tree(m)?;
                let found = crate::containers::AvlMapNode::lookup(&tree, k, &mut |x, y| {
                    compare_vals(x, y, &self.order)
                })?
                .is_some();
                Ok(RuntimeVal::Bool(found))
            }
            (names::MAP_SIZE, [m]) => {
                let n = unpack_map_tree(m)?.len() as i64;
                Ok(RuntimeVal::Int(BigInt::from_i64(n)))
            }
            (names::MAP_NULL, [m]) => Ok(RuntimeVal::Bool(unpack_map_tree(m)?.is_empty())),
            (names::MAP_FROM_LIST, [RuntimeVal::List(c)]) => {
                let mut tree = crate::containers::AvlMapNode::empty();
                for item in list_cell_to_vec(c) {
                    let RuntimeVal::Tuple(mut pair) = item else {
                        return Err(Self::err("E02101", "Map.fromList expects (k, v) tuples"));
                    };
                    if pair.len() != 2 {
                        return Err(Self::err("E02101", "Map.fromList expects 2-tuples"));
                    }
                    let v = pair.pop().unwrap();
                    let k = pair.pop().unwrap();
                    tree = crate::containers::AvlMapNode::insert(&tree, k, v, &mut |x, y| {
                        compare_vals(x, y, &self.order)
                    })?;
                }
                Ok(RuntimeVal::MapTree(tree))
            }
            (names::MAP_TO_LIST, [m]) => {
                let pairs = unpack_map_tree(m)?
                    .to_vec()
                    .into_iter()
                    .map(|(k, v)| RuntimeVal::Tuple(fields![k, v]))
                    .collect();
                Ok(vec_to_list_val(pairs))
            }
            (names::MAP_KEYS, [m]) => {
                let ks = unpack_map_tree(m)?
                    .to_vec()
                    .into_iter()
                    .map(|(k, _)| k)
                    .collect();
                Ok(vec_to_list_val(ks))
            }
            (names::MAP_ELEMS, [m]) => {
                let vs = unpack_map_tree(m)?
                    .to_vec()
                    .into_iter()
                    .map(|(_, v)| v)
                    .collect();
                Ok(vec_to_list_val(vs))
            }
            (names::MAP_UNION, [a, b]) => {
                let ta = unpack_map_tree(a)?;
                let mut acc = unpack_map_tree(b)?;
                for (k, v) in ta.to_vec() {
                    acc = crate::containers::AvlMapNode::insert(&acc, k, v, &mut |x, y| {
                        compare_vals(x, y, &self.order)
                    })?;
                }
                Ok(RuntimeVal::MapTree(acc))
            }
            (names::MAP_UNION_WITH, [f, a, b]) => {
                let ta = unpack_map_tree(a)?;
                let mut acc = unpack_map_tree(b)?;
                let order = self.order.clone();
                for (k, va) in ta.to_vec() {
                    let existing = crate::containers::AvlMapNode::lookup(&acc, &k, &mut |x, y| {
                        compare_vals(x, y, &order)
                    })?;
                    let new_v = match existing {
                        Some(vb) => self.eval_pure_subcall(f.clone(), vec![va, vb])?,
                        None => va,
                    };
                    acc = crate::containers::AvlMapNode::insert(&acc, k, new_v, &mut |x, y| {
                        compare_vals(x, y, &order)
                    })?;
                }
                Ok(RuntimeVal::MapTree(acc))
            }
            (names::MAP_INTERSECTION, [a, b]) => {
                let ta = unpack_map_tree(a)?;
                let tb = unpack_map_tree(b)?;
                let mut out = Vec::new();
                for (k, v) in ta.to_vec() {
                    if crate::containers::AvlMapNode::lookup(&tb, &k, &mut |x, y| {
                        compare_vals(x, y, &self.order)
                    })?
                    .is_some()
                    {
                        out.push((k, v));
                    }
                }
                Ok(RuntimeVal::MapTree(
                    crate::containers::AvlMapNode::from_sorted_slice(&out),
                ))
            }
            (names::MAP_INTERSECTION_WITH, [f, a, b]) => {
                let ta = unpack_map_tree(a)?;
                let tb = unpack_map_tree(b)?;
                let order = self.order.clone();
                let mut out = Vec::new();
                for (k, va) in ta.to_vec() {
                    if let Some(vb) =
                        crate::containers::AvlMapNode::lookup(&tb, &k, &mut |x, y| {
                            compare_vals(x, y, &order)
                        })?
                    {
                        let vc = self.eval_pure_subcall(f.clone(), vec![va, vb])?;
                        out.push((k, vc));
                    }
                }
                Ok(RuntimeVal::MapTree(
                    crate::containers::AvlMapNode::from_sorted_slice(&out),
                ))
            }
            (names::MAP_DIFFERENCE, [a, b]) => {
                let ta = unpack_map_tree(a)?;
                let tb = unpack_map_tree(b)?;
                let mut out = Vec::new();
                for (k, v) in ta.to_vec() {
                    if crate::containers::AvlMapNode::lookup(&tb, &k, &mut |x, y| {
                        compare_vals(x, y, &self.order)
                    })?
                    .is_none()
                    {
                        out.push((k, v));
                    }
                }
                Ok(RuntimeVal::MapTree(
                    crate::containers::AvlMapNode::from_sorted_slice(&out),
                ))
            }
            (names::MAP_FILTER, [p, m]) => {
                let tm = unpack_map_tree(m)?;
                let mut out = Vec::new();
                for (k, v) in tm.to_vec() {
                    if let RuntimeVal::Bool(true) =
                        self.eval_demanded_subcall(p.clone(), vec![v.clone()])?
                    {
                        out.push((k, v));
                    }
                }
                Ok(RuntimeVal::MapTree(
                    crate::containers::AvlMapNode::from_sorted_slice(&out),
                ))
            }
            (names::MAP_FILTER_WITH_KEY, [p, m]) => {
                let tm = unpack_map_tree(m)?;
                let mut out = Vec::new();
                for (k, v) in tm.to_vec() {
                    if let RuntimeVal::Bool(true) =
                        self.eval_demanded_subcall(p.clone(), vec![k.clone(), v.clone()])?
                    {
                        out.push((k, v));
                    }
                }
                Ok(RuntimeVal::MapTree(
                    crate::containers::AvlMapNode::from_sorted_slice(&out),
                ))
            }
            (names::MAP_MAP_WITH_KEY, [f, m]) => {
                let tm = unpack_map_tree(m)?;
                let mut out = Vec::new();
                for (k, v) in tm.to_vec() {
                    let nv = self.eval_pure_subcall(f.clone(), vec![k.clone(), v])?;
                    out.push((k, nv));
                }
                Ok(RuntimeVal::MapTree(
                    crate::containers::AvlMapNode::from_sorted_slice(&out),
                ))
            }
            (names::MAP_FOLDL_WITH_KEY, [f, z, m]) => {
                let tm = unpack_map_tree(m)?;
                let mut acc = z.clone();
                for (k, v) in tm.to_vec() {
                    acc = self.eval_pure_subcall(f.clone(), vec![acc, k, v])?;
                }
                Ok(acc)
            }
            (names::MAP_FOLDR_WITH_KEY, [f, z, m]) => {
                let tm = unpack_map_tree(m)?;
                let mut acc = z.clone();
                for (k, v) in tm.to_vec().into_iter().rev() {
                    acc = self.eval_pure_subcall(f.clone(), vec![k, v, acc])?;
                }
                Ok(acc)
            }
            (names::MAP_ADJUST, [f, k, m]) => {
                let tm = unpack_map_tree(m)?;
                let order = self.order.clone();
                if let Some(v) = crate::containers::AvlMapNode::lookup(&tm, k, &mut |x, y| {
                    compare_vals(x, y, &order)
                })? {
                    let nv = self.eval_pure_subcall(f.clone(), vec![v])?;
                    let updated =
                        crate::containers::AvlMapNode::insert(&tm, k.clone(), nv, &mut |x, y| {
                            compare_vals(x, y, &order)
                        })?;
                    Ok(RuntimeVal::MapTree(updated))
                } else {
                    Ok(RuntimeVal::MapTree(tm))
                }
            }
            (names::MAP_UPDATE, [f, k, m]) => {
                let tm = unpack_map_tree(m)?;
                let order = self.order.clone();
                if let Some(v) = crate::containers::AvlMapNode::lookup(&tm, k, &mut |x, y| {
                    compare_vals(x, y, &order)
                })? {
                    let res = self.eval_demanded_subcall(f.clone(), vec![v])?;
                    let updated = match res {
                        RuntimeVal::Data {
                            ctor_name,
                            mut fields,
                            ..
                        } if ctor_name == "Just" && fields.len() == 1 => {
                            crate::containers::AvlMapNode::insert(
                                &tm,
                                k.clone(),
                                fields.pop().unwrap(),
                                &mut |x, y| compare_vals(x, y, &order),
                            )?
                        }
                        _ => crate::containers::AvlMapNode::delete(&tm, k, &mut |x, y| {
                            compare_vals(x, y, &order)
                        })?,
                    };
                    Ok(RuntimeVal::MapTree(updated))
                } else {
                    Ok(RuntimeVal::MapTree(tm))
                }
            }
            (names::MAP_ALTER, [f, k, m]) => {
                let tm = unpack_map_tree(m)?;
                let order = self.order.clone();
                let arg = match crate::containers::AvlMapNode::lookup(&tm, k, &mut |x, y| {
                    compare_vals(x, y, &order)
                })? {
                    Some(v) => make_just(v),
                    None => make_nothing(),
                };
                let res = self.eval_demanded_subcall(f.clone(), vec![arg])?;
                let updated = match res {
                    RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } if ctor_name == "Just" && fields.len() == 1 => {
                        crate::containers::AvlMapNode::insert(
                            &tm,
                            k.clone(),
                            fields.pop().unwrap(),
                            &mut |x, y| compare_vals(x, y, &order),
                        )?
                    }
                    _ => crate::containers::AvlMapNode::delete(&tm, k, &mut |x, y| {
                        compare_vals(x, y, &order)
                    })?,
                };
                Ok(RuntimeVal::MapTree(updated))
            }
            (names::MAP_FIND_WITH_DEFAULT, [def, k, m]) => {
                let tm = unpack_map_tree(m)?;
                match crate::containers::AvlMapNode::lookup(&tm, k, &mut |x, y| {
                    compare_vals(x, y, &self.order)
                })? {
                    Some(v) => Ok(v),
                    None => Ok(def.clone()),
                }
            }
            (names::MAP_LOOKUP_MIN, [m]) => {
                let tm = unpack_map_tree(m)?;
                match crate::containers::AvlMapNode::lookup_min(&tm) {
                    Some((k, v)) => Ok(make_just(RuntimeVal::Tuple(fields![k, v]))),
                    None => Ok(make_nothing()),
                }
            }
            (names::MAP_LOOKUP_MAX, [m]) => {
                let tm = unpack_map_tree(m)?;
                match crate::containers::AvlMapNode::lookup_max(&tm) {
                    Some((k, v)) => Ok(make_just(RuntimeVal::Tuple(fields![k, v]))),
                    None => Ok(make_nothing()),
                }
            }
            (names::MAP_MAP_MAYBE, [f, m]) => {
                let tm = unpack_map_tree(m)?;
                let mut out = Vec::new();
                for (k, v) in tm.to_vec() {
                    if let RuntimeVal::Data {
                        ctor_name,
                        mut fields,
                        ..
                    } = self.eval_demanded_subcall(f.clone(), vec![v])?
                        && ctor_name == "Just"
                        && fields.len() == 1
                    {
                        out.push((k, fields.pop().unwrap()));
                    }
                }
                Ok(RuntimeVal::MapTree(
                    crate::containers::AvlMapNode::from_sorted_slice(&out),
                ))
            }
            (names::SET_EMPTY, []) => {
                Ok(RuntimeVal::SetTree(crate::containers::AvlSetNode::empty()))
            }
            (names::SET_SINGLETON, [x]) => Ok(RuntimeVal::SetTree(
                crate::containers::AvlSetNode::singleton(x.clone()),
            )),
            (names::SET_INSERT, [x, s]) => {
                let ts = unpack_set_tree(s)?;
                let updated =
                    crate::containers::AvlSetNode::insert(&ts, x.clone(), &mut |a, b| {
                        compare_vals(a, b, &self.order)
                    })?;
                Ok(RuntimeVal::SetTree(updated))
            }
            (names::SET_DELETE, [x, s]) => {
                let ts = unpack_set_tree(s)?;
                let updated = crate::containers::AvlSetNode::delete(&ts, x, &mut |a, b| {
                    compare_vals(a, b, &self.order)
                })?;
                Ok(RuntimeVal::SetTree(updated))
            }
            (names::SET_MEMBER, [x, s]) => {
                let ts = unpack_set_tree(s)?;
                let found = crate::containers::AvlSetNode::member(&ts, x, &mut |a, b| {
                    compare_vals(a, b, &self.order)
                })?;
                Ok(RuntimeVal::Bool(found))
            }
            (names::SET_SIZE, [s]) => Ok(RuntimeVal::Int(BigInt::from_i64(
                unpack_set_tree(s)?.len() as i64,
            ))),
            (names::SET_NULL, [s]) => Ok(RuntimeVal::Bool(unpack_set_tree(s)?.is_empty())),
            (names::SET_FROM_LIST, [RuntimeVal::List(c)]) => {
                let mut acc = crate::containers::AvlSetNode::empty();
                for item in list_cell_to_vec(c) {
                    acc = crate::containers::AvlSetNode::insert(&acc, item, &mut |a, b| {
                        compare_vals(a, b, &self.order)
                    })?;
                }
                Ok(RuntimeVal::SetTree(acc))
            }
            (names::SET_TO_LIST, [s]) => Ok(vec_to_list_val(unpack_set_tree(s)?.to_vec())),
            (names::SET_UNION, [a, b]) => {
                let ta = unpack_set_tree(a)?;
                let mut acc = unpack_set_tree(b)?;
                for item in ta.to_vec() {
                    acc = crate::containers::AvlSetNode::insert(&acc, item, &mut |x, y| {
                        compare_vals(x, y, &self.order)
                    })?;
                }
                Ok(RuntimeVal::SetTree(acc))
            }
            (names::SET_INTERSECTION, [a, b]) => {
                let ta = unpack_set_tree(a)?;
                let tb = unpack_set_tree(b)?;
                let mut out = Vec::new();
                for item in ta.to_vec() {
                    if crate::containers::AvlSetNode::member(&tb, &item, &mut |x, y| {
                        compare_vals(x, y, &self.order)
                    })? {
                        out.push(item);
                    }
                }
                Ok(RuntimeVal::SetTree(
                    crate::containers::AvlSetNode::from_sorted_slice(&out),
                ))
            }
            (names::SET_DIFFERENCE, [a, b]) => {
                let ta = unpack_set_tree(a)?;
                let tb = unpack_set_tree(b)?;
                let mut out = Vec::new();
                for item in ta.to_vec() {
                    if !crate::containers::AvlSetNode::member(&tb, &item, &mut |x, y| {
                        compare_vals(x, y, &self.order)
                    })? {
                        out.push(item);
                    }
                }
                Ok(RuntimeVal::SetTree(
                    crate::containers::AvlSetNode::from_sorted_slice(&out),
                ))
            }
            (names::SET_IS_SUBSET_OF, [a, b]) => {
                let ta = unpack_set_tree(a)?;
                let tb = unpack_set_tree(b)?;
                if ta.len() > tb.len() {
                    return Ok(RuntimeVal::Bool(false));
                }
                for item in ta.to_vec() {
                    if !crate::containers::AvlSetNode::member(&tb, &item, &mut |x, y| {
                        compare_vals(x, y, &self.order)
                    })? {
                        return Ok(RuntimeVal::Bool(false));
                    }
                }
                Ok(RuntimeVal::Bool(true))
            }
            (names::SET_FILTER, [p, s]) => {
                let ts = unpack_set_tree(s)?;
                let mut out = Vec::new();
                for item in ts.to_vec() {
                    if let RuntimeVal::Bool(true) =
                        self.eval_demanded_subcall(p.clone(), vec![item.clone()])?
                    {
                        out.push(item);
                    }
                }
                Ok(RuntimeVal::SetTree(
                    crate::containers::AvlSetNode::from_sorted_slice(&out),
                ))
            }
            (names::SET_MAP, [f, s]) => {
                let ts = unpack_set_tree(s)?;
                let mut acc = crate::containers::AvlSetNode::empty();
                for item in ts.to_vec() {
                    let mapped = self.eval_pure_subcall(f.clone(), vec![item])?;
                    acc = self.compare_results(|order| {
                        crate::containers::AvlSetNode::insert(&acc, mapped.clone(), &mut |x, y| {
                            compare_vals(x, y, order)
                        })
                    })?;
                }
                Ok(RuntimeVal::SetTree(acc))
            }
            (names::SET_FOLDL_PRIME, [f, z, s]) => {
                let ts = unpack_set_tree(s)?;
                let mut acc = z.clone();
                for item in ts.to_vec() {
                    acc = self.eval_pure_subcall(f.clone(), vec![acc, item])?;
                }
                Ok(acc)
            }
            (names::SET_FOLDR, [f, z, s]) => {
                let ts = unpack_set_tree(s)?;
                let mut acc = z.clone();
                for item in ts.to_vec().into_iter().rev() {
                    acc = self.eval_pure_subcall(f.clone(), vec![item, acc])?;
                }
                Ok(acc)
            }
            (names::SET_DISJOINT, [a, b]) => {
                let ta = unpack_set_tree(a)?;
                let tb = unpack_set_tree(b)?;
                for item in ta.to_vec() {
                    if crate::containers::AvlSetNode::member(&tb, &item, &mut |x, y| {
                        compare_vals(x, y, &self.order)
                    })? {
                        return Ok(RuntimeVal::Bool(false));
                    }
                }
                Ok(RuntimeVal::Bool(true))
            }
            (names::SET_IS_PROPER_SUBSET_OF, [a, b]) => {
                let ta = unpack_set_tree(a)?;
                let tb = unpack_set_tree(b)?;
                if ta.len() >= tb.len() {
                    return Ok(RuntimeVal::Bool(false));
                }
                for item in ta.to_vec() {
                    if !crate::containers::AvlSetNode::member(&tb, &item, &mut |x, y| {
                        compare_vals(x, y, &self.order)
                    })? {
                        return Ok(RuntimeVal::Bool(false));
                    }
                }
                Ok(RuntimeVal::Bool(true))
            }
            (names::SET_UNIONS, [RuntimeVal::List(c)]) => {
                let mut acc = crate::containers::AvlSetNode::empty();
                for s in list_cell_to_vec(c) {
                    let ts = unpack_set_tree(&s)?;
                    for item in ts.to_vec() {
                        acc = crate::containers::AvlSetNode::insert(&acc, item, &mut |x, y| {
                            compare_vals(x, y, &self.order)
                        })?;
                    }
                }
                Ok(RuntimeVal::SetTree(acc))
            }
            (names::SET_LOOKUP_MIN, [s]) => {
                let ts = unpack_set_tree(s)?;
                Ok(match crate::containers::AvlSetNode::lookup_min(&ts) {
                    Some(v) => make_just(v),
                    None => make_nothing(),
                })
            }
            (names::SET_LOOKUP_MAX, [s]) => {
                let ts = unpack_set_tree(s)?;
                Ok(match crate::containers::AvlSetNode::lookup_max(&ts) {
                    Some(v) => make_just(v),
                    None => make_nothing(),
                })
            }
            // ---- IntMap ----
            (names::INT_MAP_EMPTY, []) => Ok(RuntimeVal::IntMapTree(
                crate::containers::AvlMapNode::empty(),
            )),
            (names::INT_MAP_SINGLETON, [k, v]) => {
                let key = runtime_int_to_i64(k)
                    .ok_or_else(|| Self::err("E02101", "IntMap key must be Int"))?;
                Ok(RuntimeVal::IntMapTree(
                    crate::containers::AvlMapNode::singleton(key, v.clone()),
                ))
            }
            (names::INT_MAP_INSERT, [k, v, RuntimeVal::IntMapTree(tree)]) => {
                let key = runtime_int_to_i64(k)
                    .ok_or_else(|| Self::err("E02101", "IntMap key must be Int"))?;
                let updated =
                    crate::containers::AvlMapNode::insert(tree, key, v.clone(), &mut |x, y| {
                        Ok::<_, Box<Diagnostic>>(x.cmp(y))
                    })?;
                Ok(RuntimeVal::IntMapTree(updated))
            }
            (names::INT_MAP_LOOKUP, [k, RuntimeVal::IntMapTree(tree)]) => {
                let key = runtime_int_to_i64(k)
                    .ok_or_else(|| Self::err("E02101", "IntMap key must be Int"))?;
                match crate::containers::AvlMapNode::lookup(tree, &key, &mut |x, y| {
                    Ok::<_, Box<Diagnostic>>(x.cmp(y))
                })? {
                    Some(v) => Ok(make_just(v)),
                    None => Ok(make_nothing()),
                }
            }
            (names::INT_MAP_DELETE, [k, RuntimeVal::IntMapTree(tree)]) => {
                let key = runtime_int_to_i64(k)
                    .ok_or_else(|| Self::err("E02101", "IntMap key must be Int"))?;
                let updated = crate::containers::AvlMapNode::delete(tree, &key, &mut |x, y| {
                    Ok::<_, Box<Diagnostic>>(x.cmp(y))
                })?;
                Ok(RuntimeVal::IntMapTree(updated))
            }
            (names::INT_MAP_MEMBER, [k, RuntimeVal::IntMapTree(tree)]) => {
                let key = runtime_int_to_i64(k)
                    .ok_or_else(|| Self::err("E02101", "IntMap key must be Int"))?;
                let found = crate::containers::AvlMapNode::lookup(tree, &key, &mut |x, y| {
                    Ok::<_, Box<Diagnostic>>(x.cmp(y))
                })?
                .is_some();
                Ok(RuntimeVal::Bool(found))
            }
            (names::INT_MAP_SIZE, [RuntimeVal::IntMapTree(tree)]) => {
                Ok(RuntimeVal::Int(BigInt::from_i64(tree.len() as i64)))
            }
            (names::INT_MAP_NULL, [RuntimeVal::IntMapTree(tree)]) => {
                Ok(RuntimeVal::Bool(tree.is_empty()))
            }
            (names::INT_MAP_UNION, [RuntimeVal::IntMapTree(a), RuntimeVal::IntMapTree(b)]) => {
                let mut acc = Rc::clone(b);
                for (k, v) in a.to_vec() {
                    acc = crate::containers::AvlMapNode::insert(&acc, k, v, &mut |x, y| {
                        Ok::<_, Box<Diagnostic>>(x.cmp(y))
                    })?;
                }
                Ok(RuntimeVal::IntMapTree(acc))
            }
            (
                names::INT_MAP_UNION_WITH,
                [f, RuntimeVal::IntMapTree(a), RuntimeVal::IntMapTree(b)],
            ) => {
                let mut acc = Rc::clone(b);
                for (k, va) in a.to_vec() {
                    let existing = crate::containers::AvlMapNode::lookup(&acc, &k, &mut |x, y| {
                        Ok::<_, Box<Diagnostic>>(x.cmp(y))
                    })?;
                    let new_v = match existing {
                        Some(vb) => self.eval_pure_subcall(f.clone(), vec![va, vb])?,
                        None => va,
                    };
                    acc = crate::containers::AvlMapNode::insert(&acc, k, new_v, &mut |x, y| {
                        Ok::<_, Box<Diagnostic>>(x.cmp(y))
                    })?;
                }
                Ok(RuntimeVal::IntMapTree(acc))
            }
            (
                names::INT_MAP_INTERSECTION,
                [RuntimeVal::IntMapTree(a), RuntimeVal::IntMapTree(b)],
            ) => {
                let mut out = Vec::new();
                for (k, v) in a.to_vec() {
                    if crate::containers::AvlMapNode::lookup(b, &k, &mut |x, y| {
                        Ok::<_, Box<Diagnostic>>(x.cmp(y))
                    })?
                    .is_some()
                    {
                        out.push((k, v));
                    }
                }
                Ok(RuntimeVal::IntMapTree(
                    crate::containers::AvlMapNode::from_sorted_slice(&out),
                ))
            }
            (names::INT_MAP_DIFFERENCE, [RuntimeVal::IntMapTree(a), RuntimeVal::IntMapTree(b)]) => {
                let mut out = Vec::new();
                for (k, v) in a.to_vec() {
                    if crate::containers::AvlMapNode::lookup(b, &k, &mut |x, y| {
                        Ok::<_, Box<Diagnostic>>(x.cmp(y))
                    })?
                    .is_none()
                    {
                        out.push((k, v));
                    }
                }
                Ok(RuntimeVal::IntMapTree(
                    crate::containers::AvlMapNode::from_sorted_slice(&out),
                ))
            }
            (names::INT_MAP_FOLDL_WITH_KEY, [f, z, RuntimeVal::IntMapTree(tree)]) => {
                let mut acc = z.clone();
                for (k, v) in tree.to_vec() {
                    acc = self.eval_pure_subcall(
                        f.clone(),
                        vec![acc, RuntimeVal::Int(BigInt::from_i64(k)), v],
                    )?;
                }
                Ok(acc)
            }
            (names::INT_MAP_TO_LIST, [RuntimeVal::IntMapTree(tree)]) => {
                let pairs = tree
                    .to_vec()
                    .into_iter()
                    .map(|(k, v)| {
                        RuntimeVal::Tuple(fields![RuntimeVal::Int(BigInt::from_i64(k)), v])
                    })
                    .collect();
                Ok(vec_to_list_val(pairs))
            }
            (names::INT_MAP_FROM_LIST, [RuntimeVal::List(c)]) => {
                let mut tree = crate::containers::AvlMapNode::empty();
                for item in list_cell_to_vec(c) {
                    let RuntimeVal::Tuple(mut pair) = item else {
                        return Err(Self::err(
                            "E02101",
                            "IntMap.fromList expects (Int, a) tuples",
                        ));
                    };
                    if pair.len() != 2 {
                        return Err(Self::err("E02101", "IntMap.fromList expects 2-tuples"));
                    }
                    let v = pair.pop().unwrap();
                    let k = pair.pop().unwrap();
                    let key = runtime_int_to_i64(&k)
                        .ok_or_else(|| Self::err("E02101", "IntMap key must be Int"))?;
                    tree = crate::containers::AvlMapNode::insert(&tree, key, v, &mut |x, y| {
                        Ok::<_, Box<Diagnostic>>(x.cmp(y))
                    })?;
                }
                Ok(RuntimeVal::IntMapTree(tree))
            }
            // ---- IntSet ----
            (names::INT_SET_EMPTY, []) => Ok(RuntimeVal::IntSetTree(
                crate::containers::AvlSetNode::empty(),
            )),
            (names::INT_SET_SINGLETON, [x]) => {
                let val = runtime_int_to_i64(x)
                    .ok_or_else(|| Self::err("E02101", "IntSet element must be Int"))?;
                Ok(RuntimeVal::IntSetTree(
                    crate::containers::AvlSetNode::singleton(val),
                ))
            }
            (names::INT_SET_INSERT, [x, RuntimeVal::IntSetTree(tree)]) => {
                let val = runtime_int_to_i64(x)
                    .ok_or_else(|| Self::err("E02101", "IntSet element must be Int"))?;
                let updated = crate::containers::AvlSetNode::insert(tree, val, &mut |a, b| {
                    Ok::<_, Box<Diagnostic>>(a.cmp(b))
                })?;
                Ok(RuntimeVal::IntSetTree(updated))
            }
            (names::INT_SET_DELETE, [x, RuntimeVal::IntSetTree(tree)]) => {
                let val = runtime_int_to_i64(x)
                    .ok_or_else(|| Self::err("E02101", "IntSet element must be Int"))?;
                let updated = crate::containers::AvlSetNode::delete(tree, &val, &mut |a, b| {
                    Ok::<_, Box<Diagnostic>>(a.cmp(b))
                })?;
                Ok(RuntimeVal::IntSetTree(updated))
            }
            (names::INT_SET_MEMBER, [x, RuntimeVal::IntSetTree(tree)]) => {
                let val = runtime_int_to_i64(x)
                    .ok_or_else(|| Self::err("E02101", "IntSet element must be Int"))?;
                let found = crate::containers::AvlSetNode::member(tree, &val, &mut |a, b| {
                    Ok::<_, Box<Diagnostic>>(a.cmp(b))
                })?;
                Ok(RuntimeVal::Bool(found))
            }
            (names::INT_SET_SIZE, [RuntimeVal::IntSetTree(tree)]) => {
                Ok(RuntimeVal::Int(BigInt::from_i64(tree.len() as i64)))
            }
            (names::INT_SET_NULL, [RuntimeVal::IntSetTree(tree)]) => {
                Ok(RuntimeVal::Bool(tree.is_empty()))
            }
            (names::INT_SET_UNION, [RuntimeVal::IntSetTree(a), RuntimeVal::IntSetTree(b)]) => {
                let mut acc = Rc::clone(b);
                for x in a.to_vec() {
                    acc = crate::containers::AvlSetNode::insert(&acc, x, &mut |p, q| {
                        Ok::<_, Box<Diagnostic>>(p.cmp(q))
                    })?;
                }
                Ok(RuntimeVal::IntSetTree(acc))
            }
            (
                names::INT_SET_INTERSECTION,
                [RuntimeVal::IntSetTree(a), RuntimeVal::IntSetTree(b)],
            ) => {
                let mut out = Vec::new();
                for x in a.to_vec() {
                    if crate::containers::AvlSetNode::member(b, &x, &mut |p, q| {
                        Ok::<_, Box<Diagnostic>>(p.cmp(q))
                    })? {
                        out.push(x);
                    }
                }
                Ok(RuntimeVal::IntSetTree(
                    crate::containers::AvlSetNode::from_sorted_slice(&out),
                ))
            }
            (names::INT_SET_DIFFERENCE, [RuntimeVal::IntSetTree(a), RuntimeVal::IntSetTree(b)]) => {
                let mut out = Vec::new();
                for x in a.to_vec() {
                    if !crate::containers::AvlSetNode::member(b, &x, &mut |p, q| {
                        Ok::<_, Box<Diagnostic>>(p.cmp(q))
                    })? {
                        out.push(x);
                    }
                }
                Ok(RuntimeVal::IntSetTree(
                    crate::containers::AvlSetNode::from_sorted_slice(&out),
                ))
            }
            (
                names::INT_SET_IS_SUBSET_OF,
                [RuntimeVal::IntSetTree(a), RuntimeVal::IntSetTree(b)],
            ) => {
                if a.len() > b.len() {
                    return Ok(RuntimeVal::Bool(false));
                }
                for x in a.to_vec() {
                    if !crate::containers::AvlSetNode::member(b, &x, &mut |p, q| {
                        Ok::<_, Box<Diagnostic>>(p.cmp(q))
                    })? {
                        return Ok(RuntimeVal::Bool(false));
                    }
                }
                Ok(RuntimeVal::Bool(true))
            }
            (names::INT_SET_TO_LIST, [RuntimeVal::IntSetTree(tree)]) => {
                let items = tree
                    .to_vec()
                    .into_iter()
                    .map(|x| RuntimeVal::Int(BigInt::from_i64(x)))
                    .collect();
                Ok(vec_to_list_val(items))
            }
            (names::INT_SET_FROM_LIST, [RuntimeVal::List(c)]) => {
                let mut tree = crate::containers::AvlSetNode::empty();
                for item in list_cell_to_vec(c) {
                    let val = runtime_int_to_i64(&item)
                        .ok_or_else(|| Self::err("E02101", "IntSet element must be Int"))?;
                    tree = crate::containers::AvlSetNode::insert(&tree, val, &mut |p, q| {
                        Ok::<_, Box<Diagnostic>>(p.cmp(q))
                    })?;
                }
                Ok(RuntimeVal::IntSetTree(tree))
            }
            // ---- Sequence ----
            // ---- Tree ----
            (
                names::TREE_ROOT_LABEL,
                [
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) if ctor_name == "Node" && fields.len() == 2 => Ok(fields[0].clone()),
            (
                names::TREE_SUB_FOREST,
                [
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) if ctor_name == "Node" && fields.len() == 2 => Ok(fields[1].clone()),
            (names::TREE_FLATTEN, [t]) => {
                fn go(val: &RuntimeVal, out: &mut Vec<RuntimeVal>) -> EvalRes<()> {
                    let RuntimeVal::Data {
                        ctor_name, fields, ..
                    } = val
                    else {
                        return Err(Machine::err("E02101", "Tree.flatten expects Tree"));
                    };
                    if ctor_name != "Node" || fields.len() != 2 {
                        return Err(Machine::err("E02101", "Tree.flatten expects Node"));
                    }
                    out.push(fields[0].clone());
                    let RuntimeVal::List(cell) = &fields[1] else {
                        return Err(Machine::err("E02101", "corrupt Tree forest"));
                    };
                    for child in list_cell_to_vec(cell) {
                        go(&child, out)?;
                    }
                    Ok(())
                }
                let mut out = Vec::new();
                go(t, &mut out)?;
                Ok(vec_to_list_val(out))
            }
            (names::TREE_LEVELS, [t]) => {
                let mut result = Vec::new();
                let mut queue = vec![t.clone()];
                while !queue.is_empty() {
                    let mut level = Vec::with_capacity(queue.len());
                    let mut next = Vec::new();
                    for node in queue {
                        let RuntimeVal::Data {
                            ctor_name, fields, ..
                        } = node
                        else {
                            return Err(Machine::err("E02101", "Tree.levels expects Tree"));
                        };
                        if ctor_name != "Node" || fields.len() != 2 {
                            return Err(Machine::err("E02101", "Tree.levels expects Node"));
                        }
                        level.push(fields[0].clone());
                        if let RuntimeVal::List(cell) = &fields[1] {
                            next.extend(list_cell_to_vec(cell));
                        }
                    }
                    result.push(vec_to_list_val(level));
                    queue = next;
                }
                Ok(vec_to_list_val(result))
            }
            (names::TREE_UNFOLD_TREE, [f, seed]) => self.eval_unfold_tree(f.clone(), seed.clone()),
            (names::TREE_UNFOLD_FOREST, [f, RuntimeVal::List(c)]) => {
                let mut out = Vec::new();
                for seed in list_cell_to_vec(c) {
                    out.push(self.eval_unfold_tree(f.clone(), seed)?);
                }
                Ok(vec_to_list_val(out))
            }
            // ---- Graph ----
            (names::GRAPH_BUILD_G, [RuntimeVal::Tuple(bounds), RuntimeVal::List(edges_cell)])
                if bounds.len() == 2 =>
            {
                let lo = runtime_int_to_i64(&bounds[0])
                    .ok_or_else(|| Self::err("E02101", "Graph.buildG bounds must be Int"))?;
                let hi = runtime_int_to_i64(&bounds[1])
                    .ok_or_else(|| Self::err("E02101", "Graph.buildG bounds must be Int"))?;
                let mut raw_edges = Vec::new();
                for item in list_cell_to_vec(edges_cell) {
                    let RuntimeVal::Tuple(pair) = item else {
                        return Err(Self::err("E02101", "Graph.buildG edges must be (Int, Int)"));
                    };
                    if pair.len() != 2 {
                        return Err(Self::err("E02101", "Graph.buildG edges must be 2-tuples"));
                    }
                    let u = runtime_int_to_i64(&pair[0])
                        .ok_or_else(|| Self::err("E02101", "Graph vertex must be Int"))?;
                    let v = runtime_int_to_i64(&pair[1])
                        .ok_or_else(|| Self::err("E02101", "Graph vertex must be Int"))?;
                    raw_edges.push((u, v));
                }
                Ok(RuntimeVal::GraphVal(Rc::new(
                    crate::containers::GraphData::build((lo, hi), raw_edges),
                )))
            }
            (names::GRAPH_VERTICES, [RuntimeVal::GraphVal(g)]) => Ok(vec_to_list_val(
                g.vertices()
                    .into_iter()
                    .map(|v| RuntimeVal::Int(BigInt::from_i64(v)))
                    .collect(),
            )),
            (names::GRAPH_EDGES, [RuntimeVal::GraphVal(g)]) => Ok(vec_to_list_val(
                g.edge_list
                    .iter()
                    .map(|&(u, v)| {
                        RuntimeVal::Tuple(fields![
                            RuntimeVal::Int(BigInt::from_i64(u)),
                            RuntimeVal::Int(BigInt::from_i64(v)),
                        ])
                    })
                    .collect(),
            )),
            (names::GRAPH_TOP_SORT, [RuntimeVal::GraphVal(g)]) => Ok(vec_to_list_val(
                g.top_sort()
                    .into_iter()
                    .map(|v| RuntimeVal::Int(BigInt::from_i64(v)))
                    .collect(),
            )),
            (names::GRAPH_SCC, [RuntimeVal::GraphVal(g)]) => Ok(vec_to_list_val(
                g.scc()
                    .into_iter()
                    .map(|comp| {
                        vec_to_list_val(
                            comp.into_iter()
                                .map(|v| RuntimeVal::Int(BigInt::from_i64(v)))
                                .collect(),
                        )
                    })
                    .collect(),
            )),
            (names::GRAPH_REACHABLE, [RuntimeVal::GraphVal(g), v]) => {
                let start = runtime_int_to_i64(v)
                    .ok_or_else(|| Self::err("E02101", "Graph.reachable vertex must be Int"))?;
                Ok(vec_to_list_val(
                    g.reachable(start)
                        .into_iter()
                        .map(|u| RuntimeVal::Int(BigInt::from_i64(u)))
                        .collect(),
                ))
            }
            (names::GRAPH_PATH, [RuntimeVal::GraphVal(g), u, v]) => {
                let start = runtime_int_to_i64(u)
                    .ok_or_else(|| Self::err("E02101", "Graph.path vertex must be Int"))?;
                let goal = runtime_int_to_i64(v)
                    .ok_or_else(|| Self::err("E02101", "Graph.path vertex must be Int"))?;
                Ok(RuntimeVal::Bool(g.path(start, goal)))
            }
            // ---- Ix ----
            (names::IX_RANGE, [RuntimeVal::Tuple(bounds)]) if bounds.len() == 2 => {
                let xs = ix_range(&bounds[0], &bounds[1])?;
                Ok(vec_to_list_val(xs))
            }
            (names::IX_INDEX, [RuntimeVal::Tuple(bounds), i]) if bounds.len() == 2 => {
                let idx = ix_index(&bounds[0], &bounds[1], i)?;
                Ok(RuntimeVal::Int(BigInt::from_i64(idx)))
            }
            (names::IX_IN_RANGE, [RuntimeVal::Tuple(bounds), i]) if bounds.len() == 2 => {
                Ok(RuntimeVal::Bool(ix_in_range(&bounds[0], &bounds[1], i)?))
            }
            (names::IX_RANGE_SIZE, [RuntimeVal::Tuple(bounds)]) if bounds.len() == 2 => {
                let sz = ix_range_size(&bounds[0], &bounds[1])?;
                Ok(RuntimeVal::Int(BigInt::from_i64(sz)))
            }
            // ---- Array ----
            (names::ARRAY_ARRAY, [RuntimeVal::Tuple(bounds), RuntimeVal::List(c)])
                if bounds.len() == 2 =>
            {
                let lo = bounds[0].clone();
                let hi = bounds[1].clone();
                let sz = ix_range_size(&lo, &hi)?;
                let mut slots: Vec<Option<RuntimeVal>> = vec![None; sz.max(0) as usize];
                for item in list_cell_to_vec(c) {
                    let RuntimeVal::Tuple(mut pair) = item else {
                        return Err(Self::err("E02101", "Array.array expects (i, e) tuples"));
                    };
                    if pair.len() != 2 {
                        return Err(Self::err("E02101", "Array.array expects 2-tuples"));
                    }
                    let val = pair.pop().unwrap();
                    let key = pair.pop().unwrap();
                    if !ix_in_range(&lo, &hi, &key)? {
                        return Ok(make_nothing());
                    }
                    let idx = ix_index(&lo, &hi, &key)?;
                    if idx < 0 || (idx as usize) >= slots.len() {
                        return Ok(make_nothing());
                    }
                    slots[idx as usize] = Some(val);
                }
                let mut elems = Vec::with_capacity(slots.len());
                for slot in slots {
                    let Some(v) = slot else {
                        return Ok(make_nothing());
                    };
                    elems.push(v);
                }
                Ok(make_just(RuntimeVal::ArrayVal(Rc::new(ArrayData {
                    lo,
                    hi,
                    elems: Rc::from(elems),
                }))))
            }
            (names::ARRAY_LIST_ARRAY, [RuntimeVal::Tuple(bounds), RuntimeVal::List(c)])
                if bounds.len() == 2 =>
            {
                let lo = bounds[0].clone();
                let hi = bounds[1].clone();
                let sz = ix_range_size(&lo, &hi)?;
                let xs = list_cell_to_vec(c);
                let need = sz.max(0) as usize;
                if xs.len() < need {
                    return Ok(make_nothing());
                }
                let elems: Rc<[RuntimeVal]> =
                    Rc::from(xs.into_iter().take(need).collect::<Vec<_>>());
                Ok(make_just(RuntimeVal::ArrayVal(Rc::new(ArrayData {
                    lo,
                    hi,
                    elems,
                }))))
            }
            (names::ARRAY_BOUNDS, [RuntimeVal::ArrayVal(arr)]) => {
                Ok(RuntimeVal::Tuple(fields![arr.lo.clone(), arr.hi.clone()]))
            }
            (names::ARRAY_AT, [RuntimeVal::ArrayVal(arr), key]) => {
                if !ix_in_range(&arr.lo, &arr.hi, key)? {
                    return Ok(make_nothing());
                }
                let idx = ix_index(&arr.lo, &arr.hi, key)?;
                if idx < 0 || (idx as usize) >= arr.elems.len() {
                    Ok(make_nothing())
                } else {
                    Ok(make_just(arr.elems[idx as usize].clone()))
                }
            }
            (names::ARRAY_ELEMS, [RuntimeVal::ArrayVal(arr)]) => {
                Ok(vec_to_list_val(arr.elems.to_vec()))
            }
            (names::ARRAY_INDICES, [RuntimeVal::ArrayVal(arr)]) => {
                Ok(vec_to_list_val(ix_range(&arr.lo, &arr.hi)?))
            }
            (names::ARRAY_ASSOCS, [RuntimeVal::ArrayVal(arr)]) => {
                let idxs = ix_range(&arr.lo, &arr.hi)?;
                let pairs = idxs
                    .into_iter()
                    .zip(arr.elems.iter().cloned())
                    .map(|(i, e)| RuntimeVal::Tuple(fields![i, e]))
                    .collect();
                Ok(vec_to_list_val(pairs))
            }
            (
                names::ARRAY_ACCUM_ARRAY,
                [f, init, RuntimeVal::Tuple(bounds), RuntimeVal::List(c)],
            ) if bounds.len() == 2 => {
                let lo = bounds[0].clone();
                let hi = bounds[1].clone();
                let sz = ix_range_size(&lo, &hi)?;
                let mut acc = vec![init.clone(); sz.max(0) as usize];
                for item in list_cell_to_vec(c) {
                    let RuntimeVal::Tuple(mut pair) = item else {
                        return Err(Self::err(
                            "E02101",
                            "Array.accumArray expects (i, a) tuples",
                        ));
                    };
                    if pair.len() != 2 {
                        return Err(Self::err("E02101", "Array.accumArray expects 2-tuples"));
                    }
                    let a_val = pair.pop().unwrap();
                    let key = pair.pop().unwrap();
                    if !ix_in_range(&lo, &hi, &key)? {
                        return Ok(make_nothing());
                    }
                    let idx = ix_index(&lo, &hi, &key)?;
                    if idx < 0 || (idx as usize) >= acc.len() {
                        return Ok(make_nothing());
                    }
                    let cur = acc[idx as usize].clone();
                    acc[idx as usize] = self.eval_pure_subcall(f.clone(), vec![cur, a_val])?;
                }
                Ok(make_just(RuntimeVal::ArrayVal(Rc::new(ArrayData {
                    lo,
                    hi,
                    elems: Rc::from(acc),
                }))))
            }
            (names::ARRAY_IXMAP, [RuntimeVal::Tuple(bounds), f, RuntimeVal::ArrayVal(arr)])
                if bounds.len() == 2 =>
            {
                let lo = bounds[0].clone();
                let hi = bounds[1].clone();
                let new_indices = ix_range(&lo, &hi)?;
                let mut elems = Vec::with_capacity(new_indices.len());
                for i in new_indices {
                    let mapped = self.eval_pure_subcall(f.clone(), vec![i])?;
                    let mapped = self.deep_force_runtime(mapped)?;
                    if !ix_in_range(&arr.lo, &arr.hi, &mapped)? {
                        return Ok(make_nothing());
                    }
                    let idx = ix_index(&arr.lo, &arr.hi, &mapped)?;
                    if idx < 0 || (idx as usize) >= arr.elems.len() {
                        return Ok(make_nothing());
                    }
                    elems.push(arr.elems[idx as usize].clone());
                }
                Ok(make_just(RuntimeVal::ArrayVal(Rc::new(ArrayData {
                    lo,
                    hi,
                    elems: Rc::from(elems),
                }))))
            }
            (names::ARRAY_DENSE_FROM_LIST, [RuntimeVal::List(c)]) => {
                Ok(RuntimeVal::DenseArrayVal(Rc::from(list_cell_to_vec(c))))
            }
            (names::ARRAY_DENSE_TO_LIST, [RuntimeVal::DenseArrayVal(elems)]) => {
                Ok(vec_to_list_val(elems.to_vec()))
            }
            (names::ARRAY_DENSE_LENGTH, [RuntimeVal::DenseArrayVal(elems)]) => {
                Ok(RuntimeVal::Int(BigInt::from_i64(elems.len() as i64)))
            }
            (names::ARRAY_DENSE_AT, [RuntimeVal::DenseArrayVal(elems), idx]) => {
                let Some(i) = runtime_int_to_i64(idx) else {
                    return Ok(make_nothing());
                };
                if i < 0 || (i as usize) >= elems.len() {
                    Ok(make_nothing())
                } else {
                    Ok(make_just(elems[i as usize].clone()))
                }
            }
            (names::ARRAY_DENSE_SLICE, [start, end, RuntimeVal::DenseArrayVal(elems)]) => {
                let len = elems.len();
                let s = runtime_int_to_usize(start).min(len);
                let e = runtime_int_to_usize(end).clamp(s, len);
                Ok(RuntimeVal::DenseArrayVal(Rc::from(elems[s..e].to_vec())))
            }
            // ---- The positions of an array (Emet ADR 0156) ----
            (names::BUILTIN_REFILL, [RuntimeVal::ArrayVal(arr), RuntimeVal::List(elems)]) => {
                Ok(RuntimeVal::ArrayVal(Rc::new(ArrayData {
                    lo: arr.lo.clone(),
                    hi: arr.hi.clone(),
                    elems: list_cell_to_vec(elems).into(),
                })))
            }
            (names::BUILTIN_REFILL, [map, RuntimeVal::List(elems)]) => {
                let keys = unpack_map_entries(map)?.into_iter().map(|(key, _)| key);
                Ok(pack_map_entries(
                    keys.zip(list_cell_to_vec(elems)).collect(),
                ))
            }
            (names::BUILTIN_POSITIONS, [len]) => {
                let last = runtime_int_to_usize(len) as i64 - 1;
                Ok(RuntimeVal::Tuple(fields![
                    RuntimeVal::Int(BigInt::from_i64(0)),
                    RuntimeVal::Int(BigInt::from_i64(last)),
                ]))
            }
            (names::BUILTIN_REBOUND, [RuntimeVal::Tuple(bounds), RuntimeVal::ArrayVal(arr)])
                if bounds.len() == 2 =>
            {
                Ok(RuntimeVal::ArrayVal(Rc::new(ArrayData {
                    lo: bounds[0].clone(),
                    hi: bounds[1].clone(),
                    elems: Rc::clone(&arr.elems),
                })))
            }
            (names::BUILTIN_SLOTS, [RuntimeVal::ArrayVal(arr)]) => {
                let last = arr.elems.len() as i64 - 1;
                Ok(RuntimeVal::ArrayVal(Rc::new(ArrayData {
                    lo: RuntimeVal::Int(BigInt::from_i64(0)),
                    hi: RuntimeVal::Int(BigInt::from_i64(last)),
                    elems: Rc::clone(&arr.elems),
                })))
            }
            (
                names::BUILTIN_NEW_MUT_SLOTS | names::BUILTIN_NEW_STSLOTS,
                [RuntimeVal::Tuple(bounds), len, init],
            ) if bounds.len() == 2 => {
                let elems = vec![init.clone(); runtime_int_to_usize(len)];
                Ok(RuntimeVal::MutArrayVal(Rc::new(std::cell::RefCell::new(
                    MutArrayData {
                        lo: bounds[0].clone(),
                        hi: bounds[1].clone(),
                        elems,
                    },
                ))))
            }
            (
                names::BUILTIN_READ_MUT_SLOT | names::BUILTIN_READ_STSLOT,
                [RuntimeVal::MutArrayVal(arr), at],
            ) => {
                let arr = arr.borrow();
                let at = runtime_int_to_i64(at).and_then(|at| usize::try_from(at).ok());
                Ok(match at.and_then(|at| arr.elems.get(at)) {
                    Some(value) => make_just(value.clone()),
                    None => make_nothing(),
                })
            }
            (
                names::BUILTIN_WRITE_MUT_SLOT | names::BUILTIN_WRITE_STSLOT,
                [RuntimeVal::MutArrayVal(arr), at, value],
            ) => {
                let mut arr = arr.borrow_mut();
                let at = runtime_int_to_i64(at).and_then(|at| usize::try_from(at).ok());
                let slot = at.and_then(|at| arr.elems.get_mut(at));
                let is_written = slot.map(|slot| *slot = value.clone()).is_some();
                Ok(RuntimeVal::Bool(is_written))
            }
            // ---- ST / Mut ----
            (names::ST_NEW_STREF, [v]) | (names::MUT_NEW_MUT_REF, [v]) => Ok(
                RuntimeVal::MutRefVal(Rc::new(std::cell::RefCell::new(v.clone()))),
            ),
            (names::ST_READ_STREF, [RuntimeVal::MutRefVal(cell)])
            | (names::MUT_READ_MUT_REF, [RuntimeVal::MutRefVal(cell)]) => Ok(cell.borrow().clone()),
            (names::ST_WRITE_STREF, [RuntimeVal::MutRefVal(cell), v])
            | (names::MUT_WRITE_MUT_REF, [RuntimeVal::MutRefVal(cell), v]) => {
                *cell.borrow_mut() = v.clone();
                Ok(RuntimeVal::Unit)
            }
            (names::ST_MODIFY_STREF, [RuntimeVal::MutRefVal(cell), f])
            | (names::MUT_MODIFY_MUT_REF, [RuntimeVal::MutRefVal(cell), f]) => {
                let cur = cell.borrow().clone();
                let next = self.eval_pure_subcall(f.clone(), vec![cur])?;
                *cell.borrow_mut() = next;
                Ok(RuntimeVal::Unit)
            }
            (names::ST_NEW_STARRAY, [RuntimeVal::Tuple(bounds), init])
            | (names::MUT_NEW_MUT_ARRAY, [RuntimeVal::Tuple(bounds), init])
                if bounds.len() == 2 =>
            {
                let lo = bounds[0].clone();
                let hi = bounds[1].clone();
                let sz = ix_range_size(&lo, &hi)?;
                let elems = vec![init.clone(); sz.max(0) as usize];
                Ok(RuntimeVal::MutArrayVal(Rc::new(std::cell::RefCell::new(
                    MutArrayData { lo, hi, elems },
                ))))
            }
            (names::ST_READ_STARRAY, [RuntimeVal::MutArrayVal(arr), key])
            | (names::MUT_READ_MUT_ARRAY, [RuntimeVal::MutArrayVal(arr), key]) => {
                let arr = arr.borrow();
                if !ix_in_range(&arr.lo, &arr.hi, key)? {
                    return Ok(make_nothing());
                }
                let idx = ix_index(&arr.lo, &arr.hi, key)?;
                if idx < 0 || (idx as usize) >= arr.elems.len() {
                    Ok(make_nothing())
                } else {
                    Ok(make_just(arr.elems[idx as usize].clone()))
                }
            }
            (names::ST_WRITE_STARRAY, [RuntimeVal::MutArrayVal(arr), key, val])
            | (names::MUT_WRITE_MUT_ARRAY, [RuntimeVal::MutArrayVal(arr), key, val]) => {
                let mut arr = arr.borrow_mut();
                if !ix_in_range(&arr.lo, &arr.hi, key)? {
                    return Ok(RuntimeVal::Bool(false));
                }
                let idx = ix_index(&arr.lo, &arr.hi, key)?;
                if idx < 0 || (idx as usize) >= arr.elems.len() {
                    Ok(RuntimeVal::Bool(false))
                } else {
                    arr.elems[idx as usize] = val.clone();
                    Ok(RuntimeVal::Bool(true))
                }
            }
            (names::ST_BOUNDS_STARRAY, [RuntimeVal::MutArrayVal(arr)])
            | (names::MUT_BOUNDS_MUT_ARRAY, [RuntimeVal::MutArrayVal(arr)]) => {
                let arr = arr.borrow();
                Ok(RuntimeVal::Tuple(fields![arr.lo.clone(), arr.hi.clone()]))
            }
            (names::ST_FREEZE, [RuntimeVal::MutArrayVal(arr)])
            | (names::MUT_FREEZE_MUT_ARRAY, [RuntimeVal::MutArrayVal(arr)]) => {
                let arr = arr.borrow();
                Ok(RuntimeVal::ArrayVal(Rc::new(ArrayData {
                    lo: arr.lo.clone(),
                    hi: arr.hi.clone(),
                    elems: Rc::from(arr.elems.clone()),
                })))
            }
            (names::ST_THAW, [RuntimeVal::ArrayVal(arr)]) => Ok(RuntimeVal::MutArrayVal(Rc::new(
                std::cell::RefCell::new(MutArrayData {
                    lo: arr.lo.clone(),
                    hi: arr.hi.clone(),
                    elems: arr.elems.to_vec(),
                }),
            ))),
            // ---- Vec / Fin / Type.Equality ----
            (
                names::VEC_HEAD,
                [
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) if ctor_name == "Cons" && fields.len() == 2 => Ok(fields[0].clone()),
            (
                names::VEC_TAIL,
                [
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ],
            ) if ctor_name == "Cons" && fields.len() == 2 => Ok(fields[1].clone()),
            (names::VEC_APPEND, [xs, ys]) => {
                fn go(xs: &RuntimeVal, ys: &RuntimeVal) -> EvalRes<RuntimeVal> {
                    match xs {
                        RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nil" => Ok(ys.clone()),
                        RuntimeVal::Data {
                            ctor_name, fields, ..
                        } if ctor_name == "Cons" && fields.len() == 2 => {
                            let rest = go(&fields[1], ys)?;
                            Ok(RuntimeVal::Data {
                                type_name: Name::of(&"Vec"),
                                ctor_name: Name::of(&"Cons"),
                                type_module: None,
                                fields: fields![fields[0].clone(), rest],
                                field_names: None,
                                test_registration: None,
                            })
                        }
                        _ => Err(Machine::err("E02101", "Vec.append expects Vec")),
                    }
                }
                go(xs, ys)
            }
            (names::VEC_ZIP_WITH, [f, xs, ys]) => {
                let mut x_vec = Vec::new();
                let mut cur_x = xs.clone();
                while let RuntimeVal::Data {
                    ctor_name, fields, ..
                } = cur_x
                {
                    if ctor_name == "Cons" && fields.len() == 2 {
                        x_vec.push(fields[0].clone());
                        cur_x = fields[1].clone();
                    } else {
                        break;
                    }
                }
                let mut y_vec = Vec::new();
                let mut cur_y = ys.clone();
                while let RuntimeVal::Data {
                    ctor_name, fields, ..
                } = cur_y
                {
                    if ctor_name == "Cons" && fields.len() == 2 {
                        y_vec.push(fields[0].clone());
                        cur_y = fields[1].clone();
                    } else {
                        break;
                    }
                }
                let mut acc = RuntimeVal::Data {
                    type_name: Name::of(&"Vec"),
                    ctor_name: Name::of(&"Nil"),
                    type_module: None,
                    fields: Fields::default(),
                    field_names: None,
                    test_registration: None,
                };
                let mut zipped = Vec::new();
                for (xv, yv) in x_vec.into_iter().zip(y_vec) {
                    zipped.push(self.eval_pure_subcall(f.clone(), vec![xv, yv])?);
                }
                for zv in zipped.into_iter().rev() {
                    acc = RuntimeVal::Data {
                        type_name: Name::of(&"Vec"),
                        ctor_name: Name::of(&"Cons"),
                        type_module: None,
                        fields: fields![zv, acc],
                        field_names: None,
                        test_registration: None,
                    };
                }
                Ok(acc)
            }
            (names::VEC_INDEX, [xs, fin]) => {
                let mut idx = 0usize;
                let mut cur_f = fin.clone();
                while let RuntimeVal::Data {
                    ctor_name, fields, ..
                } = cur_f
                {
                    if ctor_name == "FS" && fields.len() == 1 {
                        idx += 1;
                        cur_f = fields[0].clone();
                    } else {
                        break;
                    }
                }
                let mut cur_x = xs.clone();
                for _ in 0..idx {
                    if let RuntimeVal::Data {
                        ctor_name, fields, ..
                    } = cur_x
                        && ctor_name == "Cons"
                        && fields.len() == 2
                    {
                        cur_x = fields[1].clone();
                    } else {
                        return Err(Self::err("E02101", "Vec.index out of bounds"));
                    }
                }
                if let RuntimeVal::Data {
                    ctor_name, fields, ..
                } = cur_x
                    && ctor_name == "Cons"
                    && fields.len() == 2
                {
                    Ok(fields[0].clone())
                } else {
                    Err(Self::err("E02101", "Vec.index out of bounds"))
                }
            }
            (names::VEC_TO_LIST, [xs]) => {
                let mut out = Vec::new();
                let mut cur = xs.clone();
                while let RuntimeVal::Data {
                    ctor_name, fields, ..
                } = cur
                {
                    if ctor_name == "Cons" && fields.len() == 2 {
                        out.push(fields[0].clone());
                        cur = fields[1].clone();
                    } else {
                        break;
                    }
                }
                Ok(vec_to_list_val(out))
            }
            (names::VEC_LENGTH, [xs]) => {
                let mut len = 0i64;
                let mut cur = xs.clone();
                while let RuntimeVal::Data {
                    ctor_name, fields, ..
                } = cur
                {
                    if ctor_name == "Cons" && fields.len() == 2 {
                        len += 1;
                        cur = fields[1].clone();
                    } else {
                        break;
                    }
                }
                Ok(RuntimeVal::Int(BigInt::from_i64(len)))
            }
            (names::VEC_REVERSE, [xs]) => {
                let mut elems = unpack_vec_elems(xs)?;
                elems.reverse();
                Ok(pack_vec_elems(elems))
            }
            (names::VEC_INIT, [xs]) => {
                let mut elems = unpack_vec_elems(xs)?;
                if elems.pop().is_none() {
                    return Err(Self::err("E02101", "Vec.init on empty Vec"));
                }
                Ok(pack_vec_elems(elems))
            }
            (names::VEC_LAST, [xs]) => {
                let elems = unpack_vec_elems(xs)?;
                elems
                    .into_iter()
                    .last()
                    .ok_or_else(|| Self::err("E02101", "Vec.last on empty Vec"))
            }
            (names::VEC_ZIP, [xs, ys]) => {
                let xv = unpack_vec_elems(xs)?;
                let yv = unpack_vec_elems(ys)?;
                let zipped = xv
                    .into_iter()
                    .zip(yv)
                    .map(|(a, b)| RuntimeVal::Tuple(fields![a, b]))
                    .collect();
                Ok(pack_vec_elems(zipped))
            }
            (names::VEC_SNOC, [xs, elem]) => {
                let mut elems = unpack_vec_elems(xs)?;
                elems.push(elem.clone());
                Ok(pack_vec_elems(elems))
            }
            (names::VEC_REPLICATE, [snat, elem]) => {
                let count = unpack_snat_len(snat)?;
                Ok(pack_vec_elems(vec![elem.clone(); count]))
            }
            (names::VEC_SAFE_INDEX, [xs, idx_val]) => {
                let Some(idx) = runtime_int_to_i64(idx_val) else {
                    return Ok(make_nothing());
                };
                if idx < 0 {
                    return Ok(make_nothing());
                }
                let elems = unpack_vec_elems(xs)?;
                Ok(elems
                    .get(idx as usize)
                    .cloned()
                    .map_or_else(make_nothing, make_just))
            }
            (names::FIN_TO_INT, [fin]) => {
                let mut idx = 0i64;
                let mut cur = fin.clone();
                while let RuntimeVal::Data {
                    ctor_name, fields, ..
                } = cur
                {
                    if ctor_name == "FS" && fields.len() == 1 {
                        idx += 1;
                        cur = fields[0].clone();
                    } else {
                        break;
                    }
                }
                Ok(RuntimeVal::Int(BigInt::from_i64(idx)))
            }
            (names::FIN_FROM_INT, [bound, val]) => {
                let Some(b) = runtime_int_to_i64(bound) else {
                    return Ok(make_nothing());
                };
                let Some(v) = runtime_int_to_i64(val) else {
                    return Ok(make_nothing());
                };
                Ok(build_fin_in_bound(b, v))
            }
            (names::FIN_WEAKEN, [fin]) => Ok(fin.clone()),
            (names::FIN_ABSURD0, [_]) => Err(Self::err("E02101", "Fin.absurd0 called on Fin 0")),
            (names::FIN_FROM_INT_BOUNDED, [snat, val]) => {
                let bound = unpack_snat_len(snat)? as i64;
                let Some(v) = runtime_int_to_i64(val) else {
                    return Ok(make_nothing());
                };
                Ok(build_fin_in_bound(bound, v))
            }
            (names::TYPE_EQUALITY_SYM, [_refl]) => Ok(RuntimeVal::Data {
                type_name: Name::of(&"EqType"),
                ctor_name: Name::of(&"Refl"),
                type_module: None,
                fields: Fields::default(),
                field_names: None,
                test_registration: None,
            }),
            (names::TYPE_EQUALITY_TRANS, [_r1, _r2]) => Ok(RuntimeVal::Data {
                type_name: Name::of(&"EqType"),
                ctor_name: Name::of(&"Refl"),
                type_module: None,
                fields: Fields::default(),
                field_names: None,
                test_registration: None,
            }),
            (names::TYPE_EQUALITY_CAST_WITH, [_refl, x]) => Ok(x.clone()),
            (names::READ_READ, [RuntimeVal::String(s)]) => {
                let hint = self.target_type_hints.last().map(|h| &h.ty);
                read_for_type_expr(s, hint, &mut self.work())
            }
            (names::READ_READ_INT, [RuntimeVal::String(s)]) => read_number(
                BigInt::from_decimal(s.trim(), &mut self.work()),
                RuntimeVal::Int,
            ),
            (names::ENUM_SUCC, [v]) => enum_step(v, 1, &mut self.work()),
            (names::ENUM_PRED, [v]) => enum_step(v, -1, &mut self.work()),
            (names::ENUM_TO_ENUM, [n]) => {
                let i = runtime_int_to_i64(n)
                    .ok_or_else(|| Self::err("E04104", "Enum.toEnum index out of range"))?;
                let head = self.target_type_hints.last().map(|h| h.head.as_str());
                enum_from_int(i, head)
            }
            (names::ENUM_FROM_ENUM, [v]) => Ok(RuntimeVal::Int(BigInt::from_i64(enum_to_int(v)?))),
            (names::ENUM_ENUM_FROM_TO, [start_v, end_v]) => {
                let remaining = self.order.meter.remaining();
                eval_enum_range(start_v, None, end_v, remaining)
            }
            (names::ENUM_ENUM_FROM_THEN_TO, [start_v, next_v, end_v]) => {
                let remaining = self.order.meter.remaining();
                eval_enum_range(start_v, Some(next_v), end_v, remaining)
            }
            (names::BOUNDED_MIN_BOUND, []) => {
                let hint = self.target_type_hints.last().map(|h| &h.ty);
                Ok(bounded_for_type_expr(hint, false))
            }
            (names::BOUNDED_MAX_BOUND, []) => {
                let hint = self.target_type_hints.last().map(|h| &h.ty);
                Ok(bounded_for_type_expr(hint, true))
            }
            (names::NUM_ABS, [n]) => match n {
                RuntimeVal::Rat(r) => {
                    let is_neg = r.numerator().is_neg();
                    Ok(RuntimeVal::Rat(if is_neg { r.negate() } else { r.clone() }))
                }
                _ => {
                    let i = expect_int(n)?;
                    Ok(RuntimeVal::Int(if i.is_neg() { i.negate() } else { i }))
                }
            },
            (names::NUM_NEGATE, [n]) => match n {
                RuntimeVal::Rat(r) => Ok(RuntimeVal::Rat(r.negate())),
                _ => Ok(RuntimeVal::Int(expect_int(n)?.negate())),
            },
            (names::NUM_SIGNUM, [n]) => match n {
                RuntimeVal::Rat(r) => {
                    let s = if r.is_zero() {
                        0
                    } else if r.numerator().is_neg() {
                        -1
                    } else {
                        1
                    };
                    Ok(RuntimeVal::Rat(BigRat::from_int(BigInt::from_i64(s))))
                }
                _ => {
                    let i = expect_int(n)?;
                    let s = if i.is_zero() {
                        0
                    } else if i.is_neg() {
                        -1
                    } else {
                        1
                    };
                    Ok(RuntimeVal::Int(BigInt::from_i64(s)))
                }
            },
            (names::NUM_SUBTRACT, [a, b]) => eval_binop(
                BinOp::Sub,
                b.clone(),
                a.clone(),
                self.effective_config.max_return_spread,
                &mut self.work(),
            ),
            (names::REAL_TO_RATIONAL, [n]) => Ok(RuntimeVal::Rat(expect_rat(n)?)),
            (names::INTEGRAL_TO_INTEGER, [n]) => Ok(RuntimeVal::Int(expect_int(n)?)),
            (names::FRACTIONAL_RECIP, [v]) => {
                let r = expect_rat(v)?;
                let inv = BigRat::one()
                    .checked_div(&r, &mut self.work())
                    .map_err(map_num_err)?;
                Ok(RuntimeVal::Rat(inv))
            }
            (names::FRACTIONAL_FROM_RATIONAL, [v]) => Ok(RuntimeVal::Rat(expect_rat(v)?)),
            (names::FRACTIONAL_REAL_TO_FRAC, [RuntimeVal::Floating(x)]) => {
                let rat = x.to_rat(&mut self.work()).map_err(map_num_err)?;
                Ok(RuntimeVal::Rat(rat))
            }
            (names::FRACTIONAL_REAL_TO_FRAC, [v]) => Ok(RuntimeVal::Rat(expect_rat(v)?)),
            (names::REAL_FRAC_PROPER_FRACTION, [_v]) => {
                self.eval_builtin_fn("Ratio.properFraction", args)
            }
            (names::REAL_FRAC_FLOOR, [_v]) => self.eval_builtin_fn("Ratio.floor", args),
            (names::REAL_FRAC_CEILING, [_v]) => self.eval_builtin_fn("Ratio.ceiling", args),
            (names::REAL_FRAC_TRUNCATE, [_v]) => self.eval_builtin_fn("Ratio.truncate", args),
            (names::REAL_FRAC_ROUND, [_v]) => self.eval_builtin_fn("Ratio.round", args),
            (names::SEMIGROUP_APPEND, [a, b]) => semigroup_append_vals(
                a.clone(),
                b.clone(),
                &self.joined_order(),
                &self.program.derived_via,
            ),
            (names::MONOID_MEMPTY, []) => {
                let hint = self.target_type_hints.last().map(|h| &h.ty);
                Ok(mempty_for_type_expr(hint))
            }
            (names::MONOID_MCONCAT, [RuntimeVal::List(cell)]) => {
                let xs = list_cell_to_vec(cell);
                let mut iter = xs.into_iter();
                if let Some(mut acc) = iter.next() {
                    for x in iter {
                        acc = semigroup_append_vals(
                            acc,
                            x,
                            &self.joined_order(),
                            &self.program.derived_via,
                        )?;
                    }
                    Ok(acc)
                } else {
                    let hint = self.target_type_hints.last().map(|h| &h.ty);
                    Ok(mempty_for_type_expr(hint))
                }
            }
            (names::INT_ABS, [n]) => {
                let i = expect_int(n)?;
                Ok(RuntimeVal::Int(if i.is_neg() { i.negate() } else { i }))
            }
            (names::INT_NEGATE, [n]) => Ok(RuntimeVal::Int(expect_int(n)?.negate())),
            (names::INT_SIGNUM, [n]) => {
                let i = expect_int(n)?;
                let s = if i.is_zero() {
                    0
                } else if i.is_neg() {
                    -1
                } else {
                    1
                };
                Ok(RuntimeVal::Int(BigInt::from_i64(s)))
            }
            (names::INT_TO_RAT, args) => self.eval_rat_function(name, args),
            (names::INTEGRAL_EVEN, [n]) => {
                let (_, rem) = expect_int(n)?
                    .div_rem_trunc(&BigInt::from_i64(2), &mut self.work())
                    .map_err(map_num_err)?;
                Ok(RuntimeVal::Bool(rem.is_zero()))
            }
            (names::INTEGRAL_ODD, [n]) => {
                let (_, rem) = expect_int(n)?
                    .div_rem_trunc(&BigInt::from_i64(2), &mut self.work())
                    .map_err(map_num_err)?;
                Ok(RuntimeVal::Bool(!rem.is_zero()))
            }
            (
                names::INTEGRAL_QUOT
                | names::INTEGRAL_REM
                | names::INTEGRAL_QUOT_REM
                | names::INTEGRAL_DIV
                | names::INTEGRAL_MOD
                | names::INTEGRAL_DIV_MOD
                | names::INTEGRAL_GCD
                | names::INTEGRAL_LCM,
                [a, b],
            ) => integers::integral(name, a, b, &mut self.work()),
            (names::WORD_FROM_NAT, [RuntimeVal::Nat(n)]) => Ok(RuntimeVal::Nat(n.clone())),
            (
                names::RATIO_MAKE
                | names::RATIO_FROM_INT
                | names::RATIO_NUMERATOR
                | names::RATIO_DENOMINATOR
                | names::RATIO_RECIP
                | names::RATIO_PROPER_FRACTION
                | names::RATIO_FLOOR
                | names::RATIO_CEILING
                | names::RATIO_TRUNCATE
                | names::RATIO_ROUND,
                args,
            ) => self.eval_rat_function(name, args),
            (names::RATIO_ADD, [a, b]) => {
                let r = expect_rat(a)?
                    .checked_add(&expect_rat(b)?, &mut self.work())
                    .map_err(map_num_err)?;
                Ok(RuntimeVal::Rat(r))
            }
            (names::RATIO_SUB, [a, b]) => {
                let r = expect_rat(a)?
                    .checked_sub(&expect_rat(b)?, &mut self.work())
                    .map_err(map_num_err)?;
                Ok(RuntimeVal::Rat(r))
            }
            (names::RATIO_MUL, [a, b]) => {
                let r = expect_rat(a)?
                    .checked_mul(&expect_rat(b)?, &mut self.work())
                    .map_err(map_num_err)?;
                Ok(RuntimeVal::Rat(r))
            }
            (names::RATIO_DIV, [a, b]) => {
                let r = expect_rat(a)?
                    .checked_div(&expect_rat(b)?, &mut self.work())
                    .map_err(map_num_err)?;
                Ok(RuntimeVal::Rat(r))
            }
            _ => Err(Self::err(
                "E02101",
                format!("invalid builtin call `{name}`"),
            )),
        }
    }
}

fn make_nothing() -> RuntimeVal {
    RuntimeVal::Data {
        type_name: Name::of(&"Maybe"),
        ctor_name: Name::of(&"Nothing"),
        type_module: None,
        fields: Fields::default(),
        field_names: None,
        test_registration: None,
    }
}

fn make_just(v: RuntimeVal) -> RuntimeVal {
    RuntimeVal::Data {
        type_name: Name::of(&"Maybe"),
        ctor_name: Name::of(&"Just"),
        type_module: None,
        fields: fields![v],
        field_names: None,
        test_registration: None,
    }
}

fn make_ordering(ctor: &str) -> RuntimeVal {
    RuntimeVal::Data {
        type_name: Name::of(&"Ordering"),
        ctor_name: Name::from(ctor),
        type_module: None,
        fields: Fields::default(),
        field_names: None,
        test_registration: None,
    }
}

fn unpack_non_empty(val: &RuntimeVal) -> EvalRes<Vec<RuntimeVal>> {
    let RuntimeVal::Data {
        type_name, fields, ..
    } = val
    else {
        return Err(Machine::err("E02101", "expected NonEmpty"));
    };
    if type_name != "NonEmpty" || fields.len() != 2 {
        return Err(Machine::err("E02101", "expected NonEmpty"));
    }
    let RuntimeVal::List(cell) = &fields[1] else {
        return Err(Machine::err("E02101", "corrupt NonEmpty tail"));
    };
    let mut out = vec![fields[0].clone()];
    out.extend(list_cell_to_vec(cell));
    Ok(out)
}

fn pack_non_empty(mut elems: Vec<RuntimeVal>) -> EvalRes<RuntimeVal> {
    if elems.is_empty() {
        return Err(Machine::err("E02101", "empty NonEmpty"));
    }
    let head = elems.remove(0);
    Ok(RuntimeVal::Data {
        type_name: Name::of(&"NonEmpty"),
        ctor_name: Name::of(&"NonEmpty"),
        type_module: None,
        fields: fields![head, vec_to_list_val(elems)],
        field_names: None,
        test_registration: None,
    })
}

fn map_const_val(a: &RuntimeVal, fb: &RuntimeVal) -> EvalRes<RuntimeVal> {
    match fb {
        RuntimeVal::List(cell) => {
            let n = list_cell_to_vec(cell).len();
            Ok(vec_to_list_val(vec![a.clone(); n]))
        }
        RuntimeVal::Data { type_name, .. } if type_name == "Identity" => {
            Ok(typeclassopedia::wrapper("Identity", "Identity", a.clone()))
        }
        RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => Ok(make_nothing()),
        RuntimeVal::Data { ctor_name, .. } if ctor_name == "Just" => Ok(make_just(a.clone())),
        RuntimeVal::Data { ctor_name, .. } if ctor_name == "Left" => Ok(fb.clone()),
        RuntimeVal::Data { ctor_name, .. } if ctor_name == "Right" => Ok(RuntimeVal::Data {
            type_name: Name::of(&"Either"),
            ctor_name: Name::of(&"Right"),
            type_module: None,
            fields: fields![a.clone()],
            field_names: None,
            test_registration: None,
        }),
        RuntimeVal::Data {
            type_name, fields, ..
        } if type_name == "NonEmpty" && fields.len() == 2 => {
            let tail_len = match &fields[1] {
                RuntimeVal::List(c) => list_cell_to_vec(c).len(),
                _ => 0,
            };
            Ok(RuntimeVal::Data {
                type_name: Name::of(&"NonEmpty"),
                ctor_name: Name::of(&"NonEmpty"),
                type_module: None,
                fields: fields![a.clone(), vec_to_list_val(vec![a.clone(); tail_len])],
                field_names: None,
                test_registration: None,
            })
        }
        RuntimeVal::MapTree(_) => {
            let entries = unpack_map_entries(fb)?;
            Ok(pack_map_entries(
                entries.into_iter().map(|(k, _)| (k, a.clone())).collect(),
            ))
        }
        RuntimeVal::IntMapTree(tree) => {
            let pairs = tree
                .to_vec()
                .into_iter()
                .map(|(k, _)| (k, a.clone()))
                .collect::<Vec<_>>();
            Ok(RuntimeVal::IntMapTree(
                crate::containers::AvlMapNode::from_sorted_slice(&pairs),
            ))
        }
        RuntimeVal::SeqTree(tree) => {
            let items = vec![a.clone(); tree.len()];
            Ok(RuntimeVal::SeqTree(
                crate::containers::AvlSeqNode::from_slice(&items),
            ))
        }
        RuntimeVal::ArrayVal(arr) => {
            let elems: Rc<[RuntimeVal]> = Rc::from(vec![a.clone(); arr.elems.len()]);
            Ok(RuntimeVal::ArrayVal(Rc::new(ArrayData {
                lo: arr.lo.clone(),
                hi: arr.hi.clone(),
                elems,
            })))
        }
        RuntimeVal::DenseArrayVal(elems) => Ok(RuntimeVal::DenseArrayVal(Rc::from(vec![
            a.clone();
            elems
                .len()
        ]))),
        RuntimeVal::Data { type_name, .. } if type_name == "Map" => {
            let entries = unpack_map_entries(fb)?;
            Ok(pack_map_entries(
                entries.into_iter().map(|(k, _)| (k, a.clone())).collect(),
            ))
        }
        RuntimeVal::Tuple(elems) if !elems.is_empty() => {
            let mut out = elems.clone();
            if let Some(last) = out.last_mut() {
                *last = a.clone();
            }
            Ok(RuntimeVal::Tuple(out))
        }
        RuntimeVal::Data { type_name, .. } if type_name == "Down" => Ok(RuntimeVal::Data {
            type_name: Name::of(&"Down"),
            ctor_name: Name::of(&"Down"),
            type_module: None,
            fields: fields![a.clone()],
            field_names: None,
            test_registration: None,
        }),
        _ => Err(Machine::err(
            "E02114",
            "no Functor instance for runtime value",
        )),
    }
}

fn applicative_pure_for_head(x: RuntimeVal, head: Option<&str>) -> RuntimeVal {
    match head {
        Some("Identity") => typeclassopedia::wrapper("Identity", "Identity", x),
        Some("__Fun") => RuntimeVal::BuiltinFn {
            name: Name::of(&"Function.const"),
            arity: 2,
            args: fields![x],
        },
        Some("List") => vec_to_list_val(vec![x]),
        Some("NonEmpty") => RuntimeVal::Data {
            type_name: Name::of(&"NonEmpty"),
            ctor_name: Name::of(&"NonEmpty"),
            type_module: None,
            fields: fields![x, vec_to_list_val(Vec::new())],
            field_names: None,
            test_registration: None,
        },
        Some("Either") => RuntimeVal::Data {
            type_name: Name::of(&"Either"),
            ctor_name: Name::of(&"Right"),
            type_module: None,
            fields: fields![x],
            field_names: None,
            test_registration: None,
        },
        _ => make_just(x),
    }
}

fn type_expr_head_con(ty: &TypeExpr) -> Option<String> {
    match ty {
        TypeExpr::Con(n) => Some(n.clone()),
        TypeExpr::App(f, _) => type_expr_head_con(&f.node),
        _ => None,
    }
}

fn extract_foldable_elems(val: &RuntimeVal) -> EvalRes<Vec<RuntimeVal>> {
    static EMPTY: std::sync::LazyLock<BTreeSet<String>> = std::sync::LazyLock::new(BTreeSet::new);
    extract_foldable_elems_with(val, &EMPTY)
}

fn extract_foldable_elems_with(
    val: &RuntimeVal,
    derived_foldables: &BTreeSet<String>,
) -> EvalRes<Vec<RuntimeVal>> {
    match val {
        RuntimeVal::List(cell) => Ok(list_cell_to_vec(cell)),
        RuntimeVal::Data {
            type_name, fields, ..
        } if type_name == "Identity" => Ok(fields.clone().into_vec()),
        RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => Ok(Vec::new()),
        RuntimeVal::Data {
            ctor_name, fields, ..
        } if ctor_name == "Just" && fields.len() == 1 => Ok(vec![fields[0].clone()]),
        RuntimeVal::Data { ctor_name, .. } if ctor_name == "Left" => Ok(Vec::new()),
        RuntimeVal::Data {
            ctor_name, fields, ..
        } if ctor_name == "Right" && fields.len() == 1 => Ok(vec![fields[0].clone()]),
        RuntimeVal::Data { type_name, .. } if type_name == "NonEmpty" => unpack_non_empty(val),
        RuntimeVal::SetTree(tree) => Ok(tree.to_vec()),
        RuntimeVal::MapTree(tree) => Ok(tree.to_vec().into_iter().map(|(_, v)| v).collect()),
        RuntimeVal::IntMapTree(tree) => Ok(tree.to_vec().into_iter().map(|(_, v)| v).collect()),
        RuntimeVal::SeqTree(tree) => Ok(tree.to_vec()),
        RuntimeVal::ArrayVal(arr) => Ok(arr.elems.to_vec()),
        RuntimeVal::DenseArrayVal(elems) => Ok(elems.to_vec()),
        RuntimeVal::Data { type_name, .. } if type_name == "Set" => unpack_set_items(val),
        RuntimeVal::Data { type_name, .. } if type_name == "Map" => Ok(unpack_map_entries(val)?
            .into_iter()
            .map(|(_, v)| v)
            .collect()),
        RuntimeVal::Data {
            type_name, fields, ..
        } if derived_foldables.contains(type_name.as_str()) => Ok(fields.clone().into_vec()),
        _ => Err(Machine::err(
            "E02114",
            "no Foldable instance for runtime value",
        )),
    }
}

#[allow(dead_code)]
fn unpack_traversable(val: &RuntimeVal) -> EvalRes<(TraverseKind, Vec<RuntimeVal>)> {
    static EMPTY: std::sync::LazyLock<BTreeSet<String>> = std::sync::LazyLock::new(BTreeSet::new);
    unpack_traversable_with(val, &EMPTY)
}

fn unpack_traversable_with(
    val: &RuntimeVal,
    derived_traversables: &BTreeSet<String>,
) -> EvalRes<(TraverseKind, Vec<RuntimeVal>)> {
    match val {
        RuntimeVal::List(cell) => Ok((TraverseKind::List, list_cell_to_vec(cell))),
        RuntimeVal::Data {
            type_name, fields, ..
        } if type_name == "Identity" => Ok((TraverseKind::Identity, fields.clone().into_vec())),
        RuntimeVal::Data {
            ctor_name, fields, ..
        } if ctor_name == "Just" && fields.len() == 1 => {
            Ok((TraverseKind::Maybe, vec![fields[0].clone()]))
        }
        RuntimeVal::Data {
            ctor_name, fields, ..
        } if ctor_name == "Right" && fields.len() == 1 => {
            Ok((TraverseKind::EitherRight, vec![fields[0].clone()]))
        }
        RuntimeVal::Data { type_name, .. } if type_name == "NonEmpty" => {
            Ok((TraverseKind::NonEmpty, unpack_non_empty(val)?))
        }
        RuntimeVal::MapTree(tree) => {
            let entries = tree.to_vec();
            let mut keys = Vec::with_capacity(entries.len());
            let mut vals = Vec::with_capacity(entries.len());
            for (k, v) in entries {
                keys.push(k);
                vals.push(v);
            }
            Ok((TraverseKind::Map(keys), vals))
        }
        RuntimeVal::Data { type_name, .. } if type_name == "Map" => {
            let entries = unpack_map_entries(val)?;
            let mut keys = Vec::with_capacity(entries.len());
            let mut vals = Vec::with_capacity(entries.len());
            for (k, v) in entries {
                keys.push(k);
                vals.push(v);
            }
            Ok((TraverseKind::Map(keys), vals))
        }
        RuntimeVal::ArrayVal(arr) => Ok((
            TraverseKind::Array(Box::new((arr.lo.clone(), arr.hi.clone()))),
            arr.elems.to_vec(),
        )),
        RuntimeVal::DenseArrayVal(elems) => Ok((TraverseKind::DenseArray, elems.to_vec())),
        RuntimeVal::Data {
            type_name,
            ctor_name,
            type_module,
            fields,
            field_names,
            ..
        } if derived_traversables.contains(type_name.as_str()) => Ok((
            TraverseKind::DerivedData {
                type_name: *type_name,
                ctor_name: *ctor_name,
                type_module: *type_module,
                field_names: field_names.clone(),
            },
            fields.clone().into_vec(),
        )),
        _ => Err(Machine::err(
            "E02114",
            "no Traversable instance for runtime value",
        )),
    }
}

fn wrap_traversable_container(vals: Vec<RuntimeVal>, kind: &TraverseKind) -> EvalRes<RuntimeVal> {
    match kind {
        TraverseKind::List => Ok(vec_to_list_val(vals)),
        TraverseKind::Identity => vals
            .into_iter()
            .next()
            .map(|value| typeclassopedia::wrapper("Identity", "Identity", value))
            .ok_or_else(|| Machine::err("E02101", "empty Identity traversal")),
        TraverseKind::Maybe => match vals.into_iter().next() {
            Some(v) => Ok(make_just(v)),
            None => Ok(make_nothing()),
        },
        TraverseKind::NonEmpty => pack_non_empty(vals),
        TraverseKind::EitherRight => {
            let v = vals
                .into_iter()
                .next()
                .ok_or_else(|| Machine::err("E02101", "empty Either traversal"))?;
            Ok(RuntimeVal::Data {
                type_name: Name::of(&"Either"),
                ctor_name: Name::of(&"Right"),
                type_module: None,
                fields: fields![v],
                field_names: None,
                test_registration: None,
            })
        }
        TraverseKind::Map(keys) => Ok(pack_map_entries(keys.iter().cloned().zip(vals).collect())),
        TraverseKind::Array(bounds) => Ok(RuntimeVal::ArrayVal(Rc::new(ArrayData {
            lo: bounds.0.clone(),
            hi: bounds.1.clone(),
            elems: Rc::from(vals),
        }))),
        TraverseKind::DenseArray => Ok(RuntimeVal::DenseArrayVal(Rc::from(vals))),
        TraverseKind::DerivedData {
            type_name,
            ctor_name,
            type_module,
            field_names,
        } => Ok(RuntimeVal::Data {
            type_name: *type_name,
            ctor_name: *ctor_name,
            type_module: *type_module,
            fields: vals.into(),
            field_names: field_names.clone(),
            test_registration: None,
        }),
    }
}

fn combine_traversable(
    elems: &[RuntimeVal],
    kind: &TraverseKind,
    hint: Option<&str>,
) -> EvalRes<RuntimeVal> {
    let Some(first) = elems.first() else {
        return Ok(applicative_pure_for_head(
            wrap_traversable_container(Vec::new(), kind)?,
            hint,
        ));
    };
    match first {
        RuntimeVal::Data { type_name, .. } if type_name == "Maybe" => {
            let mut inner = Vec::with_capacity(elems.len());
            for el in elems {
                match el {
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => {
                        return Ok(make_nothing());
                    }
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    } if ctor_name == "Just" && fields.len() == 1 => {
                        inner.push(fields[0].clone());
                    }
                    _ => return Err(Machine::err("E02101", "mismatched Applicative in traverse")),
                }
            }
            Ok(make_just(wrap_traversable_container(inner, kind)?))
        }
        RuntimeVal::Data { type_name, .. } if type_name == "Either" => {
            let mut inner = Vec::with_capacity(elems.len());
            for el in elems {
                match el {
                    RuntimeVal::Data { ctor_name, .. } if ctor_name == "Left" => {
                        return Ok(el.clone());
                    }
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    } if ctor_name == "Right" && fields.len() == 1 => {
                        inner.push(fields[0].clone());
                    }
                    _ => return Err(Machine::err("E02101", "mismatched Applicative in traverse")),
                }
            }
            Ok(RuntimeVal::Data {
                type_name: Name::of(&"Either"),
                ctor_name: Name::of(&"Right"),
                type_module: None,
                fields: fields![wrap_traversable_container(inner, kind)?],
                field_names: None,
                test_registration: None,
            })
        }
        RuntimeVal::List(_) | RuntimeVal::Data { .. } => {
            let is_non_empty = matches!(
                first,
                RuntimeVal::Data { type_name, .. } if type_name == "NonEmpty"
            );
            let mut combos: Vec<Vec<RuntimeVal>> = vec![Vec::new()];
            for el in elems {
                let choices = match el {
                    RuntimeVal::List(c) => list_cell_to_vec(c),
                    RuntimeVal::Data { type_name, .. } if type_name == "NonEmpty" => {
                        unpack_non_empty(el)?
                    }
                    _ => {
                        return Err(Machine::err(
                            "E02114",
                            "unsupported Applicative in Traversable",
                        ));
                    }
                };
                let mut next = Vec::with_capacity(combos.len().saturating_mul(choices.len()));
                for prefix in &combos {
                    for choice in &choices {
                        let mut p = prefix.clone();
                        p.push(choice.clone());
                        next.push(p);
                    }
                }
                combos = next;
            }
            let wrapped: EvalRes<Vec<RuntimeVal>> = combos
                .into_iter()
                .map(|c| wrap_traversable_container(c, kind))
                .collect();
            let wrapped = wrapped?;
            if is_non_empty {
                pack_non_empty(wrapped)
            } else {
                Ok(vec_to_list_val(wrapped))
            }
        }
        _ => Err(Machine::err(
            "E02114",
            "unsupported Applicative in Traversable",
        )),
    }
}

/// Whether the list of `Bool` has the element `wanted`.
fn find_bool(c: &Rc<ListCell>, wanted: bool) -> EvalRes<bool> {
    for item in list_cell_to_vec(c) {
        match item {
            RuntimeVal::Bool(item) if item == wanted => return Ok(true),
            RuntimeVal::Bool(_) => {}
            _ => return Err(Machine::err("E02101", "expected a list of Bool")),
        }
    }
    Ok(false)
}

/// The fields of the elements with the constructor `ctor`, which has one field.
fn constructor_fields(c: &Rc<ListCell>, ctor: &str) -> EvalRes<Vec<RuntimeVal>> {
    let mut out = Vec::new();
    for item in list_cell_to_vec(c) {
        match item {
            RuntimeVal::Data {
                ctor_name,
                mut fields,
                ..
            } => {
                if ctor_name == ctor && fields.len() == 1 {
                    out.extend(fields.pop());
                }
            }
            _ => return Err(Machine::err("E02101", "expected a list of constructors")),
        }
    }
    Ok(out)
}

/// `max`, or `min`, of the elements from the first one on.
fn list_extremum(c: &Rc<ListCell>, op: CompareOp, order: &ValueOrder<'_>) -> EvalRes<RuntimeVal> {
    let mut iter = list_cell_to_vec(c).into_iter();
    let Some(first) = iter.next() else {
        return Ok(make_nothing());
    };
    iter.try_fold(first, |best, item| order.choose(op, best, item))
        .map(make_just)
}

fn step_foldable_unit_acc(
    kind: &mut Option<MapMUnitKind>,
    count: &mut usize,
    val: RuntimeVal,
    remaining_steps: u64,
) -> EvalRes<Option<RuntimeVal>> {
    match val {
        RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nothing" => {
            if !matches!(*kind, None | Some(MapMUnitKind::Maybe)) {
                return Err(Machine::err("E02101", "mismatched Monad in Foldable"));
            }
            *kind = Some(MapMUnitKind::Maybe);
            Ok(Some(make_nothing()))
        }
        RuntimeVal::Data { ctor_name, .. } if ctor_name == "Just" => {
            if !matches!(*kind, None | Some(MapMUnitKind::Maybe)) {
                return Err(Machine::err("E02101", "mismatched Monad in Foldable"));
            }
            *kind = Some(MapMUnitKind::Maybe);
            Ok(None)
        }
        RuntimeVal::Data { ref ctor_name, .. } if ctor_name == "Left" => {
            if !matches!(*kind, None | Some(MapMUnitKind::Either)) {
                return Err(Machine::err("E02101", "mismatched Monad in Foldable"));
            }
            *kind = Some(MapMUnitKind::Either);
            Ok(Some(val))
        }
        RuntimeVal::Data { ctor_name, .. } if ctor_name == "Right" => {
            if !matches!(*kind, None | Some(MapMUnitKind::Either)) {
                return Err(Machine::err("E02101", "mismatched Monad in Foldable"));
            }
            *kind = Some(MapMUnitKind::Either);
            Ok(None)
        }
        RuntimeVal::List(c) => {
            if !matches!(*kind, None | Some(MapMUnitKind::List)) {
                return Err(Machine::err("E02101", "mismatched Monad in Foldable"));
            }
            *kind = Some(MapMUnitKind::List);
            let len = list_cell_to_vec(&c).len();
            *count = count.checked_mul(len).ok_or_else(|| {
                Machine::err("E04100", "Foldable sequence length exceeds step limit")
            })?;
            if (*count as u64) > remaining_steps {
                return Err(Machine::err(
                    "E04100",
                    "Foldable sequence length exceeds step limit",
                ));
            }
            Ok(None)
        }
        RuntimeVal::Data { ref type_name, .. } if type_name == "NonEmpty" => {
            if !matches!(*kind, None | Some(MapMUnitKind::NonEmpty)) {
                return Err(Machine::err("E02101", "mismatched Monad in Foldable"));
            }
            *kind = Some(MapMUnitKind::NonEmpty);
            let len = unpack_non_empty(&val)?.len();
            *count = count.checked_mul(len).ok_or_else(|| {
                Machine::err("E04100", "Foldable sequence length exceeds step limit")
            })?;
            if (*count as u64) > remaining_steps {
                return Err(Machine::err(
                    "E04100",
                    "Foldable sequence length exceeds step limit",
                ));
            }
            Ok(None)
        }
        _ => Err(Machine::err("E02114", "unsupported Monad in Foldable")),
    }
}

fn finish_foldable_unit(kind: Option<MapMUnitKind>, count: usize) -> EvalRes<RuntimeVal> {
    match kind {
        Some(MapMUnitKind::Maybe) | None => Ok(make_just(RuntimeVal::Unit)),
        Some(MapMUnitKind::Either) => Ok(RuntimeVal::Data {
            type_name: Name::of(&"Either"),
            ctor_name: Name::of(&"Right"),
            type_module: None,
            fields: fields![RuntimeVal::Unit],
            field_names: None,
            test_registration: None,
        }),
        Some(MapMUnitKind::List) => Ok(vec_to_list_val(vec![RuntimeVal::Unit; count])),
        Some(MapMUnitKind::NonEmpty) => pack_non_empty(vec![RuntimeVal::Unit; count]),
    }
}

fn combine_foldable_unit(elems: &[RuntimeVal], remaining_steps: u64) -> EvalRes<RuntimeVal> {
    let mut kind = None;
    let mut count = 1usize;
    for el in elems {
        if let Some(short_circuit) =
            step_foldable_unit_acc(&mut kind, &mut count, el.clone(), remaining_steps)?
        {
            return Ok(short_circuit);
        }
    }
    finish_foldable_unit(kind, count)
}

fn semigroup_append_vals(
    a: RuntimeVal,
    b: RuntimeVal,
    order: &ValueOrder<'_>,
    derived_via: &BTreeMap<(String, String), String>,
) -> EvalRes<RuntimeVal> {
    let keys = order.keys();
    match (a, b) {
        (RuntimeVal::ByteString(a), RuntimeVal::ByteString(b)) => {
            Ok(RuntimeVal::ByteString(append_bytes(&a, &b)))
        }
        (RuntimeVal::Text(a), RuntimeVal::Text(b)) => Ok(RuntimeVal::Text(append_text(&a, &b))),
        (RuntimeVal::Unit, RuntimeVal::Unit) => Ok(RuntimeVal::Unit),
        (RuntimeVal::String(mut sa), RuntimeVal::String(sb)) => {
            sa.push_str(&sb);
            Ok(RuntimeVal::String(sa))
        }
        (RuntimeVal::List(ca), RuntimeVal::List(cb)) => {
            let mut out = list_cell_to_vec(&ca);
            out.extend(list_cell_to_vec(&cb));
            Ok(vec_to_list_val(out))
        }
        (
            RuntimeVal::Data {
                type_name: ta,
                ctor_name: ca,
                ..
            },
            ref b_val @ RuntimeVal::Data {
                type_name: ref tb, ..
            },
        ) if ta == "Ordering" && tb == "Ordering" => match ca.as_str() {
            "LT" => Ok(make_ordering("LT")),
            "GT" => Ok(make_ordering("GT")),
            _ => Ok(b_val.clone()),
        },
        (ref a, ref b) if is_bytes(a) && is_bytes(b) => concat_bytes(a, b),
        (RuntimeVal::SetTree(a), RuntimeVal::SetTree(b)) => {
            let mut acc = Rc::clone(&a);
            for item in b.to_vec() {
                acc = crate::containers::AvlSetNode::insert(&acc, item, &mut |x, y| {
                    compare_vals(x, y, &keys)
                })?;
            }
            Ok(RuntimeVal::SetTree(acc))
        }
        (RuntimeVal::MapTree(a), RuntimeVal::MapTree(b)) => {
            let mut acc = Rc::clone(&b);
            for (k, v) in a.to_vec() {
                acc = crate::containers::AvlMapNode::insert(&acc, k, v, &mut |x, y| {
                    compare_vals(x, y, &keys)
                })?;
            }
            Ok(RuntimeVal::MapTree(acc))
        }
        (RuntimeVal::IntSetTree(a), RuntimeVal::IntSetTree(b)) => {
            let mut acc = Rc::clone(&a);
            for item in b.to_vec() {
                acc = crate::containers::AvlSetNode::insert(&acc, item, &mut |x, y| {
                    Ok::<_, Box<Diagnostic>>(x.cmp(y))
                })?;
            }
            Ok(RuntimeVal::IntSetTree(acc))
        }
        (RuntimeVal::IntMapTree(a), RuntimeVal::IntMapTree(b)) => {
            let mut acc = Rc::clone(&b);
            for (k, v) in a.to_vec() {
                acc = crate::containers::AvlMapNode::insert(&acc, k, v, &mut |x, y| {
                    Ok::<_, Box<Diagnostic>>(x.cmp(y))
                })?;
            }
            Ok(RuntimeVal::IntMapTree(acc))
        }
        (RuntimeVal::SeqTree(a), RuntimeVal::SeqTree(b)) => Ok(RuntimeVal::SeqTree(
            crate::containers::AvlSeqNode::append(&a, &b),
        )),
        (
            ref a_val @ RuntimeVal::Data {
                type_name: ref ta, ..
            },
            ref b_val @ RuntimeVal::Data {
                type_name: ref tb, ..
            },
        ) if ta == "NonEmpty" && tb == "NonEmpty" => {
            let mut out = unpack_non_empty(a_val)?;
            out.extend(unpack_non_empty(b_val)?);
            pack_non_empty(out)
        }
        (
            ref a_val @ RuntimeVal::Data {
                type_name: ref ta, ..
            },
            ref b_val @ RuntimeVal::Data {
                type_name: ref tb, ..
            },
        ) if ta == "Set" && tb == "Set" => {
            let mut out = unpack_set_items(a_val)?;
            for item in unpack_set_items(b_val)? {
                out = set_insert_sorted(out, item, &keys)?;
            }
            Ok(pack_set_items(out))
        }
        (
            ref a_val @ RuntimeVal::Data {
                type_name: ref ta, ..
            },
            ref b_val @ RuntimeVal::Data {
                type_name: ref tb, ..
            },
        ) if ta == "Map" && tb == "Map" => {
            let mut out = unpack_map_entries(b_val)?;
            for (k, v) in unpack_map_entries(a_val)? {
                out = map_insert_sorted(out, k, v, &keys)?;
            }
            Ok(pack_map_entries(out))
        }
        (RuntimeVal::Data { ctor_name, .. }, y) if ctor_name == "Nothing" => Ok(y),
        (x, RuntimeVal::Data { ctor_name, .. }) if ctor_name == "Nothing" => Ok(x),
        (
            RuntimeVal::Data {
                ctor_name: ca,
                fields: mut fa,
                ..
            },
            RuntimeVal::Data {
                ctor_name: cb,
                fields: mut fb,
                ..
            },
        ) if ca == "Just" && cb == "Just" && fa.len() == 1 && fb.len() == 1 => {
            let x = fa.pop().unwrap();
            let y = fb.pop().unwrap();
            Ok(make_just(semigroup_append_vals(
                x,
                y,
                &order.joined_part(0),
                derived_via,
            )?))
        }
        (RuntimeVal::Data { ctor_name, .. }, y) if ctor_name == "Left" => Ok(y),
        (ref x @ RuntimeVal::Data { ref ctor_name, .. }, _) if ctor_name == "Right" => {
            Ok(x.clone())
        }
        (RuntimeVal::Tuple(xs), RuntimeVal::Tuple(ys)) if xs.len() == ys.len() => {
            let mut out = Vec::with_capacity(xs.len());
            for (index, (x, y)) in xs.into_iter().zip(ys).enumerate() {
                let order = order.joined_part(index);
                out.push(semigroup_append_vals(x, y, &order, derived_via)?);
            }
            Ok(RuntimeVal::Tuple(out.into()))
        }
        (
            RuntimeVal::Data {
                type_name: ta,
                ctor_name: ca,
                type_module: ma,
                fields: fa,
                field_names: fna,
                ..
            },
            RuntimeVal::Data {
                type_name: tb,
                ctor_name: cb,
                fields: fb,
                ..
            },
        ) if ta == tb && ca == cb && ta == "Sum" && fa.len() == 1 && fb.len() == 1 => {
            let sum = join_totals(BinOp::Add, &fa[0], &fb[0], order)?;
            Ok(RuntimeVal::Data {
                type_name: ta,
                ctor_name: ca,
                type_module: ma,
                fields: fields![sum],
                field_names: fna,
                test_registration: None,
            })
        }
        (
            RuntimeVal::Data {
                type_name: ta,
                ctor_name: ca,
                type_module: ma,
                fields: fa,
                field_names: fna,
                ..
            },
            RuntimeVal::Data {
                type_name: tb,
                ctor_name: cb,
                fields: fb,
                ..
            },
        ) if ta == tb && ca == cb && ta == "Product" && fa.len() == 1 && fb.len() == 1 => {
            let prod = join_totals(BinOp::Mul, &fa[0], &fb[0], order)?;
            Ok(RuntimeVal::Data {
                type_name: ta,
                ctor_name: ca,
                type_module: ma,
                fields: fields![prod],
                field_names: fna,
                test_registration: None,
            })
        }
        (
            RuntimeVal::Data {
                type_name: ta,
                ctor_name: ca,
                type_module: ma,
                fields: fa,
                field_names: fna,
                ..
            },
            RuntimeVal::Data {
                type_name: tb,
                ctor_name: cb,
                fields: fb,
                ..
            },
        ) if ta == tb && ca == cb && fa.len() == fb.len() => {
            if let Some(via) = derived_via.get(&("Semigroup".to_owned(), ta.to_string())) {
                if via == "Generically" {
                    let mut out = Vec::with_capacity(fa.len());
                    let orders = order.joined_fields(&ca, fa.len());
                    for ((x, y), order) in fa.into_iter().zip(fb).zip(&orders) {
                        out.push(semigroup_append_vals(x, y, order, derived_via)?);
                    }
                    return Ok(RuntimeVal::Data {
                        type_name: ta,
                        ctor_name: ca,
                        type_module: ma,
                        fields: out.into(),
                        field_names: fna,
                        test_registration: None,
                    });
                }
                if fa.len() == 1 {
                    let wa = RuntimeVal::Data {
                        type_name: Name::from(via),
                        ctor_name: Name::from(via),
                        type_module: None,
                        fields: fa,
                        field_names: None,
                        test_registration: None,
                    };
                    let wb = RuntimeVal::Data {
                        type_name: Name::from(via),
                        ctor_name: Name::from(via),
                        type_module: None,
                        fields: fb,
                        field_names: None,
                        test_registration: None,
                    };
                    let res = semigroup_append_vals(wa, wb, &order.joined_via(), derived_via)?;
                    if let RuntimeVal::Data { fields, .. } = res {
                        return Ok(RuntimeVal::Data {
                            type_name: ta,
                            ctor_name: ca,
                            type_module: ma,
                            fields,
                            field_names: fna,
                            test_registration: None,
                        });
                    }
                }
            }
            Err(Machine::err(
                "E02114",
                "no Semigroup instance for runtime values",
            ))
        }
        _ => Err(Machine::err(
            "E02114",
            "no Semigroup instance for runtime values",
        )),
    }
}

/// Joins the numbers of two `Sum`s or `Product`s with `op`. A fixed-width result that is out of
/// range stops the program, like the operator (Emet ADR 0144).
fn join_totals(
    op: BinOp,
    a: &RuntimeVal,
    b: &RuntimeVal,
    order: &ValueOrder<'_>,
) -> EvalRes<RuntimeVal> {
    if let Some(ty) = order.total_type() {
        return integers::arithmetic(op, ty, a, b);
    }
    let (Some(a), Some(b)) = (to_numeric(a), to_numeric(b)) else {
        return Err(Machine::err("E02101", "numeric operation on non-number"));
    };
    eval_numeric_binop(op, &a, &b, &mut &*order.meter)
}

fn mempty_for_type_expr(ty: Option<&TypeExpr>) -> RuntimeVal {
    let Some(t) = ty else {
        return vec_to_list_val(Vec::new());
    };
    let t = unwrap_sig_wrappers(t);
    match t {
        TypeExpr::Unit => RuntimeVal::Unit,
        TypeExpr::Con(n) if n == "String" => RuntimeVal::String(String::new()),
        TypeExpr::Con(n) if n == "Ordering" => make_ordering("EQ"),
        TypeExpr::Con(n) if n == "Bytes" => pack_bytes(&[][..]),
        TypeExpr::Con(n) if n == "ByteString" => RuntimeVal::ByteString(ByteSlice::new(&[][..])),
        TypeExpr::Con(n) if n == "Text" => RuntimeVal::Text(TextSlice::new("")),
        TypeExpr::Con(n) if n == "Set" => pack_set_items(Vec::new()),
        TypeExpr::Con(n) if n == "Map" => pack_map_entries(Vec::new()),
        TypeExpr::Con(n) if n == "IntSet" => {
            RuntimeVal::IntSetTree(crate::containers::AvlSetNode::empty())
        }
        TypeExpr::Con(n) if n == "IntMap" => {
            RuntimeVal::IntMapTree(crate::containers::AvlMapNode::empty())
        }
        TypeExpr::Con(n) if n == "Seq" => {
            RuntimeVal::SeqTree(crate::containers::AvlSeqNode::empty())
        }
        TypeExpr::App(f, _) => match type_expr_head_name(&f.node).as_deref() {
            Some("Maybe") => make_nothing(),
            Some("Set") => pack_set_items(Vec::new()),
            Some("Map") => pack_map_entries(Vec::new()),
            Some("IntMap") => RuntimeVal::IntMapTree(crate::containers::AvlMapNode::empty()),
            Some("Seq") => RuntimeVal::SeqTree(crate::containers::AvlSeqNode::empty()),
            _ => vec_to_list_val(Vec::new()),
        },
        TypeExpr::Tuple(ts) => RuntimeVal::Tuple(
            ts.iter()
                .map(|elem| mempty_for_type_expr(Some(&elem.node)))
                .collect(),
        ),
        _ => vec_to_list_val(Vec::new()),
    }
}

fn bounded_for_type_expr(ty: Option<&TypeExpr>, is_max: bool) -> RuntimeVal {
    let Some(t) = ty else {
        return RuntimeVal::Int(BigInt::from_i64(if is_max { i64::MAX } else { i64::MIN }));
    };
    let t = unwrap_sig_wrappers(t);
    match t {
        TypeExpr::Unit => RuntimeVal::Unit,
        TypeExpr::Con(n) => match n.as_str() {
            "Bool" => RuntimeVal::Bool(is_max),
            "Char" => RuntimeVal::Char(if is_max { '\u{10FFFF}' } else { '\0' }),
            "Ordering" => make_ordering(if is_max { "GT" } else { "LT" }),
            "Int8" => RuntimeVal::Int(BigInt::from_i64(if is_max {
                i64::from(i8::MAX)
            } else {
                i64::from(i8::MIN)
            })),
            "Int16" => RuntimeVal::Int(BigInt::from_i64(if is_max {
                i64::from(i16::MAX)
            } else {
                i64::from(i16::MIN)
            })),
            "Int32" => RuntimeVal::Int(BigInt::from_i64(if is_max {
                i64::from(i32::MAX)
            } else {
                i64::from(i32::MIN)
            })),
            "Word8" => RuntimeVal::Nat(BigNat::from_u64(if is_max {
                u64::from(u8::MAX)
            } else {
                0
            })),
            "Word16" => RuntimeVal::Nat(BigNat::from_u64(if is_max {
                u64::from(u16::MAX)
            } else {
                0
            })),
            "Word32" => RuntimeVal::Nat(BigNat::from_u64(if is_max {
                u64::from(u32::MAX)
            } else {
                0
            })),
            "Word64" | "Word" => {
                RuntimeVal::Nat(BigNat::from_u64(if is_max { u64::MAX } else { 0 }))
            }
            _ => RuntimeVal::Int(BigInt::from_i64(if is_max { i64::MAX } else { i64::MIN })),
        },
        TypeExpr::Tuple(ts) => RuntimeVal::Tuple(
            ts.iter()
                .map(|elem| bounded_for_type_expr(Some(&elem.node), is_max))
                .collect(),
        ),
        _ => RuntimeVal::Int(BigInt::from_i64(if is_max { i64::MAX } else { i64::MIN })),
    }
}

/// `Just` the number `parsed`, or `Nothing` when the text has another form. A number above the
/// limit is an error.
fn read_number<T>(
    parsed: Result<T, NumericError>,
    value: impl FnOnce(T) -> RuntimeVal,
) -> EvalRes<RuntimeVal> {
    match parsed {
        Ok(n) => Ok(make_just(value(n))),
        Err(NumericError::InvalidLiteral(_)) => Ok(make_nothing()),
        Err(err) => Err(map_num_err(err)),
    }
}

fn read_for_type_expr(
    raw: &str,
    ty: Option<&TypeExpr>,
    meter: &mut impl WorkMeter,
) -> EvalRes<RuntimeVal> {
    let s = raw.trim();
    let target_ty = ty.map(|t| {
        let u = unwrap_sig_wrappers(t);
        if let TypeExpr::App(f, a) = u
            && type_expr_head_name(&f.node).as_deref() == Some("Maybe")
        {
            unwrap_sig_wrappers(&a.node)
        } else {
            u
        }
    });
    let Some(t) = target_ty else {
        return read_number(BigInt::from_decimal(s, meter), RuntimeVal::Int);
    };
    Ok(match t {
        TypeExpr::Unit => {
            if s == "()" {
                make_just(RuntimeVal::Unit)
            } else {
                make_nothing()
            }
        }
        TypeExpr::Con(n) => match n.as_str() {
            "Bool" => match s {
                "True" => make_just(RuntimeVal::Bool(true)),
                "False" => make_just(RuntimeVal::Bool(false)),
                _ => make_nothing(),
            },
            "Ordering" => match s {
                "LT" | "EQ" | "GT" => make_just(make_ordering(s)),
                _ => make_nothing(),
            },
            "Nat" => return read_number(BigNat::from_decimal(s, meter), RuntimeVal::Nat),
            "Int" => return read_number(BigInt::from_decimal(s, meter), RuntimeVal::Int),
            "Int8" => s.parse::<i8>().ok().map_or_else(make_nothing, |v| {
                make_just(RuntimeVal::Int(BigInt::from_i64(i64::from(v))))
            }),
            "Int16" => s.parse::<i16>().ok().map_or_else(make_nothing, |v| {
                make_just(RuntimeVal::Int(BigInt::from_i64(i64::from(v))))
            }),
            "Int32" => s.parse::<i32>().ok().map_or_else(make_nothing, |v| {
                make_just(RuntimeVal::Int(BigInt::from_i64(i64::from(v))))
            }),
            "Int64" => s.parse::<i64>().ok().map_or_else(make_nothing, |v| {
                make_just(RuntimeVal::Int(BigInt::from_i64(v)))
            }),
            "Word8" => s.parse::<u8>().ok().map_or_else(make_nothing, |v| {
                make_just(RuntimeVal::Nat(BigNat::from_u64(u64::from(v))))
            }),
            "Word16" => s.parse::<u16>().ok().map_or_else(make_nothing, |v| {
                make_just(RuntimeVal::Nat(BigNat::from_u64(u64::from(v))))
            }),
            "Word32" => s.parse::<u32>().ok().map_or_else(make_nothing, |v| {
                make_just(RuntimeVal::Nat(BigNat::from_u64(u64::from(v))))
            }),
            "Word64" | "Word" => s.parse::<u64>().ok().map_or_else(make_nothing, |v| {
                make_just(RuntimeVal::Nat(BigNat::from_u64(v)))
            }),
            "Rat" => {
                return read_number(
                    BigRat::from_decimal(s, RatLimit::Value, meter),
                    RuntimeVal::Rat,
                );
            }
            "Float" | "Double" => FloatWidth::from_name(n)
                .and_then(|width| Floating::read(width, raw))
                .map_or_else(make_nothing, |x| make_just(RuntimeVal::Floating(x))),
            "String" => make_just(RuntimeVal::String(raw.to_owned())),
            "ByteString" => read_bytes(raw).map_or_else(make_nothing, |value| {
                make_just(RuntimeVal::ByteString(value))
            }),
            "Text" => {
                read_text(raw).map_or_else(make_nothing, |value| make_just(RuntimeVal::Text(value)))
            }
            "Char" => {
                let mut chars = raw.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => make_just(RuntimeVal::Char(c)),
                    _ => make_nothing(),
                }
            }
            _ => make_nothing(),
        },
        _ => make_nothing(),
    })
}

fn enum_step(val: &RuntimeVal, delta: i64, meter: &mut impl WorkMeter) -> EvalRes<RuntimeVal> {
    match val {
        RuntimeVal::Bool(b) => match (*b, delta) {
            (false, 1) => Ok(RuntimeVal::Bool(true)),
            (true, -1) => Ok(RuntimeVal::Bool(false)),
            _ => Err(Machine::err("E04104", "Enum.Bool out of bounds")),
        },
        RuntimeVal::Char(c) => {
            let code = i64::from(u32::from(*c)) + delta;
            let u = u32::try_from(code)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| Machine::err("E04104", "Enum.Char out of bounds"))?;
            Ok(RuntimeVal::Char(u))
        }
        RuntimeVal::Data {
            type_name,
            ctor_name,
            ..
        } if type_name == "Ordering" => {
            let idx = match ctor_name.as_str() {
                "LT" => 0i64,
                "EQ" => 1,
                "GT" => 2,
                _ => return Err(Machine::err("E02101", "invalid Ordering")),
            };
            enum_from_int(idx + delta, Some("Ordering"))
        }
        RuntimeVal::Nat(n) => {
            let i = BigInt::from_nat(n.clone())
                .checked_add(&BigInt::from_i64(delta), meter)
                .map_err(map_num_err)?;
            Ok(RuntimeVal::Int(i))
        }
        _ => {
            let i = expect_int(val)?
                .checked_add(&BigInt::from_i64(delta), meter)
                .map_err(map_num_err)?;
            Ok(RuntimeVal::Int(i))
        }
    }
}

fn enum_from_int(i: i64, head: Option<&str>) -> EvalRes<RuntimeVal> {
    match head {
        Some("Bool") => match i {
            0 => Ok(RuntimeVal::Bool(false)),
            1 => Ok(RuntimeVal::Bool(true)),
            _ => Err(Machine::err("E04104", "Enum.toEnum Bool out of bounds")),
        },
        Some("Unit") => match i {
            0 => Ok(RuntimeVal::Unit),
            _ => Err(Machine::err("E04104", "Enum.toEnum Unit out of bounds")),
        },
        Some("Ordering") => match i {
            0 => Ok(make_ordering("LT")),
            1 => Ok(make_ordering("EQ")),
            2 => Ok(make_ordering("GT")),
            _ => Err(Machine::err("E04104", "Enum.toEnum Ordering out of bounds")),
        },
        Some("Char") => {
            let u = u32::try_from(i)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| Machine::err("E04104", "Enum.toEnum Char out of bounds"))?;
            Ok(RuntimeVal::Char(u))
        }
        Some("Word" | "Word8" | "Word16" | "Word32" | "Word64" | "Nat") => {
            let u = u64::try_from(i)
                .map_err(|_| Machine::err("E04104", "Enum.toEnum unsigned out of bounds"))?;
            Ok(RuntimeVal::Nat(BigNat::from_u64(u)))
        }
        _ => Ok(RuntimeVal::Int(BigInt::from_i64(i))),
    }
}

fn enum_to_int(val: &RuntimeVal) -> EvalRes<i64> {
    match val {
        RuntimeVal::Unit => Ok(0),
        RuntimeVal::Bool(b) => Ok(i64::from(*b)),
        RuntimeVal::Char(c) => Ok(i64::from(u32::from(*c))),
        RuntimeVal::Data {
            type_name,
            ctor_name,
            ..
        } if type_name == "Ordering" => match ctor_name.as_str() {
            "LT" => Ok(0),
            "EQ" => Ok(1),
            "GT" => Ok(2),
            _ => Err(Machine::err("E02101", "invalid Ordering")),
        },
        _ => runtime_int_to_i64(val)
            .ok_or_else(|| Machine::err("E04104", "Enum.fromEnum integer overflow")),
    }
}

fn enum_head_for_val(val: &RuntimeVal) -> Option<&'static str> {
    match val {
        RuntimeVal::Bool(_) => Some("Bool"),
        RuntimeVal::Unit => Some("Unit"),
        RuntimeVal::Char(_) => Some("Char"),
        RuntimeVal::Data { type_name, .. } if type_name == "Ordering" => Some("Ordering"),
        RuntimeVal::Nat(_) => Some("Nat"),
        RuntimeVal::Int(_) => Some("Int"),
        _ => None,
    }
}

fn eval_enum_range(
    start_v: &RuntimeVal,
    next_v: Option<&RuntimeVal>,
    end_v: &RuntimeVal,
    remaining_steps: u64,
) -> EvalRes<RuntimeVal> {
    let head = enum_head_for_val(start_v);
    let s = enum_to_int(start_v)?;
    let e = enum_to_int(end_v)?;
    let step = match next_v {
        None => 1i128,
        Some(nv) => i128::from(enum_to_int(nv)?) - i128::from(s),
    };
    let si = i128::from(s);
    let ei = i128::from(e);
    if step == 0 {
        if si <= ei {
            return Err(Machine::err(
                "E04100",
                "Enum.enumFromThenTo zero step exceeds evaluation step limit",
            ));
        }
        return Ok(vec_to_list_val(Vec::new()));
    }
    if (step > 0 && si > ei) || (step < 0 && si < ei) {
        return Ok(vec_to_list_val(Vec::new()));
    }
    let dist = if step > 0 { ei - si } else { si - ei };
    let abs_step = step.abs();
    let count_i128 = dist / abs_step + 1;
    let Ok(count_u64) = u64::try_from(count_i128) else {
        return Err(Machine::err(
            "E04100",
            "Enum range length exceeds evaluation step limit",
        ));
    };
    if count_u64 > remaining_steps {
        return Err(Machine::err(
            "E04100",
            "Enum range length exceeds evaluation step limit",
        ));
    }
    let Ok(count) = usize::try_from(count_u64) else {
        return Err(Machine::err(
            "E04100",
            "Enum range length exceeds evaluation step limit",
        ));
    };
    let mut out = Vec::with_capacity(count);
    for idx in 0..count {
        let cur = si + (idx as i128) * step;
        let cur_i64 = i64::try_from(cur)
            .map_err(|_| Machine::err("E04104", "Enum range value out of bounds"))?;
        out.push(enum_from_int(cur_i64, head)?);
    }
    Ok(vec_to_list_val(out))
}

fn pop_list_vec(args: &mut Vec<RuntimeVal>) -> Vec<RuntimeVal> {
    match args.pop().unwrap() {
        RuntimeVal::List(c) => list_cell_to_vec(&c),
        _ => unreachable!(),
    }
}

/// The elements of the last argument, which is a list or a string.
fn pop_items(args: &mut Vec<RuntimeVal>) -> VecDeque<RuntimeVal> {
    if let Some(RuntimeVal::String(s)) = args.last() {
        let items = s.chars().map(RuntimeVal::Char).collect();
        args.pop();
        return items;
    }
    pop_list_vec(args).into()
}

/// Splits a list into its head and rest for a list operation outside the
/// machine. A pending `lazy` tail is noted for the machine, which forces it
/// and runs the operation again (Emet ADR 0134).
fn list_uncons(cell: &Rc<ListCell>) -> Option<(RuntimeVal, Rc<ListCell>)> {
    match list_uncons_step(cell) {
        Ok(step) => step,
        Err(thunk) => {
            note_pending_thunk(thunk);
            None
        }
    }
}

/// Whether an operator keeps an explicit `lazy` thunk as its operand: the
/// head and tail of `:` are constructor fields (Emet ADR 0134).
fn keeps_lazy_operand(op: BinOp, val: &RuntimeVal) -> bool {
    let keeps =
        matches!(op, BinOp::Cons) && matches!(val, RuntimeVal::Thunk(ResolvedThunk::Lazy(_)));
    if keeps {
        note_lazy_value_stored();
    }
    keeps
}

/// Whether a builtin stopped at a value of another type, or one without an instance. In a
/// checked program, a thunk can be such a value.
fn is_type_error<T>(res: &EvalRes<T>) -> bool {
    matches!(res, Err(diagnostic) if matches!(diagnostic.code().as_str(), "E02101" | "E02114"))
}

/// The thunks that a builtin can reach in its arguments: in the elements and the fields of
/// them, and in the fields of those (Emet ADR 0134).
#[derive(Default)]
struct Settled {
    /// Whether an evaluated thunk was replaced by its value.
    replaced: bool,
    /// The first thunk of the smallest depth that is not evaluated yet.
    first_pending: Option<(usize, ResolvedThunk)>,
}

impl Settled {
    const MAX_DEPTH: usize = 2;

    /// `val` at `depth` with the values of its evaluated thunks.
    fn settle(&mut self, val: &RuntimeVal, depth: usize) -> RuntimeVal {
        let mut val = val.clone();
        while let RuntimeVal::Thunk(thunk) = &val {
            let Some(done) = thunk.map_done(Clone::clone) else {
                if self
                    .first_pending
                    .as_ref()
                    .is_none_or(|(at, _)| depth < *at)
                {
                    self.first_pending = Some((depth, thunk.clone()));
                }
                return val;
            };
            self.replaced = true;
            val = done;
        }
        if depth == Self::MAX_DEPTH {
            return val;
        }
        match &mut val {
            RuntimeVal::List(cell) => *cell = self.settle_list(cell, depth + 1),
            RuntimeVal::Tuple(fields) | RuntimeVal::Data { fields, .. } => {
                let vals = fields.iter().map(|field| self.settle(field, depth + 1));
                *fields = Fields::from(vals.collect::<Vec<_>>());
            }
            _ => {}
        }
        val
    }

    fn settle_list(&mut self, cell: &Rc<ListCell>, depth: usize) -> Rc<ListCell> {
        let mut items = Vec::new();
        let mut rest = Rc::clone(cell);
        // The cells after a pending tail are not known yet.
        while let Ok(Some((head, tail))) = list_uncons_step(&rest) {
            items.push(self.settle(&head, depth));
            rest = tail;
        }
        let cons = |rest, item| Rc::new(ListCell::cons(item, rest));
        items.into_iter().rev().fold(rest, cons)
    }
}

/// Whether `frame` puts the value that it receives in a field or an argument. A builtin that
/// continues with the result of a function can put it in a list or a map.
fn stores_value(frame: &Frame) -> bool {
    matches!(
        frame,
        Frame::AppArg { .. }
            | Frame::MakeTuple { .. }
            | Frame::MakeList { .. }
            | Frame::MakeRecord { .. }
            | Frame::MakeAnonRecord { .. }
            | Frame::RecordUpdateOp { .. }
            | Frame::PerformArgs { .. }
            | Frame::StdHo(_)
    )
}

/// The value to put in a field or an argument, or the `where` binding to evaluate before
/// that. An explicit `lazy` thunk stays a thunk (Emet ADR 0134).
fn bound_value(val: RuntimeVal) -> Result<RuntimeVal, RuntimeVal> {
    let thunk = match &val {
        RuntimeVal::Thunk(thunk @ ResolvedThunk::Local { .. }) => thunk,
        RuntimeVal::Thunk(ResolvedThunk::Lazy(_)) => {
            note_lazy_value_stored();
            return Ok(val);
        }
        _ => return Ok(val),
    };
    match thunk.map_done(Clone::clone) {
        Some(done) if !matches!(done, RuntimeVal::Thunk(_)) => Ok(done),
        _ => Err(val),
    }
}

/// The value to match again after a pattern forced a thunk. The forced
/// thunk is either this value or one below it (a `lazy` field, Emet ADR
/// 0134); in both cases the outer value is kept, with a forced thunk
/// replaced by its value.
fn value_after_force(val: RuntimeVal) -> RuntimeVal {
    if let RuntimeVal::Thunk(thunk) = &val
        && let Some(done) = thunk.map_done(Clone::clone)
    {
        return done;
    }
    val
}

/// The value bound to the rest of a cons pattern. A `lazy` rest that has
/// not been evaluated stays a thunk, so that binding it does not demand it
/// (Emet ADR 0134).
fn list_rest_value(rest: Rc<ListCell>) -> RuntimeVal {
    match &rest.0 {
        ListCellInner::Lazy(thunk) => match resolve_lazy_list(thunk) {
            Ok(cell) => RuntimeVal::List(cell),
            Err(thunk) => RuntimeVal::Thunk(thunk),
        },
        _ => RuntimeVal::List(rest),
    }
}

/// Splits a list into its head and rest, or returns the pending `lazy`
/// thunk that must be forced first (Emet ADR 0134).
fn list_uncons_step(
    cell: &Rc<ListCell>,
) -> Result<Option<(RuntimeVal, Rc<ListCell>)>, ResolvedThunk> {
    let mut stack: Vec<Rc<ListCell>> = Vec::new();
    let mut cur = Rc::clone(cell);
    loop {
        match &cur.0 {
            ListCellInner::Nil => {
                let Some(next) = stack.pop() else {
                    return Ok(None);
                };
                cur = next;
            }
            ListCellInner::Lazy(thunk) => {
                cur = resolve_lazy_list(thunk)?;
            }
            ListCellInner::Cons(h, t) => {
                let tail = if stack.is_empty() {
                    Rc::clone(t)
                } else {
                    let mut acc = Rc::clone(t);
                    while let Some(rhs) = stack.pop() {
                        if !matches!(&rhs.0, ListCellInner::Nil) {
                            acc = if matches!(&acc.0, ListCellInner::Nil) {
                                rhs
                            } else {
                                Rc::new(ListCell::append(acc, rhs))
                            };
                        }
                    }
                    acc
                };
                return Ok(Some((h.clone(), tail)));
            }
            ListCellInner::Append(left, right) => {
                stack.push(Rc::clone(right));
                cur = Rc::clone(left);
            }
        }
    }
}

fn list_cell_to_vec(cell: &Rc<ListCell>) -> Vec<RuntimeVal> {
    let mut out = Vec::new();
    let mut stack = vec![Rc::clone(cell)];
    while let Some(cur) = stack.pop() {
        match &cur.0 {
            ListCellInner::Nil => {}
            ListCellInner::Lazy(thunk) => match resolve_lazy_list(thunk) {
                Ok(rest) => stack.push(rest),
                Err(thunk) => {
                    note_pending_thunk(thunk);
                    return out;
                }
            },
            ListCellInner::Cons(h, t) => {
                out.push(h.clone());
                stack.push(Rc::clone(t));
            }
            ListCellInner::Append(l, r) => {
                stack.push(Rc::clone(r));
                stack.push(Rc::clone(l));
            }
        }
    }
    out
}

fn check_runtime_spread(val: &RuntimeVal, max_spread: Option<u64>) -> EvalRes<()> {
    let Some(mut rem) = max_spread else {
        return Ok(());
    };
    enum Item<'a> {
        Val(&'a RuntimeVal),
        List(&'a Rc<ListCell>),
    }
    let mut stack = vec![Item::Val(val)];
    while let Some(item) = stack.pop() {
        match item {
            Item::Val(v) => match v {
                RuntimeVal::String(_)
                | RuntimeVal::Bytes(_)
                | RuntimeVal::ByteString(_)
                | RuntimeVal::Text(_) => {
                    let cost = match v {
                        RuntimeVal::String(s) => 1_u64.saturating_add(s.len() as u64),
                        RuntimeVal::Bytes(bytes) => bytes_value_spread(bytes),
                        RuntimeVal::ByteString(bytes) => {
                            1_u64.saturating_add(bytes.as_slice().len() as u64)
                        }
                        RuntimeVal::Text(text) => 1_u64.saturating_add(text.as_str().len() as u64),
                        _ => unreachable!(),
                    };
                    if cost > rem {
                        return Err(Machine::err(
                            "E04107",
                            "return value spread exceeds configured max_return_spread limit",
                        ));
                    }
                    rem -= cost;
                }
                RuntimeVal::Tuple(xs) => {
                    if rem == 0 {
                        return Err(Machine::err(
                            "E04107",
                            "return value spread exceeds configured max_return_spread limit",
                        ));
                    }
                    rem -= 1;
                    for x in xs.iter().rev() {
                        stack.push(Item::Val(x));
                    }
                }
                RuntimeVal::Data { fields, .. } => {
                    if rem == 0 {
                        return Err(Machine::err(
                            "E04107",
                            "return value spread exceeds configured max_return_spread limit",
                        ));
                    }
                    rem -= 1;
                    for f in fields.iter().rev() {
                        stack.push(Item::Val(f));
                    }
                }
                RuntimeVal::List(cell) => {
                    if rem == 0 {
                        return Err(Machine::err(
                            "E04107",
                            "return value spread exceeds configured max_return_spread limit",
                        ));
                    }
                    rem -= 1;
                    stack.push(Item::List(cell));
                }
                _ => {
                    if rem == 0 {
                        return Err(Machine::err(
                            "E04107",
                            "return value spread exceeds configured max_return_spread limit",
                        ));
                    }
                    rem -= 1;
                }
            },
            Item::List(cell) => match &cell.0 {
                ListCellInner::Nil => {}
                // This check sees unapplied functions only; a `lazy` tail
                // (Emet ADR 0134) is counted when the value is deep forced.
                ListCellInner::Lazy(_) => {}
                ListCellInner::Cons(h, t) => {
                    if rem == 0 {
                        return Err(Machine::err(
                            "E04107",
                            "return value spread exceeds configured max_return_spread limit",
                        ));
                    }
                    rem -= 1;
                    stack.push(Item::List(t));
                    stack.push(Item::Val(h));
                }
                ListCellInner::Append(l, r) => {
                    stack.push(Item::List(r));
                    stack.push(Item::List(l));
                }
            },
        }
    }
    Ok(())
}

fn vec_to_list_val(items: Vec<RuntimeVal>) -> RuntimeVal {
    let mut acc = Rc::new(ListCell::nil());
    for item in items.into_iter().rev() {
        acc = Rc::new(ListCell::cons(item, acc));
    }
    RuntimeVal::List(acc)
}

fn runtime_int_to_i64(val: &RuntimeVal) -> Option<i64> {
    crate::fixed_int::to_i64(&to_numeric(val)?.widen_to_int()?)
}

/// A count or an offset. A number outside of 64 bits becomes the nearest end of the range.
fn runtime_int_to_usize(val: &RuntimeVal) -> usize {
    match to_numeric(val).and_then(|n| n.widen_to_int()) {
        Some(n) if !n.is_neg() => crate::fixed_int::to_i64(&n).map_or(usize::MAX, |v| v as usize),
        _ => 0,
    }
}

/// The length of a list to make. A number that does not fit in 64 bits stops.
fn runtime_int_to_length(val: &RuntimeVal) -> EvalRes<usize> {
    if runtime_int_to_i64(val).is_none() {
        return Err(Machine::err("E04104", "int overflow"));
    }
    Ok(runtime_int_to_usize(val))
}

fn runtime_int_to_u8(val: &RuntimeVal) -> EvalRes<u8> {
    let Some(i) = runtime_int_to_i64(val) else {
        return Err(Machine::err(
            "E02101",
            "byte value must be an integer 0..255",
        ));
    };
    u8::try_from(i).map_err(|_| Machine::err("E02101", "byte value out of range 0..255"))
}

fn expect_int(val: &RuntimeVal) -> EvalRes<BigInt> {
    to_numeric(val)
        .and_then(|n| n.widen_to_int())
        .ok_or_else(|| Machine::err("E02101", "expected integer value"))
}

fn expect_rat(val: &RuntimeVal) -> EvalRes<BigRat> {
    to_numeric(val)
        .map(|n| n.widen_to_rat())
        .ok_or_else(|| Machine::err("E02101", "expected rational value"))
}

fn pack_bytes(bytes: impl Into<Arc<[u8]>>) -> RuntimeVal {
    RuntimeVal::Bytes(ByteSlice::new(bytes))
}

pub(crate) fn bytes_from_public_value(val: &Value) -> Option<ByteSlice> {
    if let Value::Data {
        type_name,
        ctor_name,
        type_module: None,
        field_names: None,
        ..
    } = val
        && type_name == "Bytes"
        && ctor_name == "Bytes"
    {
        return crate::runtime::value_to_bytes(val).ok().map(ByteSlice::new);
    }
    None
}

fn is_bytes(val: &RuntimeVal) -> bool {
    matches!(val, RuntimeVal::Bytes(_))
        || matches!(val, RuntimeVal::Data { type_name, .. } if type_name == "Bytes")
}

fn bytes_runtime_list(bytes: &[u8]) -> RuntimeVal {
    vec_to_list_val(
        bytes
            .iter()
            .map(|&byte| RuntimeVal::Nat(BigNat::from_u64(u64::from(byte))))
            .collect(),
    )
}

fn bytes_runtime_data(bytes: &ByteSlice) -> RuntimeVal {
    RuntimeVal::Data {
        type_name: Name::of(&"Bytes"),
        ctor_name: Name::of(&"Bytes"),
        type_module: None,
        fields: fields![bytes_runtime_list(bytes.as_slice())],
        field_names: None,
        test_registration: None,
    }
}

fn unpack_bytes(val: &RuntimeVal) -> EvalRes<Cow<'_, [u8]>> {
    if let RuntimeVal::Bytes(bytes) = val {
        return Ok(Cow::Borrowed(bytes.as_slice()));
    }
    // Public values with a noncanonical constructor, metadata, or payload keep
    // their original shape and the existing validation at the point of use.
    let RuntimeVal::Data {
        type_name, fields, ..
    } = val
    else {
        return Err(Machine::err("E02101", "expected Bytes"));
    };
    if type_name != "Bytes" || fields.len() != 1 {
        return Err(Machine::err("E02101", "expected Bytes"));
    }
    let RuntimeVal::List(cell) = &fields[0] else {
        return Err(Machine::err("E02101", "corrupt Bytes payload"));
    };
    list_cell_to_vec(cell)
        .iter()
        .map(runtime_int_to_u8)
        .collect::<EvalRes<Vec<_>>>()
        .map(Cow::Owned)
}

fn concat_bytes(a: &RuntimeVal, b: &RuntimeVal) -> EvalRes<RuntimeVal> {
    let mut out = unpack_bytes(a)?.into_owned();
    out.extend_from_slice(&unpack_bytes(b)?);
    Ok(pack_bytes(out))
}

fn bytes_value_spread(bytes: &ByteSlice) -> u64 {
    // Public Bytes are Data containing a List, with a cons cell and Nat for each byte.
    2_u64.saturating_add((bytes.as_slice().len() as u64).saturating_mul(2))
}

fn pack_map_entries(pairs: Vec<(RuntimeVal, RuntimeVal)>) -> RuntimeVal {
    RuntimeVal::MapTree(crate::containers::AvlMapNode::from_sorted_slice(&pairs))
}

fn unpack_map_tree(
    val: &RuntimeVal,
) -> EvalRes<Rc<crate::containers::AvlMapNode<RuntimeVal, RuntimeVal>>> {
    match val {
        RuntimeVal::MapTree(tree) => Ok(Rc::clone(tree)),
        RuntimeVal::Data {
            type_name, fields, ..
        } if type_name == "Map" && fields.len() == 1 => {
            let pairs = unpack_map_entries(val)?;
            Ok(crate::containers::AvlMapNode::from_sorted_slice(&pairs))
        }
        _ => Err(Machine::err("E02101", "expected Map")),
    }
}

fn unpack_map_entries(val: &RuntimeVal) -> EvalRes<Vec<(RuntimeVal, RuntimeVal)>> {
    if let RuntimeVal::MapTree(tree) = val {
        return Ok(tree.to_vec());
    }
    let RuntimeVal::Data {
        type_name, fields, ..
    } = val
    else {
        return Err(Machine::err("E02101", "expected Map"));
    };
    if type_name != "Map" || fields.len() != 1 {
        return Err(Machine::err("E02101", "expected Map"));
    }
    let RuntimeVal::List(cell) = &fields[0] else {
        return Err(Machine::err("E02101", "corrupt Map payload"));
    };
    let mut out = Vec::new();
    for item in list_cell_to_vec(cell) {
        let RuntimeVal::Tuple(mut kv) = item else {
            return Err(Machine::err("E02101", "corrupt Map entry"));
        };
        if kv.len() != 2 {
            return Err(Machine::err("E02101", "corrupt Map entry"));
        }
        let v = kv.pop().unwrap();
        let k = kv.pop().unwrap();
        out.push((k, v));
    }
    Ok(out)
}

fn map_insert_sorted(
    entries: Vec<(RuntimeVal, RuntimeVal)>,
    k: RuntimeVal,
    v: RuntimeVal,
    order: &ValueOrder<'_>,
) -> EvalRes<Vec<(RuntimeVal, RuntimeVal)>> {
    let mut out = Vec::with_capacity(entries.len() + 1);
    let mut inserted = false;
    for (ek, ev) in entries {
        if !inserted {
            match compare_vals(&k, &ek, order)? {
                Ordering::Less => {
                    out.push((k.clone(), v.clone()));
                    out.push((ek, ev));
                    inserted = true;
                }
                Ordering::Equal => {
                    out.push((k.clone(), v.clone()));
                    inserted = true;
                }
                Ordering::Greater => {
                    out.push((ek, ev));
                }
            }
        } else {
            out.push((ek, ev));
        }
    }
    if !inserted {
        out.push((k, v));
    }
    Ok(out)
}

fn pack_set_items(items: Vec<RuntimeVal>) -> RuntimeVal {
    RuntimeVal::SetTree(crate::containers::AvlSetNode::from_sorted_slice(&items))
}

fn unpack_set_tree(val: &RuntimeVal) -> EvalRes<Rc<crate::containers::AvlSetNode<RuntimeVal>>> {
    match val {
        RuntimeVal::SetTree(tree) => Ok(Rc::clone(tree)),
        RuntimeVal::Data {
            type_name, fields, ..
        } if type_name == "Set" && fields.len() == 1 => {
            let items = unpack_set_items(val)?;
            Ok(crate::containers::AvlSetNode::from_sorted_slice(&items))
        }
        _ => Err(Machine::err("E02101", "expected Set")),
    }
}

fn unpack_set_items(val: &RuntimeVal) -> EvalRes<Vec<RuntimeVal>> {
    if let RuntimeVal::SetTree(tree) = val {
        return Ok(tree.to_vec());
    }
    let RuntimeVal::Data {
        type_name, fields, ..
    } = val
    else {
        return Err(Machine::err("E02101", "expected Set"));
    };
    if type_name != "Set" || fields.len() != 1 {
        return Err(Machine::err("E02101", "expected Set"));
    }
    let RuntimeVal::List(cell) = &fields[0] else {
        return Err(Machine::err("E02101", "corrupt Set payload"));
    };
    Ok(list_cell_to_vec(cell))
}

fn set_insert_sorted(
    items: Vec<RuntimeVal>,
    x: RuntimeVal,
    order: &ValueOrder<'_>,
) -> EvalRes<Vec<RuntimeVal>> {
    let mut out = Vec::with_capacity(items.len() + 1);
    let mut inserted = false;
    for elem in items {
        if !inserted {
            match compare_vals(&x, &elem, order)? {
                Ordering::Less => {
                    out.push(x.clone());
                    out.push(elem);
                    inserted = true;
                }
                Ordering::Equal => {
                    out.push(elem);
                    inserted = true;
                }
                Ordering::Greater => {
                    out.push(elem);
                }
            }
        } else {
            out.push(elem);
        }
    }
    if !inserted {
        out.push(x);
    }
    Ok(out)
}

fn runtime_val_type_name(val: &RuntimeVal) -> Option<&str> {
    match val {
        RuntimeVal::Unit => Some("Unit"),
        RuntimeVal::Bool(_) => Some("Bool"),
        RuntimeVal::Nat(_) => Some("Nat"),
        RuntimeVal::Int(_) => Some("Int"),
        RuntimeVal::Rat(_) => Some("Rat"),
        RuntimeVal::Floating(x) => Some(x.width().name()),
        RuntimeVal::Char(_) => Some("Char"),
        RuntimeVal::String(_) => Some("String"),
        RuntimeVal::Symbol(_) => Some("Symbol"),
        RuntimeVal::List(_) => Some("List"),
        RuntimeVal::Tuple(items) if items.len() == 2 => Some("__Tuple2"),
        RuntimeVal::PartialFn { .. }
        | RuntimeVal::BuiltinFn { .. }
        | RuntimeVal::PartialCtor { .. }
        | RuntimeVal::PartialClassMethod { .. }
        | RuntimeVal::Continuation(_) => Some("__Fun"),
        RuntimeVal::Bytes(_) => Some("Bytes"),
        RuntimeVal::ByteString(_) => Some("ByteString"),
        RuntimeVal::Text(_) => Some("Text"),
        RuntimeVal::MapTree(_) => Some("Map"),
        RuntimeVal::SetTree(_) => Some("Set"),
        RuntimeVal::IntMapTree(_) => Some("IntMap"),
        RuntimeVal::IntSetTree(_) => Some("IntSet"),
        RuntimeVal::SeqTree(_) => Some("Seq"),
        RuntimeVal::GraphVal(_) => Some("Graph"),
        RuntimeVal::ArrayVal(_) => Some("Array"),
        RuntimeVal::DenseArrayVal(_) => Some("DenseArray"),
        RuntimeVal::MutRefVal(_) => Some("MutRef"),
        RuntimeVal::MutArrayVal(_) => Some("MutArray"),
        RuntimeVal::Data { type_name, .. } => Some(type_name.as_str()),
        RuntimeVal::HostOpaque { type_tag, .. } => Some(type_tag.as_str()),
        _ => None,
    }
}

/// The text of `val` for the output of a result, which counts no steps.
fn show_runtime_val(val: &RuntimeVal) -> String {
    show_metered(val, &mut Unmetered).expect("the memory for the digits of a number")
}

/// The text of `val`. The digits of a large number count as steps.
/// Whether `show` puts `val` in parentheses as a field of a constructor.
fn is_compound(val: &RuntimeVal) -> bool {
    match val {
        RuntimeVal::Thunk(thunk) => thunk.map_done(is_compound).unwrap_or(false),
        RuntimeVal::Data { fields, .. } => !fields.is_empty(),
        RuntimeVal::Bytes(_) | RuntimeVal::ByteString(_) => true,
        _ => false,
    }
}

fn show_metered(val: &RuntimeVal, meter: &mut impl WorkMeter) -> Result<String, NumericError> {
    Ok(match val {
        RuntimeVal::Unit => "()".to_owned(),
        RuntimeVal::Bool(true) => "True".to_owned(),
        RuntimeVal::Bool(false) => "False".to_owned(),
        RuntimeVal::Nat(n) => n.to_decimal(meter)?,
        RuntimeVal::Int(i) => i.to_decimal(meter)?,
        RuntimeVal::Rat(r) => r.to_fraction(meter)?,
        RuntimeVal::Floating(x) => x.to_string(),
        RuntimeVal::Char(c) => format!("{c:?}"),
        RuntimeVal::String(s) => format!("{s:?}"),
        RuntimeVal::Symbol(s) => format!(":{s}"),
        RuntimeVal::HostOpaque { type_tag, handle } => format!("<{type_tag}#{handle}>"),
        RuntimeVal::Bytes(bytes) => format!("Bytes {:?}", bytes.as_slice()),
        RuntimeVal::ByteString(bytes) => show_bytes(bytes),
        RuntimeVal::Text(text) => show_text(text),
        RuntimeVal::MapTree(tree) => format!("Map {:?}", tree.to_vec().len()),
        RuntimeVal::SetTree(tree) => format!("Set {:?}", tree.to_vec().len()),
        RuntimeVal::IntMapTree(tree) => format!("IntMap {:?}", tree.to_vec().len()),
        RuntimeVal::IntSetTree(tree) => format!("IntSet {:?}", tree.to_vec().len()),
        RuntimeVal::SeqTree(tree) => format!("Seq {:?}", tree.to_vec().len()),
        RuntimeVal::GraphVal(g) => format!("Graph {:?}", g.bounds),
        RuntimeVal::ArrayVal(arr) => format!(
            "Array ({}, {}) {:?}",
            show_metered(&arr.lo, meter)?,
            show_metered(&arr.hi, meter)?,
            arr.elems.len()
        ),
        RuntimeVal::DenseArrayVal(elems) => format!("DenseArray {:?}", elems.len()),
        RuntimeVal::MutRefVal(cell) => format!("MutRef ({})", show_metered(&cell.borrow(), meter)?),
        RuntimeVal::MutArrayVal(arr) => {
            let arr = arr.borrow();
            format!(
                "MutArray ({}, {}) {:?}",
                show_metered(&arr.lo, meter)?,
                show_metered(&arr.hi, meter)?,
                arr.elems.len()
            )
        }
        RuntimeVal::Tuple(xs) => {
            let parts: Vec<String> = xs
                .iter()
                .map(|x| show_metered(x, meter))
                .collect::<Result<_, _>>()?;
            format!("({})", parts.join(", "))
        }
        RuntimeVal::List(cell) => {
            let parts: Vec<String> = list_cell_to_vec(cell)
                .iter()
                .map(|x| show_metered(x, meter))
                .collect::<Result<_, _>>()?;
            format!("[{}]", parts.join(", "))
        }
        RuntimeVal::Data {
            ctor_name, fields, ..
        } => {
            if fields.is_empty() {
                ctor_name.to_string()
            } else {
                let parts: Vec<String> = fields
                    .iter()
                    .map(|f| {
                        let shown = show_metered(f, meter)?;
                        Ok(if is_compound(f) {
                            format!("({shown})")
                        } else {
                            shown
                        })
                    })
                    .collect::<Result<_, _>>()?;
                format!("{ctor_name} {}", parts.join(" "))
            }
        }
        RuntimeVal::Thunk(thunk) => match thunk.map_done(Clone::clone) {
            Some(val) => show_metered(&val, meter)?,
            None => {
                note_pending_thunk(thunk.clone());
                "<thunk>".to_owned()
            }
        },
        _ => "<function>".to_owned(),
    })
}

enum StepResult {
    Next(Control),
    Done(RuntimeVal),
}

/// The result of a comparison with a number in a pattern. Without steps left for it, the next
/// step of the program stops with an error.
fn match_number(order: Result<Ordering, NumericError>) -> MatchIntoStep {
    if order.is_ok_and(Ordering::is_eq) {
        MatchIntoStep::Matched
    } else {
        MatchIntoStep::Mismatch
    }
}

/// Compares the number `b` with the literal `a`, which is rounded once to the type of `b`.
fn match_floating(a: &BigRat, b: Floating, meter: &StepMeter) -> MatchIntoStep {
    match_number(Floating::from_rat(b.width(), a, &mut &*meter).map(|a| a.compare(b)))
}

fn try_match_pattern_into(
    pat: &EvalPattern,
    val: &RuntimeVal,
    out: &mut Vec<(Rc<str>, RuntimeVal)>,
    meter: &StepMeter,
) -> MatchIntoStep {
    match pat {
        EvalPattern::Wildcard => MatchIntoStep::Matched,
        EvalPattern::Var(name) => {
            out.push((Rc::clone(name), val.clone()));
            MatchIntoStep::Matched
        }
        EvalPattern::Lazy(inner) => try_match_pattern_into(inner, val, out, meter),
        _ => {
            if let RuntimeVal::Thunk(cell) = val {
                // A thunk below the matched value (a `lazy` field, Emet ADR
                // 0134) is forced in place and matched again; the resume
                // frames keep the outer value, so read the written value.
                return match cell.map_done(Clone::clone) {
                    Some(done) => try_match_pattern_into(pat, &done, out, meter),
                    None => MatchIntoStep::NeedForce(cell.clone()),
                };
            }
            match (pat, val) {
                (EvalPattern::Unit, RuntimeVal::Unit) => MatchIntoStep::Matched,
                (EvalPattern::Bool(a), RuntimeVal::Bool(b)) if a == b => MatchIntoStep::Matched,
                (EvalPattern::Nat { nat, .. }, RuntimeVal::Nat(b)) => {
                    match_number(nat.checked_cmp(b, &mut &*meter))
                }
                (
                    EvalPattern::Nat { as_int: a, .. } | EvalPattern::NegNat(a),
                    RuntimeVal::Int(b),
                ) => match_number(a.checked_cmp(b, &mut &*meter)),
                // A literal of a type variable matches the numbers of each type.
                (
                    EvalPattern::Nat { as_int: a, .. } | EvalPattern::NegNat(a),
                    RuntimeVal::Rat(b),
                ) => match_number(BigRat::from_int(a.clone()).checked_cmp(b, &mut &*meter)),
                (
                    EvalPattern::Nat { as_int: a, .. } | EvalPattern::NegNat(a),
                    RuntimeVal::Floating(b),
                ) => match_floating(&BigRat::from_int(a.clone()), *b, meter),
                (EvalPattern::Rat(a) | EvalPattern::NegRat(a), RuntimeVal::Floating(b)) => {
                    match_floating(a, *b, meter)
                }
                (
                    EvalPattern::Rat(a) | EvalPattern::NegRat(a),
                    RuntimeVal::Nat(_) | RuntimeVal::Int(_),
                ) if let Some(b) = to_numeric(val) => {
                    match_number(a.checked_cmp(&b.widen_to_rat(), &mut &*meter))
                }
                (EvalPattern::Rat(a) | EvalPattern::NegRat(a), RuntimeVal::Rat(b)) => {
                    match_number(a.checked_cmp(b, &mut &*meter))
                }
                (EvalPattern::Char(a), RuntimeVal::Char(b)) if a == b => MatchIntoStep::Matched,
                (EvalPattern::String(a), RuntimeVal::String(b)) if a == b => MatchIntoStep::Matched,
                (EvalPattern::Symbol(a), RuntimeVal::Symbol(b)) if a == b => MatchIntoStep::Matched,
                (EvalPattern::Tuple(ps), RuntimeVal::Tuple(vs)) if ps.len() == vs.len() => {
                    for (p, v) in ps.iter().zip(vs.iter()) {
                        match try_match_pattern_into(p, v, out, meter) {
                            MatchIntoStep::Matched => {}
                            other => return other,
                        }
                    }
                    MatchIntoStep::Matched
                }
                (EvalPattern::List(ps), RuntimeVal::List(cell)) => {
                    let mut cur = Rc::clone(cell);
                    for p in ps.iter() {
                        let (h, t) = match list_uncons_step(&cur) {
                            Ok(Some(split)) => split,
                            Ok(None) => return MatchIntoStep::Mismatch,
                            Err(thunk) => return MatchIntoStep::NeedForce(thunk),
                        };
                        match try_match_pattern_into(p, &h, out, meter) {
                            MatchIntoStep::Matched => {}
                            other => return other,
                        }
                        cur = t;
                    }
                    match list_uncons_step(&cur) {
                        Ok(None) => MatchIntoStep::Matched,
                        Ok(Some(_)) => MatchIntoStep::Mismatch,
                        Err(thunk) => MatchIntoStep::NeedForce(thunk),
                    }
                }
                (EvalPattern::Cons(hp, tp), RuntimeVal::List(cell)) => {
                    match list_uncons_step(cell) {
                        Ok(Some((h, t))) => {
                            match try_match_pattern_into(hp, &h, out, meter) {
                                MatchIntoStep::Matched => {}
                                other => return other,
                            }
                            try_match_pattern_into(tp, &list_rest_value(t), out, meter)
                        }
                        Ok(None) => MatchIntoStep::Mismatch,
                        Err(thunk) => MatchIntoStep::NeedForce(thunk),
                    }
                }
                (EvalPattern::Con { name, args }, RuntimeVal::Bytes(bytes))
                    if name.as_ref() == "Bytes" && args.len() == 1 =>
                {
                    try_match_pattern_into(
                        &args[0],
                        &bytes_runtime_list(bytes.as_slice()),
                        out,
                        meter,
                    )
                }
                (
                    EvalPattern::Con { name, args },
                    RuntimeVal::Data {
                        ctor_name, fields, ..
                    },
                ) if name.as_ref() == ctor_name.as_str() && args.len() == fields.len() => {
                    for (p, v) in args.iter().zip(fields.iter()) {
                        match try_match_pattern_into(p, v, out, meter) {
                            MatchIntoStep::Matched => {}
                            other => return other,
                        }
                    }
                    MatchIntoStep::Matched
                }
                (
                    EvalPattern::Record {
                        name,
                        fields: pfields,
                    },
                    RuntimeVal::Data {
                        ctor_name,
                        fields,
                        field_names: Some(fnames),
                        ..
                    },
                ) if name.as_ref() == ctor_name.as_str() => {
                    for (fname, fpat) in pfields.iter() {
                        let Some(idx) = fnames.iter().position(|n| n.as_str() == fname.as_ref())
                        else {
                            return MatchIntoStep::Mismatch;
                        };
                        match try_match_pattern_into(fpat, &fields[idx], out, meter) {
                            MatchIntoStep::Matched => {}
                            other => return other,
                        }
                    }
                    MatchIntoStep::Matched
                }
                (EvalPattern::Or(pats), val) => {
                    let saved_len = out.len();
                    for p in pats.iter() {
                        match try_match_pattern_into(p, val, out, meter) {
                            MatchIntoStep::Matched => return MatchIntoStep::Matched,
                            MatchIntoStep::Mismatch => out.truncate(saved_len),
                            other => return other,
                        }
                    }
                    MatchIntoStep::Mismatch
                }
                (
                    EvalPattern::AnonRecord {
                        fields: pfields,
                        rest,
                    },
                    RuntimeVal::Data {
                        ctor_name,
                        fields,
                        field_names: Some(fnames),
                        ..
                    },
                ) if ctor_name == "__Record" => {
                    let mut matched_names = Vec::with_capacity(pfields.len());
                    for (fname, fpat) in pfields.iter() {
                        let Some(idx) = fnames.iter().position(|n| n.as_str() == fname.as_ref())
                        else {
                            return MatchIntoStep::Mismatch;
                        };
                        matched_names.push(fname.as_ref());
                        match try_match_pattern_into(fpat, &fields[idx], out, meter) {
                            MatchIntoStep::Matched => {}
                            other => return other,
                        }
                    }
                    if let Some(rest_var) = rest {
                        let mut rest_names = Vec::new();
                        let mut rest_vals = Vec::new();
                        for (fname, fval) in fnames.iter().zip(fields.iter()) {
                            if !matched_names.contains(&fname.as_str()) {
                                rest_names.push(fname.clone());
                                rest_vals.push(fval.clone());
                            }
                        }
                        out.push((
                            Rc::clone(rest_var),
                            RuntimeVal::Data {
                                type_name: Name::of(&"Record"),
                                ctor_name: Name::of(&"__Record"),
                                type_module: None,
                                fields: rest_vals.into(),
                                field_names: Some(Rc::new(rest_names)),
                                test_registration: None,
                            },
                        ));
                    }
                    MatchIntoStep::Matched
                }
                _ => MatchIntoStep::Mismatch,
            }
        }
    }
}

fn to_numeric(val: &RuntimeVal) -> Option<NumericValue> {
    match val {
        RuntimeVal::Nat(n) => Some(NumericValue::Nat(n.clone())),
        RuntimeVal::Int(i) => Some(NumericValue::Int(i.clone())),
        RuntimeVal::Rat(r) => Some(NumericValue::Rat(r.clone())),
        _ => None,
    }
}

fn map_num_err(err: NumericError) -> Box<Diagnostic> {
    let diagnostic = Machine::err(err.code(), err.to_string());
    match err.help() {
        Some(help) => Box::new(diagnostic.with_help(help)),
        None => diagnostic,
    }
}

fn eval_binop(
    op: BinOp,
    lhs: RuntimeVal,
    rhs: RuntimeVal,
    max_return_spread: Option<u64>,
    meter: &mut impl WorkMeter,
) -> EvalRes<RuntimeVal> {
    match op {
        BinOp::Concat => match (lhs, rhs) {
            (RuntimeVal::String(a), RuntimeVal::String(b)) => {
                let new_len = a.len().saturating_add(b.len());
                if max_return_spread.is_some() && new_len > 16 * 1024 * 1024 {
                    return Err(Machine::err(
                        "E04107",
                        "string concatenation exceeded return spread safety bound",
                    ));
                }
                Ok(RuntimeVal::String(format!("{a}{b}")))
            }
            (RuntimeVal::List(a), RuntimeVal::List(b)) => {
                if matches!(&a.0, ListCellInner::Nil) {
                    Ok(RuntimeVal::List(b))
                } else if matches!(&b.0, ListCellInner::Nil) {
                    Ok(RuntimeVal::List(a))
                } else {
                    Ok(RuntimeVal::List(Rc::new(ListCell::append(a, b))))
                }
            }
            _ => Err(Machine::err("E02101", "`++` operands must match")),
        },
        BinOp::Cons => match rhs {
            RuntimeVal::List(tail) => Ok(RuntimeVal::List(Rc::new(ListCell::cons(lhs, tail)))),
            _ => Err(Machine::err("E02101", "right operand of `:` must be List")),
        },
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            unreachable!("compared by `Machine::compare`")
        }
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
            if let (RuntimeVal::Floating(a), RuntimeVal::Floating(b)) = (&lhs, &rhs) {
                return Floating::arithmetic(op, *a, *b)
                    .map(RuntimeVal::Floating)
                    .ok_or_else(|| {
                        let message = format!("operator `{op}` has no result for `{}`", a.width());
                        Machine::err("E02101", message)
                    });
            }
            let (Some(a), Some(b)) = (to_numeric(&lhs), to_numeric(&rhs)) else {
                return Err(Machine::err("E02101", "numeric operation on non-number"));
            };
            eval_numeric_binop(op, &a, &b, meter)
        }
        BinOp::And | BinOp::Or => unreachable!("short-circuited"),
    }
}

fn eval_numeric_binop(
    op: BinOp,
    a: &NumericValue,
    b: &NumericValue,
    meter: &mut impl WorkMeter,
) -> EvalRes<RuntimeVal> {
    let value = match op {
        BinOp::Add => a.checked_add(b, meter),
        BinOp::Sub => a.checked_sub(b, meter),
        BinOp::Mul => a.checked_mul(b, meter),
        BinOp::Div => a.checked_div(b, meter),
        BinOp::Mod => a.checked_rem(b, meter),
        BinOp::Pow => a.checked_pow(b, meter),
        _ => unreachable!("`{op}` is not arithmetic"),
    };
    Ok(match value.map_err(map_num_err)? {
        NumericValue::Nat(n) => RuntimeVal::Nat(n),
        NumericValue::Int(n) => RuntimeVal::Int(n),
        NumericValue::Rat(n) => RuntimeVal::Rat(n),
    })
}

fn runtime_to_i64(val: &RuntimeVal) -> EvalRes<i64> {
    match val {
        RuntimeVal::Nat(n) => n
            .to_u64()
            .and_then(|v| i64::try_from(v).ok())
            .ok_or_else(|| Machine::err("E04104", "integer out of i64 range")),
        RuntimeVal::Int(i) => {
            let mag = i
                .magnitude()
                .to_u64()
                .and_then(|v| i64::try_from(v).ok())
                .ok_or_else(|| Machine::err("E04104", "integer out of i64 range"))?;
            Ok(if i.is_neg() { -mag } else { mag })
        }
        _ => Err(Machine::err("E02101", "expected integer value")),
    }
}

fn runtime_to_u64(val: &RuntimeVal) -> EvalRes<u64> {
    match val {
        RuntimeVal::Nat(n) => n
            .to_u64()
            .ok_or_else(|| Machine::err("E04104", "Nat out of u64 range")),
        RuntimeVal::Int(i) if !i.is_neg() => i
            .magnitude()
            .to_u64()
            .ok_or_else(|| Machine::err("E04104", "Int out of u64 range")),
        _ => Err(Machine::err("E02101", "expected non-negative integer")),
    }
}

fn test_data(type_name: &str, ctor_name: &str, fields: Vec<RuntimeVal>) -> RuntimeVal {
    RuntimeVal::Data {
        type_name: Name::from(type_name),
        ctor_name: Name::from(ctor_name),
        type_module: None,
        fields: fields.into(),
        field_names: None,
        test_registration: None,
    }
}

impl<'a> Machine<'a> {
    fn report_test_assertion(
        &mut self,
        message: String,
        expected: String,
        actual: String,
        tail: bool,
    ) -> EvalRes<Control> {
        self.dispatch_perform(
            Some("Fail"),
            "fail",
            vec![RuntimeVal::String(message)],
            tail,
        )
        .map_err(|mut diagnostic| {
            if diagnostic.code().as_str() == "E08001" {
                diagnostic.add_test_assertion(expected, actual);
            }
            diagnostic
        })
    }

    fn eval_test_builtin_control(
        &mut self,
        name: &str,
        args: Vec<RuntimeVal>,
        tail: bool,
    ) -> EvalRes<Control> {
        let mut forced = Vec::with_capacity(args.len());
        for a in args {
            forced.push(self.deep_force_runtime(a)?);
        }

        match (name, forced.as_slice()) {
            ("Test.Assert.assertBool", [RuntimeVal::String(msg), RuntimeVal::Bool(b)]) => {
                if *b {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Unit,
                        tail,
                    })
                } else {
                    self.report_test_assertion(
                        format!("assertion failed: {msg}"),
                        "True".into(),
                        "False".into(),
                        tail,
                    )
                }
            }
            ("Test.Assert.assertEqual", [RuntimeVal::String(msg), expected, actual]) => {
                let ord = compare_vals(expected, actual, &self.order)?;
                if ord == Ordering::Equal {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Unit,
                        tail,
                    })
                } else {
                    let expected = show_runtime_val(expected);
                    let actual = show_runtime_val(actual);
                    self.report_test_assertion(
                        format!("{msg}: expected {expected}, got {actual}"),
                        expected,
                        actual,
                        tail,
                    )
                }
            }
            ("Test.Assert.assertNotEqual", [RuntimeVal::String(msg), unexpected, actual]) => {
                let ord = compare_vals(unexpected, actual, &self.order)?;
                if ord != Ordering::Equal {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Unit,
                        tail,
                    })
                } else {
                    let forbidden = show_runtime_val(unexpected);
                    let actual = show_runtime_val(actual);
                    self.report_test_assertion(
                        format!("{msg}: expected value not equal to {forbidden}"),
                        format!("not {forbidden}"),
                        actual,
                        tail,
                    )
                }
            }
            ("Test.Assert.assertFailure", [RuntimeVal::String(msg)]) => self.dispatch_perform(
                Some("Fail"),
                "fail",
                vec![RuntimeVal::String(msg.clone())],
                tail,
            ),
            ("Test.Assert.shouldBe", [actual, expected]) => {
                let ord = compare_vals(actual, expected, &self.order)?;
                if ord == Ordering::Equal {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Unit,
                        tail,
                    })
                } else {
                    let expected = show_runtime_val(expected);
                    let actual = show_runtime_val(actual);
                    self.report_test_assertion(
                        format!("expected {expected}, but got {actual}"),
                        expected,
                        actual,
                        tail,
                    )
                }
            }
            ("Test.Assert.shouldNotBe", [actual, unexpected]) => {
                let ord = compare_vals(actual, unexpected, &self.order)?;
                if ord != Ordering::Equal {
                    Ok(Control::ApplyVal {
                        val: RuntimeVal::Unit,
                        tail,
                    })
                } else {
                    let forbidden = show_runtime_val(unexpected);
                    let actual = show_runtime_val(actual);
                    self.report_test_assertion(
                        format!("expected value not equal to {forbidden}"),
                        format!("not {forbidden}"),
                        actual,
                        tail,
                    )
                }
            }
            ("Test.withSandbox", [action, RuntimeVal::Unit]) => {
                let sandbox = DeterministicSandbox::new(self.rng.split_seed());
                let res = self.eval_subcall_with_host(
                    action.clone(),
                    vec![RuntimeVal::Unit],
                    Some(&sandbox),
                )?;
                Ok(Control::ApplyVal { val: res, tail })
            }
            ("Test.sandbox", [group_or_name, action]) => {
                let wrapped = RuntimeVal::BuiltinFn {
                    name: Name::of(&"Test.withSandbox"),
                    arity: 2,
                    args: fields![action.clone()],
                };
                Ok(Control::ApplyVal {
                    val: test_data(
                        "TestTree",
                        "SingleTest",
                        vec![
                            group_or_name.clone(),
                            RuntimeVal::String("pure".to_owned()),
                            wrapped,
                        ],
                    ),
                    tail,
                })
            }
            ("Test.testGroup", [group_name, children])
            | ("Test.Spec.describe", [group_name, children]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "Group",
                    vec![group_name.clone(), children.clone()],
                ),
                tail,
            }),
            ("Test.Spec.it", [test_name, body]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "SingleTest",
                    vec![
                        test_name.clone(),
                        RuntimeVal::String("pure".to_owned()),
                        body.clone(),
                    ],
                ),
                tail,
            }),
            ("Test.Spec.itHost", [test_name, body])
            | ("Test.withHostEffects", [test_name, body]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "SingleTest",
                    vec![
                        test_name.clone(),
                        RuntimeVal::String("host".to_owned()),
                        body.clone(),
                    ],
                ),
                tail,
            }),
            ("Test.Spec.before", [setup, tree_fn]) => Ok(Control::ApplyVal {
                val: test_data("TestTree", "Before", vec![setup.clone(), tree_fn.clone()]),
                tail,
            }),
            ("Test.Spec.around", [wrapper, body]) => Ok(Control::ApplyVal {
                val: test_data("TestTree", "Around", vec![wrapper.clone(), body.clone()]),
                tail,
            }),
            ("Test.withResource", [acq, rel, tree_fn]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "WithResource",
                    vec![acq.clone(), rel.clone(), tree_fn.clone()],
                ),
                tail,
            }),
            ("Test.after", [dep_type, pat, inner]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "After",
                    vec![dep_type.clone(), pat.clone(), inner.clone()],
                ),
                tail,
            }),
            ("Test.dependentTestGroup", [name, children]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "DependentGroup",
                    vec![name.clone(), children.clone()],
                ),
                tail,
            }),
            ("Test.inOrderTestGroup", [name, children]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "InOrderGroup",
                    vec![name.clone(), children.clone()],
                ),
                tail,
            }),
            ("Test.afterAwk", [dep_type, expr, inner]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "AfterAwk",
                    vec![dep_type.clone(), expr.clone(), inner.clone()],
                ),
                tail,
            }),
            ("Test.localOption", [key, val, inner]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "LocalOption",
                    vec![key.clone(), val.clone(), inner.clone()],
                ),
                tail,
            }),
            ("Test.withPolyProp", [pname, generator, prop_fn]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "Prop",
                    vec![
                        RuntimeVal::Nat(BigNat::from_u64(100)),
                        pname.clone(),
                        generator.clone(),
                        prop_fn.clone(),
                    ],
                ),
                tail,
            }),
            ("Test.Prop.constant", [x]) => Ok(Control::ApplyVal {
                val: test_data("Range", "Constant", vec![x.clone(), x.clone(), x.clone()]),
                tail,
            }),
            ("Test.Prop.constantFrom", [o, lo, hi]) => Ok(Control::ApplyVal {
                val: test_data(
                    "Range",
                    "ConstantFrom",
                    vec![o.clone(), lo.clone(), hi.clone()],
                ),
                tail,
            }),
            ("Test.Prop.linear", [lo, hi]) => Ok(Control::ApplyVal {
                val: test_data("Range", "Linear", vec![lo.clone(), lo.clone(), hi.clone()]),
                tail,
            }),
            ("Test.Prop.linearFrom", [o, lo, hi]) => Ok(Control::ApplyVal {
                val: test_data(
                    "Range",
                    "LinearFrom",
                    vec![o.clone(), lo.clone(), hi.clone()],
                ),
                tail,
            }),
            ("Test.Prop.uniform", [lo, hi]) => Ok(Control::ApplyVal {
                val: test_data("Range", "Uniform", vec![lo.clone(), lo.clone(), hi.clone()]),
                tail,
            }),
            ("Test.Prop.inclusive", [lo, hi]) => Ok(Control::ApplyVal {
                val: test_data(
                    "Range",
                    "Inclusive",
                    vec![RuntimeVal::Int(BigInt::from_i64(0)), lo.clone(), hi.clone()],
                ),
                tail,
            }),
            ("Test.Prop.withOrigin", [o, lo, hi]) => Ok(Control::ApplyVal {
                val: test_data(
                    "Range",
                    "WithOrigin",
                    vec![o.clone(), lo.clone(), hi.clone()],
                ),
                tail,
            }),
            ("Test.Prop.skewedBy", [skew, _o, lo, hi]) => Ok(Control::ApplyVal {
                val: test_data(
                    "Range",
                    "SkewedBy",
                    vec![skew.clone(), lo.clone(), hi.clone()],
                ),
                tail,
            }),
            ("Test.Prop.towards", [o, lo, hi]) => Ok(Control::ApplyVal {
                val: test_data("Range", "Towards", vec![o.clone(), lo.clone(), hi.clone()]),
                tail,
            }),
            ("Test.Prop.origin", [RuntimeVal::Data { fields, .. }]) if fields.len() == 3 => {
                Ok(Control::ApplyVal {
                    val: fields[0].clone(),
                    tail,
                })
            }
            ("Test.Prop.bounds", [RuntimeVal::Data { fields, .. }]) if fields.len() == 3 => {
                Ok(Control::ApplyVal {
                    val: RuntimeVal::Tuple(fields![fields[1].clone(), fields[2].clone()]),
                    tail,
                })
            }
            ("Test.Prop.int", [r]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Int", vec![r.clone()]),
                tail,
            }),
            ("Test.Prop.nat", [r]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Nat", vec![r.clone()]),
                tail,
            }),
            ("Test.Prop.bool", []) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Bool", Vec::new()),
                tail,
            }),
            ("Test.Prop.char", [lo, hi]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Char", vec![lo.clone(), hi.clone()]),
                tail,
            }),
            ("Test.Prop.string", [r, cg]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "String", vec![r.clone(), cg.clone()]),
                tail,
            }),
            ("Test.Prop.list", [r, g]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "List", vec![r.clone(), g.clone()]),
                tail,
            }),
            ("Test.Prop.maybe", [g]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Maybe", vec![g.clone()]),
                tail,
            }),
            ("Test.Prop.either", [ga, gb]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Either", vec![ga.clone(), gb.clone()]),
                tail,
            }),
            ("Test.Prop.tuple", [ga, gb]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Tuple", vec![ga.clone(), gb.clone()]),
                tail,
            }),
            ("Test.Prop.constantGen", [x]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Constant", vec![x.clone()]),
                tail,
            }),
            ("Test.Prop.element", [xs]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Element", vec![xs.clone()]),
                tail,
            }),
            ("Test.Prop.choose", [lo, hi]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Choose", vec![lo.clone(), hi.clone()]),
                tail,
            }),
            ("Test.Prop.mapGen", [f, g]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Map", vec![f.clone(), g.clone()]),
                tail,
            }),
            ("Test.Prop.bindGen", [g, f]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Bind", vec![g.clone(), f.clone()]),
                tail,
            }),
            ("Test.Prop.filterGen", [p, g]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Filter", vec![p.clone(), g.clone()]),
                tail,
            }),
            ("Test.Prop.branch", [c, t, f]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Branch", vec![c.clone(), t.clone(), f.clone()]),
                tail,
            }),
            ("Test.Prop.perturb", [k, g]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Perturb", vec![k.clone(), g.clone()]),
                tail,
            }),
            ("Test.Prop.bindIntegral", [g, f]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "BindIntegral", vec![g.clone(), f.clone()]),
                tail,
            }),
            ("Test.Prop.funGen", [cod]) => Ok(Control::ApplyVal {
                val: test_data("Gen", "Fun", vec![cod.clone()]),
                tail,
            }),
            ("Test.Prop.applyFun", [fun_val, arg]) => {
                if let RuntimeVal::Data {
                    ctor_name, fields, ..
                } = fun_val
                    && ctor_name == "Fun"
                    && fields.len() == 2
                    && let RuntimeVal::List(entries) = &fields[0]
                {
                    let mut out = fields[1].clone();
                    for entry in list_cell_to_vec(entries) {
                        if let RuntimeVal::Tuple(pair) = entry
                            && pair.len() == 2
                            && show_runtime_val(&pair[0]) == show_runtime_val(arg)
                        {
                            out = pair[1].clone();
                            break;
                        }
                    }
                    Ok(Control::ApplyVal { val: out, tail })
                } else {
                    Err(Self::err("E02101", "expected Fun value"))
                }
            }
            ("Test.Prop.prop", [pname, generator, prop_fn]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "Prop",
                    vec![
                        RuntimeVal::Nat(BigNat::from_u64(100)),
                        pname.clone(),
                        generator.clone(),
                        prop_fn.clone(),
                    ],
                ),
                tail,
            }),
            ("Test.Prop.propN", [count, pname, generator, prop_fn]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "Prop",
                    vec![
                        count.clone(),
                        pname.clone(),
                        generator.clone(),
                        prop_fn.clone(),
                    ],
                ),
                tail,
            }),
            ("Test.Prop.forAll", [generator, prop_fn]) => {
                let sample = self.sample_runtime_gen(generator, 50)?;
                let res = self.eval_demanded_subcall(prop_fn.clone(), vec![sample])?;
                Ok(Control::ApplyVal { val: res, tail })
            }
            ("Test.Prop.Exhaustive.tiersBool", []) => Ok(Control::ApplyVal {
                val: vec_to_list_val(vec![vec_to_list_val(vec![
                    RuntimeVal::Bool(false),
                    RuntimeVal::Bool(true),
                ])]),
                tail,
            }),
            ("Test.Prop.Exhaustive.tiersNat", []) => {
                let tiers: Vec<RuntimeVal> = (0u64..16)
                    .map(|n| vec_to_list_val(vec![RuntimeVal::Nat(BigNat::from_u64(n))]))
                    .collect();
                Ok(Control::ApplyVal {
                    val: vec_to_list_val(tiers),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.tiersInt", []) => {
                let mut tiers = vec![vec_to_list_val(vec![RuntimeVal::Int(BigInt::from_i64(0))])];
                for n in 1i64..16 {
                    tiers.push(vec_to_list_val(vec![
                        RuntimeVal::Int(BigInt::from_i64(n)),
                        RuntimeVal::Int(BigInt::from_i64(-n)),
                    ]));
                }
                Ok(Control::ApplyVal {
                    val: vec_to_list_val(tiers),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.tiersList", [RuntimeVal::List(cell)]) => {
                let elem_tiers = unpack_tiers(&RuntimeVal::List(Rc::clone(cell)))?;
                let mut out: Vec<Vec<RuntimeVal>> = vec![vec![vec_to_list_val(Vec::new())]];
                for size in 1..=6 {
                    let mut tier = Vec::new();
                    for head_sz in 0..size {
                        let tail_sz = size - 1 - head_sz;
                        if let (Some(hs), Some(ts)) = (elem_tiers.get(head_sz), out.get(tail_sz)) {
                            for h in hs {
                                for t in ts {
                                    let mut items = match t {
                                        RuntimeVal::List(tc) => list_cell_to_vec(tc),
                                        _ => Vec::new(),
                                    };
                                    items.insert(0, h.clone());
                                    tier.push(vec_to_list_val(items));
                                }
                            }
                        }
                    }
                    out.push(tier);
                }
                Ok(Control::ApplyVal {
                    val: pack_tiers(out),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.tiersPair", [ta_v, tb_v]) => {
                let ta = unpack_tiers(ta_v)?;
                let tb = unpack_tiers(tb_v)?;
                let max_sum = ta.len().saturating_add(tb.len());
                let mut out = Vec::with_capacity(max_sum);
                for total in 0..max_sum {
                    let mut tier = Vec::new();
                    for i in 0..=total {
                        let j = total - i;
                        if let (Some(as_t), Some(bs_t)) = (ta.get(i), tb.get(j)) {
                            for a in as_t {
                                for b in bs_t {
                                    tier.push(RuntimeVal::Tuple(fields![a.clone(), b.clone()]));
                                }
                            }
                        }
                    }
                    out.push(tier);
                }
                Ok(Control::ApplyVal {
                    val: pack_tiers(out),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.cons0", [x]) => Ok(Control::ApplyVal {
                val: pack_tiers(vec![vec![x.clone()]]),
                tail,
            }),
            ("Test.Prop.Exhaustive.cons1", [f, ta_v]) => {
                let ta = unpack_tiers(ta_v)?;
                let mut out = vec![Vec::new()];
                for tier in ta {
                    let mut mapped = Vec::with_capacity(tier.len());
                    for item in tier {
                        mapped.push(self.eval_pure_subcall(f.clone(), vec![item])?);
                    }
                    out.push(mapped);
                }
                Ok(Control::ApplyVal {
                    val: pack_tiers(out),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.cons2", [f, ta_v, tb_v]) => {
                let ta = unpack_tiers(ta_v)?;
                let tb = unpack_tiers(tb_v)?;
                let mut out = vec![Vec::new()];
                let max_sum = ta.len().saturating_add(tb.len());
                for total in 0..max_sum {
                    let mut tier = Vec::new();
                    for i in 0..=total {
                        let j = total - i;
                        if let (Some(as_t), Some(bs_t)) = (ta.get(i), tb.get(j)) {
                            for a in as_t {
                                for b in bs_t {
                                    tier.push(self.eval_pure_subcall(
                                        f.clone(),
                                        vec![a.clone(), b.clone()],
                                    )?);
                                }
                            }
                        }
                    }
                    if !tier.is_empty() || total + 1 < max_sum {
                        out.push(tier);
                    }
                }
                Ok(Control::ApplyVal {
                    val: pack_tiers(out),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.delay", [ts_v]) => {
                let mut ts = unpack_tiers(ts_v)?;
                ts.insert(0, Vec::new());
                Ok(Control::ApplyVal {
                    val: pack_tiers(ts),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.concatTiers", [ta_v, tb_v]) => {
                let ta = unpack_tiers(ta_v)?;
                let tb = unpack_tiers(tb_v)?;
                let max_len = ta.len().max(tb.len());
                let mut out = Vec::with_capacity(max_len);
                for i in 0..max_len {
                    let mut tier = Vec::new();
                    if let Some(xs) = ta.get(i) {
                        tier.extend(xs.iter().cloned());
                    }
                    if let Some(ys) = tb.get(i) {
                        tier.extend(ys.iter().cloned());
                    }
                    out.push(tier);
                }
                Ok(Control::ApplyVal {
                    val: pack_tiers(out),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.holds", [depth_v, tiers_v, pred]) => {
                let depth = runtime_to_u64(depth_v)? as usize;
                let tiers = unpack_tiers(tiers_v)?;
                let found = self.find_exhaustive_counterexample(depth, &tiers, pred)?;
                Ok(Control::ApplyVal {
                    val: RuntimeVal::Bool(found.is_none()),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.fails", [depth_v, tiers_v, pred]) => {
                let depth = runtime_to_u64(depth_v)? as usize;
                let tiers = unpack_tiers(tiers_v)?;
                let found = self.find_exhaustive_counterexample(depth, &tiers, pred)?;
                Ok(Control::ApplyVal {
                    val: RuntimeVal::Bool(found.is_some()),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.counterExample", [depth_v, tiers_v, pred]) => {
                let depth = runtime_to_u64(depth_v)? as usize;
                let tiers = unpack_tiers(tiers_v)?;
                let found = self.find_exhaustive_counterexample(depth, &tiers, pred)?;
                Ok(Control::ApplyVal {
                    val: match found {
                        Some(v) => make_just(RuntimeVal::String(show_runtime_val(&v))),
                        None => make_nothing(),
                    },
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.exhaustive", [ename, tiers_v, prop_fn]) => {
                Ok(Control::ApplyVal {
                    val: test_data(
                        "TestTree",
                        "Exhaustive",
                        vec![
                            RuntimeVal::Nat(BigNat::from_u64(5)),
                            ename.clone(),
                            tiers_v.clone(),
                            prop_fn.clone(),
                        ],
                    ),
                    tail,
                })
            }
            ("Test.Prop.Exhaustive.exhaustiveDepth", [depth, ename, tiers_v, prop_fn]) => {
                Ok(Control::ApplyVal {
                    val: test_data(
                        "TestTree",
                        "Exhaustive",
                        vec![
                            depth.clone(),
                            ename.clone(),
                            tiers_v.clone(),
                            prop_fn.clone(),
                        ],
                    ),
                    tail,
                })
            }
            ("Test.Prop.StateMachine.command", [cname, req, generator, upd, exec]) => {
                Ok(Control::ApplyVal {
                    val: test_data(
                        "StateCommand",
                        "StateCommand",
                        vec![
                            cname.clone(),
                            req.clone(),
                            generator.clone(),
                            upd.clone(),
                            exec.clone(),
                        ],
                    ),
                    tail,
                })
            }
            ("Test.Prop.StateMachine.sequential", [sname, init, cmds]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "StateMachine",
                    vec![
                        RuntimeVal::Bool(false),
                        sname.clone(),
                        init.clone(),
                        cmds.clone(),
                    ],
                ),
                tail,
            }),
            ("Test.Prop.StateMachine.parallel", [sname, init, cmds]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "StateMachine",
                    vec![
                        RuntimeVal::Bool(true),
                        sname.clone(),
                        init.clone(),
                        cmds.clone(),
                    ],
                ),
                tail,
            }),
            ("Test.Golden.goldenVsFile", [gname, ref_p, out_p, action]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "GoldenFile",
                    vec![gname.clone(), ref_p.clone(), out_p.clone(), action.clone()],
                ),
                tail,
            }),
            ("Test.Golden.goldenVsString", [gname, ref_p, action]) => Ok(Control::ApplyVal {
                val: test_data(
                    "TestTree",
                    "GoldenString",
                    vec![gname.clone(), ref_p.clone(), action.clone()],
                ),
                tail,
            }),
            ("Test.Golden.goldenVsStringDiff", [gname, ref_p, diff_fn, action]) => {
                Ok(Control::ApplyVal {
                    val: test_data(
                        "TestTree",
                        "GoldenStringDiff",
                        vec![
                            gname.clone(),
                            ref_p.clone(),
                            diff_fn.clone(),
                            action.clone(),
                        ],
                    ),
                    tail,
                })
            }
            ("Test.Doc.doctestFile", [path]) => Ok(Control::ApplyVal {
                val: test_data("TestTree", "DocFile", vec![path.clone()]),
                tail,
            }),
            _ => Err(Self::err(
                "E02101",
                format!("invalid Test builtin call `{name}`"),
            )),
        }
    }

    fn find_exhaustive_counterexample(
        &mut self,
        depth: usize,
        tiers: &[Vec<RuntimeVal>],
        pred: &RuntimeVal,
    ) -> EvalRes<Option<RuntimeVal>> {
        for tier in tiers.iter().take(depth.saturating_add(1)) {
            for item in tier {
                let res = self.eval_demanded_subcall(pred.clone(), vec![item.clone()])?;
                if matches!(res, RuntimeVal::Bool(false)) {
                    return Ok(Some(item.clone()));
                }
            }
        }
        Ok(None)
    }

    fn sample_runtime_gen(&mut self, generator: &RuntimeVal, size: usize) -> EvalRes<RuntimeVal> {
        let RuntimeVal::Data {
            ctor_name, fields, ..
        } = generator
        else {
            return Err(Self::err("E02101", "expected Gen value"));
        };
        match (ctor_name.as_str(), fields.as_slice()) {
            (
                "Int",
                [
                    RuntimeVal::Data {
                        ctor_name: rk,
                        fields: rf,
                        ..
                    },
                ],
            ) if rf.len() == 3 => {
                let o = runtime_to_i64(&rf[0])?;
                let lo = runtime_to_i64(&rf[1])?;
                let hi = runtime_to_i64(&rf[2])?;
                let range = match rk.as_str() {
                    "Constant" => crate::testing::prop::Range::constant(o),
                    "ConstantFrom" => crate::testing::prop::Range::constant_from(o, lo, hi),
                    "Linear" => crate::testing::prop::Range::linear(lo, hi),
                    _ => crate::testing::prop::Range::linear_from(o, lo, hi),
                };
                let (blo, bhi) = range.bounds(size);
                Ok(RuntimeVal::Int(BigInt::from_i64(
                    self.rng.next_int(blo, bhi),
                )))
            }
            (
                "Nat",
                [
                    RuntimeVal::Data {
                        ctor_name: rk,
                        fields: rf,
                        ..
                    },
                ],
            ) if rf.len() == 3 => {
                let o = runtime_to_i64(&rf[0])?;
                let lo = runtime_to_i64(&rf[1])?;
                let hi = runtime_to_i64(&rf[2])?;
                let range = match rk.as_str() {
                    "Constant" => crate::testing::prop::Range::constant(o),
                    "ConstantFrom" => crate::testing::prop::Range::constant_from(o, lo, hi),
                    "Linear" => crate::testing::prop::Range::linear(lo, hi),
                    _ => crate::testing::prop::Range::linear_from(o, lo, hi),
                };
                let (blo, bhi) = range.bounds(size);
                let val = self.rng.next_int(blo.max(0), bhi.max(0)).max(0) as u64;
                Ok(RuntimeVal::Nat(BigNat::from_u64(val)))
            }
            ("Bool", []) => Ok(RuntimeVal::Bool(self.rng.next_bool())),
            ("Choose", [lo_v, hi_v]) => {
                let lo = runtime_to_i64(lo_v)?;
                let hi = runtime_to_i64(hi_v)?;
                Ok(RuntimeVal::Int(BigInt::from_i64(self.rng.next_int(lo, hi))))
            }
            ("Constant", [x]) => Ok(x.clone()),
            ("Map", [f, inner]) => {
                let v = self.sample_runtime_gen(inner, size)?;
                self.eval_pure_subcall(f.clone(), vec![v])
            }
            ("Bind", [inner, f]) => {
                let v = self.sample_runtime_gen(inner, size)?;
                let next_gen = self.eval_demanded_subcall(f.clone(), vec![v])?;
                self.sample_runtime_gen(&next_gen, size)
            }
            ("Filter", [p, inner]) => {
                for _ in 0..256 {
                    let v = self.sample_runtime_gen(inner, size)?;
                    if matches!(
                        self.eval_demanded_subcall(p.clone(), vec![v.clone()])?,
                        RuntimeVal::Bool(true)
                    ) {
                        return Ok(v);
                    }
                }
                self.sample_runtime_gen(inner, size)
            }
            _ => Err(Self::err("E02101", "unsupported Gen combinator")),
        }
    }
}

fn unpack_tiers(val: &RuntimeVal) -> EvalRes<Vec<Vec<RuntimeVal>>> {
    let RuntimeVal::List(outer) = val else {
        return Err(Machine::err("E02101", "expected List (List a) tiers"));
    };
    let rows = list_cell_to_vec(outer);
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let RuntimeVal::List(inner) = row else {
            return Err(Machine::err("E02101", "expected List a inside tiers"));
        };
        out.push(list_cell_to_vec(&inner));
    }
    Ok(out)
}

fn pack_tiers(tiers: Vec<Vec<RuntimeVal>>) -> RuntimeVal {
    vec_to_list_val(tiers.into_iter().map(vec_to_list_val).collect())
}

/// The frames and cells of one freeze (Emet ADR 0166). Values inside the table
/// refer to it by index only, so that it never owns itself.
struct FrozenArena(OnceLock<FrozenSlots>);

struct FrozenSlots {
    frames: Vec<FrozenFrame>,
    cells: Vec<FrozenCell>,
}

struct FrozenFrame {
    /// The module whose names the frame sees outside its layers.
    module: Option<String>,
    layer: FrozenLayer,
    parent: Option<usize>,
}

/// A value that can lead back to itself.
enum FrozenCell {
    /// An evaluated `lazy` value.
    Lazy(FrozenVal),
    Ref(FrozenVal),
    Array {
        lo: FrozenVal,
        hi: FrozenVal,
        elems: Vec<FrozenVal>,
    },
}

/// A frame or a cell that a freeze shares (Emet ADR 0166).
#[derive(Clone)]
pub struct FrozenRef {
    /// `None` inside the table itself.
    arena: Option<Arc<FrozenArena>>,
    index: usize,
}

/// Shows the index only, because the contents can lead back here.
impl std::fmt::Debug for FrozenRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FrozenRef({})", self.index)
    }
}

#[cfg(test)]
impl FrozenRef {
    /// The layers of the frame, from the inside.
    fn layers(&self) -> Vec<&FrozenLayer> {
        let slots = self.arena.as_ref().unwrap().0.get().unwrap();
        std::iter::successors(Some(self.index), |i| slots.frames[*i].parent)
            .map(|i| &slots.frames[i].layer)
            .collect()
    }
}

/// A part of a [`FrozenVal::LazyList`].
#[derive(Debug, Clone)]
pub enum FrozenPiece {
    Item(FrozenVal),
    /// The rest of the list, an evaluated `lazy` value.
    Tail(FrozenRef),
}

/// Elements and their frozen form.
type FrozenFields = (Fields, Arc<Vec<FrozenVal>>);

/// The state of one [`freeze_runtime_val`] conversion.
#[derive(Default)]
struct Freezer {
    /// The table for values outside it, or `None` while it is filled.
    arena: Option<Arc<FrozenArena>>,
    /// Whether only the evaluator reads the value, because it is reached
    /// through a function, a mutable cell or a container. Evaluated `lazy`
    /// values become cells there.
    hidden: bool,
    /// The indexes by the address of the originals, which `frames` and `cells`
    /// keep.
    frame_index: HashMap<usize, usize>,
    cell_index: HashMap<usize, usize>,
    /// Each frame with its module and the index of its parent.
    frames: Vec<(Env, Option<String>, Option<usize>)>,
    cells: Vec<RuntimeVal>,
    /// The frozen elements by the address of the originals and `hidden`. The
    /// originals are kept, so that no other elements get their address.
    shared: HashMap<(usize, bool), FrozenFields>,
}

impl Freezer {
    fn slot(&self, index: usize) -> FrozenRef {
        FrozenRef {
            arena: self.arena.clone(),
            index,
        }
    }

    /// The cell of `val`. Its contents are frozen later.
    fn cell(&mut self, key: usize, val: RuntimeVal) -> FrozenRef {
        let next = self.cells.len();
        let index = *self.cell_index.entry(key).or_insert(next);
        if index == next {
            self.cells.push(val);
        }
        self.slot(index)
    }

    /// Freezes shared elements once (Emet ADR 0165).
    fn fields(&mut self, xs: &Fields) -> Arc<Vec<FrozenVal>> {
        let Some(rc) = &xs.0 else {
            return Arc::default();
        };
        let key = (Rc::as_ptr(rc) as usize, self.hidden);
        if let Some((_, frozen)) = self.shared.get(&key) {
            return Arc::clone(frozen);
        }
        let frozen: Vec<_> = xs.iter().map(|x| freeze_val(x, self)).collect();
        let frozen = Arc::new(frozen);
        self.shared.insert(key, (xs.clone(), Arc::clone(&frozen)));
        frozen
    }

    /// Runs `freeze` for values that only the evaluator reads.
    fn hidden<T>(&mut self, freeze: impl FnOnce(&mut Self) -> T) -> T {
        let hidden = std::mem::replace(&mut self.hidden, true);
        let res = freeze(self);
        self.hidden = hidden;
        res
    }

    fn hidden_vals<'v>(
        &mut self,
        vals: impl IntoIterator<Item = &'v RuntimeVal>,
    ) -> Vec<FrozenVal> {
        self.hidden(|f| vals.into_iter().map(|x| freeze_val(x, f)).collect())
    }

    /// Freezes the contents of the frames and cells found so far, and of those
    /// that they lead to.
    fn fill(mut self) -> FrozenSlots {
        // The values outside the table own it, so the table must not share them.
        self.shared.clear();
        self.arena = None;
        self.hidden = true;
        let mut slots = FrozenSlots {
            frames: Vec::new(),
            cells: Vec::new(),
        };
        loop {
            if let Some((env, module, parent)) = self.frames.get(slots.frames.len()).cloned() {
                let layer = freeze_layer(&env, &mut self);
                slots.frames.push(FrozenFrame {
                    module,
                    layer,
                    parent,
                });
            } else if let Some(cell) = self.cells.get(slots.cells.len()).cloned() {
                slots.cells.push(freeze_cell(&cell, &mut self));
            } else {
                return slots;
            }
        }
    }
}

fn thunk_key(thunk: &ResolvedThunk) -> usize {
    match thunk {
        ResolvedThunk::Lazy(cell) => Arc::as_ptr(cell) as usize,
        ResolvedThunk::Local { cell, .. } => Arc::as_ptr(cell) as usize,
    }
}

fn freeze_runtime_val(val: &RuntimeVal) -> FrozenVal {
    let arena = Arc::new(FrozenArena(OnceLock::new()));
    let mut freezer = Freezer {
        arena: Some(Arc::clone(&arena)),
        ..Freezer::default()
    };
    let frozen = freeze_val(val, &mut freezer);
    let filled = arena.0.set(freezer.fill());
    debug_assert!(filled.is_ok());
    frozen
}

/// A value to put into a restored cell once every frame exists.
enum Fill<'a> {
    Local(MemoCell<EvalWhereThunkSpec>, &'a FrozenVal),
    Lazy(MemoCell<LazySpec>, &'a FrozenVal),
    Module(
        Rc<RefCell<BTreeMap<String, RuntimeVal>>>,
        &'a str,
        &'a FrozenVal,
    ),
    Ref(Rc<RefCell<RuntimeVal>>, &'a FrozenVal),
    Array {
        cell: Rc<RefCell<MutArrayData>>,
        lo: &'a FrozenVal,
        hi: &'a FrozenVal,
        elems: &'a [FrozenVal],
    },
}

/// A restored environment, and the names that its layers bind.
type ThawedEnv = (Env, Rc<BTreeSet<String>>);

/// The state of one [`thaw_frozen_val`] conversion.
struct Thawer<'a, 'r> {
    program: &'a Program,
    /// The table that holds the value being restored.
    arena: Option<&'a FrozenArena>,
    /// The thawed elements by the address of the frozen ones.
    shared: HashMap<usize, Fields>,
    /// The restored frames and cells by the address of the table and the index.
    envs: HashMap<(usize, usize), ThawedEnv>,
    cells: HashMap<(usize, usize), RuntimeVal>,
    fills: Vec<(&'a FrozenArena, Fill<'a>)>,
    restored: &'r mut Restored,
}

impl<'a> Thawer<'a, '_> {
    /// Thaws shared elements once (Emet ADR 0165).
    fn fields(&mut self, xs: &'a Arc<Vec<FrozenVal>>) -> Fields {
        let key = Arc::as_ptr(xs) as usize;
        if let Some(thawed) = self.shared.get(&key) {
            return thawed.clone();
        }
        let thawed: Fields = xs.iter().map(|x| thaw_val(x, self)).collect();
        self.shared.insert(key, thawed.clone());
        thawed
    }

    fn table(&self, at: &'a FrozenRef) -> (&'a FrozenArena, &'a FrozenSlots) {
        let arena = at.arena.as_deref().or(self.arena).expect("a table");
        (arena, arena.0.get().expect("a filled table"))
    }

    fn cell(&mut self, at: &'a FrozenRef) -> RuntimeVal {
        let (arena, slots) = self.table(at);
        let key = (std::ptr::from_ref(arena) as usize, at.index);
        if let Some(thawed) = self.cells.get(&key) {
            return thawed.clone();
        }
        let (thawed, fill) = match &slots.cells[at.index] {
            FrozenCell::Lazy(val) => {
                let cell = MemoCellInner::new_cell(ThunkState::Done(RuntimeVal::Unit));
                self.restored.lazy.push(Arc::clone(&cell));
                (
                    RuntimeVal::Thunk(ResolvedThunk::Lazy(Arc::clone(&cell))),
                    Fill::Lazy(cell, val),
                )
            }
            FrozenCell::Ref(val) => {
                let cell = Rc::new(RefCell::new(RuntimeVal::Unit));
                self.restored.refs.push(Rc::clone(&cell));
                (
                    RuntimeVal::MutRefVal(Rc::clone(&cell)),
                    Fill::Ref(cell, val),
                )
            }
            FrozenCell::Array { lo, hi, elems } => {
                let cell = Rc::new(RefCell::new(empty_mut_array()));
                self.restored.arrays.push(Rc::clone(&cell));
                (
                    RuntimeVal::MutArrayVal(Rc::clone(&cell)),
                    Fill::Array {
                        cell,
                        lo,
                        hi,
                        elems,
                    },
                )
            }
        };
        self.fills.push((arena, fill));
        self.cells.insert(key, thawed.clone());
        thawed
    }

    /// Restores a frame and its parents once.
    fn env(&mut self, at: &'a FrozenRef) -> ThawedEnv {
        let (arena, slots) = self.table(at);
        let id = std::ptr::from_ref(arena) as usize;
        let mut missing = Vec::new();
        let mut next = Some(at.index);
        let mut found = None;
        while let Some(index) = next {
            if let Some(env) = self.envs.get(&(id, index)) {
                found = Some(env.clone());
                break;
            }
            missing.push(index);
            next = slots.frames[index].parent;
        }
        let program = self.program;
        let module = slots.frames[at.index].module.as_deref();
        let (mut env, mut names) = found.unwrap_or_else(|| {
            let env = program.scope_env(module);
            (env.unwrap_or_else(|| program.top_env()), Rc::default())
        });
        let outer = self.arena.replace(arena);
        for index in missing.into_iter().rev() {
            let layer = &slots.frames[index].layer;
            env = self.frame(arena, layer, module, env, Rc::make_mut(&mut names));
            self.envs
                .insert((id, index), (env.clone(), Rc::clone(&names)));
        }
        self.arena = outer;
        (env, names)
    }

    /// Restores one frame inside `parent`, and adds its names to `names`.
    fn frame(
        &mut self,
        arena: &'a FrozenArena,
        layer: &'a FrozenLayer,
        module: Option<&str>,
        parent: Env,
        names: &mut BTreeSet<String>,
    ) -> Env {
        match layer {
            FrozenLayer::Module(layer) => {
                let map = Rc::new(RefCell::new(BTreeMap::new()));
                self.restored.modules.push(Rc::clone(&map));
                for (name, val) in layer {
                    names.insert(name.clone());
                    self.fills
                        .push((arena, Fill::Module(Rc::clone(&map), name, val)));
                }
                Env::module_where_frame(map, Some(parent))
            }
            // A way from an argument back to its frame leads through a cell or
            // a frame that is filled later, so this ends.
            FrozenLayer::Bindings(layer) => {
                names.extend(layer.keys().cloned());
                let bindings = layer
                    .iter()
                    .map(|(name, val)| (name.clone(), thaw_val(val, self)))
                    .collect();
                Env::scope(bindings, Some(parent))
            }
            FrozenLayer::Local(layer) => {
                names.extend(layer.iter().map(|(name, _)| name.clone()));
                let ctx = LowerCtx::for_module(self.program, module);
                let mut bindings = BTreeMap::new();
                for (name, local) in layer {
                    let binding = thaw_local_binding(name, local, names, &ctx);
                    if let LocalBinding::Delayed(cell) = &binding {
                        self.restored.locals.push(Arc::clone(cell));
                        if let FrozenLocal::Value(val) = local {
                            self.fills.push((arena, Fill::Local(Arc::clone(cell), val)));
                        }
                    }
                    bindings.insert(name.clone(), binding);
                }
                let env = Env::local_frame(bindings, parent);
                #[cfg(test)]
                where_lifetime_tests::record_local_frame(&env);
                env
            }
        }
    }

    fn fill(&mut self) {
        while let Some((arena, fill)) = self.fills.pop() {
            self.arena = Some(arena);
            match fill {
                Fill::Local(cell, val) => cell.complete(thaw_val(val, self)),
                Fill::Lazy(cell, val) => cell.complete(thaw_val(val, self)),
                Fill::Module(map, name, val) => {
                    let val = thaw_val(val, self);
                    map.borrow_mut().insert(name.to_owned(), val);
                }
                Fill::Ref(cell, val) => {
                    let val = thaw_val(val, self);
                    cell.replace(val);
                }
                Fill::Array {
                    cell,
                    lo,
                    hi,
                    elems,
                } => {
                    let data = MutArrayData {
                        lo: thaw_val(lo, self),
                        hi: thaw_val(hi, self),
                        elems: elems.iter().map(|x| thaw_val(x, self)).collect(),
                    };
                    cell.replace(data);
                }
            }
        }
    }
}

const fn empty_mut_array() -> MutArrayData {
    MutArrayData {
        lo: RuntimeVal::Unit,
        hi: RuntimeVal::Unit,
        elems: Vec::new(),
    }
}

/// The cells and frames that a thaw made. Dropping it empties them, because a
/// frame with a function of its own would never be freed (Emet ADR 0166).
#[derive(Default)]
struct Restored {
    locals: Vec<MemoCell<EvalWhereThunkSpec>>,
    lazy: Vec<MemoCell<LazySpec>>,
    modules: Vec<Rc<RefCell<BTreeMap<String, RuntimeVal>>>>,
    refs: Vec<Rc<RefCell<RuntimeVal>>>,
    arrays: Vec<Rc<RefCell<MutArrayData>>>,
}

impl Drop for Restored {
    fn drop(&mut self) {
        for cell in &self.locals {
            cell.complete(RuntimeVal::Unit);
        }
        for cell in &self.lazy {
            cell.complete(RuntimeVal::Unit);
        }
        for map in &self.modules {
            drop(map.take());
        }
        for cell in &self.refs {
            drop(cell.replace(RuntimeVal::Unit));
        }
        for cell in &self.arrays {
            drop(cell.replace(empty_mut_array()));
        }
    }
}

/// Restores a value. Its cells and frames are empty after `restored` is dropped.
fn thaw_frozen_val(val: &FrozenVal, program: &Program, restored: &mut Restored) -> RuntimeVal {
    let mut thawer = Thawer {
        program,
        arena: None,
        shared: HashMap::new(),
        envs: HashMap::new(),
        cells: HashMap::new(),
        fills: Vec::new(),
        restored,
    };
    let thawed = thaw_val(val, &mut thawer);
    thawer.fill();
    thawed
}

/// Thread-safe frozen runtime value preserving closures, partial applications,
/// and `where` scopes across worker threads (ADR 0008).
#[derive(Debug, Clone)]
pub enum FrozenVal {
    Unit,
    Bool(bool),
    Nat(BigNat),
    Int(BigInt),
    Rat(BigRat),
    Floating(Floating),
    Char(char),
    String(String),
    Symbol(String),
    HostOpaque {
        type_tag: String,
        handle: u64,
    },
    Tuple(Arc<Vec<FrozenVal>>),
    List(Vec<FrozenVal>),
    Bytes(ByteSlice),
    ByteString(ByteSlice),
    Text(TextSlice),
    MapEntries(Vec<(FrozenVal, FrozenVal)>),
    SetItems(Vec<FrozenVal>),
    IntMapEntries(Vec<(i64, FrozenVal)>),
    IntSetItems(Vec<i64>),
    SeqItems(Vec<FrozenVal>),
    GraphVal(crate::containers::GraphData),
    ArrayVal {
        lo: Box<FrozenVal>,
        hi: Box<FrozenVal>,
        elems: Vec<FrozenVal>,
    },
    DenseArrayVal(Vec<FrozenVal>),
    /// A list with evaluated `lazy` tails, where only the evaluator reads it.
    LazyList(Vec<FrozenPiece>),
    /// A mutable reference or array, or an evaluated `lazy` value where only the
    /// evaluator reads it.
    Cell(FrozenRef),
    Data {
        type_name: String,
        ctor_name: String,
        type_module: Option<String>,
        fields: Arc<Vec<FrozenVal>>,
        field_names: Option<Vec<String>>,
    },
    PartialFn {
        name: String,
        arity: usize,
        lazy_params: Vec<bool>,
        equations: Vec<FunEq>,
        /// The module whose names the equations use.
        module: Option<String>,
        /// The captured environment. Functions frozen together share its frames
        /// (Emet ADR 0166).
        env: Option<FrozenRef>,
        args: Arc<Vec<FrozenVal>>,
    },
    PartialCtor {
        type_name: String,
        ctor_name: String,
        type_module: Option<String>,
        arity: usize,
        field_names: Option<Vec<String>>,
        args: Arc<Vec<FrozenVal>>,
    },
    PartialClassMethod {
        name: String,
        arity: usize,
        args: Arc<Vec<FrozenVal>>,
    },
    BuiltinFn {
        name: String,
        arity: usize,
        args: Arc<Vec<FrozenVal>>,
    },
}

/// One layer of the environment a frozen function captured.
#[derive(Debug, Clone)]
pub enum FrozenLayer {
    /// A scope of arguments or pattern bindings.
    Bindings(BTreeMap<String, FrozenVal>),
    /// A module `where` layer without its functions, which the scope of the
    /// module has.
    Module(BTreeMap<String, FrozenVal>),
    /// A local `where` layer. Restoring it builds one local frame again
    /// (Emet ADR 0082).
    Local(Vec<(String, FrozenLocal)>),
}

/// One binding of a frozen local `where` layer (Emet ADR 0082).
#[derive(Debug, Clone)]
pub enum FrozenLocal {
    /// An evaluated binding, or `Unit` for one whose evaluation is still
    /// running.
    Value(FrozenVal),
    /// A local function, restored with the names of its layer and the outer
    /// layers as local names.
    Function {
        arity: usize,
        lazy_params: Vec<bool>,
        equations: Vec<FunEq>,
        return_type: Option<TypeExpr>,
    },
    /// An unevaluated binding, evaluated at most once after restoring.
    Deferred {
        expr: Spanned<Expr>,
        type_hint: Option<TypeExpr>,
    },
}

/// Renders a [`FrozenVal`] using Emet's canonical `show` representation.
#[must_use]
pub fn show_frozen_val(val: &FrozenVal) -> String {
    let mut restored = Restored::default();
    let program = Program::from_module(&Module::default());
    let rt = thaw_frozen_val(val, &program, &mut restored);
    show_runtime_val(&rt)
}

/// The same as [`show_value`] for a running program, which counts the digits of large numbers.
pub(crate) fn show_value_metered(
    val: &Value,
    meter: &mut impl WorkMeter,
) -> Result<String, NumericError> {
    show_metered(&value_to_runtime(val.clone()), meter)
}

/// Renders a [`Value`] using Emet's canonical `show` representation.
#[must_use]
pub fn show_value(val: &Value) -> String {
    show_runtime_val(&value_to_runtime(val.clone()))
}

#[derive(Default)]
pub(crate) struct TestTreeSites {
    pub(crate) registration: Option<ByteRange>,
    pub(crate) children: Vec<Self>,
}

impl TestTreeSites {
    fn from_value(value: &RuntimeVal) -> Self {
        let RuntimeVal::Data {
            type_name,
            ctor_name,
            fields,
            test_registration,
            ..
        } = value
        else {
            return Self::default();
        };
        if type_name != "TestTree" {
            return Self::default();
        }
        let children = match (ctor_name.as_str(), fields.as_slice()) {
            ("Group", [_, RuntimeVal::List(children)]) => list_cell_to_vec(children)
                .iter()
                .map(Self::from_value)
                .collect(),
            ("After", [_, _, leaf]) => vec![Self::from_value(leaf)],
            _ => Vec::new(),
        };
        Self {
            registration: test_registration.as_deref().copied(),
            children,
        }
    }
}

fn freeze_test_tree(value: &RuntimeVal) -> (FrozenVal, TestTreeSites) {
    (freeze_runtime_val(value), TestTreeSites::from_value(value))
}

/// Evaluates top-level binding `fn_name` in `module` to a [`FrozenVal`]
/// preserving closures and `TestTree` payloads.
#[allow(clippy::result_large_err)]
pub fn eval_module_binding_frozen(
    module: &Module,
    fn_name: &str,
    config: &EvalConfig,
) -> Result<FrozenVal, Diagnostic> {
    eval_module_binding(module, fn_name, config, freeze_runtime_val).map(|(v, _)| v)
}

#[allow(clippy::result_large_err)]
fn eval_module_binding<R>(
    module: &Module,
    fn_name: &str,
    config: &EvalConfig,
    freeze: impl FnOnce(&RuntimeVal) -> R,
) -> Result<(R, EvalStats), Diagnostic> {
    eval_program_binding(&Program::from_module(module), fn_name, config, freeze)
}

#[allow(clippy::result_large_err)]
fn eval_program_binding<R>(
    program: &Program,
    fn_name: &str,
    config: &EvalConfig,
    freeze: impl FnOnce(&RuntimeVal) -> R,
) -> Result<(R, EvalStats), Diagnostic> {
    let Some(fn_def) = program.functions.get(fn_name).cloned() else {
        return Err(Diagnostic::error(
            DiagnosticCode::from_static("E02102"),
            Span::new("<eval>", 1, 1, ByteRange::new(0, 0)),
            format!("undefined binding `{fn_name}`"),
        ));
    };
    let mut machine = Machine::new(program, config, None);
    let res = machine
        .run_function_raw(fn_def, Vec::new())
        .map_err(|b| *b)?;
    machine.finalize_profiler();
    Ok((freeze(&res), machine.run_stats()))
}

/// Invokes a [`FrozenVal`] callable against `module` with `args` under `host`.
#[allow(clippy::result_large_err)]
pub fn invoke_frozen_callable(
    module: &Module,
    callee: &FrozenVal,
    args: Vec<FrozenVal>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<(FrozenVal, EvalStats), Diagnostic> {
    invoke_frozen_callable_with(
        &Program::from_module(module),
        callee,
        args,
        config,
        host,
        freeze_runtime_val,
    )
}

#[allow(clippy::result_large_err)]
fn invoke_frozen_callable_with<R>(
    program: &Program,
    callee: &FrozenVal,
    args: Vec<FrozenVal>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
    freeze: impl FnOnce(&RuntimeVal) -> R,
) -> Result<(R, EvalStats), Diagnostic> {
    let mut machine = Machine::new(program, config, host);
    let mut restored = Restored::default();
    let rt_callee = thaw_frozen_val(callee, program, &mut restored);
    let rt_args = args
        .iter()
        .map(|arg| thaw_frozen_val(arg, program, &mut restored))
        .collect();
    let out = machine
        .eval_pure_subcall(rt_callee, rt_args)
        .map_err(|b| *b)?;
    let forced = machine.deep_force_runtime(out).map_err(|b| *b)?;
    machine.finalize_profiler();
    Ok((freeze(&forced), machine.run_stats()))
}

/// Parses and evaluates an arbitrary `-- >>>` doctest expression against `module`
/// declarations, returning the rendered output string (`show`).
pub fn eval_doctest_expr(
    module: &Module,
    expr_src: &str,
    config: &EvalConfig,
) -> Result<String, DiagnosticBag> {
    eval_repl_expr_with_imports(module, &[], expr_src, config, None).map(|r| r.rendered)
}

/// The name of the function that a REPL expression or a doctest expression becomes.
const REPL_EXPR_NAME: &str = "__emet_doctest_expr__";

/// Parses an expression as the module that defines it as [`REPL_EXPR_NAME`].
fn parse_repl_expr(expr_src: &str) -> Result<Module, DiagnosticBag> {
    let trimmed = expr_src.trim();
    let paren_snippet = format!("{REPL_EXPR_NAME} = (\n{trimmed}\n)\n");
    if let Some(module) = parse_module("<doctest>", &paren_snippet, &mut DiagnosticBag::new()) {
        return Ok(module);
    }
    let snippet = format!("{REPL_EXPR_NAME} = {}\n", trimmed.replace('\n', "\n  "));
    let mut bag = DiagnosticBag::new();
    parse_module("<doctest>", &snippet, &mut bag).ok_or(bag)
}

/// Parses and evaluates a REPL expression against `module` and `imported` modules,
/// optionally using `host` for allowed host effects, and returning the rendered value
/// together with any structured `Exit.exitWith` code (ADR 0022).
pub fn eval_repl_expr_with_imports(
    module: &Module,
    imported: &[ImportedEvalModule],
    expr_src: &str,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<ReplEvalResult, DiagnosticBag> {
    let mut tmp_mod = parse_repl_expr(expr_src)?;
    let mut combined = module.clone();
    combined.decls.append(&mut tmp_mod.decls);
    let program = Program::from_modules_with_imports(&combined, imported);
    let Some(fn_def) = program.functions.get(REPL_EXPR_NAME).cloned() else {
        return Err(DiagnosticBag::new());
    };
    eval_repl_fn(&program, fn_def, config, host)
}

/// Evaluates the function of a REPL expression and renders its value.
fn eval_repl_fn(
    program: &Program,
    fn_def: Rc<FnDef>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<ReplEvalResult, DiagnosticBag> {
    let mut machine = Machine::new(program, config, host);
    let res = machine
        .run_function_raw(fn_def, Vec::new())
        .map_err(|d| DiagnosticBag::new().with(*d))?;
    if let Some(code) = machine.exit_code {
        machine.finalize_profiler();
        return Ok(ReplEvalResult {
            rendered: "()".to_owned(),
            exit_code: Some(code),
            stats: machine.run_stats(),
        });
    }
    let forced = machine
        .deep_force_and_check_spread(res, machine.effective_config.max_return_spread)
        .map_err(|d| DiagnosticBag::new().with(*d))?;
    machine.finalize_profiler();
    Ok(ReplEvalResult {
        rendered: show_runtime_val(&forced),
        exit_code: None,
        stats: machine.run_stats(),
    })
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

#[allow(clippy::result_large_err)]
fn value_to_i64_host(val: Option<&Value>) -> EvalRes<i64> {
    match val {
        Some(Value::Nat(n)) => n
            .to_u64()
            .and_then(|v| i64::try_from(v).ok())
            .ok_or_else(|| Machine::err("E04001", "exit code out of range")),
        Some(Value::Int(i)) => {
            let mag = i
                .magnitude()
                .to_u64()
                .and_then(|v| i64::try_from(v).ok())
                .ok_or_else(|| Machine::err("E04001", "exit code out of range"))?;
            Ok(if i.is_neg() { -mag } else { mag })
        }
        _ => Err(Machine::err("E04001", "Exit.exitWith expects Int")),
    }
}

impl<'a> Machine<'a> {
    fn run_function_raw(
        &mut self,
        fn_def: Rc<FnDef>,
        args: Vec<RuntimeVal>,
    ) -> EvalRes<RuntimeVal> {
        let mut control = Control::InvokeFn {
            fn_def,
            defining: None,
            args,
            tail: true,
        };
        let raw_val = loop {
            if self.exit_code.is_some() {
                return Ok(RuntimeVal::Unit);
            }
            self.tick()?;
            control = match control {
                Control::Exit(code) => {
                    self.exit_code = Some(code);
                    return Ok(RuntimeVal::Unit);
                }
                Control::Eval { expr, env, tail } => self.step_eval(expr, env, tail)?,
                Control::InvokeFn {
                    fn_def,
                    defining,
                    args,
                    tail,
                } => self.step_invoke_fn(fn_def, defining, args, tail)?,
                Control::MatchEqs {
                    fn_def,
                    eq_idx,
                    args,
                    fn_env,
                    tail,
                } => self.step_match_eqs(fn_def, eq_idx, args, fn_env, tail)?,
                Control::MatchCase {
                    scrutinee,
                    branches,
                    branch_idx,
                    env,
                    tail,
                } => self.step_match_case(scrutinee, branches, branch_idx, env, tail)?,
                Control::JudgeBusy(request) => self.judge_busy(*request)?,
                Control::ApplyVal { val, tail } => match self.kont.pop() {
                    None => break val,
                    Some(frame) => match self.step_frame(frame, val, tail)? {
                        StepResult::Next(next) => next,
                        StepResult::Done(final_val) => break final_val,
                    },
                },
            };
        };
        self.deep_force_runtime(raw_val)
    }
}

fn freeze_val(val: &RuntimeVal, freezer: &mut Freezer) -> FrozenVal {
    match val {
        RuntimeVal::Unit => FrozenVal::Unit,
        RuntimeVal::Bool(b) => FrozenVal::Bool(*b),
        RuntimeVal::Nat(n) => FrozenVal::Nat(n.clone()),
        RuntimeVal::Int(i) => FrozenVal::Int(i.clone()),
        RuntimeVal::Rat(r) => FrozenVal::Rat(r.clone()),
        RuntimeVal::Floating(x) => FrozenVal::Floating(*x),
        RuntimeVal::Char(c) => FrozenVal::Char(*c),
        RuntimeVal::String(s) => FrozenVal::String(s.clone()),
        RuntimeVal::Bytes(bytes) => FrozenVal::Bytes(bytes.clone()),
        RuntimeVal::ByteString(bytes) => FrozenVal::ByteString(bytes.clone()),
        RuntimeVal::Text(text) => FrozenVal::Text(text.clone()),
        RuntimeVal::MapTree(tree) => FrozenVal::MapEntries(freezer.hidden(|f| {
            let entries = tree.to_vec();
            let entries = entries.iter();
            entries
                .map(|(k, v)| (freeze_val(k, f), freeze_val(v, f)))
                .collect()
        })),
        RuntimeVal::SetTree(tree) => FrozenVal::SetItems(freezer.hidden_vals(&tree.to_vec())),
        RuntimeVal::IntMapTree(tree) => FrozenVal::IntMapEntries(freezer.hidden(|f| {
            let entries = tree.to_vec();
            entries
                .iter()
                .map(|(k, v)| (*k, freeze_val(v, f)))
                .collect()
        })),
        RuntimeVal::IntSetTree(tree) => FrozenVal::IntSetItems(tree.to_vec()),
        RuntimeVal::SeqTree(tree) => FrozenVal::SeqItems(freezer.hidden_vals(&tree.to_vec())),
        RuntimeVal::GraphVal(g) => FrozenVal::GraphVal((**g).clone()),
        RuntimeVal::ArrayVal(arr) => freezer.hidden(|f| FrozenVal::ArrayVal {
            lo: Box::new(freeze_val(&arr.lo, f)),
            hi: Box::new(freeze_val(&arr.hi, f)),
            elems: f.hidden_vals(arr.elems.iter()),
        }),
        RuntimeVal::DenseArrayVal(elems) => {
            FrozenVal::DenseArrayVal(freezer.hidden_vals(elems.iter()))
        }
        RuntimeVal::MutRefVal(cell) => {
            FrozenVal::Cell(freezer.cell(Rc::as_ptr(cell) as usize, val.clone()))
        }
        RuntimeVal::MutArrayVal(cell) => {
            FrozenVal::Cell(freezer.cell(Rc::as_ptr(cell) as usize, val.clone()))
        }
        RuntimeVal::Symbol(s) => FrozenVal::Symbol(s.clone()),
        RuntimeVal::HostOpaque { type_tag, handle } => FrozenVal::HostOpaque {
            type_tag: type_tag.clone(),
            handle: *handle,
        },
        RuntimeVal::Tuple(xs) => FrozenVal::Tuple(freezer.fields(xs)),
        RuntimeVal::List(cell) if freezer.hidden => freeze_hidden_list(cell, freezer),
        RuntimeVal::List(cell) => FrozenVal::List(
            list_cell_to_vec(cell)
                .iter()
                .map(|x| freeze_val(x, freezer))
                .collect(),
        ),
        RuntimeVal::Data {
            type_name,
            ctor_name,
            type_module,
            fields,
            field_names,
            ..
        } => FrozenVal::Data {
            type_name: type_name.to_string(),
            ctor_name: ctor_name.to_string(),
            type_module: type_module.map(|name| name.to_string()),
            fields: freezer.fields(fields),
            field_names: field_names.as_deref().cloned(),
        },
        RuntimeVal::PartialFn {
            fn_def,
            defining,
            args,
        } => {
            let env = defining.as_ref().or(fn_def.captured_env.as_ref());
            let module = env.and_then(Env::defining_module).map(str::to_owned);
            let env = env.and_then(|env| freeze_env(env, freezer));
            FrozenVal::PartialFn {
                name: fn_def.name.clone(),
                arity: fn_def.arity,
                lazy_params: fn_def.lazy_params.to_vec(),
                equations: fn_def.raw_equations.to_vec(),
                module,
                env,
                args: freezer.hidden(|f| f.fields(args)),
            }
        }
        RuntimeVal::PartialCtor {
            type_name,
            ctor_name,
            type_module,
            arity,
            field_names,
            args,
        } => FrozenVal::PartialCtor {
            type_name: type_name.to_string(),
            ctor_name: ctor_name.to_string(),
            type_module: type_module.map(|name| name.to_string()),
            arity: *arity,
            field_names: field_names.as_deref().cloned(),
            args: freezer.hidden(|f| f.fields(args)),
        },
        RuntimeVal::PartialClassMethod { name, arity, args } => FrozenVal::PartialClassMethod {
            name: name.to_string(),
            arity: *arity,
            args: freezer.hidden(|f| f.fields(args)),
        },
        RuntimeVal::BuiltinFn { name, arity, args } => FrozenVal::BuiltinFn {
            name: name.to_string(),
            arity: *arity,
            args: freezer.hidden(|f| f.fields(args)),
        },
        RuntimeVal::Thunk(thunk) => match thunk.map_done(Clone::clone) {
            None => FrozenVal::Unit,
            Some(_) if freezer.hidden => {
                FrozenVal::Cell(freezer.cell(thunk_key(thunk), val.clone()))
            }
            Some(done) => freeze_val(&done, freezer),
        },
        RuntimeVal::Continuation(_) => FrozenVal::Unit,
    }
}

/// Freezes a list whose evaluated `lazy` tails can lead back to it.
fn freeze_hidden_list(cell: &Rc<ListCell>, freezer: &mut Freezer) -> FrozenVal {
    let mut pieces = Vec::new();
    let mut stack = vec![Rc::clone(cell)];
    while let Some(cur) = stack.pop() {
        match &cur.0 {
            ListCellInner::Nil => {}
            ListCellInner::Lazy(thunk) => {
                if resolve_lazy_list(thunk).is_err() {
                    break;
                }
                let val = RuntimeVal::Thunk(thunk.clone());
                pieces.push(FrozenPiece::Tail(freezer.cell(thunk_key(thunk), val)));
            }
            ListCellInner::Cons(head, tail) => {
                pieces.push(FrozenPiece::Item(freeze_val(head, freezer)));
                stack.push(Rc::clone(tail));
            }
            ListCellInner::Append(left, right) => {
                stack.push(Rc::clone(right));
                stack.push(Rc::clone(left));
            }
        }
    }
    let items = pieces.iter().map(|piece| match piece {
        FrozenPiece::Item(val) => Some(val.clone()),
        FrozenPiece::Tail(_) => None,
    });
    match items.collect() {
        Some(items) => FrozenVal::List(items),
        None => FrozenVal::LazyList(pieces),
    }
}

/// Freezes the contents of a cell that [`Freezer::cell`] listed.
fn freeze_cell(cell: &RuntimeVal, freezer: &mut Freezer) -> FrozenCell {
    match cell {
        RuntimeVal::Thunk(thunk) => {
            let val = thunk.map_done(Clone::clone).expect("an evaluated value");
            FrozenCell::Lazy(freeze_val(&val, freezer))
        }
        RuntimeVal::MutRefVal(cell) => FrozenCell::Ref(freeze_val(&cell.borrow(), freezer)),
        RuntimeVal::MutArrayVal(cell) => {
            let arr = cell.borrow();
            FrozenCell::Array {
                lo: freeze_val(&arr.lo, freezer),
                hi: freeze_val(&arr.hi, freezer),
                elems: freezer.hidden_vals(&arr.elems),
            }
        }
        _ => unreachable!("not a cell"),
    }
}

/// Freezes one binding of a local `where` layer without evaluating it
/// (Emet ADR 0082).
fn freeze_local_binding(binding: &LocalBinding, freezer: &mut Freezer) -> FrozenLocal {
    enum CellView {
        Done(RuntimeVal),
        Running,
        Deferred(Rc<Spanned<Expr>>, Option<TypeExpr>),
    }
    match binding {
        LocalBinding::Function(fn_def) => FrozenLocal::Function {
            arity: fn_def.arity,
            lazy_params: fn_def.lazy_params.to_vec(),
            equations: fn_def.raw_equations.to_vec(),
            return_type: fn_def.return_type.clone(),
        },
        LocalBinding::Delayed(cell) => {
            // The lock is released before a value is frozen, because the
            // value may refer to this cell.
            let view = match &*cell.lock() {
                ThunkState::Done(val) => CellView::Done(val.clone()),
                ThunkState::Busy { guard, .. } if guard_alive(guard) => CellView::Running,
                ThunkState::Pending(spec) | ThunkState::Busy { spec, .. } => {
                    CellView::Deferred(Rc::clone(&spec.raw_expr), spec.raw_type.clone())
                }
            };
            match view {
                CellView::Done(val) => FrozenLocal::Value(freeze_val(&val, freezer)),
                CellView::Running => FrozenLocal::Value(FrozenVal::Unit),
                CellView::Deferred(expr, type_hint) => FrozenLocal::Deferred {
                    expr: (*expr).clone(),
                    type_hint,
                },
            }
        }
    }
}

/// Restores one binding of a local `where` layer. `locals` holds the names of
/// the layer and of the outer layers (Emet ADR 0082).
fn thaw_local_binding(
    name: &str,
    local: &FrozenLocal,
    locals: &BTreeSet<String>,
    ctx: &LowerCtx<'_>,
) -> LocalBinding {
    match local {
        // The value can lead back to this frame, so it is put in later.
        FrozenLocal::Value(_) => {
            LocalBinding::Delayed(MemoCellInner::new_cell(ThunkState::Done(RuntimeVal::Unit)))
        }
        FrozenLocal::Function {
            arity,
            lazy_params,
            equations,
            return_type,
        } => LocalBinding::Function(Rc::new(FnDef {
            name: name.to_owned(),
            arity: *arity,
            lazy_params: Rc::from(lazy_params.as_slice()),
            return_type_hint: return_type.as_ref().and_then(type_expr_hint_from),
            return_type: return_type.clone(),
            is_caf: false,
            equations: lower_fun_eqs(equations, locals, ctx),
            raw_equations: Rc::from(equations.as_slice()),
            captured_env: None,
        })),
        FrozenLocal::Deferred { expr, type_hint } => LocalBinding::Delayed(
            MemoCellInner::new_cell(ThunkState::Pending(EvalWhereThunkSpec {
                name: name.to_owned(),
                trace_name: Rc::from(format!("thunk:{name}")),
                expr: lower_expr(expr, locals, ctx),
                type_hint: type_hint.as_ref().and_then(type_expr_hint_from),
                raw_expr: Rc::new(expr.clone()),
                raw_type: type_hint.clone(),
            })),
        ),
    }
}

/// Freezes `env` and its parents. Each frame gets one index, so that all the
/// functions that captured it share it, also those inside it. The layers are
/// frozen later (Emet ADR 0166).
fn freeze_env(env: &Env, freezer: &mut Freezer) -> Option<FrozenRef> {
    let mut missing = Vec::new();
    let mut next = Some(env);
    let mut index = None;
    while let Some(node) = next {
        index = freezer
            .frame_index
            .get(&(Rc::as_ptr(&node.0) as usize))
            .copied();
        if index.is_some() {
            break;
        }
        next = match &*node.0 {
            // The top-level scope is the whole program, which is not copied.
            EnvNode::Scope { parent: None, .. } | EnvNode::SmallScope { parent: None, .. } => break,
            EnvNode::Evidence { parent, .. } => {
                next = Some(parent);
                continue;
            }
            EnvNode::Scope { parent, .. }
            | EnvNode::SmallScope { parent, .. }
            | EnvNode::ModuleWhereFrame { parent, .. } => parent.as_ref(),
            EnvNode::LocalFrame { parent, .. } => Some(parent),
        };
        missing.push(node);
    }
    let module = env.defining_module().map(str::to_owned);
    for node in missing.into_iter().rev() {
        let new = freezer.frames.len();
        freezer
            .frame_index
            .insert(Rc::as_ptr(&node.0) as usize, new);
        freezer.frames.push((node.clone(), module.clone(), index));
        index = Some(new);
    }
    index.map(|index| freezer.slot(index))
}

fn freeze_layer(env: &Env, freezer: &mut Freezer) -> FrozenLayer {
    match &*env.0 {
        EnvNode::Scope { bindings, .. } => FrozenLayer::Bindings(
            bindings
                .iter()
                .map(|(name, val)| (name.clone(), freeze_val(val, freezer)))
                .collect(),
        ),
        EnvNode::SmallScope { bindings, .. } => FrozenLayer::Bindings(
            bindings
                .iter()
                .map(|(name, val)| (name.as_ref().to_owned(), freeze_val(val, freezer)))
                .collect(),
        ),
        EnvNode::ModuleWhereFrame { bindings, .. } => FrozenLayer::Module(
            bindings
                .borrow()
                .iter()
                .filter(|(_, val)| {
                    !matches!(val, RuntimeVal::PartialFn { fn_def, args, .. }
                        if fn_def.captured_env.is_some() && args.is_empty())
                })
                .map(|(name, val)| (name.clone(), freeze_val(val, freezer)))
                .collect(),
        ),
        EnvNode::LocalFrame { bindings, .. } => FrozenLayer::Local(
            bindings
                .iter()
                .map(|(name, binding)| (name.clone(), freeze_local_binding(binding, freezer)))
                .collect(),
        ),
        EnvNode::Evidence { .. } => unreachable!("evidence has no frozen frame"),
    }
}

fn thaw_lazy_list<'a>(pieces: &'a [FrozenPiece], thawer: &mut Thawer<'a, '_>) -> RuntimeVal {
    let mut list = Rc::new(ListCell::nil());
    for piece in pieces.iter().rev() {
        list = Rc::new(match piece {
            FrozenPiece::Item(val) => ListCell::cons(thaw_val(val, thawer), list),
            FrozenPiece::Tail(at) => {
                let RuntimeVal::Thunk(thunk) = thawer.cell(at) else {
                    unreachable!("the rest of a list is a `lazy` value")
                };
                let tail = ListCell::lazy(thunk);
                if matches!(list.0, ListCellInner::Nil) {
                    tail
                } else {
                    ListCell::append(Rc::new(tail), list)
                }
            }
        });
    }
    RuntimeVal::List(list)
}

fn thaw_val<'a>(val: &'a FrozenVal, thawer: &mut Thawer<'a, '_>) -> RuntimeVal {
    let program = thawer.program;
    match val {
        FrozenVal::Unit => RuntimeVal::Unit,
        FrozenVal::Bool(b) => RuntimeVal::Bool(*b),
        FrozenVal::Nat(n) => RuntimeVal::Nat(n.clone()),
        FrozenVal::Int(i) => RuntimeVal::Int(i.clone()),
        FrozenVal::Rat(r) => RuntimeVal::Rat(r.clone()),
        FrozenVal::Floating(x) => RuntimeVal::Floating(*x),
        FrozenVal::Char(c) => RuntimeVal::Char(*c),
        FrozenVal::String(s) => RuntimeVal::String(s.clone()),
        FrozenVal::Bytes(bytes) => RuntimeVal::Bytes(bytes.clone()),
        FrozenVal::ByteString(bytes) => RuntimeVal::ByteString(bytes.clone()),
        FrozenVal::Text(text) => RuntimeVal::Text(text.clone()),
        FrozenVal::MapEntries(entries) => {
            RuntimeVal::MapTree(crate::containers::AvlMapNode::from_sorted_slice(
                &entries
                    .iter()
                    .map(|(k, v)| (thaw_val(k, thawer), thaw_val(v, thawer)))
                    .collect::<Vec<_>>(),
            ))
        }
        FrozenVal::SetItems(items) => {
            RuntimeVal::SetTree(crate::containers::AvlSetNode::from_sorted_slice(
                &items
                    .iter()
                    .map(|x| thaw_val(x, thawer))
                    .collect::<Vec<_>>(),
            ))
        }
        FrozenVal::IntMapEntries(entries) => {
            RuntimeVal::IntMapTree(crate::containers::AvlMapNode::from_sorted_slice(
                &entries
                    .iter()
                    .map(|(k, v)| (*k, thaw_val(v, thawer)))
                    .collect::<Vec<_>>(),
            ))
        }
        FrozenVal::IntSetItems(items) => {
            RuntimeVal::IntSetTree(crate::containers::AvlSetNode::from_sorted_slice(items))
        }
        FrozenVal::SeqItems(items) => {
            RuntimeVal::SeqTree(crate::containers::AvlSeqNode::from_slice(
                &items
                    .iter()
                    .map(|x| thaw_val(x, thawer))
                    .collect::<Vec<_>>(),
            ))
        }
        FrozenVal::GraphVal(g) => RuntimeVal::GraphVal(Rc::new(g.clone())),
        FrozenVal::ArrayVal { lo, hi, elems } => RuntimeVal::ArrayVal(Rc::new(ArrayData {
            lo: thaw_val(lo, thawer),
            hi: thaw_val(hi, thawer),
            elems: Rc::from(
                elems
                    .iter()
                    .map(|x| thaw_val(x, thawer))
                    .collect::<Vec<_>>(),
            ),
        })),
        FrozenVal::DenseArrayVal(elems) => RuntimeVal::DenseArrayVal(Rc::from(
            elems
                .iter()
                .map(|x| thaw_val(x, thawer))
                .collect::<Vec<_>>(),
        )),
        FrozenVal::Cell(at) => thawer.cell(at),
        FrozenVal::LazyList(pieces) => thaw_lazy_list(pieces, thawer),
        FrozenVal::Symbol(s) => RuntimeVal::Symbol(s.clone()),
        FrozenVal::HostOpaque { type_tag, handle } => RuntimeVal::HostOpaque {
            type_tag: type_tag.clone(),
            handle: *handle,
        },
        FrozenVal::Tuple(xs) => RuntimeVal::Tuple(thawer.fields(xs)),
        FrozenVal::List(xs) => vec_to_list_val(xs.iter().map(|x| thaw_val(x, thawer)).collect()),
        FrozenVal::Data {
            type_name,
            ctor_name,
            type_module,
            fields,
            field_names,
        } => RuntimeVal::Data {
            type_name: Name::from(type_name),
            ctor_name: Name::from(ctor_name),
            type_module: type_module.as_deref().map(Name::from),
            fields: thawer.fields(fields),
            field_names: field_names.clone().map(Rc::new),
            test_registration: None,
        },
        FrozenVal::PartialFn {
            name,
            arity,
            lazy_params,
            equations,
            module,
            env,
            args,
        } => {
            let module = module.as_deref();
            let ctx = LowerCtx::for_module(program, module);
            let new_fn = |env, locals: &BTreeSet<String>| {
                Rc::new(FnDef {
                    name: name.clone(),
                    arity: *arity,
                    lazy_params: Rc::from(lazy_params.as_slice()),
                    return_type: None,
                    return_type_hint: None,
                    is_caf: false,
                    equations: lower_fun_eqs(equations, locals, &ctx),
                    raw_equations: Rc::from(equations.as_slice()),
                    captured_env: env,
                })
            };
            let fn_def = match env {
                Some(env) => {
                    let (env, locals) = thawer.env(env);
                    new_fn(Some(env), &locals)
                }
                None => program
                    .module_function(module, name)
                    .unwrap_or_else(|| new_fn(program.scope_env(module), &BTreeSet::new())),
            };
            RuntimeVal::PartialFn {
                fn_def,
                defining: None,
                args: thawer.fields(args),
            }
        }
        FrozenVal::PartialCtor {
            type_name,
            ctor_name,
            type_module,
            arity,
            field_names,
            args,
        } => RuntimeVal::PartialCtor {
            type_name: Name::from(type_name),
            ctor_name: Name::from(ctor_name),
            type_module: type_module.as_deref().map(Name::from),
            arity: *arity,
            field_names: field_names.clone().map(Rc::new),
            args: thawer.fields(args),
        },
        FrozenVal::PartialClassMethod { name, arity, args } => RuntimeVal::PartialClassMethod {
            name: Name::from(name),
            arity: *arity,
            args: thawer.fields(args),
        },
        FrozenVal::BuiltinFn { name, arity, args } => RuntimeVal::BuiltinFn {
            name: Name::from(name),
            arity: *arity,
            args: thawer.fields(args),
        },
    }
}

fn ix_in_range(lo: &RuntimeVal, hi: &RuntimeVal, idx: &RuntimeVal) -> EvalRes<bool> {
    match (lo, hi, idx) {
        (RuntimeVal::Unit, RuntimeVal::Unit, RuntimeVal::Unit) => Ok(true),
        (RuntimeVal::Bool(l), RuntimeVal::Bool(h), RuntimeVal::Bool(x)) => Ok(l <= x && x <= h),
        (RuntimeVal::Char(l), RuntimeVal::Char(h), RuntimeVal::Char(x)) => Ok(l <= x && x <= h),
        (RuntimeVal::Tuple(ls), RuntimeVal::Tuple(hs), RuntimeVal::Tuple(xs))
            if ls.len() == 2 && hs.len() == 2 && xs.len() == 2 =>
        {
            Ok(ix_in_range(&ls[0], &hs[0], &xs[0])? && ix_in_range(&ls[1], &hs[1], &xs[1])?)
        }
        _ => match (
            runtime_int_to_i64(lo),
            runtime_int_to_i64(hi),
            runtime_int_to_i64(idx),
        ) {
            (Some(l), Some(h), Some(x)) => Ok(l <= x && x <= h),
            _ => Err(Machine::err("E02101", "invalid Ix values in inRange")),
        },
    }
}

fn ix_range_size(lo: &RuntimeVal, hi: &RuntimeVal) -> EvalRes<i64> {
    match (lo, hi) {
        (RuntimeVal::Unit, RuntimeVal::Unit) => Ok(1),
        (RuntimeVal::Bool(l), RuntimeVal::Bool(h)) => {
            let li = i64::from(*l);
            let hi_i = i64::from(*h);
            Ok((hi_i - li + 1).max(0))
        }
        (RuntimeVal::Char(l), RuntimeVal::Char(h)) => {
            let li = i64::from(*l as u32);
            let hi_i = i64::from(*h as u32);
            Ok((hi_i - li + 1).max(0))
        }
        (RuntimeVal::Tuple(ls), RuntimeVal::Tuple(hs)) if ls.len() == 2 && hs.len() == 2 => {
            let s0 = ix_range_size(&ls[0], &hs[0])?;
            let s1 = ix_range_size(&ls[1], &hs[1])?;
            Ok(s0.saturating_mul(s1))
        }
        _ => match (runtime_int_to_i64(lo), runtime_int_to_i64(hi)) {
            (Some(l), Some(h)) => Ok((h - l + 1).max(0)),
            _ => Err(Machine::err("E02101", "invalid Ix bounds in rangeSize")),
        },
    }
}

fn ix_index(lo: &RuntimeVal, hi: &RuntimeVal, idx: &RuntimeVal) -> EvalRes<i64> {
    match (lo, hi, idx) {
        (RuntimeVal::Unit, RuntimeVal::Unit, RuntimeVal::Unit) => Ok(0),
        (RuntimeVal::Bool(l), RuntimeVal::Bool(_), RuntimeVal::Bool(x)) => {
            Ok(i64::from(*x) - i64::from(*l))
        }
        (RuntimeVal::Char(l), RuntimeVal::Char(_), RuntimeVal::Char(x)) => {
            Ok(i64::from(*x as u32) - i64::from(*l as u32))
        }
        (RuntimeVal::Tuple(ls), RuntimeVal::Tuple(hs), RuntimeVal::Tuple(xs))
            if ls.len() == 2 && hs.len() == 2 && xs.len() == 2 =>
        {
            let i0 = ix_index(&ls[0], &hs[0], &xs[0])?;
            let i1 = ix_index(&ls[1], &hs[1], &xs[1])?;
            let s1 = ix_range_size(&ls[1], &hs[1])?;
            Ok(i0 * s1 + i1)
        }
        _ => match (runtime_int_to_i64(lo), runtime_int_to_i64(idx)) {
            (Some(l), Some(x)) => Ok(x - l),
            _ => Err(Machine::err("E02101", "invalid Ix values in index")),
        },
    }
}

fn ix_range(lo: &RuntimeVal, hi: &RuntimeVal) -> EvalRes<Vec<RuntimeVal>> {
    match (lo, hi) {
        (RuntimeVal::Unit, RuntimeVal::Unit) => Ok(vec![RuntimeVal::Unit]),
        (RuntimeVal::Bool(l), RuntimeVal::Bool(h)) => {
            let mut out = Vec::new();
            for b in [false, true] {
                if *l <= b && b <= *h {
                    out.push(RuntimeVal::Bool(b));
                }
            }
            Ok(out)
        }
        (RuntimeVal::Char(l), RuntimeVal::Char(h)) => {
            let mut out = Vec::new();
            for code in (*l as u32)..=(*h as u32) {
                if let Some(ch) = char::from_u32(code) {
                    out.push(RuntimeVal::Char(ch));
                }
            }
            Ok(out)
        }
        (RuntimeVal::Tuple(ls), RuntimeVal::Tuple(hs)) if ls.len() == 2 && hs.len() == 2 => {
            let r0 = ix_range(&ls[0], &hs[0])?;
            let r1 = ix_range(&ls[1], &hs[1])?;
            let mut out = Vec::with_capacity(r0.len() * r1.len());
            for a in r0 {
                for b in &r1 {
                    out.push(RuntimeVal::Tuple(fields![a.clone(), b.clone()]));
                }
            }
            Ok(out)
        }
        (RuntimeVal::Nat(_), _) | (_, RuntimeVal::Nat(_)) => {
            match (runtime_int_to_i64(lo), runtime_int_to_i64(hi)) {
                (Some(l), Some(h)) if l <= h => Ok((l..=h)
                    .map(|n| RuntimeVal::Nat(BigNat::from_u64(n.max(0) as u64)))
                    .collect()),
                (Some(_), Some(_)) => Ok(Vec::new()),
                _ => Err(Machine::err("E02101", "invalid Ix bounds in range")),
            }
        }
        _ => match (runtime_int_to_i64(lo), runtime_int_to_i64(hi)) {
            (Some(l), Some(h)) if l <= h => Ok((l..=h)
                .map(|n| RuntimeVal::Int(BigInt::from_i64(n)))
                .collect()),
            (Some(_), Some(_)) => Ok(Vec::new()),
            _ => Err(Machine::err("E02101", "invalid Ix bounds in range")),
        },
    }
}

fn register_std_effect_ops(op_to_effect: &mut BTreeMap<String, Vec<String>>) {
    for (op, eff) in [
        ("ask", "Reader"),
        ("get", "State"),
        ("put", "State"),
        ("tell", "Writer"),
        ("throwError", "Except"),
    ] {
        let entry = op_to_effect.entry(op.to_owned()).or_default();
        if !entry.iter().any(|e| e == eff) {
            entry.push(eff.to_owned());
        }
    }
}

fn make_left(val: RuntimeVal) -> RuntimeVal {
    RuntimeVal::Data {
        type_name: Name::of(&"Either"),
        ctor_name: Name::of(&"Left"),
        type_module: None,
        fields: fields![val],
        field_names: None,
        test_registration: None,
    }
}

fn make_right(val: RuntimeVal) -> RuntimeVal {
    RuntimeVal::Data {
        type_name: Name::of(&"Either"),
        ctor_name: Name::of(&"Right"),
        type_module: None,
        fields: fields![val],
        field_names: None,
        test_registration: None,
    }
}

fn make_ordering_from_ord(ord: Ordering) -> RuntimeVal {
    let ctor = match ord {
        Ordering::Less => "LT",
        Ordering::Equal => "EQ",
        Ordering::Greater => "GT",
    };
    make_ordering(ctor)
}

fn expect_ordering(val: &RuntimeVal) -> EvalRes<Ordering> {
    match val {
        RuntimeVal::Data {
            type_name,
            ctor_name,
            ..
        } if type_name == "Ordering" => match ctor_name.as_str() {
            "LT" => Ok(Ordering::Less),
            "EQ" => Ok(Ordering::Equal),
            "GT" => Ok(Ordering::Greater),
            _ => Err(Machine::err("E02101", "invalid Ordering value")),
        },
        _ => Err(Machine::err("E02101", "expected Ordering")),
    }
}

fn mempty_for_head_name(head: &str) -> RuntimeVal {
    match head {
        "String" => RuntimeVal::String(String::new()),
        "Ordering" => make_ordering("EQ"),
        "Bytes" => pack_bytes(&[][..]),
        "ByteString" => RuntimeVal::ByteString(ByteSlice::new(&[][..])),
        "Text" => RuntimeVal::Text(TextSlice::new("")),
        "Set" => pack_set_items(Vec::new()),
        "Map" => pack_map_entries(Vec::new()),
        "IntSet" => RuntimeVal::IntSetTree(crate::containers::AvlSetNode::empty()),
        "IntMap" => RuntimeVal::IntMapTree(crate::containers::AvlMapNode::empty()),
        "Seq" => RuntimeVal::SeqTree(crate::containers::AvlSeqNode::empty()),
        "Unit" => RuntimeVal::Unit,
        _ => vec_to_list_val(Vec::new()),
    }
}

fn mempty_for_writer(ty: Option<&TypeExpr>, is_pair: bool) -> RuntimeVal {
    if is_pair
        && let Some(t) = ty
        && let TypeExpr::Tuple(elems) = unwrap_sig_wrappers(t)
        && elems.len() == 2
    {
        return mempty_for_type_expr(Some(&elems[1].node));
    }
    mempty_for_type_expr(ty)
}

fn unpack_vec_elems(val: &RuntimeVal) -> EvalRes<Vec<RuntimeVal>> {
    let mut out = Vec::new();
    let mut cur = val;
    loop {
        match cur {
            RuntimeVal::Data { ctor_name, .. } if ctor_name == "Nil" => return Ok(out),
            RuntimeVal::Data {
                ctor_name, fields, ..
            } if ctor_name == "Cons" && fields.len() == 2 => {
                out.push(fields[0].clone());
                cur = &fields[1];
            }
            _ => return Err(Machine::err("E02101", "expected Vec")),
        }
    }
}

fn pack_vec_elems(elems: Vec<RuntimeVal>) -> RuntimeVal {
    let mut acc = RuntimeVal::Data {
        type_name: Name::of(&"Vec"),
        ctor_name: Name::of(&"Nil"),
        type_module: None,
        fields: Fields::default(),
        field_names: None,
        test_registration: None,
    };
    for elem in elems.into_iter().rev() {
        acc = RuntimeVal::Data {
            type_name: Name::of(&"Vec"),
            ctor_name: Name::of(&"Cons"),
            type_module: None,
            fields: fields![elem, acc],
            field_names: None,
            test_registration: None,
        };
    }
    acc
}

fn unpack_snat_len(val: &RuntimeVal) -> EvalRes<usize> {
    let mut count = 0usize;
    let mut cur = val;
    loop {
        match cur {
            RuntimeVal::Data { ctor_name, .. } if ctor_name == "SZ" => return Ok(count),
            RuntimeVal::Data {
                ctor_name, fields, ..
            } if ctor_name == "SS" && fields.len() == 1 => {
                count += 1;
                cur = &fields[0];
            }
            _ => return Err(Machine::err("E02101", "expected SNat")),
        }
    }
}

fn build_fin_in_bound(bound: i64, val: i64) -> RuntimeVal {
    if val < 0 || val >= bound {
        return make_nothing();
    }
    let mut acc = RuntimeVal::Data {
        type_name: Name::of(&"Fin"),
        ctor_name: Name::of(&"FZ"),
        type_module: None,
        fields: Fields::default(),
        field_names: None,
        test_registration: None,
    };
    for _ in 0..val {
        acc = RuntimeVal::Data {
            type_name: Name::of(&"Fin"),
            ctor_name: Name::of(&"FS"),
            type_module: None,
            fields: fields![acc],
            field_names: None,
            test_registration: None,
        };
    }
    make_just(acc)
}

fn eval_list_group(elems: &[RuntimeVal], order: &ValueOrder<'_>) -> EvalRes<RuntimeVal> {
    let mut groups = Vec::new();
    let mut cur_group: Vec<RuntimeVal> = Vec::new();
    for item in elems {
        if let Some(head) = cur_group.first() {
            if compare_vals(head, item, order)? == Ordering::Equal {
                cur_group.push(item.clone());
            } else {
                groups.push(vec_to_list_val(cur_group));
                cur_group = vec![item.clone()];
            }
        } else {
            cur_group.push(item.clone());
        }
    }
    if !cur_group.is_empty() {
        groups.push(vec_to_list_val(cur_group));
    }
    Ok(vec_to_list_val(groups))
}

fn eval_nonempty_group1(elems: &[RuntimeVal], order: &ValueOrder<'_>) -> EvalRes<RuntimeVal> {
    let mut groups = Vec::new();
    let mut cur_group: Vec<RuntimeVal> = Vec::new();
    for item in elems {
        if let Some(head) = cur_group.first() {
            if compare_vals(head, item, order)? == Ordering::Equal {
                cur_group.push(item.clone());
            } else {
                groups.push(pack_non_empty(cur_group)?);
                cur_group = vec![item.clone()];
            }
        } else {
            cur_group.push(item.clone());
        }
    }
    if !cur_group.is_empty() {
        groups.push(pack_non_empty(cur_group)?);
    }
    pack_non_empty(groups)
}

fn eval_list_inits(elems: &[RuntimeVal]) -> RuntimeVal {
    let mut out = Vec::with_capacity(elems.len() + 1);
    for i in 0..=elems.len() {
        out.push(vec_to_list_val(elems[..i].to_vec()));
    }
    vec_to_list_val(out)
}

fn eval_list_tails(elems: &[RuntimeVal]) -> RuntimeVal {
    let mut out = Vec::with_capacity(elems.len() + 1);
    for i in 0..=elems.len() {
        out.push(vec_to_list_val(elems[i..].to_vec()));
    }
    vec_to_list_val(out)
}

fn list_slice_eq(a: &[RuntimeVal], b: &[RuntimeVal], order: &ValueOrder<'_>) -> EvalRes<bool> {
    if a.len() != b.len() {
        return Ok(false);
    }
    for (x, y) in a.iter().zip(b.iter()) {
        if compare_vals(x, y, order)? != Ordering::Equal {
            return Ok(false);
        }
    }
    Ok(true)
}

fn eval_list_is_prefix(
    prefix: &[RuntimeVal],
    xs: &[RuntimeVal],
    order: &ValueOrder<'_>,
) -> EvalRes<bool> {
    if prefix.len() > xs.len() {
        return Ok(false);
    }
    list_slice_eq(prefix, &xs[..prefix.len()], order)
}

fn eval_list_is_suffix(
    suffix: &[RuntimeVal],
    xs: &[RuntimeVal],
    order: &ValueOrder<'_>,
) -> EvalRes<bool> {
    if suffix.len() > xs.len() {
        return Ok(false);
    }
    list_slice_eq(suffix, &xs[xs.len() - suffix.len()..], order)
}

fn eval_list_is_infix(
    needle: &[RuntimeVal],
    haystack: &[RuntimeVal],
    order: &ValueOrder<'_>,
) -> EvalRes<bool> {
    if needle.is_empty() {
        return Ok(true);
    }
    if needle.len() > haystack.len() {
        return Ok(false);
    }
    for start in 0..=(haystack.len() - needle.len()) {
        if list_slice_eq(needle, &haystack[start..start + needle.len()], order)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn eval_list_strip_prefix(
    prefix: &[RuntimeVal],
    xs: &[RuntimeVal],
    order: &ValueOrder<'_>,
) -> EvalRes<RuntimeVal> {
    if eval_list_is_prefix(prefix, xs, order)? {
        Ok(make_just(vec_to_list_val(xs[prefix.len()..].to_vec())))
    } else {
        Ok(make_nothing())
    }
}

fn eval_list_delete(
    target: &RuntimeVal,
    mut xs: Vec<RuntimeVal>,
    order: &ValueOrder<'_>,
) -> EvalRes<RuntimeVal> {
    for (idx, item) in xs.iter().enumerate() {
        if compare_vals(target, item, order)? == Ordering::Equal {
            xs.remove(idx);
            break;
        }
    }
    Ok(vec_to_list_val(xs))
}

fn eval_list_union(
    xs: Vec<RuntimeVal>,
    ys: Vec<RuntimeVal>,
    order: &ValueOrder<'_>,
) -> EvalRes<RuntimeVal> {
    let mut ys_nub: Vec<RuntimeVal> = Vec::new();
    for y in ys {
        let mut seen = false;
        for existing in &ys_nub {
            if compare_vals(existing, &y, order)? == Ordering::Equal {
                seen = true;
                break;
            }
        }
        if !seen {
            ys_nub.push(y);
        }
    }
    let mut kept_y = Vec::new();
    for y in ys_nub {
        let mut in_xs = false;
        for x in &xs {
            if compare_vals(x, &y, order)? == Ordering::Equal {
                in_xs = true;
                break;
            }
        }
        if !in_xs {
            kept_y.push(y);
        }
    }
    let mut out = xs;
    out.extend(kept_y);
    Ok(vec_to_list_val(out))
}

fn eval_list_intersect(
    xs: Vec<RuntimeVal>,
    ys: &[RuntimeVal],
    order: &ValueOrder<'_>,
) -> EvalRes<RuntimeVal> {
    let mut out = Vec::new();
    for x in xs {
        let mut found = false;
        for y in ys {
            if compare_vals(&x, y, order)? == Ordering::Equal {
                found = true;
                break;
            }
        }
        if found {
            out.push(x);
        }
    }
    Ok(vec_to_list_val(out))
}

fn eval_list_insert(
    elem: &RuntimeVal,
    mut xs: Vec<RuntimeVal>,
    order: &ValueOrder<'_>,
) -> EvalRes<RuntimeVal> {
    let mut pos = xs.len();
    for (idx, item) in xs.iter().enumerate() {
        if compare_vals(elem, item, order)? != Ordering::Greater {
            pos = idx;
            break;
        }
    }
    xs.insert(pos, elem.clone());
    Ok(vec_to_list_val(xs))
}

fn eval_list_elem_index(
    target: &RuntimeVal,
    xs: &[RuntimeVal],
    order: &ValueOrder<'_>,
) -> EvalRes<RuntimeVal> {
    for (idx, item) in xs.iter().enumerate() {
        if compare_vals(target, item, order)? == Ordering::Equal {
            return Ok(make_just(RuntimeVal::Int(BigInt::from_i64(idx as i64))));
        }
    }
    Ok(make_nothing())
}

fn eval_list_elem_indices(
    target: &RuntimeVal,
    xs: &[RuntimeVal],
    order: &ValueOrder<'_>,
) -> EvalRes<RuntimeVal> {
    let mut out = Vec::new();
    for (idx, item) in xs.iter().enumerate() {
        if compare_vals(target, item, order)? == Ordering::Equal {
            out.push(RuntimeVal::Int(BigInt::from_i64(idx as i64)));
        }
    }
    Ok(vec_to_list_val(out))
}

#[cfg(test)]
mod where_lifetime_tests;

#[cfg(test)]
mod packed_bytes_tests;

#[cfg(test)]
mod packed_types_tests;

#[cfg(test)]
mod list_drop_tests;

#[cfg(test)]
mod shared_fields_tests;

#[cfg(test)]
mod tail_call_hints_tests;

#[cfg(test)]
mod merged_steps_tests;

#[cfg(test)]
mod kept_program_tests;
