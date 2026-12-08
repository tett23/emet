//! Lexer, layout-independent `SepNl`/`Nl` classifier, and core parser for Emet.
//!
//! Enforces BOM-less UTF-8, LF-only line endings, `--` comments, strict
//! literal and escape validation, operator precedence 1..10, non-associative
//! comparison chaining rejection, `Unit` `()`, `Symbol` literals, `lazy`,
//! `where`, `case`, `data`, `type`, and disallowed/Golem keyword diagnostics.

use std::fmt;
use std::hash::{Hash, Hasher};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::numeric::{BigNat, BigRat, NumericError, NumericValue, parse_numeric_literal};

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

/// Top-level declaration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Decl {
    Import {
        vis: VisibilitySpec,
        target: ImportTarget,
    },
    Data {
        vis: VisibilitySpec,
        name: String,
        params: Vec<String>,
        ctors: Vec<Spanned<DataCtor>>,
        deriving: Vec<String>,
    },
    TypeAlias {
        vis: VisibilitySpec,
        name: String,
        params: Vec<String>,
        ty: Spanned<TypeExpr>,
    },
    TypeSig {
        vis: VisibilitySpec,
        name: String,
        is_lazy: bool,
        ty: Spanned<TypeExpr>,
    },
    FunEq(FunEq),
}

/// Data constructor declaration inside `data`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DataCtor {
    pub name: String,
    pub kind: CtorKind,
}

/// Positional or record fields of a data constructor.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CtorKind {
    Positional(Vec<Spanned<TypeExpr>>),
    Record(Vec<Spanned<RecordField>>),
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
        effect: Option<Vec<String>>,
        ret: Box<Spanned<TypeExpr>>,
    },
    Lazy(Box<Spanned<TypeExpr>>),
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

/// Parses an Emet module from source text, emitting all independent lex/parse diagnostics.
pub fn parse_module(file: &str, source: &str, bag: &mut DiagnosticBag) -> Option<Module> {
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
    };
    let module = parser.parse_module();
    if bag.has_errors(false) {
        None
    } else {
        Some(module)
    }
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
    Question,
    Dot,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokKind,
    span: ByteRange,
}

const CORE_KEYWORDS: &[&str] = &[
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

const DISALLOWED_KEYWORDS: &[&str] = &["as", "if", "then", "else", "for", "while", "let"];

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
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
            b'?' => Some(TokKind::Question),
            b'.' => Some(TokKind::Dot),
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
enum Delim {
    Paren,
    Bracket,
    BraceRecord,
    BraceBlock,
    AngleType,
}

fn is_post_continuation(kind: &TokKind) -> bool {
    matches!(
        kind,
        TokKind::Pow
            | TokKind::Star
            | TokKind::Slash
            | TokKind::Percent
            | TokKind::Plus
            | TokKind::Minus
            | TokKind::Concat
            | TokKind::Colon
            | TokKind::EqEq
            | TokKind::Neq
            | TokKind::Lt
            | TokKind::Le
            | TokKind::Gt
            | TokKind::Ge
            | TokKind::AndAnd
            | TokKind::OrOr
            | TokKind::Eq
            | TokKind::Arrow
            | TokKind::FatArrow
            | TokKind::ColonColon
            | TokKind::Comma
            | TokKind::Question
    )
}

fn is_pre_continuation(kind: &TokKind) -> bool {
    matches!(
        kind,
        TokKind::Pipe
            | TokKind::Pow
            | TokKind::Star
            | TokKind::Slash
            | TokKind::Percent
            | TokKind::Plus
            | TokKind::Concat
            | TokKind::Colon
            | TokKind::EqEq
            | TokKind::Neq
            | TokKind::Lt
            | TokKind::Le
            | TokKind::Gt
            | TokKind::Ge
            | TokKind::AndAnd
            | TokKind::OrOr
            | TokKind::Question
            | TokKind::Keyword("where")
            | TokKind::Arrow
            | TokKind::FatArrow
    )
}

fn classify_newlines(raw: Vec<Token>) -> Vec<Token> {
    let mut stack: Vec<Delim> = Vec::new();
    let mut classified = Vec::with_capacity(raw.len());
    let mut last_non_nl: Option<TokKind> = None;

    for (idx, tok) in raw.iter().enumerate() {
        match &tok.kind {
            TokKind::RawNewline => {
                let suppressed_by_delim = matches!(
                    stack.last(),
                    Some(Delim::Paren | Delim::Bracket | Delim::BraceRecord | Delim::AngleType)
                );
                let next_non_nl = raw[idx + 1..]
                    .iter()
                    .find(|t| t.kind != TokKind::RawNewline)
                    .map(|t| &t.kind);

                let is_nl = suppressed_by_delim
                    || last_non_nl.as_ref().is_some_and(is_post_continuation)
                    || next_non_nl.is_some_and(is_pre_continuation);

                if !is_nl {
                    classified.push(Token {
                        kind: TokKind::SepNl,
                        span: tok.span,
                    });
                }
            }
            kind => {
                match kind {
                    TokKind::LParen => stack.push(Delim::Paren),
                    TokKind::RParen => {
                        if stack.last() == Some(&Delim::Paren) {
                            stack.pop();
                        }
                    }
                    TokKind::LBracket => stack.push(Delim::Bracket),
                    TokKind::RBracket => {
                        if stack.last() == Some(&Delim::Bracket) {
                            stack.pop();
                        }
                    }
                    TokKind::LBrace => {
                        let is_block = matches!(
                            last_non_nl,
                            Some(TokKind::Keyword("where") | TokKind::Keyword("of"))
                        );
                        stack.push(if is_block {
                            Delim::BraceBlock
                        } else {
                            Delim::BraceRecord
                        });
                    }
                    TokKind::RBrace => {
                        if matches!(stack.last(), Some(Delim::BraceBlock | Delim::BraceRecord)) {
                            stack.pop();
                        }
                    }
                    TokKind::Lt => {
                        if matches!(last_non_nl, Some(TokKind::Arrow | TokKind::ColonColon)) {
                            stack.push(Delim::AngleType);
                        }
                    }
                    TokKind::Gt if stack.last() == Some(&Delim::AngleType) => {
                        stack.pop();
                    }
                    _ => {}
                }
                last_non_nl = Some(kind.clone());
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
                TokKind::SepNl if depth == 0 => {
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
            } else if self.pos == start_pos {
                self.skip_to_next_sep_or_rbrace();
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
                self.skip_to_next_sep_or_rbrace();
            }
        }
        Module { decls }
    }

    fn parse_visibility(&mut self) -> VisibilitySpec {
        if self.peek_kind() != Some(&TokKind::Keyword("pub")) {
            return VisibilitySpec::Private;
        }
        self.pos += 1;

        // Check excluded Golem publication modifiers (`pub inline`, `pub block`, `pub filter`, `pub fn`).
        if let Some(TokKind::Lower(w)) = self.peek_kind().cloned()
            && matches!(w.as_str(), "inline" | "block" | "filter" | "fn")
        {
            let span = self.cur_span();
            self.err_span(
                "E01013",
                span,
                format!("Golem-specific modifier `pub {w}` is excluded from Emet core"),
            );
            self.pos += 1;
            return VisibilitySpec::Pub;
        }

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

    fn parse_top_decl(&mut self) -> Option<Spanned<Decl>> {
        let start = self.cur_span().start;
        if let Some(TokKind::DisallowedKeyword(kw)) = self.peek_kind().cloned() {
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
                Some(Spanned::new(
                    Decl::Import { vis, target },
                    ByteRange::new(start, self.prev_span().end),
                ))
            }
            Some(TokKind::Keyword("data")) => self.parse_data_decl(start, vis),
            Some(TokKind::Keyword("type")) => self.parse_type_alias(start, vis),
            Some(TokKind::Keyword("lazy")) => {
                self.pos += 1;
                self.parse_sig_or_eq(start, vis, true)
            }
            Some(TokKind::Lower(_)) => self.parse_sig_or_eq(start, vis, false),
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
            None => None,
        }
    }

    fn parse_data_decl(&mut self, start: usize, vis: VisibilitySpec) -> Option<Spanned<Decl>> {
        self.pos += 1;
        let Some(TokKind::Upper(name)) = self.peek_kind().cloned() else {
            self.err_span("E01009", self.cur_span(), "expected type name after `data`");
            self.skip_to_next_sep_or_rbrace();
            return None;
        };
        self.pos += 1;

        let mut params = Vec::new();
        while let Some(TokKind::Lower(p)) = self.peek_kind().cloned() {
            params.push(p);
            self.pos += 1;
        }

        let mut ctors = Vec::new();
        if self.peek_kind() == Some(&TokKind::Eq) {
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

    fn parse_type_alias(&mut self, start: usize, vis: VisibilitySpec) -> Option<Spanned<Decl>> {
        self.pos += 1;
        let Some(TokKind::Upper(name)) = self.peek_kind().cloned() else {
            self.err_span("E01009", self.cur_span(), "expected type name after `type`");
            self.skip_to_next_sep_or_rbrace();
            return None;
        };
        self.pos += 1;
        let mut params = Vec::new();
        while let Some(TokKind::Lower(p)) = self.peek_kind().cloned() {
            params.push(p);
            self.pos += 1;
        }
        if !self.expect_kind(&TokKind::Eq, "`=`") {
            self.skip_to_next_sep_or_rbrace();
            return None;
        }
        let ty = self.parse_type_expr()?;
        Some(Spanned::new(
            Decl::TypeAlias {
                vis,
                name,
                params,
                ty,
            },
            ByteRange::new(start, self.prev_span().end),
        ))
    }

    fn parse_sig_or_eq(
        &mut self,
        start: usize,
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
        let eq = self.parse_fun_eq_after_name(name, is_lazy)?;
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
            let items = self.parse_where_block()?;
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
            self.skip_sep();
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

    fn parse_type_expr(&mut self) -> Option<Spanned<TypeExpr>> {
        let mut lhs = self.parse_type_app()?;
        if self.peek_kind() == Some(&TokKind::Arrow) {
            self.pos += 1;
            let effect = if self.peek_kind() == Some(&TokKind::Lt) {
                Some(self.parse_effect_row())
            } else {
                None
            };
            let rhs = self.parse_type_expr()?;
            let span = ByteRange::new(lhs.span.start, rhs.span.end);
            lhs = Spanned::new(
                TypeExpr::Fun {
                    param: Box::new(lhs),
                    effect,
                    ret: Box::new(rhs),
                },
                span,
            );
        }
        Some(lhs)
    }

    fn parse_effect_row(&mut self) -> Vec<String> {
        self.pos += 1; // consume `<`
        let mut items = Vec::new();
        while let Some(k) = self.peek_kind().cloned() {
            if k == TokKind::Gt {
                self.pos += 1;
                break;
            }
            match k {
                TokKind::Upper(s) | TokKind::Lower(s) => items.push(s),
                TokKind::Pipe | TokKind::Comma => {}
                _ => {}
            }
            self.pos += 1;
        }
        items
    }

    fn parse_type_app(&mut self) -> Option<Spanned<TypeExpr>> {
        if self.peek_kind() == Some(&TokKind::Keyword("lazy")) {
            let start = self.cur_span().start;
            self.pos += 1;
            let inner = self.parse_type_app()?;
            let span = ByteRange::new(start, inner.span.end);
            return Some(Spanned::new(TypeExpr::Lazy(Box::new(inner)), span));
        }
        let mut base = self.try_parse_type_atom()?;
        while let Some(arg) = self.try_parse_type_atom() {
            let span = ByteRange::new(base.span.start, arg.span.end);
            base = Spanned::new(TypeExpr::App(Box::new(base), Box::new(arg)), span);
        }
        Some(base)
    }

    fn try_parse_type_atom(&mut self) -> Option<Spanned<TypeExpr>> {
        match self.peek_kind().cloned()? {
            TokKind::UnitLit => {
                let sp = self.bump()?.span;
                Some(Spanned::new(TypeExpr::Unit, sp))
            }
            TokKind::Upper(name) => {
                let start = self.bump()?.span.start;
                if self.peek_kind() == Some(&TokKind::Dot) {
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
            TokKind::Lower(name) => {
                let sp = self.bump()?.span;
                Some(Spanned::new(TypeExpr::Var(name), sp))
            }
            TokKind::LParen => {
                let start = self.bump()?.span.start;
                let first = self.parse_type_expr()?;
                if self.peek_kind() == Some(&TokKind::Comma) {
                    let mut elems = vec![first];
                    while self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                        elems.push(self.parse_type_expr()?);
                    }
                    let _ = self.expect_kind(&TokKind::RParen, "`)`");
                    Some(Spanned::new(
                        TypeExpr::Tuple(elems),
                        ByteRange::new(start, self.prev_span().end),
                    ))
                } else {
                    let _ = self.expect_kind(&TokKind::RParen, "`)`");
                    Some(first)
                }
            }
            _ => None,
        }
    }

    fn parse_pat(&mut self) -> Option<Spanned<Pattern>> {
        let head = self.parse_pat_app()?;
        if self.peek_kind() == Some(&TokKind::Colon) {
            self.pos += 1;
            let tail = self.parse_pat()?;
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
            let inner = self.parse_pat_atom()?;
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
                self.parse_pat()?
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
                let inner = self.parse_pat_atom()?;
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
                        items.push(self.parse_pat()?);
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
                let first = self.parse_pat()?;
                if self.peek_kind() == Some(&TokKind::Comma) {
                    let mut elems = vec![first];
                    while self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                        elems.push(self.parse_pat()?);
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
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> Option<Spanned<Expr>> {
        let cond = self.parse_or(true)?;
        if self.peek_kind() == Some(&TokKind::Question) {
            self.pos += 1;
            let then_br = self.parse_or(false)?;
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
            let else_br = self.parse_ternary()?;
            let span = ByteRange::new(cond.span.start, else_br.span.end);
            return Some(Spanned::new(
                Expr::Ternary {
                    cond: Box::new(cond),
                    then_br: Box::new(then_br),
                    else_br: Box::new(else_br),
                },
                span,
            ));
        }
        Some(cond)
    }

    fn parse_or(&mut self, allow_cons: bool) -> Option<Spanned<Expr>> {
        let lhs = self.parse_and(allow_cons)?;
        if self.peek_kind() == Some(&TokKind::OrOr) {
            self.pos += 1;
            let rhs = self.parse_or(allow_cons)?;
            let span = ByteRange::new(lhs.span.start, rhs.span.end);
            return Some(Spanned::new(
                Expr::BinOp {
                    op: BinOp::Or,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            ));
        }
        Some(lhs)
    }

    fn parse_and(&mut self, allow_cons: bool) -> Option<Spanned<Expr>> {
        let lhs = self.parse_cmp(allow_cons)?;
        if self.peek_kind() == Some(&TokKind::AndAnd) {
            self.pos += 1;
            let rhs = self.parse_and(allow_cons)?;
            let span = ByteRange::new(lhs.span.start, rhs.span.end);
            return Some(Spanned::new(
                Expr::BinOp {
                    op: BinOp::And,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            ));
        }
        Some(lhs)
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

    fn parse_cmp(&mut self, allow_cons: bool) -> Option<Spanned<Expr>> {
        let lhs = self.parse_cons(allow_cons)?;
        if let Some(op) = self.peek_cmp_op() {
            self.pos += 1;
            let rhs = self.parse_cons(allow_cons)?;
            if self.peek_cmp_op().is_some() {
                self.err_span(
                    "E01007",
                    self.cur_span(),
                    "comparison operators are non-associative and cannot be chained without parentheses",
                );
                // Consume remaining chained comparisons so one clear E01007 is emitted.
                while self.peek_cmp_op().is_some() {
                    self.pos += 1;
                    let _ = self.parse_cons(allow_cons);
                }
            }
            let span = ByteRange::new(lhs.span.start, rhs.span.end);
            return Some(Spanned::new(
                Expr::BinOp {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            ));
        }
        Some(lhs)
    }

    fn parse_cons(&mut self, allow_cons: bool) -> Option<Spanned<Expr>> {
        let lhs = self.parse_add()?;
        let op = match self.peek_kind() {
            Some(TokKind::Concat) => Some(BinOp::Concat),
            Some(TokKind::Colon) if allow_cons => Some(BinOp::Cons),
            _ => None,
        };
        if let Some(op) = op {
            self.pos += 1;
            let rhs = self.parse_cons(allow_cons)?;
            let span = ByteRange::new(lhs.span.start, rhs.span.end);
            return Some(Spanned::new(
                Expr::BinOp {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            ));
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<Spanned<Expr>> {
        let mut lhs = self.parse_mul()?;
        while let Some(op) = match self.peek_kind() {
            Some(TokKind::Plus) => Some(BinOp::Add),
            Some(TokKind::Minus) => Some(BinOp::Sub),
            _ => None,
        } {
            self.pos += 1;
            let rhs = self.parse_mul()?;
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

    fn parse_mul(&mut self) -> Option<Spanned<Expr>> {
        let mut lhs = self.parse_unary()?;
        while let Some(op) = match self.peek_kind() {
            Some(TokKind::Star) => Some(BinOp::Mul),
            Some(TokKind::Slash) => Some(BinOp::Div),
            Some(TokKind::Percent) => Some(BinOp::Mod),
            _ => None,
        } {
            self.pos += 1;
            let rhs = self.parse_unary()?;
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
            let start = self.bump()?.span.start;
            let inner = self.parse_unary()?;
            let span = ByteRange::new(start, inner.span.end);
            return Some(Spanned::new(Expr::Neg(Box::new(inner)), span));
        }
        self.parse_pow()
    }

    fn parse_pow(&mut self) -> Option<Spanned<Expr>> {
        let lhs = self.parse_app()?;
        if self.peek_kind() == Some(&TokKind::Pow) {
            self.pos += 1;
            let rhs = self.parse_unary()?;
            let span = ByteRange::new(lhs.span.start, rhs.span.end);
            return Some(Spanned::new(
                Expr::BinOp {
                    op: BinOp::Pow,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            ));
        }
        Some(lhs)
    }

    fn parse_app(&mut self) -> Option<Spanned<Expr>> {
        if self.peek_kind() == Some(&TokKind::Keyword("lazy")) {
            let start = self.bump()?.span.start;
            let inner = self.parse_atom()?;
            let span = ByteRange::new(start, inner.span.end);
            let mut expr = Spanned::new(Expr::Lazy(Box::new(inner)), span);
            while self.can_start_atom() {
                let arg = self.parse_atom()?;
                let sp = ByteRange::new(expr.span.start, arg.span.end);
                expr = Spanned::new(Expr::App(Box::new(expr), Box::new(arg)), sp);
            }
            return Some(expr);
        }

        let mut expr = self.parse_atom()?;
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
                    | TokKind::Keyword("lazy" | "case" | "assume")
                    | TokKind::DisallowedKeyword(_)
            )
        )
    }

    fn parse_atom(&mut self) -> Option<Spanned<Expr>> {
        let tok = self.peek()?.clone();
        let mut base = match tok.kind {
            TokKind::DisallowedKeyword(kw) => {
                self.pos += 1;
                self.err_span(
                    "E01004",
                    tok.span,
                    format!("disallowed reserved keyword `{kw}`"),
                );
                return None;
            }
            TokKind::Keyword("in") => {
                self.pos += 1;
                self.err_span(
                    "E01004",
                    tok.span,
                    "standalone `in` is disallowed outside `assume ... in`",
                );
                return None;
            }
            TokKind::Keyword("assume") => {
                self.pos += 1;
                let cond = self.parse_expr()?;
                if !self.expect_kind(&TokKind::Keyword("in"), "`in` after `assume` condition") {
                    return None;
                }
                let body = self.parse_expr()?;
                let span = ByteRange::new(tok.span.start, body.span.end);
                return Some(Spanned::new(
                    Expr::Assume {
                        cond: Box::new(cond),
                        body: Box::new(body),
                    },
                    span,
                ));
            }
            TokKind::Keyword("case") => return self.parse_case(tok.span.start),
            TokKind::Keyword("lazy") => {
                self.pos += 1;
                let inner = self.parse_atom()?;
                let span = ByteRange::new(tok.span.start, inner.span.end);
                return Some(Spanned::new(Expr::Lazy(Box::new(inner)), span));
            }
            TokKind::Lower(name) => {
                self.pos += 1;
                Spanned::new(Expr::Var(name), tok.span)
            }
            TokKind::Upper(name) => {
                self.pos += 1;
                if self.peek_kind() == Some(&TokKind::LBrace) {
                    self.parse_record_expr(tok.span.start, name)?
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
                    Spanned::new(
                        Expr::Qualified(segs),
                        ByteRange::new(tok.span.start, self.prev_span().end),
                    )
                } else {
                    Spanned::new(Expr::Con(name), tok.span)
                }
            }
            TokKind::UnitLit => {
                self.pos += 1;
                Spanned::new(Expr::Unit, tok.span)
            }
            TokKind::NatLit(raw) => {
                self.pos += 1;
                let n = BigNat::from_decimal(&raw).ok()?;
                Spanned::new(Expr::Nat(n), tok.span)
            }
            TokKind::RatLit(raw) => {
                self.pos += 1;
                let r = BigRat::from_literal(&raw).ok()?;
                Spanned::new(Expr::Rat(r), tok.span)
            }
            TokKind::CharLit(c) => {
                self.pos += 1;
                Spanned::new(Expr::Char(c), tok.span)
            }
            TokKind::StringLit(s) => {
                self.pos += 1;
                Spanned::new(Expr::String(s), tok.span)
            }
            TokKind::SymbolLit(s) => {
                self.pos += 1;
                Spanned::new(Expr::Symbol(s), tok.span)
            }
            TokKind::LBracket => {
                self.pos += 1;
                let mut items = Vec::new();
                if self.peek_kind() != Some(&TokKind::RBracket) {
                    loop {
                        items.push(self.parse_expr()?);
                        if self.peek_kind() == Some(&TokKind::Comma) {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                }
                let _ = self.expect_kind(&TokKind::RBracket, "`]`");
                Spanned::new(
                    Expr::List(items),
                    ByteRange::new(tok.span.start, self.prev_span().end),
                )
            }
            TokKind::LParen => {
                self.pos += 1;
                let first = self.parse_expr()?;
                if self.peek_kind() == Some(&TokKind::Comma) {
                    let mut elems = vec![first];
                    while self.peek_kind() == Some(&TokKind::Comma) {
                        self.pos += 1;
                        elems.push(self.parse_expr()?);
                    }
                    let _ = self.expect_kind(&TokKind::RParen, "`)`");
                    Spanned::new(
                        Expr::Tuple(elems),
                        ByteRange::new(tok.span.start, self.prev_span().end),
                    )
                } else {
                    let _ = self.expect_kind(&TokKind::RParen, "`)`");
                    first
                }
            }
            _ => {
                self.err_span("E01009", tok.span, "expected expression");
                return None;
            }
        };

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
            self.skip_sep();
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
}

/// Converts a literal parse error into `NumericError` if needed externally.
pub fn check_literal(raw: &str) -> Result<NumericValue, NumericError> {
    parse_numeric_literal(raw)
}
