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

/// Kind expression AST (`*`, value kinds like `Int`, and arrow kinds `* -> *`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum KindExpr {
    Star,
    Value(String),
    Arrow(Box<Spanned<KindExpr>>, Box<Spanned<KindExpr>>),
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

/// Right-hand side of a function equation or `case` branch.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EqBody {
    Simple(Spanned<Expr>),
    Guarded(Vec<Spanned<GuardBranch>>),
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
        param: Box<Spanned<TypeExpr>>,
        effect: Option<EffectRowExpr>,
        ret: Box<Spanned<TypeExpr>>,
    },
    DepFun {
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

/// Parses an Emet module from source text, emitting all independent lex/parse diagnostics.
pub fn parse_module(file: &str, source: &str, bag: &mut DiagnosticBag) -> Option<Module> {
    let module = parse_module_recover(file, source, bag)?;
    if bag.has_errors(false) {
        None
    } else {
        Some(module)
    }
}

/// Temporary first-stage recorder of Emet ADR 0063: when `EMET_RECORD_PARSE_DIR` is set,
/// every source handed to the parser is written there under its content hash.
#[cfg(not(target_arch = "wasm32"))]
fn record_parse_source(source: &str) {
    let Some(dir) = std::env::var_os("EMET_RECORD_PARSE_DIR").filter(|d| !d.is_empty()) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let name = format!("{:016x}", crate::cst::source_hash(source));
    let path = dir.join(format!("{name}.emet"));
    if path.exists() {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    if std::fs::write(&tmp, source.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[cfg(target_arch = "wasm32")]
fn record_parse_source(_source: &str) {}

pub(crate) fn parse_module_recover(
    file: &str,
    source: &str,
    bag: &mut DiagnosticBag,
) -> Option<Module> {
    record_parse_source(source);
    if source.starts_with('\u{FEFF}') || source.contains('\r') {
        let _ = validate_source_bytes(file, source.as_bytes(), bag);
        return None;
    }

    let raw_tokens = lex(file, source, bag);
    let tokens = classify_newlines(raw_tokens);
    let mut parser = Parser {
        file,
        source,
        tokens: &tokens,
        pos: 0,
        bag,
        depth: 0,
        depth_exceeded: false,
    };
    Some(parser.parse_module())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokKind {
    RawNewline,
    SepNl,
    Lower(String),
    Upper(String),
    Wildcard,
    Keyword(&'static str),
    DisallowedKeyword(&'static str),
    NatLit(String),
    RatLit(String),
    CharLit(char),
    StringLit(String),
    SymbolLit(String),
    UnitLit,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    ColonColon,
    Arrow,
    FatArrow,
    Pow,
    Concat,
    EqEq,
    Neq,
    Le,
    Ge,
    AndAnd,
    OrOr,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Colon,
    Lt,
    Gt,
    Eq,
    Pipe,
    Comma,
    Semi,
    Question,
    Dot,
    At,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokKind,
    span: ByteRange,
}

pub(crate) const CORE_KEYWORDS: &[&str] = &[
    "pub",
    "data",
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
];

pub(crate) const DISALLOWED_KEYWORDS: &[&str] =
    &["as", "if", "then", "else", "for", "while", "let"];

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'\''
}

fn lex(file: &str, src: &str, bag: &mut DiagnosticBag) -> Vec<Token> {
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    let mut tokens = Vec::new();
    let mut prev_was_ws_or_open = true;

    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b' ' || b == b'\t' {
            pos += 1;
            prev_was_ws_or_open = true;
            continue;
        }
        if b == b'\n' {
            tokens.push(Token {
                kind: TokKind::RawNewline,
                span: ByteRange::new(pos, pos + 1),
            });
            pos += 1;
            prev_was_ws_or_open = true;
            continue;
        }
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            prev_was_ws_or_open = true;
            continue;
        }
        if let Some((end, msg)) = scan_disallowed_pragma_end(bytes, pos) {
            bag.push(
                Diagnostic::error(
                    DiagnosticCode::from_static("E01015"),
                    Span::from_source(file, src, pos, end),
                    msg,
                )
                .with_help(
                    "remove the pragma or use `@ident(...)` declaration annotations for host metadata",
                ),
            );
            pos = end;
            prev_was_ws_or_open = true;
            continue;
        }

        // Unit literal `()`
        if b == b'(' && bytes.get(pos + 1) == Some(&b')') {
            tokens.push(Token {
                kind: TokKind::UnitLit,
                span: ByteRange::new(pos, pos + 2),
            });
            pos += 2;
            prev_was_ws_or_open = false;
            continue;
        }

        // Symbol literal `:name` or `:"text"`
        if b == b':' && bytes.get(pos + 1) == Some(&b'"') {
            let start = pos;
            pos += 1;
            if let Some((s, next_pos)) = lex_quoted_string(file, src, pos, bag) {
                tokens.push(Token {
                    kind: TokKind::SymbolLit(s),
                    span: ByteRange::new(start, next_pos),
                });
                pos = next_pos;
            } else {
                pos = skip_to_eol(bytes, pos + 1);
            }
            prev_was_ws_or_open = false;
            continue;
        }
        if b == b':'
            && prev_was_ws_or_open
            && bytes.get(pos + 1).is_some_and(|&c| is_ident_start(c))
        {
            let start = pos;
            pos += 1;
            let name_start = pos;
            while pos < bytes.len() && is_ident_cont(bytes[pos]) {
                pos += 1;
            }
            tokens.push(Token {
                kind: TokKind::SymbolLit(src[name_start..pos].to_owned()),
                span: ByteRange::new(start, pos),
            });
            prev_was_ws_or_open = false;
            continue;
        }

        // String literal
        if b == b'"' {
            let start = pos;
            if let Some((s, next_pos)) = lex_quoted_string(file, src, pos, bag) {
                tokens.push(Token {
                    kind: TokKind::StringLit(s),
                    span: ByteRange::new(start, next_pos),
                });
                pos = next_pos;
            } else {
                pos = skip_to_eol(bytes, pos + 1);
            }
            prev_was_ws_or_open = false;
            continue;
        }

        // Char literal
        if b == b'\'' {
            let start = pos;
            if let Some((ch, next_pos)) = lex_char_lit(file, src, pos, bag) {
                tokens.push(Token {
                    kind: TokKind::CharLit(ch),
                    span: ByteRange::new(start, next_pos),
                });
                pos = next_pos;
            } else {
                pos = skip_to_eol(bytes, pos + 1);
            }
            prev_was_ws_or_open = false;
            continue;
        }

        // Reject leading-dot numbers like `.5`
        if b == b'.' && bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) {
            let start = pos;
            pos += 1;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01003"),
                Span::from_source(file, src, start, pos),
                format!(
                    "invalid numeric literal `{}` (leading dot is not allowed)",
                    &src[start..pos]
                ),
            ));
            prev_was_ws_or_open = false;
            continue;
        }

        // Numeric literals
        if b.is_ascii_digit() {
            let start = pos;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            let mut is_rat = false;
            let mut valid = true;
            if bytes.get(pos) == Some(&b'.') {
                is_rat = true;
                pos += 1;
                if bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                        pos += 1;
                    }
                } else {
                    valid = false;
                }
            }
            if matches!(bytes.get(pos), Some(&b'e' | &b'E')) {
                is_rat = true;
                if bytes[pos] == b'E' {
                    valid = false;
                }
                pos += 1;
                if matches!(bytes.get(pos), Some(&b'+' | &b'-')) {
                    pos += 1;
                }
                if bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                        pos += 1;
                    }
                } else {
                    valid = false;
                }
            }
            if bytes.get(pos).is_some_and(|&c| is_ident_cont(c)) {
                while pos < bytes.len() && is_ident_cont(bytes[pos]) {
                    pos += 1;
                }
                valid = false;
            }

            let lexeme = &src[start..pos];
            if !valid || parse_numeric_literal(lexeme).is_err() {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01003"),
                    Span::from_source(file, src, start, pos),
                    format!("invalid numeric literal `{lexeme}`"),
                ));
            } else if is_rat {
                tokens.push(Token {
                    kind: TokKind::RatLit(lexeme.to_owned()),
                    span: ByteRange::new(start, pos),
                });
            } else {
                tokens.push(Token {
                    kind: TokKind::NatLit(lexeme.to_owned()),
                    span: ByteRange::new(start, pos),
                });
            }
            prev_was_ws_or_open = false;
            continue;
        }

        // Identifiers and keywords
        if is_ident_start(b) {
            let start = pos;
            while pos < bytes.len() && is_ident_cont(bytes[pos]) {
                pos += 1;
            }
            let word = &src[start..pos];
            let kind = if word == "_" {
                TokKind::Wildcard
            } else if let Some(&kw) = DISALLOWED_KEYWORDS.iter().find(|&&k| k == word) {
                TokKind::DisallowedKeyword(kw)
            } else if let Some(&kw) = CORE_KEYWORDS.iter().find(|&&k| k == word) {
                TokKind::Keyword(kw)
            } else if word.as_bytes()[0].is_ascii_uppercase() {
                TokKind::Upper(word.to_owned())
            } else {
                TokKind::Lower(word.to_owned())
            };
            tokens.push(Token {
                kind,
                span: ByteRange::new(start, pos),
            });
            prev_was_ws_or_open = false;
            continue;
        }

        // Two-char operators
        if let Some((kind, len)) = match (b, bytes.get(pos + 1).copied()) {
            (b':', Some(b':')) => Some((TokKind::ColonColon, 2)),
            (b'-', Some(b'>')) => Some((TokKind::Arrow, 2)),
            (b'=', Some(b'>')) => Some((TokKind::FatArrow, 2)),
            (b'*', Some(b'*')) => Some((TokKind::Pow, 2)),
            (b'+', Some(b'+')) => Some((TokKind::Concat, 2)),
            (b'=', Some(b'=')) => Some((TokKind::EqEq, 2)),
            (b'/', Some(b'=')) => Some((TokKind::Neq, 2)),
            (b'<', Some(b'=')) => Some((TokKind::Le, 2)),
            (b'>', Some(b'=')) => Some((TokKind::Ge, 2)),
            (b'&', Some(b'&')) => Some((TokKind::AndAnd, 2)),
            (b'|', Some(b'|')) => Some((TokKind::OrOr, 2)),
            _ => None,
        } {
            tokens.push(Token {
                kind,
                span: ByteRange::new(pos, pos + len),
            });
            pos += len;
            prev_was_ws_or_open = true;
            continue;
        }

        // Single-char punctuation/operators
        let single = match b {
            b'(' => Some(TokKind::LParen),
            b')' => Some(TokKind::RParen),
            b'[' => Some(TokKind::LBracket),
            b']' => Some(TokKind::RBracket),
            b'{' => Some(TokKind::LBrace),
            b'}' => Some(TokKind::RBrace),
            b'+' => Some(TokKind::Plus),
            b'-' => Some(TokKind::Minus),
            b'*' => Some(TokKind::Star),
            b'/' => Some(TokKind::Slash),
            b'%' => Some(TokKind::Percent),
            b':' => Some(TokKind::Colon),
            b'<' => Some(TokKind::Lt),
            b'>' => Some(TokKind::Gt),
            b'=' => Some(TokKind::Eq),
            b'|' => Some(TokKind::Pipe),
            b',' => Some(TokKind::Comma),
            b';' => Some(TokKind::Semi),
            b'?' => Some(TokKind::Question),
            b'.' => Some(TokKind::Dot),
            b'@' => Some(TokKind::At),
            _ => None,
        };
        if let Some(kind) = single {
            let opens_or_op =
                !matches!(kind, TokKind::RParen | TokKind::RBracket | TokKind::RBrace);
            tokens.push(Token {
                kind,
                span: ByteRange::new(pos, pos + 1),
            });
            pos += 1;
            prev_was_ws_or_open = opens_or_op;
            continue;
        }

        let ch = src[pos..].chars().next().unwrap_or('?');
        let end = pos + ch.len_utf8();
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01009"),
            Span::from_source(file, src, pos, end),
            format!("unexpected character `{ch}`"),
        ));
        pos = end;
        prev_was_ws_or_open = false;
    }

    tokens
}

fn scan_disallowed_pragma_end(bytes: &[u8], start: usize) -> Option<(usize, &'static str)> {
    if bytes[start..].starts_with(b"{-#") {
        let search_from = start + 3;
        let end = match bytes[search_from..].windows(3).position(|w| w == b"#-}") {
            Some(rel_end) => search_from + rel_end + 3,
            None => skip_to_eol(bytes, search_from),
        };
        return Some((
            end,
            "compiler pragma directives (`{-# ... #-}`) are disallowed in Emet",
        ));
    }
    if bytes[start..].starts_with(b"#pragma")
        && !bytes.get(start + 7).is_some_and(|&c| is_ident_cont(c))
    {
        let end = skip_to_eol(bytes, start + 7);
        return Some((
            end,
            "compiler pragma directives (`#pragma`) are disallowed in Emet",
        ));
    }
    None
}

fn skip_to_eol(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && bytes[pos] != b'\n' {
        pos += 1;
    }
    pos
}

fn lex_quoted_string(
    file: &str,
    src: &str,
    start: usize,
    bag: &mut DiagnosticBag,
) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    let mut pos = start + 1;
    let mut out = String::new();
    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'"' {
            return Some((out, pos + 1));
        }
        if b == b'\n' {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01002"),
                Span::from_source(file, src, start, pos),
                "unterminated string literal before end of line",
            ));
            return None;
        }
        if b == b'\\' {
            let esc_start = pos;
            pos += 1;
            let ch = parse_escape(file, src, esc_start, &mut pos, bag)?;
            out.push(ch);
        } else {
            let ch = src[pos..].chars().next()?;
            out.push(ch);
            pos += ch.len_utf8();
        }
    }
    bag.push(Diagnostic::error(
        DiagnosticCode::from_static("E01002"),
        Span::from_source(file, src, start, pos),
        "unterminated string literal at end of file",
    ));
    None
}

fn lex_char_lit(
    file: &str,
    src: &str,
    start: usize,
    bag: &mut DiagnosticBag,
) -> Option<(char, usize)> {
    let bytes = src.as_bytes();
    let mut pos = start + 1;
    let mut chars = Vec::new();
    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'\'' {
            return if chars.len() == 1 {
                Some((chars[0], pos + 1))
            } else {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01006"),
                    Span::from_source(file, src, start, pos + 1),
                    "character literal must contain exactly one Unicode scalar value",
                ));
                None
            };
        }
        if b == b'\n' {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01002"),
                Span::from_source(file, src, start, pos),
                "unterminated character literal before end of line",
            ));
            return None;
        }
        if b == b'\\' {
            let esc_start = pos;
            pos += 1;
            let ch = parse_escape(file, src, esc_start, &mut pos, bag)?;
            chars.push(ch);
        } else {
            let ch = src[pos..].chars().next()?;
            chars.push(ch);
            pos += ch.len_utf8();
        }
    }
    bag.push(Diagnostic::error(
        DiagnosticCode::from_static("E01002"),
        Span::from_source(file, src, start, pos),
        "unterminated character literal at end of file",
    ));
    None
}

fn parse_escape(
    file: &str,
    src: &str,
    esc_start: usize,
    pos: &mut usize,
    bag: &mut DiagnosticBag,
) -> Option<char> {
    let bytes = src.as_bytes();
    let Some(&code) = bytes.get(*pos) else {
        bag.push(Diagnostic::error(
            DiagnosticCode::from_static("E01002"),
            Span::from_source(file, src, esc_start, *pos),
            "unterminated escape sequence",
        ));
        return None;
    };
    *pos += 1;
    match code {
        b'"' => Some('"'),
        b'\'' => Some('\''),
        b'\\' => Some('\\'),
        b'n' => Some('\n'),
        b't' => Some('\t'),
        b'u' => {
            if bytes.get(*pos) != Some(&b'{') {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01006"),
                    Span::from_source(file, src, esc_start, *pos),
                    "expected `{` after `\\u` escape",
                ));
                return None;
            }
            *pos += 1;
            let hex_start = *pos;
            while *pos < bytes.len() && bytes[*pos] != b'}' && bytes[*pos] != b'\n' {
                *pos += 1;
            }
            if bytes.get(*pos) != Some(&b'}') {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01006"),
                    Span::from_source(file, src, esc_start, *pos),
                    "unterminated `\\u{...}` escape",
                ));
                return None;
            }
            let hex = &src[hex_start..*pos];
            *pos += 1;
            if hex.is_empty() || hex.len() > 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01006"),
                    Span::from_source(file, src, esc_start, *pos),
                    format!("invalid Unicode escape `\\u{{{hex}}}`"),
                ));
                return None;
            }
            let scalar = u32::from_str_radix(hex, 16).ok()?;
            if (0xD800..=0xDFFF).contains(&scalar) || scalar > 0x10_FFFF {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E01006"),
                    Span::from_source(file, src, esc_start, *pos),
                    format!("invalid Unicode scalar value U+{scalar:04X}"),
                ));
                return None;
            }
            char::from_u32(scalar)
        }
        other => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E01006"),
                Span::from_source(file, src, esc_start, *pos),
                format!("unsupported escape sequence `\\{}`", other as char),
            ));
            None
        }
    }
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
    Other,
}

impl LayoutTokRole {
    fn from_tok_kind(kind: &TokKind) -> Self {
        match kind {
            TokKind::Keyword("class" | "instance" | "effect") => Self::ClassOrInstanceOrEffect,
            TokKind::Keyword("where") => Self::Where,
            TokKind::Keyword("of") => Self::Of,
            TokKind::Keyword("with") => Self::With,
            TokKind::LParen => Self::LParen,
            TokKind::RParen => Self::RParen,
            TokKind::LBracket => Self::LBracket,
            TokKind::RBracket => Self::RBracket,
            TokKind::LBrace => Self::LBrace,
            TokKind::RBrace => Self::RBrace,
            TokKind::ColonColon => Self::ColonColon,
            TokKind::Arrow => Self::Arrow,
            TokKind::FatArrow => Self::FatArrow,
            TokKind::Eq => Self::Eq,
            TokKind::Lt => Self::Lt,
            TokKind::Gt => Self::Gt,
            TokKind::Pipe => Self::Pipe,
            TokKind::Comma => Self::Comma,
            TokKind::Minus => Self::Minus,
            TokKind::Star => Self::Star,
            TokKind::At => Self::At,
            TokKind::Lower(_) => Self::LowerIdent,
            TokKind::UnitLit => Self::UnitLit,
            TokKind::Pow
            | TokKind::Slash
            | TokKind::Percent
            | TokKind::Plus
            | TokKind::Concat
            | TokKind::Colon
            | TokKind::EqEq
            | TokKind::Neq
            | TokKind::Le
            | TokKind::Ge
            | TokKind::AndAnd
            | TokKind::OrOr
            | TokKind::Question => Self::PreAndPostContOp,
            _ => Self::Other,
        }
    }

    pub(crate) fn from_op_or_word(op: Option<&str>, word: Option<&str>) -> Self {
        if let Some(w) = word {
            return match w {
                "class" | "instance" | "effect" => Self::ClassOrInstanceOrEffect,
                "where" => Self::Where,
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

fn scan_two_char_op(b0: u8, b1: Option<u8>) -> Option<&'static str> {
    match (b0, b1) {
        (b':', Some(b':')) => Some("::"),
        (b'-', Some(b'>')) => Some("->"),
        (b'=', Some(b'>')) => Some("=>"),
        (b'*', Some(b'*')) => Some("**"),
        (b'+', Some(b'+')) => Some("++"),
        (b'=', Some(b'=')) => Some("=="),
        (b'/', Some(b'=')) => Some("/="),
        (b'<', Some(b'=')) => Some("<="),
        (b'>', Some(b'=')) => Some(">="),
        (b'&', Some(b'&')) => Some("&&"),
        (b'|', Some(b'|')) => Some("||"),
        _ => None,
    }
}

fn scan_quoted_slice(src: &str, start: usize, quote: u8) -> usize {
    let bytes = src.as_bytes();
    let mut pos = start + 1;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'\n' {
            break;
        }
        if b == b'\\' {
            pos += 1;
            if pos < bytes.len() && bytes[pos] != b'\n' {
                let esc_len = src[pos..].chars().next().map_or(1, char::len_utf8);
                pos += esc_len;
            }
            continue;
        }
        let ch_len = src[pos..].chars().next().map_or(1, char::len_utf8);
        pos += ch_len;
        if b == quote {
            break;
        }
    }
    pos
}

/// Lossless token scanner shared with `crate::fmt` so no comments, literals,
/// symbols, or non-ASCII / unknown characters are dropped.
pub(crate) fn scan_lossless_tokens(src: &str) -> Vec<LosslessToken> {
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    let mut tokens = Vec::new();
    let mut prev_was_ws_or_open = true;

    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b' ' || b == b'\t' {
            pos += 1;
            prev_was_ws_or_open = true;
            continue;
        }
        if b == b'\n' {
            tokens.push(LosslessToken {
                kind: LosslessTokKind::Newline,
                span: ByteRange::new(pos, pos + 1),
            });
            pos += 1;
            prev_was_ws_or_open = true;
            continue;
        }
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            let start = pos;
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            let text = src[start..pos].trim_end().to_owned();
            tokens.push(LosslessToken {
                kind: LosslessTokKind::Comment(text),
                span: ByteRange::new(start, pos),
            });
            prev_was_ws_or_open = true;
            continue;
        }

        if b == b'(' && bytes.get(pos + 1) == Some(&b')') {
            tokens.push(LosslessToken {
                kind: LosslessTokKind::Word("()".to_owned()),
                span: ByteRange::new(pos, pos + 2),
            });
            pos += 2;
            prev_was_ws_or_open = false;
            continue;
        }

        if b == b':' && bytes.get(pos + 1) == Some(&b'"') {
            let start = pos;
            pos = scan_quoted_slice(src, pos + 1, b'"');
            tokens.push(LosslessToken {
                kind: LosslessTokKind::Symbol(src[start..pos].to_owned()),
                span: ByteRange::new(start, pos),
            });
            prev_was_ws_or_open = false;
            continue;
        }
        if b == b':'
            && prev_was_ws_or_open
            && bytes.get(pos + 1).is_some_and(|&c| is_ident_start(c))
        {
            let start = pos;
            pos += 1;
            while pos < bytes.len() && is_ident_cont(bytes[pos]) {
                pos += 1;
            }
            tokens.push(LosslessToken {
                kind: LosslessTokKind::Symbol(src[start..pos].to_owned()),
                span: ByteRange::new(start, pos),
            });
            prev_was_ws_or_open = false;
            continue;
        }

        if b == b'"' || b == b'\'' {
            let start = pos;
            pos = scan_quoted_slice(src, pos, b);
            tokens.push(LosslessToken {
                kind: LosslessTokKind::Quoted(src[start..pos].to_owned()),
                span: ByteRange::new(start, pos),
            });
            prev_was_ws_or_open = false;
            continue;
        }

        if b.is_ascii_digit() {
            let start = pos;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            if bytes.get(pos) == Some(&b'.') && bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) {
                pos += 1;
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
            }
            if matches!(bytes.get(pos), Some(&b'e' | &b'E')) {
                pos += 1;
                if matches!(bytes.get(pos), Some(&b'+' | &b'-')) {
                    pos += 1;
                }
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
            }
            tokens.push(LosslessToken {
                kind: LosslessTokKind::Number(src[start..pos].to_owned()),
                span: ByteRange::new(start, pos),
            });
            prev_was_ws_or_open = false;
            continue;
        }

        if is_ident_start(b) {
            let start = pos;
            while pos < bytes.len() && is_ident_cont(bytes[pos]) {
                pos += 1;
            }
            tokens.push(LosslessToken {
                kind: LosslessTokKind::Word(src[start..pos].to_owned()),
                span: ByteRange::new(start, pos),
            });
            prev_was_ws_or_open = false;
            continue;
        }

        if let Some(op) = scan_two_char_op(b, bytes.get(pos + 1).copied()) {
            tokens.push(LosslessToken {
                kind: LosslessTokKind::Op(op.to_owned()),
                span: ByteRange::new(pos, pos + 2),
            });
            pos += 2;
            prev_was_ws_or_open = true;
            continue;
        }

        let single = match b {
            b'(' => Some(LosslessTokKind::LParen),
            b')' => Some(LosslessTokKind::RParen),
            b'[' => Some(LosslessTokKind::LBracket),
            b']' => Some(LosslessTokKind::RBracket),
            b'{' => Some(LosslessTokKind::LBrace),
            b'}' => Some(LosslessTokKind::RBrace),
            b',' => Some(LosslessTokKind::Comma),
            b';' => Some(LosslessTokKind::Semi),
            b'.' => Some(LosslessTokKind::Dot),
            b'@' => Some(LosslessTokKind::At),
            b'+' | b'-' | b'*' | b'/' | b'%' | b':' | b'<' | b'>' | b'=' | b'|' | b'?' => {
                Some(LosslessTokKind::Op((b as char).to_string()))
            }
            _ => None,
        };
        if let Some(kind) = single {
            let opens_or_op = !matches!(
                kind,
                LosslessTokKind::RParen | LosslessTokKind::RBracket | LosslessTokKind::RBrace
            );
            tokens.push(LosslessToken {
                kind,
                span: ByteRange::new(pos, pos + 1),
            });
            pos += 1;
            prev_was_ws_or_open = opens_or_op;
            continue;
        }

        let start = pos;
        let first = src[pos..].chars().next().unwrap_or('?');
        pos += first.len_utf8();
        if !first.is_ascii() {
            while pos < bytes.len() {
                let Some(next_ch) = src[pos..].chars().next() else {
                    break;
                };
                if next_ch.is_ascii() || next_ch.is_whitespace() {
                    break;
                }
                pos += next_ch.len_utf8();
            }
        }
        tokens.push(LosslessToken {
            kind: LosslessTokKind::Other(src[start..pos].to_owned()),
            span: ByteRange::new(start, pos),
        });
        prev_was_ws_or_open = false;
    }

    tokens
}

fn classify_newlines(raw: Vec<Token>) -> Vec<Token> {
    let mut classifier = NewlineClassifier::new();
    let mut classified = Vec::with_capacity(raw.len());

    for (idx, tok) in raw.iter().enumerate() {
        match &tok.kind {
            TokKind::RawNewline => {
                let next_role = raw[idx + 1..]
                    .iter()
                    .find(|t| t.kind != TokKind::RawNewline)
                    .map(|t| LayoutTokRole::from_tok_kind(&t.kind));

                if classifier.step_newline(next_role) == NewlineKind::SepNl {
                    classified.push(Token {
                        kind: TokKind::SepNl,
                        span: tok.span,
                    });
                }
            }
            kind => {
                classifier.step_token(LayoutTokRole::from_tok_kind(kind));
                classified.push(tok.clone());
            }
        }
    }

    // Deduplicate SepNl and drop leading/trailing SepNl or SepNl directly inside block braces.
    let mut out: Vec<Token> = Vec::with_capacity(classified.len());
    for (idx, tok) in classified.iter().enumerate() {
        if tok.kind == TokKind::SepNl {
            let after_start_or_open = out.is_empty()
                || matches!(
                    out.last().map(|t| &t.kind),
                    Some(TokKind::SepNl | TokKind::LBrace)
                );
            let before_end_or_close = classified[idx + 1..]
                .iter()
                .find(|t| t.kind != TokKind::SepNl)
                .is_none_or(|t| t.kind == TokKind::RBrace);
            if after_start_or_open || before_end_or_close {
                continue;
            }
        }
        out.push(tok.clone());
    }
    out
}

struct Parser<'a> {
    file: &'a str,
    source: &'a str,
    tokens: &'a [Token],
    pos: usize,
    bag: &'a mut DiagnosticBag,
    depth: usize,
    depth_exceeded: bool,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_kind(&self) -> Option<&TokKind> {
        self.peek().map(|t| &t.kind)
    }

    fn peek_n(&self, n: usize) -> Option<&TokKind> {
        self.tokens.get(self.pos + n).map(|t| &t.kind)
    }

    fn eof_span(&self) -> ByteRange {
        let len = self.source.len();
        ByteRange::new(len, len)
    }

    fn cur_span(&self) -> ByteRange {
        self.peek().map_or_else(|| self.eof_span(), |t| t.span)
    }

    fn prev_span(&self) -> ByteRange {
        if self.pos > 0 {
            self.tokens[self.pos - 1].span
        } else {
            self.eof_span()
        }
    }

    fn err_span(&mut self, code: &'static str, span: ByteRange, msg: impl Into<String>) {
        self.bag.push(Diagnostic::error(
            DiagnosticCode::from_static(code),
            Span::from_source(self.file, self.source, span.start, span.end),
            msg,
        ));
    }

    fn enter_depth(&mut self) -> bool {
        let next = self.depth.saturating_add(1);
        if next > MAX_SYNTAX_DEPTH {
            if !self.depth_exceeded {
                self.depth_exceeded = true;
                self.err_span(
                    "E01009",
                    self.cur_span(),
                    format!("syntax nesting depth exceeds maximum of {MAX_SYNTAX_DEPTH}"),
                );
            }
            return false;
        }
        self.depth = next;
        true
    }

    fn with_depth<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if !self.enter_depth() {
            return None;
        }
        let res = f(self);
        self.depth -= 1;
        res
    }

    fn bump(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos).cloned()?;
        self.pos += 1;
        Some(tok)
    }

    fn skip_sep(&mut self) {
        while self.peek_kind() == Some(&TokKind::SepNl) {
            self.pos += 1;
        }
    }

    fn skip_sep_or_semi(&mut self) {
        while matches!(self.peek_kind(), Some(TokKind::SepNl | TokKind::Semi)) {
            self.pos += 1;
        }
    }

    fn skip_to_next_sep_or_rbrace(&mut self) {
        let mut depth = 0usize;
        while let Some(k) = self.peek_kind() {
            match k {
                TokKind::LParen | TokKind::LBracket | TokKind::LBrace => depth += 1,
                TokKind::RParen | TokKind::RBracket => depth = depth.saturating_sub(1),
                TokKind::RBrace => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                TokKind::SepNl | TokKind::Semi if depth == 0 => {
                    self.pos += 1;
                    break;
                }
                _ => {}
            }
            self.pos += 1;
        }
    }

    fn expect_kind(&mut self, expected: &TokKind, desc: &str) -> bool {
        if self.peek_kind() == Some(expected) {
            self.pos += 1;
            true
        } else {
            self.err_span("E01009", self.cur_span(), format!("expected {desc}"));
            false
        }
    }

    fn has_colon_qualified_next(&self) -> bool {
        self.peek_kind() == Some(&TokKind::ColonColon)
            && matches!(self.peek_n(1), Some(TokKind::Upper(_) | TokKind::Lower(_)))
    }

    fn parse_colon_qualified_segs(&mut self, first: String) -> Vec<String> {
        let mut segs = vec![first];
        while self.has_colon_qualified_next() {
            self.pos += 1;
            if let Some(TokKind::Upper(s) | TokKind::Lower(s)) = self.peek_kind().cloned() {
                segs.push(s);
                self.pos += 1;
            } else {
                break;
            }
        }
        segs
    }

    fn parse_module(&mut self) -> Module {
        let mut decls = Vec::new();
        loop {
            self.skip_sep();
            if self.peek().is_none() {
                break;
            }
            let start_pos = self.pos;
            if let Some(decl) = self.parse_top_decl() {
                decls.push(decl);
            } else if self.depth_exceeded {
                self.skip_to_next_sep_or_rbrace();
                if self.pos == start_pos && self.peek().is_some() {
                    self.pos += 1;
                }
                continue;
            } else if self.pos == start_pos {
                self.skip_to_next_sep_or_rbrace();
                if self.pos == start_pos && self.peek().is_some() {
                    self.pos += 1;
                }
            }
            if let Some(k) = self.peek_kind().cloned()
                && k != TokKind::SepNl
            {
                match k {
                    TokKind::DisallowedKeyword(kw) => {
                        self.err_span(
                            "E01004",
                            self.cur_span(),
                            format!("disallowed reserved keyword `{kw}`"),
                        );
                    }
                    TokKind::Keyword("in") => {
                        self.err_span(
                            "E01004",
                            self.cur_span(),
                            "standalone `in` is disallowed outside `assume ... in`",
                        );
                    }
                    _ => {
                        self.err_span(
                            "E01009",
                            self.cur_span(),
                            "unexpected trailing tokens on declaration line",
                        );
                    }
                }
                let before_skip = self.pos;
                self.skip_to_next_sep_or_rbrace();
                if self.pos == before_skip && self.peek().is_some() {
                    self.pos += 1;
                }
            }
        }
        Module { decls }
    }

    fn parse_visibility(&mut self) -> VisibilitySpec {
        if self.peek_kind() != Some(&TokKind::Keyword("pub")) {
            return VisibilitySpec::Private;
        }
        self.pos += 1;

        if self.peek_kind() != Some(&TokKind::LParen) {
            return VisibilitySpec::Pub;
        }
        self.pos += 1;
        let spec = match self.peek_kind().cloned() {
            Some(TokKind::Lower(w)) if w == "package" => {
                self.pos += 1;
                VisibilitySpec::PubPackage
            }
            Some(TokKind::Lower(w)) if w == "super" => {
                self.pos += 1;
                VisibilitySpec::PubSuper
            }
            Some(TokKind::Keyword("in")) => {
                self.pos += 1;
                let mut segs = Vec::new();
                while let Some(TokKind::Lower(s) | TokKind::Upper(s)) = self.peek_kind().cloned() {
                    segs.push(s);
                    self.pos += 1;
                    if self.peek_kind() == Some(&TokKind::ColonColon) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                VisibilitySpec::PubIn(segs)
            }
            _ => {
                self.err_span(
                    "E01009",
                    self.cur_span(),
                    "invalid `pub(...)` visibility scope",
                );
                VisibilitySpec::Pub
            }
        };
        let _ = self.expect_kind(&TokKind::RParen, "`)`");
        spec
    }

    fn parse_annotations(&mut self) -> Option<Vec<Annotation>> {
        let mut anns = Vec::new();
        while self.peek_kind() == Some(&TokKind::At) {
            anns.push(self.parse_annotation()?);
        }
        Some(anns)
    }

    fn parse_annotation(&mut self) -> Option<Annotation> {
        let at_tok = self.bump()?;
        let start = at_tok.span.start;
        let Some(name_tok) = self.peek().cloned() else {
            self.err_span(
                "E01009",
                at_tok.span,
                "expected annotation identifier after `@`",
            );
            return None;
        };
        let TokKind::Lower(name) = name_tok.kind else {
            self.err_span(
                "E01009",
                ByteRange::new(start, name_tok.span.end),
                "expected lowercase identifier immediately after `@`",
            );
            return None;
        };
        if name_tok.span.start != at_tok.span.end {
            self.err_span(
                "E01009",
                ByteRange::new(start, name_tok.span.end),
                "whitespace is not allowed between `@` and annotation identifier",
            );
            return None;
        }
        self.pos += 1;

        let mut args = Vec::new();
        if self.peek_kind() == Some(&TokKind::UnitLit) {
            self.pos += 1;
        } else if self.peek_kind() == Some(&TokKind::LParen) {
            self.pos += 1;
            if self.peek_kind() != Some(&TokKind::RParen) {
                loop {
                    args.push(self.parse_annotation_arg()?);
                    if self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
            }
            if !self.expect_kind(&TokKind::RParen, "`)` in annotation") {
                return None;
            }
        }
        Some(Annotation {
            name,
            args,
            span: ByteRange::new(start, self.prev_span().end),
        })
    }

    fn parse_annotation_arg(&mut self) -> Option<AnnotationArg> {
        match (self.peek_kind().cloned(), self.peek_n(1).cloned()) {
            (Some(TokKind::Lower(k)), Some(TokKind::Eq)) => {
                self.pos += 2;
                let value = self.parse_annotation_value()?;
                Some(AnnotationArg {
                    key: Some(k),
                    key_quoted: false,
                    value,
                })
            }
            (Some(TokKind::StringLit(k)), Some(TokKind::Eq)) => {
                self.pos += 2;
                let value = self.parse_annotation_value()?;
                Some(AnnotationArg {
                    key: Some(k),
                    key_quoted: true,
                    value,
                })
            }
            _ => {
                let value = self.parse_annotation_value()?;
                Some(AnnotationArg {
                    key: None,
                    key_quoted: false,
                    value,
                })
            }
        }
    }

    fn parse_annotation_value(&mut self) -> Option<AnnotationValue> {
        let Some(tok) = self.peek().cloned() else {
            self.err_span(
                "E01009",
                self.eof_span(),
                "unexpected end of input; expected annotation value",
            );
            return None;
        };
        match tok.kind {
            TokKind::Lower(s) => {
                self.pos += 1;
                Some(AnnotationValue::Ident(s))
            }
            TokKind::Upper(s) => {
                self.pos += 1;
                match s.as_str() {
                    "True" => Some(AnnotationValue::Bool(true)),
                    "False" => Some(AnnotationValue::Bool(false)),
                    _ => Some(AnnotationValue::Ident(s)),
                }
            }
            TokKind::NatLit(raw) => {
                self.pos += 1;
                match BigInt::from_decimal(&raw) {
                    Ok(n) => Some(AnnotationValue::Int(n)),
                    Err(e) => {
                        self.err_span("E01009", tok.span, format!("invalid integer `{raw}`: {e}"));
                        None
                    }
                }
            }
            TokKind::RatLit(raw) => {
                self.pos += 1;
                match BigRat::from_literal(&raw) {
                    Ok(r) => Some(AnnotationValue::Rat(r)),
                    Err(e) => {
                        self.err_span("E01009", tok.span, format!("invalid rational `{raw}`: {e}"));
                        None
                    }
                }
            }
            TokKind::Minus => {
                self.pos += 1;
                match self.peek().cloned() {
                    Some(Token {
                        kind: TokKind::NatLit(raw),
                        span,
                    }) => {
                        self.pos += 1;
                        match BigInt::from_decimal(&raw) {
                            Ok(n) => Some(AnnotationValue::Int(n.negate())),
                            Err(e) => {
                                self.err_span(
                                    "E01009",
                                    span,
                                    format!("invalid integer `-{raw}`: {e}"),
                                );
                                None
                            }
                        }
                    }
                    Some(Token {
                        kind: TokKind::RatLit(raw),
                        span,
                    }) => {
                        self.pos += 1;
                        match BigRat::from_literal(&raw) {
                            Ok(r) => Some(AnnotationValue::Rat(r.negate())),
                            Err(e) => {
                                self.err_span(
                                    "E01009",
                                    span,
                                    format!("invalid rational `-{raw}`: {e}"),
                                );
                                None
                            }
                        }
                    }
                    _ => {
                        self.err_span(
                            "E01009",
                            tok.span,
                            "expected numeric literal after `-` in annotation",
                        );
                        None
                    }
                }
            }
            TokKind::StringLit(s) => {
                self.pos += 1;
                Some(AnnotationValue::String(s))
            }
            TokKind::CharLit(c) => {
                self.pos += 1;
                Some(AnnotationValue::Char(c))
            }
            TokKind::SymbolLit(s) => {
                self.pos += 1;
                Some(AnnotationValue::Symbol(s))
            }
            TokKind::UnitLit => {
                self.pos += 1;
                Some(AnnotationValue::Unit)
            }
            TokKind::LBracket => {
                self.pos += 1;
                let mut elems = Vec::new();
                if self.peek_kind() != Some(&TokKind::RBracket) {
                    loop {
                        let elem = self.with_depth(Self::parse_annotation_value)?;
                        elems.push(elem);
                        if self.peek_kind() == Some(&TokKind::Comma) {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                }
                if !self.expect_kind(&TokKind::RBracket, "`]` in annotation list") {
                    return None;
                }
                Some(AnnotationValue::List(elems))
            }
            TokKind::LParen => {
                self.pos += 1;
                if self.peek_kind() == Some(&TokKind::RParen) {
                    self.pos += 1;
                    return Some(AnnotationValue::Unit);
                }
                let first = self.with_depth(Self::parse_annotation_value)?;
                if self.peek_kind() == Some(&TokKind::Comma) {
                    let mut elems = vec![first];
                    while self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                        let next = self.with_depth(Self::parse_annotation_value)?;
                        elems.push(next);
                    }
                    if !self.expect_kind(&TokKind::RParen, "`)` in annotation tuple") {
                        return None;
                    }
                    Some(AnnotationValue::Tuple(elems))
                } else {
                    if !self.expect_kind(&TokKind::RParen, "`)` in annotation value") {
                        return None;
                    }
                    Some(first)
                }
            }
            _ => {
                self.err_span("E01009", tok.span, "expected annotation value");
                None
            }
        }
    }

    fn parse_import_named_items(&mut self) -> Option<ImportItems> {
        self.pos += 1; // `{`
        let mut names = Vec::new();
        while let Some(k) = self.peek_kind().cloned() {
            match k {
                TokKind::RBrace => {
                    self.pos += 1;
                    return Some(ImportItems::Named(names));
                }
                TokKind::Lower(n) | TokKind::Upper(n) => {
                    names.push(n);
                    self.pos += 1;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        self.err_span("E01009", self.cur_span(), "unclosed `{` in import list");
        None
    }

    fn parse_top_decl(&mut self) -> Option<Spanned<Decl>> {
        let start = self.cur_span().start;
        let annotations = match self.parse_annotations() {
            Some(anns) => anns,
            None => {
                self.skip_to_next_sep_or_rbrace();
                return None;
            }
        };
        if annotations.is_empty()
            && let Some(TokKind::DisallowedKeyword(kw)) = self.peek_kind().cloned()
        {
            self.err_span(
                "E01004",
                self.cur_span(),
                format!("disallowed reserved keyword `{kw}`"),
            );
            self.skip_to_next_sep_or_rbrace();
            return None;
        }

        let vis = self.parse_visibility();
        match self.peek_kind().cloned() {
            Some(TokKind::Keyword("import")) => {
                self.pos += 1;
                let mut has_item_suffix = false;
                let mut items = ImportItems::Module;
                let target = match self.peek_kind().cloned() {
                    Some(TokKind::StringLit(p)) => {
                        self.pos += 1;
                        ImportTarget::RelativePath(p)
                    }
                    Some(TokKind::Lower(_) | TokKind::Upper(_)) => {
                        let mut segs = Vec::new();
                        while let Some(TokKind::Lower(s) | TokKind::Upper(s)) =
                            self.peek_kind().cloned()
                        {
                            segs.push(s);
                            self.pos += 1;
                            if self.peek_kind() == Some(&TokKind::ColonColon) {
                                self.pos += 1;
                                if self.peek_kind() == Some(&TokKind::LBrace) {
                                    has_item_suffix = true;
                                    let Some(parsed_items) = self.parse_import_named_items() else {
                                        self.skip_to_next_sep_or_rbrace();
                                        return None;
                                    };
                                    items = parsed_items;
                                    break;
                                } else if self.peek_kind() == Some(&TokKind::Star) {
                                    has_item_suffix = true;
                                    items = ImportItems::All;
                                    self.pos += 1;
                                    break;
                                }
                            } else {
                                break;
                            }
                        }
                        ImportTarget::ModulePath(segs)
                    }
                    _ => {
                        self.err_span("E01009", self.cur_span(), "expected import path");
                        self.skip_to_next_sep_or_rbrace();
                        return None;
                    }
                };
                let mut empty = false;
                if !has_item_suffix {
                    match self.peek_kind().cloned() {
                        Some(TokKind::UnitLit) => {
                            self.pos += 1;
                            empty = true;
                            items = ImportItems::Empty;
                        }
                        Some(TokKind::LParen) => {
                            self.pos += 1;
                            if self.peek_kind() == Some(&TokKind::RParen) {
                                self.pos += 1;
                                empty = true;
                                items = ImportItems::Empty;
                            } else {
                                let msg = if self.peek().is_none()
                                    || self.peek_kind() == Some(&TokKind::SepNl)
                                {
                                    "unclosed `(` in empty import; expected `)`"
                                } else {
                                    "empty import `()` cannot contain import items; use `::{...}` for named imports"
                                };
                                self.err_span("E01009", self.cur_span(), msg);
                                self.skip_to_next_sep_or_rbrace();
                                return None;
                            }
                        }
                        _ => {}
                    }
                } else if matches!(self.peek_kind(), Some(TokKind::UnitLit | TokKind::LParen)) {
                    self.err_span(
                        "E01009",
                        self.cur_span(),
                        "empty import `()` cannot be combined with `::{...}` or `::*`",
                    );
                    self.skip_to_next_sep_or_rbrace();
                    return None;
                }
                if let Some(k) = self.peek_kind()
                    && *k != TokKind::SepNl
                {
                    self.err_span(
                        "E01009",
                        self.cur_span(),
                        "unexpected trailing tokens on `import` declaration",
                    );
                    self.skip_to_next_sep_or_rbrace();
                    return None;
                }
                Some(Spanned::new(
                    Decl::Import {
                        annotations,
                        vis,
                        target,
                        items,
                        empty,
                    },
                    ByteRange::new(start, self.prev_span().end),
                ))
            }
            Some(TokKind::Keyword("data")) => self.parse_data_decl(start, annotations, vis),
            Some(TokKind::Keyword("type")) => self.parse_type_alias(start, annotations, vis),
            Some(TokKind::Keyword("class")) => self.parse_class_decl(start, annotations, vis),
            Some(TokKind::Keyword("effect")) => self.parse_effect_decl(start, annotations, vis),
            Some(TokKind::Keyword("instance")) => {
                if vis != VisibilitySpec::Private {
                    self.err_span(
                        "E01009",
                        ByteRange::new(start, self.cur_span().end),
                        "visibility modifier is not allowed on `instance` declaration",
                    );
                }
                self.parse_instance_decl(start, annotations)
            }
            Some(TokKind::Keyword("default")) => {
                if vis != VisibilitySpec::Private {
                    self.err_span(
                        "E01009",
                        ByteRange::new(start, self.cur_span().end),
                        "visibility modifier is not allowed on `default` declaration",
                    );
                }
                self.parse_default_decl(start, annotations)
            }
            Some(TokKind::Keyword("lazy")) => {
                self.pos += 1;
                self.parse_sig_or_eq(start, annotations, vis, true)
            }
            Some(TokKind::Lower(_)) => self.parse_sig_or_eq(start, annotations, vis, false),
            Some(TokKind::DisallowedKeyword(kw)) => {
                self.err_span(
                    "E01004",
                    self.cur_span(),
                    format!("disallowed reserved keyword `{kw}`"),
                );
                self.skip_to_next_sep_or_rbrace();
                None
            }
            Some(_) => {
                self.err_span("E01009", self.cur_span(), "expected top-level declaration");
                self.skip_to_next_sep_or_rbrace();
                None
            }
            None => {
                if !annotations.is_empty() || vis != VisibilitySpec::Private {
                    self.err_span(
                        "E01009",
                        self.eof_span(),
                        "expected top-level declaration after annotation or visibility modifier",
                    );
                }
                None
            }
        }
    }

    fn parse_kind_expr(&mut self) -> Option<Spanned<KindExpr>> {
        let lhs = self.parse_kind_atom()?;
        if self.peek_kind() == Some(&TokKind::Arrow) {
            self.pos += 1;
            let rhs = self.with_depth(|p| p.parse_kind_expr())?;
            let span = ByteRange::new(lhs.span.start, rhs.span.end);
            return Some(Spanned::new(
                KindExpr::Arrow(Box::new(lhs), Box::new(rhs)),
                span,
            ));
        }
        Some(lhs)
    }

    fn parse_kind_atom(&mut self) -> Option<Spanned<KindExpr>> {
        match self.peek_kind().cloned()? {
            TokKind::Star => {
                let sp = self.bump()?.span;
                Some(Spanned::new(KindExpr::Star, sp))
            }
            TokKind::Upper(name) => {
                let sp = self.bump()?.span;
                Some(Spanned::new(KindExpr::Value(name), sp))
            }
            TokKind::LParen => {
                self.pos += 1;
                let inner = self.with_depth(|p| p.parse_kind_expr())?;
                let _ = self.expect_kind(&TokKind::RParen, "`)` in kind");
                Some(inner)
            }
            _ => {
                self.err_span("E01009", self.cur_span(), "expected kind expression");
                None
            }
        }
    }

    fn parse_type_params(&mut self) -> Vec<TypeParam> {
        let mut params = Vec::new();
        loop {
            match self.peek_kind().cloned() {
                Some(TokKind::Lower(p)) => {
                    params.push(TypeParam::unannotated(p));
                    self.pos += 1;
                }
                Some(TokKind::LParen)
                    if matches!(self.peek_n(1), Some(TokKind::Lower(_)))
                        && self.peek_n(2) == Some(&TokKind::ColonColon) =>
                {
                    self.pos += 1; // `(`
                    let Some(TokKind::Lower(name)) = self.bump().map(|t| t.kind) else {
                        break;
                    };
                    self.pos += 1; // `::`
                    let Some(kind) = self.parse_kind_expr() else {
                        break;
                    };
                    let _ = self.expect_kind(&TokKind::RParen, "`)` after kinded parameter");
                    params.push(TypeParam {
                        name,
                        kind: Some(kind),
                    });
                }
                _ => break,
            }
        }
        params
    }

    fn parse_data_decl(
        &mut self,
        start: usize,
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
    ) -> Option<Spanned<Decl>> {
        self.pos += 1;
        let Some(TokKind::Upper(name)) = self.peek_kind().cloned() else {
            self.err_span("E01009", self.cur_span(), "expected type name after `data`");
            self.skip_to_next_sep_or_rbrace();
            return None;
        };
        self.pos += 1;

        let params = self.parse_type_params();

        let mut ctors = Vec::new();
        if self.peek_kind() == Some(&TokKind::Keyword("where")) {
            self.pos += 1;
            if !self.expect_kind(&TokKind::LBrace, "`{` after `data ... where`") {
                self.skip_to_next_sep_or_rbrace();
                return None;
            }
            loop {
                self.skip_sep();
                if self.peek_kind() == Some(&TokKind::RBrace) {
                    self.pos += 1;
                    break;
                }
                if self.peek().is_none() {
                    self.err_span(
                        "E01009",
                        self.cur_span(),
                        "unterminated `data ... where { ... }` block",
                    );
                    break;
                }
                let cstart = self.cur_span().start;
                let Some(TokKind::Upper(cname)) = self.peek_kind().cloned() else {
                    self.err_span(
                        "E01009",
                        self.cur_span(),
                        "expected GADT constructor name in `where` block",
                    );
                    self.skip_to_next_sep_or_rbrace();
                    continue;
                };
                self.pos += 1;
                if !self.expect_kind(&TokKind::ColonColon, "`::` in GADT constructor") {
                    self.skip_to_next_sep_or_rbrace();
                    continue;
                }
                let Some(cty) = self.parse_type_expr() else {
                    self.skip_to_next_sep_or_rbrace();
                    continue;
                };
                let cend = self.prev_span().end;
                ctors.push(Spanned::new(
                    DataCtor {
                        name: cname,
                        kind: CtorKind::Gadt(cty),
                    },
                    ByteRange::new(cstart, cend),
                ));
            }
        } else if self.peek_kind() == Some(&TokKind::Eq) {
            self.pos += 1;
            loop {
                let ctor = self.parse_data_ctor()?;
                ctors.push(ctor);
                if self.peek_kind() == Some(&TokKind::Pipe) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        let mut deriving = Vec::new();
        if self.peek_kind() == Some(&TokKind::Keyword("deriving")) {
            self.pos += 1;
            if self.peek_kind() == Some(&TokKind::LParen) {
                self.pos += 1;
                while let Some(TokKind::Upper(cls)) = self.peek_kind().cloned() {
                    deriving.push(cls);
                    self.pos += 1;
                    if self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                let _ = self.expect_kind(&TokKind::RParen, "`)`");
            } else if let Some(TokKind::Upper(cls)) = self.peek_kind().cloned() {
                deriving.push(cls);
                self.pos += 1;
            }
        }

        Some(Spanned::new(
            Decl::Data {
                annotations,
                vis,
                name,
                params,
                ctors,
                deriving,
            },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_data_ctor(&mut self) -> Option<Spanned<DataCtor>> {
        let start = self.cur_span().start;
        let Some(TokKind::Upper(name)) = self.peek_kind().cloned() else {
            self.err_span("E01009", self.cur_span(), "expected constructor name");
            return None;
        };
        self.pos += 1;

        if self.peek_kind() == Some(&TokKind::ColonColon) {
            self.pos += 1;
            let ty = self.parse_type_expr()?;
            return Some(Spanned::new(
                DataCtor {
                    name,
                    kind: CtorKind::Gadt(ty),
                },
                ByteRange::new(start, self.prev_span().end),
            ));
        }

        if self.peek_kind() == Some(&TokKind::LBrace) {
            self.pos += 1;
            let mut fields = Vec::new();
            if self.peek_kind() == Some(&TokKind::RBrace) {
                let close_span = self.cur_span();
                self.pos += 1;
                self.err_span(
                    "E01011",
                    ByteRange::new(start, close_span.end),
                    format!("empty record constructor `{name} {{}}` is not allowed"),
                );
                return Some(Spanned::new(
                    DataCtor {
                        name,
                        kind: CtorKind::Record(fields),
                    },
                    ByteRange::new(start, close_span.end),
                ));
            }
            loop {
                let fstart = self.cur_span().start;
                let fvis = self.parse_visibility();
                let Some(TokKind::Lower(fname)) = self.peek_kind().cloned() else {
                    self.err_span("E01009", self.cur_span(), "expected record field name");
                    break;
                };
                self.pos += 1;
                if !self.expect_kind(&TokKind::ColonColon, "`::`") {
                    break;
                }
                let fty = self.parse_type_expr()?;
                let fend = self.prev_span().end;
                fields.push(Spanned::new(
                    RecordField {
                        vis: fvis,
                        name: fname,
                        ty: fty,
                    },
                    ByteRange::new(fstart, fend),
                ));
                if self.peek_kind() == Some(&TokKind::Comma) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let _ = self.expect_kind(&TokKind::RBrace, "`}`");
            return Some(Spanned::new(
                DataCtor {
                    name,
                    kind: CtorKind::Record(fields),
                },
                ByteRange::new(start, self.prev_span().end),
            ));
        }

        let mut args = Vec::new();
        while let Some(arg) = self.try_parse_type_atom() {
            args.push(arg);
        }
        Some(Spanned::new(
            DataCtor {
                name,
                kind: CtorKind::Positional(args),
            },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_type_alias(
        &mut self,
        start: usize,
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
    ) -> Option<Spanned<Decl>> {
        self.pos += 1;
        let Some(TokKind::Upper(name)) = self.peek_kind().cloned() else {
            self.err_span("E01009", self.cur_span(), "expected type name after `type`");
            self.skip_to_next_sep_or_rbrace();
            return None;
        };
        self.pos += 1;
        let params = self.parse_type_params();
        if !self.expect_kind(&TokKind::Eq, "`=`") {
            self.skip_to_next_sep_or_rbrace();
            return None;
        }
        let ty = if self.peek_kind() == Some(&TokKind::Lt) {
            let row_start = self.cur_span().start;
            let effect = self.parse_effect_row();
            let row_end = self.prev_span().end;
            if matches!(self.peek_kind(), None | Some(TokKind::SepNl)) {
                Spanned::new(
                    TypeExpr::EffectAnnotated {
                        effect,
                        ty: Box::new(Spanned::new(
                            TypeExpr::Unit,
                            ByteRange::new(row_start, row_end),
                        )),
                    },
                    ByteRange::new(row_start, row_end),
                )
            } else {
                let inner = self.with_depth(|p| p.parse_type_expr())?;
                let span = ByteRange::new(row_start, inner.span.end);
                Spanned::new(
                    TypeExpr::EffectAnnotated {
                        effect,
                        ty: Box::new(inner),
                    },
                    span,
                )
            }
        } else {
            self.parse_type_expr()?
        };
        Some(Spanned::new(
            Decl::TypeAlias {
                annotations,
                vis,
                name,
                params,
                ty,
            },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn has_fat_arrow_before_block(&self) -> bool {
        let mut depth = 0usize;
        let mut i = self.pos;
        while let Some(tok) = self.tokens.get(i) {
            match &tok.kind {
                TokKind::LParen | TokKind::LBracket => depth += 1,
                TokKind::RParen | TokKind::RBracket => depth = depth.saturating_sub(1),
                TokKind::FatArrow if depth == 0 => return true,
                TokKind::LBrace | TokKind::Keyword("where") | TokKind::SepNl if depth == 0 => {
                    return false;
                }
                _ => {}
            }
            i += 1;
        }
        false
    }

    fn parse_constraints_prefix(&mut self) -> Option<Vec<Spanned<TypeConstraint>>> {
        if !self.has_fat_arrow_before_block() {
            return Some(Vec::new());
        }
        let lhs = self.parse_type_app()?;
        if !self.expect_kind(&TokKind::FatArrow, "`=>`") {
            return None;
        }
        self.type_expr_to_constraints(lhs)
    }

    fn type_expr_to_constraints(
        &mut self,
        expr: Spanned<TypeExpr>,
    ) -> Option<Vec<Spanned<TypeConstraint>>> {
        match expr.node {
            TypeExpr::Tuple(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.single_type_constraint(item)?);
                }
                Some(out)
            }
            _ => Some(vec![self.single_type_constraint(expr)?]),
        }
    }

    fn single_type_constraint(
        &mut self,
        expr: Spanned<TypeExpr>,
    ) -> Option<Spanned<TypeConstraint>> {
        let span = expr.span;
        let mut args = Vec::new();
        let mut cur = expr.node;
        while let TypeExpr::App(f, a) = cur {
            args.push(*a);
            cur = f.node;
        }
        args.reverse();
        if let TypeExpr::Con(class_name) = cur {
            Some(Spanned::new(TypeConstraint { class_name, args }, span))
        } else {
            self.err_span(
                "E01009",
                span,
                "expected type class constraint `Class arg...`",
            );
            None
        }
    }

    fn parse_class_decl(
        &mut self,
        start: usize,
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
    ) -> Option<Spanned<Decl>> {
        self.pos += 1; // consume `class`
        let supers = self.parse_constraints_prefix()?;
        let Some(TokKind::Upper(name)) = self.peek_kind().cloned() else {
            self.err_span(
                "E01009",
                self.cur_span(),
                "expected class name after `class`",
            );
            self.skip_to_next_sep_or_rbrace();
            return None;
        };
        self.pos += 1;
        let params = self.parse_type_params();
        let mut methods = Vec::new();
        let mut defaults = Vec::new();
        if self.peek_kind() == Some(&TokKind::Keyword("where")) {
            self.pos += 1;
        }
        if self.peek_kind() == Some(&TokKind::LBrace) {
            self.pos += 1;
            loop {
                self.skip_sep_or_semi();
                if self.peek_kind() == Some(&TokKind::RBrace) {
                    self.pos += 1;
                    break;
                }
                if self.peek().is_none() {
                    self.err_span("E01009", self.cur_span(), "unterminated `class` block");
                    break;
                }
                let istart = self.cur_span().start;
                let Some(TokKind::Lower(mname)) = self.peek_kind().cloned() else {
                    self.err_span("E01009", self.cur_span(), "expected method name in `class`");
                    self.skip_to_next_sep_or_rbrace();
                    continue;
                };
                if self.peek_n(1) == Some(&TokKind::ColonColon) {
                    self.pos += 2;
                    if let Some(ty) = self.parse_type_expr() {
                        methods.push(Spanned::new(
                            ClassMethodSig { name: mname, ty },
                            ByteRange::new(istart, self.prev_span().end),
                        ));
                    }
                } else if let Some(eq) = self.parse_fun_eq_after_name(mname, false) {
                    defaults.push(Spanned::new(
                        eq,
                        ByteRange::new(istart, self.prev_span().end),
                    ));
                }
            }
        }
        Some(Spanned::new(
            Decl::Class {
                annotations,
                vis,
                supers,
                name,
                params,
                methods,
                defaults,
            },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_effect_decl(
        &mut self,
        start: usize,
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
    ) -> Option<Spanned<Decl>> {
        self.pos += 1; // consume `effect`
        let Some(TokKind::Upper(name)) = self.peek_kind().cloned() else {
            self.err_span(
                "E01009",
                self.cur_span(),
                "expected effect name after `effect`",
            );
            self.skip_to_next_sep_or_rbrace();
            return None;
        };
        self.pos += 1;
        let params = self.parse_type_params();
        if self.peek_kind() == Some(&TokKind::Keyword("where")) {
            self.pos += 1;
        }
        let mut ops = Vec::new();
        if self.peek_kind() == Some(&TokKind::LBrace) {
            self.pos += 1;
            loop {
                self.skip_sep_or_semi();
                if self.peek_kind() == Some(&TokKind::RBrace) {
                    self.pos += 1;
                    break;
                }
                if self.peek().is_none() {
                    self.err_span("E01009", self.cur_span(), "unterminated `effect` block");
                    break;
                }
                let istart = self.cur_span().start;
                let Some(TokKind::Lower(op_name)) = self.peek_kind().cloned() else {
                    self.err_span(
                        "E01009",
                        self.cur_span(),
                        "expected operation name in `effect` block",
                    );
                    self.skip_to_next_sep_or_rbrace();
                    continue;
                };
                self.pos += 1;
                if !self.expect_kind(&TokKind::ColonColon, "`::` in effect operation") {
                    self.skip_to_next_sep_or_rbrace();
                    continue;
                }
                if let Some(ty) = self.parse_type_expr() {
                    ops.push(Spanned::new(
                        EffectOpSig { name: op_name, ty },
                        ByteRange::new(istart, self.prev_span().end),
                    ));
                } else {
                    self.skip_to_next_sep_or_rbrace();
                }
            }
        } else {
            self.err_span(
                "E01009",
                self.cur_span(),
                "expected `{` in `effect` declaration",
            );
        }
        Some(Spanned::new(
            Decl::Effect {
                annotations,
                vis,
                name,
                params,
                ops,
            },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_instance_decl(
        &mut self,
        start: usize,
        annotations: Vec<Annotation>,
    ) -> Option<Spanned<Decl>> {
        self.pos += 1; // consume `instance`
        let constraints = self.parse_constraints_prefix()?;
        let Some(TokKind::Upper(class_name)) = self.peek_kind().cloned() else {
            self.err_span(
                "E01009",
                self.cur_span(),
                "expected class name after `instance`",
            );
            self.skip_to_next_sep_or_rbrace();
            return None;
        };
        self.pos += 1;
        let mut args = Vec::new();
        while !matches!(
            self.peek_kind(),
            Some(TokKind::Keyword("where") | TokKind::LBrace | TokKind::SepNl) | None
        ) {
            let Some(arg) = self.try_parse_type_atom() else {
                break;
            };
            args.push(arg);
        }
        let mut methods = Vec::new();
        if self.peek_kind() == Some(&TokKind::Keyword("where")) {
            self.pos += 1;
        }
        if self.peek_kind() == Some(&TokKind::LBrace) {
            self.pos += 1;
            loop {
                self.skip_sep_or_semi();
                if self.peek_kind() == Some(&TokKind::RBrace) {
                    self.pos += 1;
                    break;
                }
                if self.peek().is_none() {
                    self.err_span("E01009", self.cur_span(), "unterminated `instance` block");
                    break;
                }
                let istart = self.cur_span().start;
                let Some(TokKind::Lower(mname)) = self.peek_kind().cloned() else {
                    self.err_span(
                        "E01009",
                        self.cur_span(),
                        "expected method implementation in `instance`",
                    );
                    self.skip_to_next_sep_or_rbrace();
                    continue;
                };
                if let Some(eq) = self.parse_fun_eq_after_name(mname, false) {
                    methods.push(Spanned::new(
                        eq,
                        ByteRange::new(istart, self.prev_span().end),
                    ));
                }
            }
        }
        Some(Spanned::new(
            Decl::Instance {
                annotations,
                constraints,
                class_name,
                args,
                methods,
            },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_default_decl(
        &mut self,
        start: usize,
        annotations: Vec<Annotation>,
    ) -> Option<Spanned<Decl>> {
        self.pos += 1; // consume `default`
        let mut types = Vec::new();
        if self.peek_kind() == Some(&TokKind::LParen) {
            self.pos += 1;
            if self.peek_kind() != Some(&TokKind::RParen) {
                loop {
                    types.push(self.parse_type_expr()?);
                    if self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
            }
            let _ = self.expect_kind(&TokKind::RParen, "`)` in `default`");
        } else {
            types.push(self.parse_type_expr()?);
        }
        Some(Spanned::new(
            Decl::Default { annotations, types },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_sig_or_eq(
        &mut self,
        start: usize,
        annotations: Vec<Annotation>,
        vis: VisibilitySpec,
        is_lazy: bool,
    ) -> Option<Spanned<Decl>> {
        let Some(TokKind::Lower(name)) = self.peek_kind().cloned() else {
            self.err_span("E01009", self.cur_span(), "expected binding name");
            self.skip_to_next_sep_or_rbrace();
            return None;
        };
        if self.peek_n(1) == Some(&TokKind::ColonColon) {
            self.pos += 2;
            let ty = self.parse_type_expr()?;
            return Some(Spanned::new(
                Decl::TypeSig {
                    annotations,
                    vis,
                    name,
                    is_lazy,
                    ty,
                },
                ByteRange::new(start, self.prev_span().end),
            ));
        }

        if vis != VisibilitySpec::Private {
            self.err_span(
                "E01009",
                ByteRange::new(start, self.cur_span().end),
                "visibility modifier belongs on type signature, not equation",
            );
        }
        let mut eq = self.parse_fun_eq_after_name(name, is_lazy)?;
        eq.annotations = annotations;
        Some(Spanned::new(
            Decl::FunEq(eq),
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_fun_eq_after_name(&mut self, name: String, is_lazy: bool) -> Option<FunEq> {
        self.pos += 1; // consume function name
        let mut params = Vec::new();
        while !matches!(
            self.peek_kind(),
            Some(TokKind::Eq | TokKind::Pipe | TokKind::SepNl | TokKind::RBrace) | None
        ) {
            let pat = self.parse_pat_atom()?;
            params.push(pat);
        }

        let body = self.parse_eq_body()?;
        let mut where_clauses = Vec::new();
        while self.peek_kind() == Some(&TokKind::Keyword("where")) {
            let wstart = self.cur_span().start;
            let items = self.with_depth(|p| p.parse_where_block())?;
            where_clauses.push(Spanned::new(
                items,
                ByteRange::new(wstart, self.prev_span().end),
            ));
        }
        if where_clauses.len() > 1 {
            self.err_span(
                "E01008",
                where_clauses[1].span,
                "multiple `where` clauses on a single equation are not allowed",
            );
        }

        Some(FunEq {
            annotations: Vec::new(),
            name,
            is_lazy,
            params,
            body,
            where_clauses,
        })
    }

    fn parse_eq_body(&mut self) -> Option<EqBody> {
        if self.peek_kind() == Some(&TokKind::Eq) {
            self.pos += 1;
            let expr = self.parse_expr()?;
            return Some(EqBody::Simple(expr));
        }
        if self.peek_kind() == Some(&TokKind::Pipe) {
            let mut branches = Vec::new();
            while self.peek_kind() == Some(&TokKind::Pipe) {
                let gstart = self.cur_span().start;
                self.pos += 1;
                let cond = if self.peek_kind() == Some(&TokKind::Keyword("otherwise")) {
                    let sp = self.cur_span();
                    self.pos += 1;
                    Spanned::new(GuardCond::Otherwise, sp)
                } else {
                    let expr = self.parse_expr()?;
                    let sp = expr.span;
                    Spanned::new(GuardCond::Expr(expr), sp)
                };
                if !self.expect_kind(&TokKind::Eq, "`=`") {
                    return None;
                }
                let body = self.parse_expr()?;
                branches.push(Spanned::new(
                    GuardBranch { cond, body },
                    ByteRange::new(gstart, self.prev_span().end),
                ));
            }
            return Some(EqBody::Guarded(branches));
        }
        self.err_span("E01009", self.cur_span(), "expected `=` or guard `|`");
        None
    }

    fn parse_where_block(&mut self) -> Option<Vec<Spanned<WhereItem>>> {
        self.pos += 1; // consume `where`
        if !self.expect_kind(&TokKind::LBrace, "`{` after `where`") {
            return None;
        }
        let mut items = Vec::new();
        loop {
            self.skip_sep_or_semi();
            if self.peek_kind() == Some(&TokKind::RBrace) {
                self.pos += 1;
                break;
            }
            if self.peek().is_none() {
                self.err_span(
                    "E01009",
                    self.cur_span(),
                    "unterminated `where { ... }` block",
                );
                break;
            }
            let istart = self.cur_span().start;
            let is_lazy = if self.peek_kind() == Some(&TokKind::Keyword("lazy")) {
                self.pos += 1;
                true
            } else {
                false
            };
            let Some(TokKind::Lower(name)) = self.peek_kind().cloned() else {
                self.err_span(
                    "E01009",
                    self.cur_span(),
                    "expected binding in `where` block",
                );
                self.skip_to_next_sep_or_rbrace();
                continue;
            };
            if self.peek_n(1) == Some(&TokKind::ColonColon) {
                self.pos += 2;
                if let Some(ty) = self.parse_type_expr() {
                    items.push(Spanned::new(
                        WhereItem::Sig { name, is_lazy, ty },
                        ByteRange::new(istart, self.prev_span().end),
                    ));
                }
            } else if let Some(eq) = self.parse_fun_eq_after_name(name, is_lazy) {
                for wc in &eq.where_clauses {
                    self.err_span(
                        "E01008",
                        wc.span,
                        "nested `where` inside a `where` binding is not allowed",
                    );
                }
                items.push(Spanned::new(
                    WhereItem::Eq(eq),
                    ByteRange::new(istart, self.prev_span().end),
                ));
            }
        }
        Some(items)
    }

    fn is_dep_fun_param(&self) -> bool {
        let (Some(t1), Some(t2), Some(t3)) = (
            self.tokens.get(self.pos + 1),
            self.tokens.get(self.pos + 2),
            self.tokens.get(self.pos + 3),
        ) else {
            return false;
        };
        if self.peek_kind() != Some(&TokKind::LParen)
            || !matches!(t1.kind, TokKind::Lower(_))
            || t2.kind != TokKind::ColonColon
        {
            return false;
        }
        if t1.span.end == t2.span.start && t2.span.end == t3.span.start {
            return false;
        }
        let mut depth = 0usize;
        let mut i = self.pos;
        while let Some(tok) = self.tokens.get(i) {
            match tok.kind {
                TokKind::LParen => depth += 1,
                TokKind::RParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return self.tokens.get(i + 1).map(|t| &t.kind) == Some(&TokKind::Arrow);
                    }
                }
                _ => {}
            }
            i += 1;
        }
        false
    }

    fn is_refinement_brace(&self) -> bool {
        if self.peek_kind() != Some(&TokKind::LBrace)
            || !matches!(self.peek_n(1), Some(TokKind::Lower(_)))
            || self.peek_n(2) != Some(&TokKind::ColonColon)
        {
            return false;
        }
        let mut depth = 0usize;
        let mut i = self.pos + 3;
        while let Some(tok) = self.tokens.get(i) {
            match &tok.kind {
                TokKind::LParen | TokKind::LBracket | TokKind::LBrace => depth += 1,
                TokKind::RParen | TokKind::RBracket => depth = depth.saturating_sub(1),
                TokKind::RBrace => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                TokKind::SepNl | TokKind::Eq if depth == 0 => return false,
                TokKind::Pipe if depth == 0 => return true,
                _ => {}
            }
            i += 1;
        }
        false
    }

    fn parse_type_expr(&mut self) -> Option<Spanned<TypeExpr>> {
        match self.peek_kind() {
            Some(TokKind::Lt) => return self.parse_effect_annotated_type(),
            Some(TokKind::LParen) if self.is_dep_fun_param() => {
                return self.parse_dep_fun_type();
            }
            _ => {}
        }

        let lhs = self.parse_type_binop(1)?;
        match self.peek_kind() {
            Some(TokKind::FatArrow) => self.finish_constrained_type(lhs),
            Some(TokKind::Arrow) => self.finish_fun_type(lhs),
            _ => Some(lhs),
        }
    }

    #[inline(never)]
    fn finish_constrained_type(&mut self, lhs: Spanned<TypeExpr>) -> Option<Spanned<TypeExpr>> {
        self.pos += 1;
        let constraints = self.type_expr_to_constraints(lhs)?;
        if !self.enter_depth() {
            return None;
        }
        let rhs = self.parse_type_expr();
        self.depth -= 1;
        let rhs = rhs?;
        let span = ByteRange::new(
            constraints.first().map_or(rhs.span.start, |c| c.span.start),
            rhs.span.end,
        );
        Some(Spanned::new(
            TypeExpr::Constrained {
                constraints,
                ty: Box::new(rhs),
            },
            span,
        ))
    }

    #[inline(never)]
    fn finish_fun_type(&mut self, lhs: Spanned<TypeExpr>) -> Option<Spanned<TypeExpr>> {
        self.pos += 1;
        let effect = if self.peek_kind() == Some(&TokKind::Lt) {
            Some(self.parse_effect_row())
        } else {
            None
        };
        if !self.enter_depth() {
            return None;
        }
        let rhs = self.parse_type_expr();
        self.depth -= 1;
        let rhs = rhs?;
        let span = ByteRange::new(lhs.span.start, rhs.span.end);
        Some(Spanned::new(
            TypeExpr::Fun {
                param: Box::new(lhs),
                effect,
                ret: Box::new(rhs),
            },
            span,
        ))
    }

    #[inline(never)]
    fn parse_effect_annotated_type(&mut self) -> Option<Spanned<TypeExpr>> {
        let start = self.cur_span().start;
        let effect = self.parse_effect_row();
        if !self.enter_depth() {
            return None;
        }
        let inner = self.parse_type_expr();
        self.depth -= 1;
        let inner = inner?;
        let span = ByteRange::new(start, inner.span.end);
        Some(Spanned::new(
            TypeExpr::EffectAnnotated {
                effect,
                ty: Box::new(inner),
            },
            span,
        ))
    }

    #[inline(never)]
    fn parse_dep_fun_type(&mut self) -> Option<Spanned<TypeExpr>> {
        let start = self.bump()?.span.start; // `(`
        let Some(TokKind::Lower(param_name)) = self.bump().map(|t| t.kind) else {
            return None;
        };
        self.pos += 1; // `::`
        let param = self.with_depth(|p| p.parse_type_expr())?;
        let _ = self.expect_kind(&TokKind::RParen, "`)`");
        let _ = self.expect_kind(&TokKind::Arrow, "`->`");
        let effect = if self.peek_kind() == Some(&TokKind::Lt) {
            Some(self.parse_effect_row())
        } else {
            None
        };
        let ret = self.with_depth(|p| p.parse_type_expr())?;
        let span = ByteRange::new(start, ret.span.end);
        Some(Spanned::new(
            TypeExpr::DepFun {
                param_name,
                param: Box::new(param),
                effect,
                ret: Box::new(ret),
            },
            span,
        ))
    }

    fn parse_effect_row(&mut self) -> EffectRowExpr {
        self.pos += 1; // consume `<`
        let mut effects = Vec::new();
        let mut tail = None;
        let mut bare_vars = Vec::new();

        loop {
            match self.peek_kind().cloned() {
                None => {
                    self.err_span("E01009", self.cur_span(), "unterminated effect row `<...>`");
                    break;
                }
                Some(TokKind::Gt) => {
                    self.pos += 1;
                    break;
                }
                Some(TokKind::Pipe) => {
                    self.pos += 1;
                    match self.peek_kind().cloned() {
                        Some(TokKind::Lower(var)) => {
                            let sp = self.bump().expect("lower token").span;
                            tail = Some(Spanned::new(var, sp));
                        }
                        _ => {
                            self.err_span(
                                "E01009",
                                self.cur_span(),
                                "expected lowercase effect row variable after `|`",
                            );
                        }
                    }
                    if self.peek_kind() == Some(&TokKind::Gt) {
                        self.pos += 1;
                        break;
                    }
                    if self.peek_kind().is_some() {
                        self.err_span(
                            "E01009",
                            self.cur_span(),
                            "expected `>` after effect row variable",
                        );
                        while let Some(k) = self.peek_kind() {
                            if matches!(k, TokKind::Gt | TokKind::SepNl) {
                                if *k == TokKind::Gt {
                                    self.pos += 1;
                                }
                                break;
                            }
                            self.pos += 1;
                        }
                    }
                    break;
                }
                Some(TokKind::Upper(_)) => {
                    if let Some(eff) = self.parse_effect_elem() {
                        effects.push(eff);
                    } else {
                        self.pos += 1;
                    }
                    if self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                    }
                }
                Some(TokKind::Lower(name)) if self.is_effect_lit_at(1) => {
                    self.err_span(
                        "E01009",
                        self.cur_span(),
                        format!(
                            "effect names start with an uppercase letter; `{name}` cannot take a literal argument"
                        ),
                    );
                    self.pos += 1;
                    let _ = self.parse_effect_lit();
                    if self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                    }
                }
                Some(TokKind::Lower(name)) => {
                    if self.peek_n(1) == Some(&TokKind::ColonColon)
                        && matches!(self.peek_n(2), Some(TokKind::Upper(_) | TokKind::Lower(_)))
                    {
                        if let Some(eff) = self.parse_type_app() {
                            effects.push(eff);
                        } else {
                            self.pos += 1;
                        }
                    } else {
                        let sp = self.bump().expect("lower token").span;
                        bare_vars.push(Spanned::new(name, sp));
                    }
                    if self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                    }
                }
                Some(TokKind::Comma) => {
                    self.err_span("E01009", self.cur_span(), "unexpected `,` in effect row");
                    self.pos += 1;
                }
                Some(_) => {
                    self.err_span(
                        "E01009",
                        self.cur_span(),
                        "expected effect name or `| row_var` in `<...>`",
                    );
                    self.pos += 1;
                }
            }
        }

        EffectRowExpr {
            effects,
            tail,
            bare_vars,
        }
    }

    /// Returns `true` when a literal argument (`"s"`, `'c'`, `1`, `1.5`, `-1`, `:s`) starts at `pos + n`.
    fn is_effect_lit_at(&self, n: usize) -> bool {
        match self.peek_n(n) {
            Some(
                TokKind::StringLit(_)
                | TokKind::CharLit(_)
                | TokKind::NatLit(_)
                | TokKind::RatLit(_)
                | TokKind::SymbolLit(_),
            ) => true,
            Some(TokKind::Minus) => {
                matches!(
                    self.peek_n(n + 1),
                    Some(TokKind::NatLit(_) | TokKind::RatLit(_))
                )
            }
            _ => false,
        }
    }

    /// Parses one literal argument of an effect row element (ADR 0064).
    fn parse_effect_lit(&mut self) -> Option<Spanned<TypeExpr>> {
        let start = self.cur_span().start;
        let neg = self.peek_kind() == Some(&TokKind::Minus);
        if neg {
            self.pos += 1;
        }
        let tok = self.bump()?;
        let span = ByteRange::new(start, tok.span.end);
        let node = match tok.kind {
            TokKind::StringLit(v) if !neg => TypeExpr::Lit(TypeLit::Str(v)),
            TokKind::CharLit(c) if !neg => TypeExpr::Lit(TypeLit::Char(c)),
            TokKind::SymbolLit(v) if !neg => TypeExpr::Lit(TypeLit::Symbol(v)),
            TokKind::NatLit(raw) => {
                let n = BigInt::from_decimal(&raw).ok()?;
                TypeExpr::IntLit(if neg { n.negate() } else { n })
            }
            TokKind::RatLit(raw) => match BigRat::from_literal(&raw) {
                Ok(r) => TypeExpr::Lit(TypeLit::Rat(if neg { r.negate() } else { r })),
                Err(e) => {
                    self.err_span("E01009", span, format!("invalid rational `{raw}`: {e}"));
                    return None;
                }
            },
            _ => return None,
        };
        Some(Spanned::new(node, span))
    }

    /// Parses an effect row element `E`, `E arg ...`, or `E lit` (ADR 0064).
    ///
    /// The element takes at most one literal argument. A tuple argument holds
    /// only literals, or only types.
    fn parse_effect_elem(&mut self) -> Option<Spanned<TypeExpr>> {
        let mut base = self.try_parse_type_atom()?;
        let mut lit_args = 0usize;
        let mut non_int_lit = false;
        loop {
            let arg = if self.is_effect_lit_at(0) {
                self.parse_effect_lit()
            } else if self.peek_kind() == Some(&TokKind::LParen) {
                self.parse_effect_paren_arg()
            } else {
                self.try_parse_type_atom()
            };
            let Some(arg) = arg else { break };
            if is_effect_literal_arg(&arg.node) {
                lit_args += 1;
                non_int_lit |= !matches!(arg.node, TypeExpr::IntLit(_));
            }
            let span = ByteRange::new(base.span.start, arg.span.end);
            base = Spanned::new(TypeExpr::App(Box::new(base), Box::new(arg)), span);
        }
        if lit_args >= 2 && non_int_lit {
            self.err_span(
                "E01009",
                base.span,
                "an effect row element takes one literal argument; pass several values as a tuple",
            );
        }
        Some(base)
    }

    /// Parses a parenthesized argument of an effect row element, which may be a tuple of literals.
    fn parse_effect_paren_arg(&mut self) -> Option<Spanned<TypeExpr>> {
        let start = self.bump()?.span.start; // `(`
        let mut elems = Vec::new();
        let mut saw_comma = false;
        loop {
            let ends_lit = self.is_effect_lit_at(0) && {
                let skip = usize::from(self.peek_kind() == Some(&TokKind::Minus));
                matches!(
                    self.peek_n(skip + 1),
                    Some(TokKind::Comma | TokKind::RParen)
                )
            };
            let elem = if ends_lit {
                self.parse_effect_lit()
            } else {
                self.with_depth(|p| p.parse_type_expr())
            };
            elems.push(elem?);
            if self.peek_kind() == Some(&TokKind::Comma) {
                self.pos += 1;
                saw_comma = true;
            } else {
                break;
            }
        }
        let _ = self.expect_kind(&TokKind::RParen, "`)`");
        let span = ByteRange::new(start, self.prev_span().end);
        if !saw_comma {
            return elems.pop().map(|e| Spanned::new(e.node, span));
        }
        let lits = elems
            .iter()
            .filter(|e| matches!(e.node, TypeExpr::Lit(_) | TypeExpr::IntLit(_)))
            .count();
        let has_str_like = elems.iter().any(|e| matches!(e.node, TypeExpr::Lit(_)));
        if has_str_like && lits != elems.len() {
            self.err_span(
                "E01009",
                span,
                "a tuple argument of an effect row element must contain only literals",
            );
        }
        Some(Spanned::new(TypeExpr::Tuple(elems), span))
    }

    fn parse_type_binop(&mut self, min_prec: u8) -> Option<Spanned<TypeExpr>> {
        let lhs = self.parse_type_app()?;
        if !matches!(
            self.peek_kind(),
            Some(TokKind::Plus | TokKind::Minus | TokKind::Star)
        ) {
            return Some(lhs);
        }
        self.finish_type_binop(lhs, min_prec)
    }

    #[inline(never)]
    fn finish_type_binop(
        &mut self,
        mut lhs: Spanned<TypeExpr>,
        min_prec: u8,
    ) -> Option<Spanned<TypeExpr>> {
        loop {
            let (prec, op) = match self.peek_kind() {
                Some(TokKind::Plus) => (1u8, TypeArithOp::Add),
                Some(TokKind::Minus) => (1u8, TypeArithOp::Sub),
                Some(TokKind::Star) => (2u8, TypeArithOp::Mul),
                _ => break,
            };
            if prec < min_prec {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_type_binop(prec + 1)?;
            let span = ByteRange::new(lhs.span.start, rhs.span.end);
            lhs = Spanned::new(
                TypeExpr::Arith {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
        }
        Some(lhs)
    }

    fn parse_type_app(&mut self) -> Option<Spanned<TypeExpr>> {
        if self.peek_kind() == Some(&TokKind::Minus) {
            return self.parse_type_neg();
        }
        if self.peek_kind() == Some(&TokKind::Keyword("lazy")) {
            return self.parse_type_lazy();
        }
        let base = self.try_parse_type_atom()?;
        self.finish_type_app(base)
    }

    #[inline(never)]
    fn finish_type_app(&mut self, mut base: Spanned<TypeExpr>) -> Option<Spanned<TypeExpr>> {
        while let Some(arg) = self.try_parse_type_atom() {
            let span = ByteRange::new(base.span.start, arg.span.end);
            base = Spanned::new(TypeExpr::App(Box::new(base), Box::new(arg)), span);
        }
        Some(base)
    }

    #[inline(never)]
    fn parse_type_neg(&mut self) -> Option<Spanned<TypeExpr>> {
        let start = self.bump()?.span.start;
        let inner = self.with_depth(|p| p.parse_type_app())?;
        let span = ByteRange::new(start, inner.span.end);
        if let TypeExpr::IntLit(n) = inner.node {
            return Some(Spanned::new(TypeExpr::IntLit(n.negate()), span));
        }
        Some(Spanned::new(
            TypeExpr::Arith {
                op: TypeArithOp::Sub,
                lhs: Box::new(Spanned::new(TypeExpr::IntLit(BigInt::zero()), span)),
                rhs: Box::new(inner),
            },
            span,
        ))
    }

    #[inline(never)]
    fn parse_type_lazy(&mut self) -> Option<Spanned<TypeExpr>> {
        let start = self.cur_span().start;
        self.pos += 1;
        let inner = self.with_depth(|p| p.parse_type_app())?;
        let span = ByteRange::new(start, inner.span.end);
        Some(Spanned::new(TypeExpr::Lazy(Box::new(inner)), span))
    }

    fn try_parse_type_atom(&mut self) -> Option<Spanned<TypeExpr>> {
        match self.peek_kind()? {
            TokKind::LParen => self.parse_paren_or_tuple_type(),
            TokKind::LBrace if self.is_refinement_brace() => self.parse_refinement_type(),
            TokKind::UnitLit => {
                let sp = self.bump()?.span;
                Some(Spanned::new(TypeExpr::Unit, sp))
            }
            TokKind::NatLit(_) => {
                let tok = self.bump()?;
                let TokKind::NatLit(raw) = tok.kind else {
                    return None;
                };
                let n = BigInt::from_decimal(&raw).ok()?;
                Some(Spanned::new(TypeExpr::IntLit(n), tok.span))
            }
            TokKind::Upper(_) => self.parse_upper_type_atom(),
            TokKind::StringLit(_)
            | TokKind::CharLit(_)
            | TokKind::RatLit(_)
            | TokKind::SymbolLit(_) => {
                let lit = self.parse_effect_lit()?;
                self.err_span(
                    "E01009",
                    lit.span,
                    "a non-integer literal can appear only as the argument of an effect row element",
                );
                Some(lit)
            }
            TokKind::Lower(_) => {
                let tok = self.bump()?;
                let TokKind::Lower(name) = tok.kind else {
                    return None;
                };
                if self.has_colon_qualified_next() {
                    let segs = self.parse_colon_qualified_segs(name);
                    let span = ByteRange::new(tok.span.start, self.prev_span().end);
                    return Some(Spanned::new(TypeExpr::QualifiedCon(segs), span));
                }
                Some(Spanned::new(TypeExpr::Var(name), tok.span))
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn parse_upper_type_atom(&mut self) -> Option<Spanned<TypeExpr>> {
        let tok = self.bump()?;
        let TokKind::Upper(name) = tok.kind else {
            return None;
        };
        let start = tok.span.start;
        if self.peek_kind() == Some(&TokKind::Dot) {
            let mut segs = vec![name];
            while self.peek_kind() == Some(&TokKind::Dot) {
                self.pos += 1;
                if let Some(TokKind::Upper(s) | TokKind::Lower(s)) = self.peek_kind().cloned() {
                    segs.push(s);
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let span = ByteRange::new(start, self.prev_span().end);
            return Some(Spanned::new(TypeExpr::QualifiedCon(segs), span));
        }
        if self.has_colon_qualified_next() {
            let segs = self.parse_colon_qualified_segs(name);
            let span = ByteRange::new(start, self.prev_span().end);
            return Some(Spanned::new(TypeExpr::QualifiedCon(segs), span));
        }
        let span = self.prev_span();
        if name == "Unit" {
            Some(Spanned::new(TypeExpr::Unit, span))
        } else {
            Some(Spanned::new(TypeExpr::Con(name), span))
        }
    }

    #[inline(never)]
    fn parse_refinement_type(&mut self) -> Option<Spanned<TypeExpr>> {
        let start = self.bump()?.span.start; // `{`
        let Some(TokKind::Lower(var)) = self.bump().map(|t| t.kind) else {
            return None;
        };
        self.pos += 1; // `::`
        let base = self.with_depth(|p| p.parse_type_expr())?;
        if !self.expect_kind(&TokKind::Pipe, "`|` in refinement type") {
            return None;
        }
        let pred = self.with_depth(|p| p.parse_expr())?;
        let _ = self.expect_kind(&TokKind::RBrace, "`}` in refinement type");
        let span = ByteRange::new(start, self.prev_span().end);
        Some(Spanned::new(
            TypeExpr::Refined {
                var,
                base: Box::new(base),
                pred: Box::new(pred),
            },
            span,
        ))
    }

    fn parse_paren_or_tuple_type(&mut self) -> Option<Spanned<TypeExpr>> {
        let start = self.bump()?.span.start;
        if !self.enter_depth() {
            return None;
        }
        let first = self.parse_type_expr();
        self.depth -= 1;
        let first = first?;
        if self.peek_kind() == Some(&TokKind::Comma) {
            return self.finish_tuple_type(start, first);
        }
        let _ = self.expect_kind(&TokKind::RParen, "`)`");
        Some(first)
    }

    #[inline(never)]
    fn finish_tuple_type(
        &mut self,
        start: usize,
        first: Spanned<TypeExpr>,
    ) -> Option<Spanned<TypeExpr>> {
        let mut elems = vec![first];
        while self.peek_kind() == Some(&TokKind::Comma) {
            self.pos += 1;
            if !self.enter_depth() {
                return None;
            }
            let next = self.parse_type_expr();
            self.depth -= 1;
            elems.push(next?);
        }
        let _ = self.expect_kind(&TokKind::RParen, "`)`");
        Some(Spanned::new(
            TypeExpr::Tuple(elems),
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_pat(&mut self) -> Option<Spanned<Pattern>> {
        let head = self.parse_pat_app()?;
        if self.peek_kind() == Some(&TokKind::Colon) {
            self.pos += 1;
            let tail = self.with_depth(|p| p.parse_pat())?;
            let span = ByteRange::new(head.span.start, tail.span.end);
            return Some(Spanned::new(
                Pattern::Cons(Box::new(head), Box::new(tail)),
                span,
            ));
        }
        Some(head)
    }

    fn parse_pat_app(&mut self) -> Option<Spanned<Pattern>> {
        if self.peek_kind() == Some(&TokKind::Keyword("lazy")) {
            let start = self.cur_span().start;
            self.pos += 1;
            let inner = self.with_depth(|p| p.parse_pat_atom())?;
            let span = ByteRange::new(start, inner.span.end);
            return Some(Spanned::new(Pattern::Lazy(Box::new(inner)), span));
        }
        if let Some(TokKind::Upper(name)) = self.peek_kind().cloned() {
            let start = self.bump()?.span.start;
            if self.peek_kind() == Some(&TokKind::LBrace) {
                return self.parse_record_pat(start, name);
            }
            let mut args = Vec::new();
            while self.can_start_pat_atom() {
                args.push(self.parse_pat_atom()?);
            }
            let span = ByteRange::new(start, self.prev_span().end);
            if name == "True" && args.is_empty() {
                return Some(Spanned::new(Pattern::Bool(true), span));
            }
            if name == "False" && args.is_empty() {
                return Some(Spanned::new(Pattern::Bool(false), span));
            }
            return Some(Spanned::new(Pattern::Con { name, args }, span));
        }
        self.parse_pat_atom()
    }

    fn can_start_pat_atom(&self) -> bool {
        matches!(
            self.peek_kind(),
            Some(
                TokKind::Wildcard
                    | TokKind::Lower(_)
                    | TokKind::Upper(_)
                    | TokKind::UnitLit
                    | TokKind::NatLit(_)
                    | TokKind::RatLit(_)
                    | TokKind::CharLit(_)
                    | TokKind::StringLit(_)
                    | TokKind::SymbolLit(_)
                    | TokKind::LParen
                    | TokKind::LBracket
                    | TokKind::Minus
                    | TokKind::Keyword("lazy")
            )
        )
    }

    fn parse_record_pat(&mut self, start: usize, name: String) -> Option<Spanned<Pattern>> {
        self.pos += 1; // consume `{`
        let mut fields = Vec::new();
        if self.peek_kind() == Some(&TokKind::RBrace) {
            let end = self.bump()?.span.end;
            let span = ByteRange::new(start, end);
            self.err_span(
                "E01011",
                span,
                format!("empty record pattern `{name} {{}}` is not allowed"),
            );
            return Some(Spanned::new(Pattern::Record { name, fields }, span));
        }
        loop {
            let Some(TokKind::Lower(fname)) = self.peek_kind().cloned() else {
                self.err_span(
                    "E01009",
                    self.cur_span(),
                    "expected field name in record pattern",
                );
                break;
            };
            let fspan = self.bump()?.span;
            let pat = if self.peek_kind() == Some(&TokKind::Eq) {
                self.pos += 1;
                self.with_depth(|p| p.parse_pat())?
            } else {
                Spanned::new(Pattern::Var(fname.clone()), fspan)
            };
            fields.push((fname, pat));
            if self.peek_kind() == Some(&TokKind::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let _ = self.expect_kind(&TokKind::RBrace, "`}`");
        Some(Spanned::new(
            Pattern::Record { name, fields },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_pat_atom(&mut self) -> Option<Spanned<Pattern>> {
        let tok = self.peek()?.clone();
        match tok.kind {
            TokKind::Wildcard => {
                self.pos += 1;
                Some(Spanned::new(Pattern::Wildcard, tok.span))
            }
            TokKind::Lower(name) => {
                self.pos += 1;
                Some(Spanned::new(Pattern::Var(name), tok.span))
            }
            TokKind::Keyword("lazy") => {
                self.pos += 1;
                let inner = self.with_depth(|p| p.parse_pat_atom())?;
                let span = ByteRange::new(tok.span.start, inner.span.end);
                Some(Spanned::new(Pattern::Lazy(Box::new(inner)), span))
            }
            TokKind::Upper(name) => {
                self.pos += 1;
                if self.peek_kind() == Some(&TokKind::LBrace) {
                    return self.parse_record_pat(tok.span.start, name);
                }
                match name.as_str() {
                    "True" => Some(Spanned::new(Pattern::Bool(true), tok.span)),
                    "False" => Some(Spanned::new(Pattern::Bool(false), tok.span)),
                    _ => Some(Spanned::new(
                        Pattern::Con {
                            name,
                            args: Vec::new(),
                        },
                        tok.span,
                    )),
                }
            }
            TokKind::UnitLit => {
                self.pos += 1;
                Some(Spanned::new(Pattern::Unit, tok.span))
            }
            TokKind::NatLit(raw) => {
                self.pos += 1;
                let n = BigNat::from_decimal(&raw).ok()?;
                Some(Spanned::new(Pattern::Nat(n), tok.span))
            }
            TokKind::RatLit(raw) => {
                self.pos += 1;
                let r = BigRat::from_literal(&raw).ok()?;
                Some(Spanned::new(Pattern::Rat(r), tok.span))
            }
            TokKind::Minus => {
                self.pos += 1;
                match self.peek_kind().cloned() {
                    Some(TokKind::NatLit(raw)) => {
                        let end = self.bump()?.span.end;
                        let n = BigNat::from_decimal(&raw).ok()?;
                        Some(Spanned::new(
                            Pattern::NegNat(n),
                            ByteRange::new(tok.span.start, end),
                        ))
                    }
                    Some(TokKind::RatLit(raw)) => {
                        let end = self.bump()?.span.end;
                        let r = BigRat::from_literal(&raw).ok()?;
                        Some(Spanned::new(
                            Pattern::NegRat(r),
                            ByteRange::new(tok.span.start, end),
                        ))
                    }
                    _ => {
                        self.err_span(
                            "E01009",
                            tok.span,
                            "expected numeric literal after `-` in pattern",
                        );
                        None
                    }
                }
            }
            TokKind::CharLit(c) => {
                self.pos += 1;
                Some(Spanned::new(Pattern::Char(c), tok.span))
            }
            TokKind::StringLit(s) => {
                self.pos += 1;
                Some(Spanned::new(Pattern::String(s), tok.span))
            }
            TokKind::SymbolLit(s) => {
                self.pos += 1;
                Some(Spanned::new(Pattern::Symbol(s), tok.span))
            }
            TokKind::LBracket => {
                self.pos += 1;
                let mut items = Vec::new();
                if self.peek_kind() != Some(&TokKind::RBracket) {
                    loop {
                        items.push(self.with_depth(|p| p.parse_pat())?);
                        if self.peek_kind() == Some(&TokKind::Comma) {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                }
                let _ = self.expect_kind(&TokKind::RBracket, "`]`");
                Some(Spanned::new(
                    Pattern::List(items),
                    ByteRange::new(tok.span.start, self.prev_span().end),
                ))
            }
            TokKind::LParen => {
                self.pos += 1;
                let first = self.with_depth(|p| p.parse_pat())?;
                if self.peek_kind() == Some(&TokKind::Comma) {
                    let mut elems = vec![first];
                    while self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                        elems.push(self.with_depth(|p| p.parse_pat())?);
                    }
                    let _ = self.expect_kind(&TokKind::RParen, "`)`");
                    Some(Spanned::new(
                        Pattern::Tuple(elems),
                        ByteRange::new(tok.span.start, self.prev_span().end),
                    ))
                } else {
                    let _ = self.expect_kind(&TokKind::RParen, "`)`");
                    Some(first)
                }
            }
            _ => {
                self.err_span("E01009", tok.span, "expected pattern");
                None
            }
        }
    }

    fn parse_expr(&mut self) -> Option<Spanned<Expr>> {
        let cond = self.parse_binop(1, true)?;
        if self.peek_kind() == Some(&TokKind::Question) {
            return self.finish_ternary(cond);
        }
        Some(cond)
    }

    #[inline(never)]
    fn finish_ternary(&mut self, cond: Spanned<Expr>) -> Option<Spanned<Expr>> {
        self.pos += 1;
        let then_br = self.with_depth(|p| p.parse_binop(1, false))?;
        if self.peek_kind() == Some(&TokKind::Question) {
            self.err_span(
                "E01010",
                self.cur_span(),
                "unparenthesized `?` is not allowed in the true branch of `? :`",
            );
            return None;
        }
        if !self.expect_kind(&TokKind::Colon, "`:` in ternary expression") {
            return None;
        }
        let else_br = self.with_depth(|p| p.parse_expr())?;
        let span = ByteRange::new(cond.span.start, else_br.span.end);
        Some(Spanned::new(
            Expr::Ternary {
                cond: Box::new(cond),
                then_br: Box::new(then_br),
                else_br: Box::new(else_br),
            },
            span,
        ))
    }

    fn peek_binop(&self, allow_cons: bool) -> Option<(u8, BinOp, bool)> {
        match self.peek_kind()? {
            TokKind::OrOr => Some((1, BinOp::Or, true)),
            TokKind::AndAnd => Some((2, BinOp::And, true)),
            TokKind::EqEq => Some((3, BinOp::Eq, false)),
            TokKind::Neq => Some((3, BinOp::Ne, false)),
            TokKind::Lt => Some((3, BinOp::Lt, false)),
            TokKind::Le => Some((3, BinOp::Le, false)),
            TokKind::Gt => Some((3, BinOp::Gt, false)),
            TokKind::Ge => Some((3, BinOp::Ge, false)),
            TokKind::Concat => Some((4, BinOp::Concat, true)),
            TokKind::Colon if allow_cons => Some((4, BinOp::Cons, true)),
            TokKind::Plus => Some((5, BinOp::Add, false)),
            TokKind::Minus => Some((5, BinOp::Sub, false)),
            TokKind::Star => Some((6, BinOp::Mul, false)),
            TokKind::Slash => Some((6, BinOp::Div, false)),
            TokKind::Percent => Some((6, BinOp::Mod, false)),
            _ => None,
        }
    }

    fn peek_cmp_op(&self) -> Option<BinOp> {
        match self.peek_kind()? {
            TokKind::EqEq => Some(BinOp::Eq),
            TokKind::Neq => Some(BinOp::Ne),
            TokKind::Lt => Some(BinOp::Lt),
            TokKind::Le => Some(BinOp::Le),
            TokKind::Gt => Some(BinOp::Gt),
            TokKind::Ge => Some(BinOp::Ge),
            _ => None,
        }
    }

    fn parse_binop(&mut self, min_prec: u8, allow_cons: bool) -> Option<Spanned<Expr>> {
        let lhs = self.parse_unary()?;
        if self
            .peek_binop(allow_cons)
            .is_none_or(|(prec, _, _)| prec < min_prec)
        {
            return Some(lhs);
        }
        self.finish_binop(lhs, min_prec, allow_cons)
    }

    #[inline(never)]
    fn finish_binop(
        &mut self,
        mut lhs: Spanned<Expr>,
        min_prec: u8,
        allow_cons: bool,
    ) -> Option<Spanned<Expr>> {
        while let Some((prec, op, right_assoc)) = self.peek_binop(allow_cons) {
            if prec < min_prec {
                break;
            }
            self.pos += 1;
            if prec == 3 {
                let rhs = self.parse_binop(4, allow_cons)?;
                if self.peek_cmp_op().is_some() {
                    self.err_span(
                        "E01007",
                        self.cur_span(),
                        "comparison operators are non-associative and cannot be chained without parentheses",
                    );
                    // Consume remaining chained comparisons so one clear E01007 is emitted.
                    while self.peek_cmp_op().is_some() {
                        self.pos += 1;
                        let _ = self.parse_binop(4, allow_cons);
                    }
                }
                let span = ByteRange::new(lhs.span.start, rhs.span.end);
                lhs = Spanned::new(
                    Expr::BinOp {
                        op,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    span,
                );
                continue;
            }
            let rhs = if right_assoc {
                self.with_depth(|p| p.parse_binop(prec, allow_cons))?
            } else {
                self.parse_binop(prec + 1, allow_cons)?
            };
            let span = ByteRange::new(lhs.span.start, rhs.span.end);
            lhs = Spanned::new(
                Expr::BinOp {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<Spanned<Expr>> {
        if self.peek_kind() == Some(&TokKind::Minus) {
            return self.parse_neg_expr();
        }
        let lhs = self.parse_app()?;
        if self.peek_kind() == Some(&TokKind::Pow) {
            return self.finish_pow_expr(lhs);
        }
        Some(lhs)
    }

    #[inline(never)]
    fn parse_neg_expr(&mut self) -> Option<Spanned<Expr>> {
        let start = self.bump()?.span.start;
        let inner = self.with_depth(|p| p.parse_unary())?;
        let span = ByteRange::new(start, inner.span.end);
        Some(Spanned::new(Expr::Neg(Box::new(inner)), span))
    }

    #[inline(never)]
    fn finish_pow_expr(&mut self, lhs: Spanned<Expr>) -> Option<Spanned<Expr>> {
        self.pos += 1;
        let rhs = self.with_depth(|p| p.parse_unary())?;
        let span = ByteRange::new(lhs.span.start, rhs.span.end);
        Some(Spanned::new(
            Expr::BinOp {
                op: BinOp::Pow,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            span,
        ))
    }

    fn parse_app(&mut self) -> Option<Spanned<Expr>> {
        if self.peek_kind() == Some(&TokKind::Keyword("lazy")) {
            return self.parse_lazy_app();
        }

        let expr = self.parse_atom()?;
        if !self.can_start_atom() {
            return Some(expr);
        }
        self.finish_app_loop(expr)
    }

    #[inline(never)]
    fn parse_lazy_app(&mut self) -> Option<Spanned<Expr>> {
        let start = self.bump()?.span.start;
        let inner = self.with_depth(|p| p.parse_atom())?;
        let span = ByteRange::new(start, inner.span.end);
        let expr = Spanned::new(Expr::Lazy(Box::new(inner)), span);
        self.finish_app_loop(expr)
    }

    #[inline(never)]
    fn finish_app_loop(&mut self, mut expr: Spanned<Expr>) -> Option<Spanned<Expr>> {
        while self.can_start_atom() {
            let arg = self.parse_atom()?;
            let span = ByteRange::new(expr.span.start, arg.span.end);
            expr = Spanned::new(Expr::App(Box::new(expr), Box::new(arg)), span);
        }
        Some(expr)
    }

    fn can_start_atom(&self) -> bool {
        matches!(
            self.peek_kind(),
            Some(
                TokKind::Lower(_)
                    | TokKind::Upper(_)
                    | TokKind::UnitLit
                    | TokKind::NatLit(_)
                    | TokKind::RatLit(_)
                    | TokKind::CharLit(_)
                    | TokKind::StringLit(_)
                    | TokKind::SymbolLit(_)
                    | TokKind::LParen
                    | TokKind::LBracket
                    | TokKind::Keyword(
                        "lazy" | "case" | "assume" | "perform" | "handle" | "resume"
                    )
                    | TokKind::DisallowedKeyword(_)
            )
        )
    }

    fn parse_atom(&mut self) -> Option<Spanned<Expr>> {
        let Some(kind) = self.peek_kind() else {
            self.err_span(
                "E01009",
                self.eof_span(),
                "unexpected end of input; expected expression",
            );
            return None;
        };

        let base = match kind {
            TokKind::LParen => self.parse_paren_or_tuple_expr()?,
            TokKind::LBracket => self.parse_list_expr()?,
            TokKind::Keyword("case") => {
                let start = self.cur_span().start;
                return self.with_depth(|p| p.parse_case(start));
            }
            TokKind::Keyword("perform") => {
                let start = self.cur_span().start;
                return self.with_depth(|p| p.parse_perform(start));
            }
            TokKind::Keyword("handle") => {
                let start = self.cur_span().start;
                return self.with_depth(|p| p.parse_handle(start));
            }
            TokKind::Keyword("assume") => return self.parse_assume_expr(),
            TokKind::Keyword("lazy") => {
                let start = self.bump()?.span.start;
                if !self.enter_depth() {
                    return None;
                }
                let inner = self.parse_atom();
                self.depth -= 1;
                let inner = inner?;
                let span = ByteRange::new(start, inner.span.end);
                return Some(Spanned::new(Expr::Lazy(Box::new(inner)), span));
            }
            _ => self.parse_simple_atom()?,
        };

        if self.peek_kind() == Some(&TokKind::Dot) {
            return self.finish_field_access(base);
        }
        Some(base)
    }

    #[inline(never)]
    fn finish_field_access(&mut self, mut base: Spanned<Expr>) -> Option<Spanned<Expr>> {
        while self.peek_kind() == Some(&TokKind::Dot) {
            self.pos += 1;
            let Some(TokKind::Lower(field)) = self.peek_kind().cloned() else {
                self.err_span("E01009", self.cur_span(), "expected field name after `.`");
                break;
            };
            let end = self.bump()?.span.end;
            let span = ByteRange::new(base.span.start, end);
            base = Spanned::new(
                Expr::FieldAccess {
                    target: Box::new(base),
                    field,
                },
                span,
            );
        }

        Some(base)
    }

    fn parse_paren_or_tuple_expr(&mut self) -> Option<Spanned<Expr>> {
        let start = self.bump()?.span.start;
        if !self.enter_depth() {
            return None;
        }
        let first = self.parse_expr();
        self.depth -= 1;
        let first = first?;
        if self.peek_kind() == Some(&TokKind::Comma) {
            return self.finish_tuple_expr(start, first);
        }
        let _ = self.expect_kind(&TokKind::RParen, "`)`");
        Some(first)
    }

    #[inline(never)]
    fn finish_tuple_expr(&mut self, start: usize, first: Spanned<Expr>) -> Option<Spanned<Expr>> {
        let mut elems = vec![first];
        while self.peek_kind() == Some(&TokKind::Comma) {
            self.pos += 1;
            if !self.enter_depth() {
                return None;
            }
            let next = self.parse_expr();
            self.depth -= 1;
            elems.push(next?);
        }
        let _ = self.expect_kind(&TokKind::RParen, "`)`");
        Some(Spanned::new(
            Expr::Tuple(elems),
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    #[inline(never)]
    fn parse_list_expr(&mut self) -> Option<Spanned<Expr>> {
        let start = self.bump()?.span.start;
        let mut items = Vec::new();
        if self.peek_kind() != Some(&TokKind::RBracket) {
            loop {
                if !self.enter_depth() {
                    return None;
                }
                let elem = self.parse_expr();
                self.depth -= 1;
                items.push(elem?);
                if self.peek_kind() == Some(&TokKind::Comma) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        let _ = self.expect_kind(&TokKind::RBracket, "`]`");
        Some(Spanned::new(
            Expr::List(items),
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    #[inline(never)]
    fn parse_assume_expr(&mut self) -> Option<Spanned<Expr>> {
        let start = self.bump()?.span.start;
        let cond = self.with_depth(|p| p.parse_expr())?;
        if !self.expect_kind(&TokKind::Keyword("in"), "`in` after `assume` condition") {
            return None;
        }
        let body = self.with_depth(|p| p.parse_expr())?;
        let span = ByteRange::new(start, body.span.end);
        Some(Spanned::new(
            Expr::Assume {
                cond: Box::new(cond),
                body: Box::new(body),
            },
            span,
        ))
    }

    #[inline(never)]
    fn parse_simple_atom(&mut self) -> Option<Spanned<Expr>> {
        let tok = self.peek()?.clone();
        match tok.kind {
            TokKind::DisallowedKeyword(kw) => {
                self.pos += 1;
                self.err_span(
                    "E01004",
                    tok.span,
                    format!("disallowed reserved keyword `{kw}`"),
                );
                None
            }
            TokKind::Keyword("in") => {
                self.pos += 1;
                self.err_span(
                    "E01004",
                    tok.span,
                    "standalone `in` is disallowed outside `assume ... in`",
                );
                None
            }
            TokKind::Keyword("resume") => {
                self.pos += 1;
                Some(Spanned::new(Expr::Resume, tok.span))
            }
            TokKind::Lower(name) => {
                self.pos += 1;
                if self.has_colon_qualified_next() {
                    let segs = self.parse_colon_qualified_segs(name);
                    Some(Spanned::new(
                        Expr::Qualified(segs),
                        ByteRange::new(tok.span.start, self.prev_span().end),
                    ))
                } else {
                    Some(Spanned::new(Expr::Var(name), tok.span))
                }
            }
            TokKind::Upper(name) => {
                self.pos += 1;
                if self.peek_kind() == Some(&TokKind::LBrace) {
                    self.parse_record_expr(tok.span.start, name)
                } else if self.peek_kind() == Some(&TokKind::Dot) {
                    let mut segs = vec![name];
                    while self.peek_kind() == Some(&TokKind::Dot) {
                        self.pos += 1;
                        if let Some(TokKind::Upper(s) | TokKind::Lower(s)) =
                            self.peek_kind().cloned()
                        {
                            segs.push(s);
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    Some(Spanned::new(
                        Expr::Qualified(segs),
                        ByteRange::new(tok.span.start, self.prev_span().end),
                    ))
                } else if self.has_colon_qualified_next() {
                    let segs = self.parse_colon_qualified_segs(name);
                    Some(Spanned::new(
                        Expr::Qualified(segs),
                        ByteRange::new(tok.span.start, self.prev_span().end),
                    ))
                } else {
                    Some(Spanned::new(Expr::Con(name), tok.span))
                }
            }
            TokKind::UnitLit => {
                self.pos += 1;
                Some(Spanned::new(Expr::Unit, tok.span))
            }
            TokKind::NatLit(raw) => {
                self.pos += 1;
                let n = BigNat::from_decimal(&raw).ok()?;
                Some(Spanned::new(Expr::Nat(n), tok.span))
            }
            TokKind::RatLit(raw) => {
                self.pos += 1;
                let r = BigRat::from_literal(&raw).ok()?;
                Some(Spanned::new(Expr::Rat(r), tok.span))
            }
            TokKind::CharLit(c) => {
                self.pos += 1;
                Some(Spanned::new(Expr::Char(c), tok.span))
            }
            TokKind::StringLit(s) => {
                self.pos += 1;
                Some(Spanned::new(Expr::String(s), tok.span))
            }
            TokKind::SymbolLit(s) => {
                self.pos += 1;
                Some(Spanned::new(Expr::Symbol(s), tok.span))
            }
            _ => {
                self.err_span("E01009", tok.span, "expected expression");
                None
            }
        }
    }

    fn parse_record_expr(&mut self, start: usize, name: String) -> Option<Spanned<Expr>> {
        self.pos += 1; // consume `{`
        let mut fields = Vec::new();
        if self.peek_kind() == Some(&TokKind::RBrace) {
            let end = self.bump()?.span.end;
            let span = ByteRange::new(start, end);
            self.err_span(
                "E01011",
                span,
                format!("empty record construction `{name} {{}}` is not allowed"),
            );
            return Some(Spanned::new(Expr::Record { name, fields }, span));
        }
        loop {
            let Some(TokKind::Lower(fname)) = self.peek_kind().cloned() else {
                self.err_span("E01009", self.cur_span(), "expected field name in record");
                break;
            };
            self.pos += 1;
            if !self.expect_kind(&TokKind::Eq, "`=` after field name") {
                break;
            }
            let val = self.parse_expr()?;
            fields.push((fname, val));
            if self.peek_kind() == Some(&TokKind::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let _ = self.expect_kind(&TokKind::RBrace, "`}`");
        Some(Spanned::new(
            Expr::Record { name, fields },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_case(&mut self, start: usize) -> Option<Spanned<Expr>> {
        self.pos += 1; // consume `case`
        let scrutinee = self.parse_expr()?;
        if !self.expect_kind(&TokKind::Keyword("of"), "`of` after `case` expression") {
            return None;
        }
        if !self.expect_kind(&TokKind::LBrace, "`{` after `of`") {
            return None;
        }
        let mut branches = Vec::new();
        loop {
            self.skip_sep_or_semi();
            if self.peek_kind() == Some(&TokKind::RBrace) {
                self.pos += 1;
                break;
            }
            if self.peek().is_none() {
                self.err_span(
                    "E01009",
                    self.cur_span(),
                    "unterminated `case ... of { ... }`",
                );
                break;
            }
            let bstart = self.cur_span().start;
            let Some(pat) = self.parse_pat() else {
                self.skip_to_next_sep_or_rbrace();
                continue;
            };
            let body = if self.peek_kind() == Some(&TokKind::Arrow) {
                self.pos += 1;
                let expr = self.parse_expr()?;
                EqBody::Simple(expr)
            } else if self.peek_kind() == Some(&TokKind::Pipe) {
                let mut gbranches = Vec::new();
                while self.peek_kind() == Some(&TokKind::Pipe) {
                    let gstart = self.cur_span().start;
                    self.pos += 1;
                    let cond = if self.peek_kind() == Some(&TokKind::Keyword("otherwise")) {
                        let sp = self.cur_span();
                        self.pos += 1;
                        Spanned::new(GuardCond::Otherwise, sp)
                    } else {
                        let e = self.parse_expr()?;
                        let sp = e.span;
                        Spanned::new(GuardCond::Expr(e), sp)
                    };
                    let _ = self.expect_kind(&TokKind::Arrow, "`->` in case guard");
                    let e = self.parse_expr()?;
                    gbranches.push(Spanned::new(
                        GuardBranch { cond, body: e },
                        ByteRange::new(gstart, self.prev_span().end),
                    ));
                }
                EqBody::Guarded(gbranches)
            } else {
                self.err_span(
                    "E01009",
                    self.cur_span(),
                    "expected `->` or `|` in case branch",
                );
                self.skip_to_next_sep_or_rbrace();
                continue;
            };

            if self.peek_kind() == Some(&TokKind::Keyword("where")) {
                let wstart = self.cur_span().start;
                let _ = self.parse_where_block();
                self.err_span(
                    "E01008",
                    ByteRange::new(wstart, self.prev_span().end),
                    "`where` clause is not allowed inside a `case` branch",
                );
            }

            branches.push(Spanned::new(
                CaseBranch { pat, body },
                ByteRange::new(bstart, self.prev_span().end),
            ));
        }

        Some(Spanned::new(
            Expr::Case {
                scrutinee: Box::new(scrutinee),
                branches,
            },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_perform(&mut self, start: usize) -> Option<Spanned<Expr>> {
        self.pos += 1; // consume `perform`
        let (effect, op) = match self.peek_kind().cloned() {
            Some(TokKind::Upper(eff)) if self.peek_n(1) == Some(&TokKind::Dot) => {
                self.pos += 2; // consume `Eff` and `.`
                let Some(TokKind::Lower(op_name)) = self.peek_kind().cloned() else {
                    self.err_span(
                        "E01009",
                        self.cur_span(),
                        "expected operation name after `.` in `perform`",
                    );
                    return None;
                };
                self.pos += 1;
                (Some(eff), op_name)
            }
            Some(TokKind::Lower(op_name)) => {
                self.pos += 1;
                (None, op_name)
            }
            _ => {
                self.err_span(
                    "E01009",
                    self.cur_span(),
                    "expected operation name after `perform`",
                );
                return None;
            }
        };

        let mut args = Vec::new();
        while self.can_start_atom() {
            args.push(self.parse_atom()?);
        }
        Some(Spanned::new(
            Expr::Perform { effect, op, args },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_handle(&mut self, start: usize) -> Option<Spanned<Expr>> {
        self.pos += 1; // consume `handle`
        let body = self.parse_expr()?;
        if !self.expect_kind(
            &TokKind::Keyword("with"),
            "`with` after `handle` expression",
        ) {
            return None;
        }
        if !self.expect_kind(&TokKind::LBrace, "`{` after `with`") {
            return None;
        }

        let mut return_clauses = Vec::new();
        let mut op_clauses = Vec::new();
        loop {
            self.skip_sep_or_semi();
            if self.peek_kind() == Some(&TokKind::RBrace) {
                self.pos += 1;
                break;
            }
            if self.peek().is_none() {
                self.err_span(
                    "E01009",
                    self.cur_span(),
                    "unterminated `handle ... with { ... }` block",
                );
                break;
            }
            let cstart = self.cur_span().start;
            match self.peek_kind().cloned() {
                Some(TokKind::Lower(kw)) if kw == "return" => {
                    self.pos += 1;
                    let Some(pat) = self.parse_pat() else {
                        self.skip_to_next_sep_or_rbrace();
                        continue;
                    };
                    if !self.expect_kind(&TokKind::Arrow, "`->` in `return` clause") {
                        self.skip_to_next_sep_or_rbrace();
                        continue;
                    }
                    let Some(cbody) = self.parse_expr() else {
                        self.skip_to_next_sep_or_rbrace();
                        continue;
                    };
                    return_clauses.push(Spanned::new(
                        HandleReturnClause { pat, body: cbody },
                        ByteRange::new(cstart, self.prev_span().end),
                    ));
                }
                Some(TokKind::Upper(eff)) if self.peek_n(1) == Some(&TokKind::Dot) => {
                    self.pos += 2;
                    let Some(TokKind::Lower(op)) = self.peek_kind().cloned() else {
                        self.err_span(
                            "E01009",
                            self.cur_span(),
                            "expected operation name after `.` in handler clause",
                        );
                        self.skip_to_next_sep_or_rbrace();
                        continue;
                    };
                    self.pos += 1;
                    if let Some(clause) = self.parse_op_clause_after_name(cstart, Some(eff), op) {
                        op_clauses.push(clause);
                    }
                }
                Some(TokKind::Lower(op)) => {
                    self.pos += 1;
                    if let Some(clause) = self.parse_op_clause_after_name(cstart, None, op) {
                        op_clauses.push(clause);
                    }
                }
                _ => {
                    self.err_span(
                        "E01009",
                        self.cur_span(),
                        "expected `return` or operation handler clause in `handle`",
                    );
                    self.skip_to_next_sep_or_rbrace();
                }
            }
        }

        Some(Spanned::new(
            Expr::Handle {
                body: Box::new(body),
                return_clauses,
                op_clauses,
            },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_op_clause_after_name(
        &mut self,
        cstart: usize,
        effect: Option<String>,
        op: String,
    ) -> Option<Spanned<HandleOpClause>> {
        let mut params = Vec::new();
        while self.can_start_pat_atom() {
            let p = self.parse_pat_atom()?;
            params.push(p);
        }
        if !self.expect_kind(&TokKind::Arrow, "`->` in handler clause") {
            self.skip_to_next_sep_or_rbrace();
            return None;
        }
        let Some(cbody) = self.parse_expr() else {
            self.skip_to_next_sep_or_rbrace();
            return None;
        };
        Some(Spanned::new(
            HandleOpClause {
                effect,
                op,
                params,
                body: cbody,
            },
            ByteRange::new(cstart, self.prev_span().end),
        ))
    }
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
