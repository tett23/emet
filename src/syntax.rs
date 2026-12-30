//! Lexer, layout-independent `SepNl`/`Nl` classifier, and core parser for Emet.
//!
//! Enforces BOM-less UTF-8, LF-only line endings, `--` comments, strict
//! literal and escape validation, operator precedence 1..10, non-associative
//! comparison chaining rejection, `Unit` `()`, `Symbol` literals, `lazy`,
//! `where`, `case`, `data`, `type`, and disallowed/Golem keyword diagnostics.

use std::fmt;
use std::hash::{Hash, Hasher};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::numeric::{BigInt, BigNat, BigRat, NumericError, NumericValue, parse_numeric_literal};

/// Wrapper attaching a source [`ByteRange`] to an AST node while keeping
/// structural equality invariant under indentation changes (ADR 0001 I1).
#[derive(Debug, Clone, Eq)]
pub struct Spanned<T> {
    pub node: T,
    pub span: ByteRange,
}

impl<T> Spanned<T> {
    #[must_use]
    pub const fn new(node: T, span: ByteRange) -> Self {
        Self { node, span }
    }
}

impl<T: PartialEq> PartialEq for Spanned<T> {
    fn eq(&self, other: &Self) -> bool {
        self.node == other.node
    }
}

impl<T: Hash> Hash for Spanned<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.node.hash(state);
    }
}

/// Visibility modifier attached to a top-level declaration or record field.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum VisibilitySpec {
    #[default]
    Private,
    Pub,
    PubPackage,
    PubSuper,
    PubIn(Vec<String>),
}

impl fmt::Display for VisibilitySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Private => f.write_str("private"),
            Self::Pub => f.write_str("pub"),
            Self::PubPackage => f.write_str("pub(package)"),
            Self::PubSuper => f.write_str("pub(super)"),
            Self::PubIn(segs) => write!(f, "pub(in {})", segs.join("::")),
        }
    }
}

/// Items selected by an `import` declaration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ImportItems {
    Module,
    All,
    Named(Vec<String>),
    Empty,
}

/// Value inside a declaration annotation `@name(...)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AnnotationValue {
    Ident(String),
    Int(BigInt),
    Rat(BigRat),
    String(String),
    Char(char),
    Bool(bool),
    Symbol(String),
    Unit,
    List(Vec<AnnotationValue>),
    Tuple(Vec<AnnotationValue>),
}

/// Argument inside a declaration annotation (`val`, `key = val`, or `"key" = val`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AnnotationArg {
    pub key: Option<String>,
    pub key_quoted: bool,
    pub value: AnnotationValue,
}

/// Declaration annotation `@ident` or `@ident(args...)`.
#[derive(Debug, Clone)]
pub struct Annotation {
    pub name: String,
    pub args: Vec<AnnotationArg>,
    pub span: ByteRange,
}

impl PartialEq for Annotation {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.args == other.args
    }
}

impl Eq for Annotation {}

impl Hash for Annotation {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
        self.args.hash(state);
    }
}

/// Target of an `import` declaration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ImportTarget {
    ModulePath(Vec<String>),
    RelativePath(String),
}

/// Top-level Emet module AST.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Module {
    pub decls: Vec<Spanned<Decl>>,
}

/// Kind expression AST (`*`, value kinds like `Int`, arrow kinds `* -> *`, the row kind
/// `Row` of Emet ADR 0077, and the kind variables `k` of Emet ADR 0078).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum KindExpr {
    Star,
    Value(String),
    Arrow(Box<Spanned<KindExpr>>, Box<Spanned<KindExpr>>),
    Row,
    /// A kind variable, quantified at the head of the declaration that writes it (Emet ADR
    /// 0078).
    Var(String),
}

/// Type or class parameter, optionally annotated with a kind (`a` or `(n :: Int)`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypeParam {
    pub name: String,
    pub kind: Option<Spanned<KindExpr>>,
}

impl TypeParam {
    #[must_use]
    pub fn unannotated(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: None,
        }
    }
}

/// Type class constraint (`C a` or `Functor f`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypeConstraint {
    pub class_name: String,
    pub args: Vec<Spanned<TypeExpr>>,
}

/// Method signature inside a `class` declaration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClassMethodSig {
    pub name: String,
    pub ty: Spanned<TypeExpr>,
}

/// Operation signature inside an `effect` declaration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EffectOpSig {
    pub name: String,
    pub ty: Spanned<TypeExpr>,
}

/// Koka-style effect row annotation (`<>`, `<E1, E2>`, `<|e>`, `<E1 | e>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct EffectRowExpr {
    pub effects: Vec<Spanned<TypeExpr>>,
    pub tail: Option<Spanned<String>>,
    /// Lowercase row variables written without a leading `|` (invalid, diagnosed as `E04009`).
    pub bare_vars: Vec<Spanned<String>>,
}

impl EffectRowExpr {
    /// Returns `true` when this row represents the empty pure effect `<>`.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty() && self.tail.is_none() && self.bare_vars.is_empty()
    }
}

/// `return pat -> expr` clause in a `handle ... with` expression.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HandleReturnClause {
    pub pat: Spanned<Pattern>,
    pub body: Spanned<Expr>,
}

/// Operation handler clause `op pat... -> expr` in a `handle ... with` expression.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HandleOpClause {
    pub effect: Option<String>,
    pub op: String,
    pub params: Vec<Spanned<Pattern>>,
    pub body: Spanned<Expr>,
}

/// Type-level integer arithmetic operator (`+`, `-`, `*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeArithOp {
    Add,
    Sub,
    Mul,
}

/// `deriving (C1, C2) via T` clause on a `data` or `newtype` declaration (ADR 0086).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DerivingViaClause {
    pub classes: Vec<String>,
    pub via: Spanned<TypeExpr>,
}

/// Top-level declaration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Decl {
    Import {
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
        target: ImportTarget,
        items: ImportItems,
        empty: bool,
    },
    Data {
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
        name: String,
        params: Vec<TypeParam>,
        ctors: Vec<Spanned<DataCtor>>,
        deriving: Vec<String>,
        deriving_via: Vec<DerivingViaClause>,
        is_newtype: bool,
    },
    TypeAlias {
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
        name: String,
        params: Vec<TypeParam>,
        ty: Spanned<TypeExpr>,
    },
    Class {
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
        supers: Vec<Spanned<TypeConstraint>>,
        name: String,
        params: Vec<TypeParam>,
        methods: Vec<Spanned<ClassMethodSig>>,
        defaults: Vec<Spanned<FunEq>>,
    },
    Effect {
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
        name: String,
        params: Vec<TypeParam>,
        ops: Vec<Spanned<EffectOpSig>>,
    },
    Instance {
        annotations: Vec<Annotation>,
        constraints: Vec<Spanned<TypeConstraint>>,
        class_name: String,
        args: Vec<Spanned<TypeExpr>>,
        methods: Vec<Spanned<FunEq>>,
    },
    Default {
        annotations: Vec<Annotation>,
        types: Vec<Spanned<TypeExpr>>,
    },
    TypeSig {
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
        name: String,
        is_lazy: bool,
        ty: Spanned<TypeExpr>,
    },
    FunEq(FunEq),
}

impl Decl {
    /// Returns the declaration annotations attached to this top-level declaration.
    #[must_use]
    pub fn annotations(&self) -> &[Annotation] {
        match self {
            Self::Import { annotations, .. }
            | Self::Data { annotations, .. }
            | Self::TypeAlias { annotations, .. }
            | Self::Class { annotations, .. }
            | Self::Effect { annotations, .. }
            | Self::Instance { annotations, .. }
            | Self::Default { annotations, .. }
            | Self::TypeSig { annotations, .. } => annotations,
            Self::FunEq(eq) => &eq.annotations,
        }
    }
}

/// Data constructor declaration inside `data`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DataCtor {
    pub name: String,
    pub kind: CtorKind,
}

/// Positional, record, or GADT constructor fields.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CtorKind {
    Positional(Vec<Spanned<TypeExpr>>),
    Record(Vec<Spanned<RecordField>>),
    Gadt(Spanned<TypeExpr>),
}

/// Named field in a record constructor declaration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordField {
    pub vis: VisibilitySpec,
    pub name: String,
    pub ty: Spanned<TypeExpr>,
}

/// A function or constant equation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FunEq {
    pub annotations: Vec<Annotation>,
    pub name: String,
    pub is_lazy: bool,
    pub params: Vec<Spanned<Pattern>>,
    pub body: EqBody,
    pub where_clauses: Vec<Spanned<Vec<Spanned<WhereItem>>>>,
}

/// The parameters a function declares `lazy` (Emet ADR 0137): parameter `i`
/// is `lazy` when the `i`-th pattern of any equation is `lazy p`, or when
/// `sig`, the signature of a top-level function, gives the `i`-th parameter
/// the type `lazy T`. The result has one entry per parameter of the
/// equations. A `where` function passes `None` for `sig`, because a `lazy T`
/// in its signature does not defer the argument. The static cycle check and
/// the lowering to `mCore` both use this one definition.
#[must_use]
pub fn declared_lazy_params<'a>(
    eqs: impl IntoIterator<Item = &'a FunEq>,
    sig: Option<&TypeExpr>,
) -> Vec<bool> {
    let from_sig = sig.map(signature_laziness).unwrap_or_default();
    eqs.into_iter().fold(Vec::new(), |acc, eq| {
        (0..acc.len().max(eq.params.len()))
            .map(|i| {
                acc.get(i).copied().unwrap_or(false)
                    || from_sig.get(i).copied().unwrap_or(false)
                    || eq
                        .params
                        .get(i)
                        .is_some_and(|p| matches!(p.node, Pattern::Lazy(_)))
            })
            .collect()
    })
}

/// Per parameter of a signature, whether its type is `lazy T`.
fn signature_laziness(ty: &TypeExpr) -> Vec<bool> {
    match ty {
        TypeExpr::Constrained { ty, .. }
        | TypeExpr::EffectAnnotated { ty, .. }
        | TypeExpr::Forall { ty, .. } => signature_laziness(&ty.node),
        TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
            std::iter::once(matches!(param.node, TypeExpr::Lazy(_)))
                .chain(signature_laziness(&ret.node))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// Right-hand side of a function equation or `case` branch.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EqBody {
    Simple(Spanned<Expr>),
    Guarded(Vec<Spanned<GuardBranch>>),
    /// Agda-style `with <expr> { ... }` abstraction (ADR 0087).
    With {
        scrutinee: Box<Spanned<Expr>>,
        branches: Vec<Spanned<CaseBranch>>,
    },
}

/// QTT binder/arrow multiplicity (`0` erased, `1` linear, `ω` unrestricted; ADR 0087).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Multiplicity {
    Zero,
    One,
    #[default]
    Many,
}

/// A single guarded branch `| cond = expr`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GuardBranch {
    pub cond: Spanned<GuardCond>,
    pub body: Spanned<Expr>,
}

/// Guard condition (`otherwise` or boolean expression).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GuardCond {
    Otherwise,
    Expr(Spanned<Expr>),
}

/// Local binding inside a `where { ... }` block.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WhereItem {
    Sig {
        name: String,
        is_lazy: bool,
        ty: Spanned<TypeExpr>,
    },
    Eq(FunEq),
}

/// Type expression AST.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TypeExpr {
    Unit,
    Con(String),
    QualifiedCon(Vec<String>),
    Var(String),
    App(Box<Spanned<TypeExpr>>, Box<Spanned<TypeExpr>>),
    Tuple(Vec<Spanned<TypeExpr>>),
    Fun {
        multiplicity: Multiplicity,
        param: Box<Spanned<TypeExpr>>,
        effect: Option<EffectRowExpr>,
        ret: Box<Spanned<TypeExpr>>,
    },
    DepFun {
        multiplicity: Multiplicity,
        param_name: String,
        param: Box<Spanned<TypeExpr>>,
        effect: Option<EffectRowExpr>,
        ret: Box<Spanned<TypeExpr>>,
    },
    EffectAnnotated {
        effect: EffectRowExpr,
        ty: Box<Spanned<TypeExpr>>,
    },
    Constrained {
        constraints: Vec<Spanned<TypeConstraint>>,
        ty: Box<Spanned<TypeExpr>>,
    },
    Refined {
        var: String,
        base: Box<Spanned<TypeExpr>>,
        pred: Box<Spanned<Expr>>,
    },
    IntLit(BigInt),
    Arith {
        op: TypeArithOp,
        lhs: Box<Spanned<TypeExpr>>,
        rhs: Box<Spanned<TypeExpr>>,
    },
    Lazy(Box<Spanned<TypeExpr>>),
    /// Non-integer literal argument of an effect row element (ADR 0064).
    Lit(TypeLit),
    /// `forall a (b :: k). T`, with at least one binder (Emet ADR 0076).
    Forall {
        binders: Vec<TypeParam>,
        ty: Box<Spanned<TypeExpr>>,
    },
    /// A row as the argument of a type application, `(<E1, E2 | e>)` or `(<>)` (Emet ADR
    /// 0077).
    RowArg(EffectRowExpr),
    /// Anonymous structural record type `{ x :: Int, y :: String }` or `{ x :: Int | r }` (ADR 0086).
    Record {
        fields: Vec<(String, Spanned<TypeExpr>)>,
        tail: Option<Spanned<String>>,
    },
}

impl TypeExpr {
    /// Whether a top-level 0-arity binding of this declared type is a CAF,
    /// evaluated once per run (Emet ADR 0134). The type must be a plain
    /// value type: no effect row, no constraint, no type variable, and no
    /// function, so that evaluating it once cannot change what it does.
    #[must_use]
    pub fn is_caf_value_type(&self) -> bool {
        match self {
            Self::Unit | Self::Con(_) | Self::QualifiedCon(_) => true,
            Self::App(f, a) => f.node.is_caf_value_type() && a.node.is_caf_value_type(),
            Self::Tuple(items) => items.iter().all(|t| t.node.is_caf_value_type()),
            Self::Lazy(inner) => inner.node.is_caf_value_type(),
            Self::Refined { base, .. } => base.node.is_caf_value_type(),
            Self::Record { fields, tail } => {
                tail.is_none() && fields.iter().all(|(_, t)| t.node.is_caf_value_type())
            }
            Self::Var(_)
            | Self::Fun { .. }
            | Self::DepFun { .. }
            | Self::EffectAnnotated { .. }
            | Self::Constrained { .. }
            | Self::IntLit(_)
            | Self::Arith { .. }
            | Self::Lit(_)
            | Self::Forall { .. }
            | Self::RowArg(_) => false,
        }
    }
}

/// Literal argument of an effect row element other than an integer (ADR 0064).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TypeLit {
    Str(String),
    Char(char),
    /// Number written with a decimal point or an exponent.
    Rat(BigRat),
    Symbol(String),
}

impl fmt::Display for TypeLit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Str(s) => write!(f, "\"{}\"", escape_literal_text(s, '"')),
            Self::Char(c) => write!(f, "'{}'", escape_literal_text(&c.to_string(), '\'')),
            Self::Rat(r) => f.write_str(&r.to_decimal_string()),
            Self::Symbol(s) => {
                let plain =
                    s.bytes().next().is_some_and(is_ident_start) && s.bytes().all(is_ident_cont);
                if plain {
                    write!(f, ":{s}")
                } else {
                    write!(f, ":\"{}\"", escape_literal_text(s, '"'))
                }
            }
        }
    }
}

/// Escapes `text` for an Emet string or char literal delimited by `quote`.
#[must_use]
pub fn escape_literal_text(text: &str, quote: char) -> String {
    text.chars().fold(String::new(), |mut out, c| {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", u32::from(c))),
            c => out.push(c),
        }
        out
    })
}

/// Returns `true` for a literal argument of an effect row element (ADR 0064):
/// a literal, or a tuple whose elements are all literals.
#[must_use]
pub fn is_effect_literal_arg(t: &TypeExpr) -> bool {
    match t {
        TypeExpr::Lit(_) | TypeExpr::IntLit(_) => true,
        TypeExpr::Tuple(xs) => xs
            .iter()
            .all(|x| matches!(x.node, TypeExpr::Lit(_) | TypeExpr::IntLit(_))),
        _ => false,
    }
}

/// Pattern AST.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Pattern {
    Wildcard,
    Var(String),
    Lazy(Box<Spanned<Pattern>>),
    Unit,
    Bool(bool),
    Nat(BigNat),
    NegNat(BigNat),
    Rat(BigRat),
    NegRat(BigRat),
    Char(char),
    String(String),
    Symbol(String),
    Tuple(Vec<Spanned<Pattern>>),
    List(Vec<Spanned<Pattern>>),
    Cons(Box<Spanned<Pattern>>, Box<Spanned<Pattern>>),
    Con {
        name: String,
        args: Vec<Spanned<Pattern>>,
    },
    Record {
        name: String,
        fields: Vec<(String, Spanned<Pattern>)>,
    },
    /// GHC-style or-pattern `p1 | p2` (ADR 0087).
    Or(Vec<Spanned<Pattern>>),
    /// Anonymous structural record pattern `{ x, y | rest }` or `{ x = p, y }` (ADR 0086).
    AnonRecord {
        fields: Vec<(String, Spanned<Pattern>)>,
        rest: Option<String>,
    },
}

/// The width of a binary floating-point number (Emet ADR 0146): `Float` or `Double`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FloatWidth {
    F32,
    F64,
}

/// Binary operators in Emet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinOp {
    Pow,
    Mul,
    Div,
    Mod,
    Add,
    Sub,
    Concat,
    Cons,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinOp {
    /// Returns `true` if this operator is a non-associative comparison operator.
    #[must_use]
    pub const fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge
        )
    }

    /// Returns the source symbol of this operator.
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Pow => "**",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Mod => "%",
            Self::Add => "+",
            Self::Sub => "-",
            Self::Concat => "++",
            Self::Cons => ":",
            Self::Eq => "==",
            Self::Ne => "/=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::And => "&&",
            Self::Or => "||",
        }
    }
}

impl fmt::Display for BinOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.symbol())
    }
}

/// Expression AST.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Expr {
    Var(String),
    Qualified(Vec<String>),
    Con(String),
    Unit,
    Nat(BigNat),
    Rat(BigRat),
    Char(char),
    String(String),
    Symbol(String),
    Tuple(Vec<Spanned<Expr>>),
    List(Vec<Spanned<Expr>>),
    Record {
        name: String,
        fields: Vec<(String, Spanned<Expr>)>,
    },
    /// Anonymous structural record literal `{ x = 1, y = "ok" }` or `{ }` (ADR 0086).
    AnonRecord {
        fields: Vec<(String, Spanned<Expr>)>,
    },
    /// Structural record extension/update `{ r | z = True, x := 10 }` (ADR 0086).
    RecordUpdate {
        base: Box<Spanned<Expr>>,
        ops: Vec<RecordUpdateOp>,
    },
    FieldAccess {
        target: Box<Spanned<Expr>>,
        field: String,
    },
    Neg(Box<Spanned<Expr>>),
    Lazy(Box<Spanned<Expr>>),
    App(Box<Spanned<Expr>>, Box<Spanned<Expr>>),
    BinOp {
        op: BinOp,
        lhs: Box<Spanned<Expr>>,
        rhs: Box<Spanned<Expr>>,
    },
    Ternary {
        cond: Box<Spanned<Expr>>,
        then_br: Box<Spanned<Expr>>,
        else_br: Box<Spanned<Expr>>,
    },
    Case {
        scrutinee: Box<Spanned<Expr>>,
        branches: Vec<Spanned<CaseBranch>>,
    },
    Assume {
        cond: Box<Spanned<Expr>>,
        body: Box<Spanned<Expr>>,
    },
    Perform {
        effect: Option<String>,
        op: String,
        args: Vec<Spanned<Expr>>,
    },
    Handle {
        body: Box<Spanned<Expr>>,
        return_clauses: Vec<Spanned<HandleReturnClause>>,
        op_clauses: Vec<Spanned<HandleOpClause>>,
    },
    Resume,
    /// `\p1 … pn -> body` with one or more parameter patterns (Emet ADR 0079).
    Lambda {
        params: Vec<Spanned<Pattern>>,
        body: Box<Spanned<Expr>>,
    },
}

/// A single field operation inside `{ base | ... }` (ADR 0086).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordUpdateOp {
    pub field: String,
    pub is_update: bool,
    pub value: Spanned<Expr>,
}

/// Branch inside `case expr of { ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CaseBranch {
    pub pat: Spanned<Pattern>,
    pub body: EqBody,
}

/// Validates raw source bytes for BOM-less UTF-8 and LF-only line endings.
///
/// Emits `E01001` into `bag` and returns `None` on UTF-8 BOM, invalid UTF-8,
/// or any `\r` byte.
pub fn validate_source_bytes(file: &str, bytes: &[u8], bag: &mut DiagnosticBag) -> Option<String> {
    let mut ok = true;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01001"),
            Span::new(file, 1, 1, ByteRange::new(0, 3)),
            "UTF-8 BOM is not allowed in Emet source files",
        ));
        ok = false;
    }

    let text = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(err) => {
            let start = err.valid_up_to();
            let end = (start + 1).min(bytes.len());
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01001"),
                Span::new(file, 1, 1, ByteRange::new(start, end)),
                format!("source file is not valid UTF-8 (at byte {start})"),
            ));
            return None;
        }
    };

    if let Some(cr_idx) = text.find('\r') {
        let end = if text.as_bytes().get(cr_idx + 1) == Some(&b'\n') {
            cr_idx + 2
        } else {
            cr_idx + 1
        };
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01001"),
            Span::from_source(file, text, cr_idx, end),
            "CR/CRLF line endings are not allowed; use LF (`\\n`) only",
        ));
        ok = false;
    }

    if ok { Some(text.to_owned()) } else { None }
}

/// Maximum recursion depth for nested syntax constructs (parentheses, lists, expressions, types, patterns).
pub const MAX_SYNTAX_DEPTH: usize = 256;

pub(crate) const PARALLEL_PARSE_THRESHOLD: usize = 4;

/// Maps `f` over `items` in deterministic order, using `std::thread::scope` when
/// `parallel` is `true`, `items.len() >= PARALLEL_PARSE_THRESHOLD`, and the target supports threads.
pub(crate) fn map_in_order_maybe_parallel<T: Sync, R: Send>(
    items: &[T],
    parallel: bool,
    f: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    if !parallel || items.len() < PARALLEL_PARSE_THRESHOLD || cfg!(target_arch = "wasm32") {
        return items.iter().map(f).collect();
    }
    // Warm the process-wide parser backend (`OnceLock`) once before spawning workers.
    let _ = crate::parser_backend::select_backend(&crate::parser_backend::Discovery::default());
    let workers = std::thread::available_parallelism()
        .map_or(PARALLEL_PARSE_THRESHOLD, std::num::NonZeroUsize::get)
        .min(items.len())
        .max(1);
    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let mut results: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if idx >= items.len() {
                            break;
                        }
                        local.push((idx, f(&items[idx])));
                    }
                    local
                })
            })
            .collect();
        for handle in handles {
            for (idx, val) in handle.join().expect("parallel parse worker panicked") {
                results[idx] = Some(val);
            }
        }
    });
    results
        .into_iter()
        .map(|slot| slot.expect("all parallel parse slots populated"))
        .collect()
}

/// Parses an Emet module from source text, emitting all independent lex/parse diagnostics.
pub fn parse_module(file: &str, source: &str, bag: &mut DiagnosticBag) -> Option<Module> {
    let module = parse_module_recover(file, source, bag)?;
    if bag.has_errors(false) {
        None
    } else {
        Some(module)
    }
}

/// Parses an Emet module and keeps the module when only lexical diagnostics were reported.
///
/// The source is parsed with the backend of this process and `grammar/Emet.hpeg`, and
/// the syntax tree is converted by [`crate::cst::cst_to_module`] (Emet ADR 0063). When
/// no backend is available, `E01014` is reported and `None` is returned.
pub(crate) fn parse_module_recover(
    file: &str,
    source: &str,
    bag: &mut DiagnosticBag,
) -> Option<Module> {
    parse_module_shared(file, source, bag).map(std::sync::Arc::unwrap_or_clone)
}

/// [`parse_module_recover`] without a copy of a module that the parser callback of the host
/// gave before.
pub(crate) fn parse_module_shared(
    file: &str,
    source: &str,
    bag: &mut DiagnosticBag,
) -> Option<std::sync::Arc<Module>> {
    if source.starts_with('\u{FEFF}') || source.contains('\r') {
        let _ = validate_source_bytes(file, source.as_bytes(), bag);
        return None;
    }
    let kept = crate::parser_backend::callback_modules();
    if let Some(module) = kept.as_ref().and_then(|modules| modules.get(source)) {
        return Some(module);
    }
    let reported = bag.len();
    let module = crate::cst::try_parse_module(file, source, bag)
        .unwrap_or_else(|errors| {
            bag.extend_bag(errors);
            None
        })
        .map(std::sync::Arc::new)?;
    if let Some(modules) = kept
        && bag.len() == reported
    {
        modules.insert(source, std::sync::Arc::clone(&module));
    }
    Some(module)
}

pub(crate) const CORE_KEYWORDS: &[&str] = &[
    "pub",
    "data",
    "newtype",
    "type",
    "import",
    "where",
    "case",
    "of",
    "otherwise",
    "class",
    "instance",
    "deriving",
    "default",
    "effect",
    "perform",
    "handle",
    "with",
    "resume",
    "assume",
    "in",
    "lazy",
    "forall",
];

pub(crate) const DISALLOWED_KEYWORDS: &[&str] =
    &["as", "if", "then", "else", "for", "while", "let"];

const fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

const fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'\''
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delim {
    Paren,
    Bracket,
    BraceRecord,
    BraceBlock,
    AngleType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewlineKind {
    SepNl,
    Nl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayoutTokRole {
    ClassOrInstanceOrEffect,
    Where,
    Of,
    With,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    ColonColon,
    Arrow,
    FatArrow,
    Eq,
    Lt,
    Gt,
    Pipe,
    Comma,
    Minus,
    Star,
    PreAndPostContOp,
    At,
    LowerIdent,
    UnitLit,
    Deriving,
    Other,
}

impl LayoutTokRole {
    pub(crate) fn from_op_or_word(op: Option<&str>, word: Option<&str>) -> Self {
        if let Some(w) = word {
            return match w {
                "class" | "instance" | "effect" => Self::ClassOrInstanceOrEffect,
                "where" => Self::Where,
                "deriving" => Self::Deriving,
                "of" => Self::Of,
                "with" => Self::With,
                "()" => Self::UnitLit,
                _ if !CORE_KEYWORDS.contains(&w)
                    && !DISALLOWED_KEYWORDS.contains(&w)
                    && w != "_"
                    && w.as_bytes()
                        .first()
                        .is_some_and(|b| b.is_ascii_lowercase() || *b == b'_') =>
                {
                    Self::LowerIdent
                }
                _ => Self::Other,
            };
        }
        if let Some(o) = op {
            return match o {
                "::" => Self::ColonColon,
                "->" => Self::Arrow,
                "=>" => Self::FatArrow,
                "=" => Self::Eq,
                "<" => Self::Lt,
                ">" => Self::Gt,
                "|" => Self::Pipe,
                "-" => Self::Minus,
                "*" => Self::Star,
                "**" | "/" | "%" | "+" | "++" | ":" | "==" | "/=" | "<=" | ">=" | "&&" | "||"
                | "?" => Self::PreAndPostContOp,
                _ => Self::Other,
            };
        }
        Self::Other
    }

    pub(crate) const fn is_post_continuation(self) -> bool {
        matches!(
            self,
            Self::PreAndPostContOp
                | Self::Star
                | Self::Minus
                | Self::Lt
                | Self::Gt
                | Self::Eq
                | Self::Arrow
                | Self::FatArrow
                | Self::ColonColon
                | Self::Comma
        )
    }

    pub(crate) const fn is_pre_continuation(self) -> bool {
        matches!(
            self,
            Self::Pipe
                | Self::PreAndPostContOp
                | Self::Star
                | Self::Lt
                | Self::Gt
                | Self::Where
                | Self::Deriving
                | Self::Arrow
                | Self::FatArrow
        )
    }

    pub(crate) const fn is_effect_row_opener(self) -> bool {
        matches!(
            self,
            Self::Arrow | Self::ColonColon | Self::FatArrow | Self::Eq
        )
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct NewlineClassifier {
    stack: Vec<Delim>,
    last_code: Option<LayoutTokRole>,
    pending_block_header: bool,
    in_annotation_head: bool,
    after_annotation_name: bool,
    annotation_paren_depth: usize,
    annotation_completed: bool,
}

impl NewlineClassifier {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn stack_top(&self) -> Option<Delim> {
        self.stack.last().copied()
    }

    pub(crate) fn is_stack_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub(crate) const fn is_after_annotation(&self) -> bool {
        self.stack.is_empty() && self.annotation_completed
    }

    pub(crate) fn step_newline(&mut self, next_code: Option<LayoutTokRole>) -> NewlineKind {
        self.after_annotation_name = false;
        let suppressed_by_delim = matches!(
            self.stack.last(),
            Some(Delim::Paren | Delim::Bracket | Delim::BraceRecord | Delim::AngleType)
        );
        let is_nl = suppressed_by_delim
            || (self.stack.is_empty() && self.annotation_completed)
            || self
                .last_code
                .is_some_and(LayoutTokRole::is_post_continuation)
            || next_code.is_some_and(LayoutTokRole::is_pre_continuation);

        if is_nl {
            NewlineKind::Nl
        } else {
            self.pending_block_header = false;
            NewlineKind::SepNl
        }
    }

    pub(crate) fn step_token(&mut self, role: LayoutTokRole) -> Option<Delim> {
        let mut delim_event = None;
        if self.annotation_paren_depth > 0 {
            match role {
                LayoutTokRole::LParen => self.annotation_paren_depth += 1,
                LayoutTokRole::RParen => {
                    self.annotation_paren_depth -= 1;
                    if self.annotation_paren_depth == 0 {
                        self.annotation_completed = true;
                    }
                }
                _ => {}
            }
        } else if self.in_annotation_head {
            self.in_annotation_head = false;
            if role == LayoutTokRole::LowerIdent {
                self.after_annotation_name = true;
                self.annotation_completed = true;
            } else {
                self.after_annotation_name = false;
                self.annotation_completed = false;
            }
        } else if self.after_annotation_name {
            self.after_annotation_name = false;
            match role {
                LayoutTokRole::LParen => {
                    self.annotation_paren_depth = 1;
                    self.annotation_completed = false;
                }
                LayoutTokRole::UnitLit => {
                    self.annotation_completed = true;
                }
                LayoutTokRole::At if self.stack.is_empty() => {
                    self.in_annotation_head = true;
                    self.annotation_completed = false;
                }
                _ => {
                    self.annotation_completed = false;
                }
            }
        } else if role == LayoutTokRole::At && self.stack.is_empty() {
            self.in_annotation_head = true;
            self.annotation_completed = false;
        } else {
            self.annotation_completed = false;
        }

        match role {
            LayoutTokRole::ClassOrInstanceOrEffect if self.stack.is_empty() => {
                self.pending_block_header = true;
            }
            LayoutTokRole::LParen => self.stack.push(Delim::Paren),
            LayoutTokRole::RParen => {
                if self.stack.last() == Some(&Delim::Paren) {
                    self.stack.pop();
                }
            }
            LayoutTokRole::LBracket => self.stack.push(Delim::Bracket),
            LayoutTokRole::RBracket => {
                if self.stack.last() == Some(&Delim::Bracket) {
                    self.stack.pop();
                }
            }
            LayoutTokRole::LBrace => {
                let is_block = self.pending_block_header
                    || matches!(
                        self.last_code,
                        Some(LayoutTokRole::Where | LayoutTokRole::Of | LayoutTokRole::With)
                    );
                self.pending_block_header = false;
                let delim = if is_block {
                    Delim::BraceBlock
                } else {
                    Delim::BraceRecord
                };
                self.stack.push(delim);
                delim_event = Some(delim);
            }
            LayoutTokRole::RBrace => {
                if matches!(
                    self.stack.last(),
                    Some(Delim::BraceBlock | Delim::BraceRecord)
                ) {
                    delim_event = self.stack.pop();
                }
            }
            LayoutTokRole::Lt => {
                if self
                    .last_code
                    .is_some_and(LayoutTokRole::is_effect_row_opener)
                {
                    self.stack.push(Delim::AngleType);
                }
            }
            LayoutTokRole::Gt if self.stack.last() == Some(&Delim::AngleType) => {
                self.stack.pop();
                self.last_code = Some(LayoutTokRole::Other);
                return None;
            }
            _ => {}
        }
        if role == LayoutTokRole::Star && self.last_code == Some(LayoutTokRole::ColonColon) {
            self.last_code = Some(LayoutTokRole::Other);
        } else {
            self.last_code = Some(role);
        }
        delim_event
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LosslessTokKind {
    Newline,
    Comment(String),
    Word(String),
    Number(String),
    Quoted(String),
    Symbol(String),
    Op(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Dot,
    At,
    Other(String),
}

#[derive(Debug, Clone)]
pub(crate) struct LosslessToken {
    pub(crate) kind: LosslessTokKind,
    pub(crate) span: ByteRange,
}

/// Converts a literal parse error into `NumericError` if needed externally.
pub fn check_literal(raw: &str) -> Result<NumericValue, NumericError> {
    parse_numeric_literal(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adr0042_i3_parse_module_recover_checks_following_decl_type_error() {
        let src = "\
{-# LANGUAGE GADTs #-}
#pragma once
bad :: Int
bad = \"wrong\"
";
        let mut bag = DiagnosticBag::new();
        let module = parse_module_recover("recover.emet", src, &mut bag)
            .expect("parse_module_recover yields module");
        crate::check::check_module("recover.emet", src, &module, &mut bag);
        let diags = bag.resolve();
        let e01015 = DiagnosticCode::from_static("E01015");
        let e02101 = DiagnosticCode::from_static("E02101");
        let e01009 = DiagnosticCode::from_static("E01009");
        assert_eq!(diags.iter().filter(|d| d.code() == e01015).count(), 2);
        assert!(
            diags.iter().any(|d| d.code() == e02101),
            "expected independent E02101 after pragmas, got: {diags:?}"
        );
        assert!(!diags.iter().any(|d| d.code() == e01009));
    }
}
