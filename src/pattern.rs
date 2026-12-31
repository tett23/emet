//! Maranget usefulness-vector pattern exhaustiveness, unreachable branch,
//! and `otherwise`-terminated guard checking (ADR 0001 I4).

use std::collections::{BTreeMap, BTreeSet};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::haskell_import::names::wildcard_help;
use crate::numeric::BigRat;
use crate::syntax::{
    CaseBranch, CtorKind, Decl, EqBody, Expr, FunEq, GuardCond, Module, Pattern, Spanned, TypeExpr,
    WhereItem,
};
use crate::typesys::{Pred, infer_data_nonneg_indices, is_gadt_ctor_reachable};

/// Constructor specification for an external (imported/host) `data` type (ADR 0035).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalCtorSpec {
    pub name: String,
    pub field_names: Option<Vec<String>>,
    pub arg_types: Vec<TypeExpr>,
    pub ret_type: Option<TypeExpr>,
    /// Whether the module can write the constructor. Another type can have a constructor of
    /// the same name in scope when this is false (ADR 0151).
    pub in_scope: bool,
}

/// External (imported/host) `data` type definition passed into pattern checking (ADR 0035).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalDataSpec {
    pub type_name: String,
    pub type_param_count: usize,
    pub ctors: Vec<ExternalCtorSpec>,
    pub nonneg_indices: BTreeSet<usize>,
    pub is_gadt: bool,
    /// Whether some values match only `_` and variables, because they have constructors that
    /// the module cannot name (ADR 0151).
    pub needs_wildcard: bool,
}

/// Additional type-checker context passed into pattern exhaustiveness checking (ADR 0003, ADR 0035).
#[derive(Debug, Clone, Default)]
pub struct PatternCheckContext {
    pub case_scrutinee_types: BTreeMap<ByteRange, TypeExpr>,
    pub fn_param_refinements: BTreeMap<String, Vec<Pred>>,
    pub external_data: Vec<ExternalDataSpec>,
}

/// Constructor signature for a type in Maranget's algorithm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeDomain {
    Finite(Vec<(String, usize)>),
    Infinite,
}

/// Registry mapping type names and constructor names to their [`TypeDomain`]s.
#[derive(Debug, Clone, Default)]
pub struct PatternEnv {
    pub type_domains: BTreeMap<String, TypeDomain>,
    pub ctor_to_type: BTreeMap<String, String>,
    pub ctor_fields: BTreeMap<String, Vec<String>>,
    pub gadt_ctors: BTreeMap<String, Vec<(String, Vec<TypeExpr>, TypeExpr)>>,
    pub nonneg_indices: BTreeMap<String, BTreeSet<usize>>,
}

impl PatternEnv {
    /// Builds a [`PatternEnv`] populated with built-in types and module `data` declarations.
    #[must_use]
    pub fn from_module(module: &Module) -> Self {
        Self::from_module_with_context(module, &PatternCheckContext::default())
    }

    /// Builds a [`PatternEnv`] populated with built-in types, external `data` definitions
    /// from [`PatternCheckContext`], and local module `data` declarations (ADR 0035).
    #[must_use]
    pub fn from_module_with_context(module: &Module, ctx: &PatternCheckContext) -> Self {
        let mut env = Self::default();
        env.register_type("Unit", vec![("()".to_owned(), 0)]);
        env.register_type(
            "Bool",
            vec![("False".to_owned(), 0), ("True".to_owned(), 0)],
        );
        env.register_type(
            "Maybe",
            vec![("Nothing".to_owned(), 0), ("Just".to_owned(), 1)],
        );
        env.register_type("List", vec![("[]".to_owned(), 0), (":".to_owned(), 2)]);
        for inf in ["Nat", "Int", "Rat", "Char", "String", "Symbol"] {
            env.type_domains
                .insert(inf.to_owned(), TypeDomain::Infinite);
        }

        for ext in &ctx.external_data {
            if env.type_domains.contains_key(&ext.type_name) {
                continue;
            }
            let mut ctor_specs = Vec::with_capacity(ext.ctors.len());
            let mut gadt_list = Vec::new();
            for c in &ext.ctors {
                if c.in_scope {
                    env.ctor_to_type
                        .insert(c.name.clone(), ext.type_name.clone());
                    if let Some(fnames) = &c.field_names {
                        env.ctor_fields.insert(c.name.clone(), fnames.clone());
                    }
                }
                if ext.is_gadt
                    && let Some(ret_ty) = &c.ret_type
                {
                    gadt_list.push((c.name.clone(), c.arg_types.clone(), ret_ty.clone()));
                }
                ctor_specs.push((c.name.clone(), c.arg_types.len()));
            }
            if ext.is_gadt && !gadt_list.is_empty() {
                env.nonneg_indices
                    .insert(ext.type_name.clone(), ext.nonneg_indices.clone());
                env.gadt_ctors.insert(ext.type_name.clone(), gadt_list);
            }
            if ext.needs_wildcard {
                ctor_specs.push((format!("{UNNAMED}{}", ext.type_name), 0));
            }
            env.type_domains
                .insert(ext.type_name.clone(), TypeDomain::Finite(ctor_specs));
        }

        for decl in &module.decls {
            if let Decl::Data {
                name,
                params,
                ctors,
                ..
            } = &decl.node
            {
                let mut ctor_specs = Vec::with_capacity(ctors.len());
                let mut gadt_list = Vec::new();
                for c in ctors {
                    let arity = match &c.node.kind {
                        CtorKind::Positional(args) => args.len(),
                        CtorKind::Record(fields) => {
                            let fnames: Vec<String> =
                                fields.iter().map(|f| f.node.name.clone()).collect();
                            env.ctor_fields.insert(c.node.name.clone(), fnames);
                            fields.len()
                        }
                        CtorKind::Gadt(ty) => {
                            let (field_tys, ret_ty) = split_gadt_type_expr(&ty.node);
                            let arity = field_tys.len();
                            gadt_list.push((c.node.name.clone(), field_tys, ret_ty));
                            arity
                        }
                    };
                    ctor_specs.push((c.node.name.clone(), arity));
                }
                if !gadt_list.is_empty() {
                    let nonneg = infer_data_nonneg_indices(name, params.len(), ctors);
                    env.nonneg_indices.insert(name.clone(), nonneg);
                    env.gadt_ctors.insert(name.clone(), gadt_list);
                }
                env.register_type(name, ctor_specs);
            }
        }
        env
    }

    fn register_type(&mut self, type_name: &str, ctors: Vec<(String, usize)>) {
        for (cname, _) in &ctors {
            self.ctor_to_type
                .insert(cname.clone(), type_name.to_owned());
        }
        self.type_domains
            .insert(type_name.to_owned(), TypeDomain::Finite(ctors));
    }

    fn domain_for_type(&self, ty_name: Option<&str>) -> TypeDomain {
        let Some(name) = ty_name else {
            return TypeDomain::Infinite;
        };
        if let Some(rest) = name.strip_prefix("__Tuple")
            && let Ok(k) = rest.parse::<usize>()
        {
            return TypeDomain::Finite(vec![(format!("__Tuple{k}"), k)]);
        }
        self.type_domains
            .get(name)
            .cloned()
            .unwrap_or(TypeDomain::Infinite)
    }

    fn domain_for_type_expr(&self, ty_expr: Option<&TypeExpr>, assumptions: &[Pred]) -> TypeDomain {
        let Some(te) = ty_expr else {
            return TypeDomain::Infinite;
        };
        let head_name = head_type_name(te);
        let base_dom = self.domain_for_type(head_name.as_deref());
        let Some(tname) = head_name else {
            return base_dom;
        };
        let (TypeDomain::Finite(all_ctors), Some(gadt_specs)) =
            (&base_dom, self.gadt_ctors.get(&tname))
        else {
            return base_dom;
        };
        let empty_nonneg = BTreeSet::new();
        let nonneg = self.nonneg_indices.get(&tname).unwrap_or(&empty_nonneg);
        let filtered: Vec<(String, usize)> = all_ctors
            .iter()
            .filter(|(cname, _)| {
                if let Some((_, field_tys, ret_ty)) = gadt_specs.iter().find(|(n, _, _)| n == cname)
                {
                    is_gadt_ctor_reachable(&tname, field_tys, ret_ty, te, assumptions, nonneg)
                } else {
                    true
                }
            })
            .cloned()
            .collect();
        TypeDomain::Finite(filtered)
    }

    /// Whether `pat` has a constructor of a type other than `ty_expr`. The type checker reports
    /// such a pattern, so it is not reported again as an unreachable branch.
    fn is_of_another_type(&self, pat: &NormPat, ty_expr: Option<&TypeExpr>) -> bool {
        match pat {
            NormPat::Ctor {
                head: PatHead::Ctor(name),
                ..
            } => {
                let head = ty_expr.and_then(head_type_name);
                matches!(
                    self.domain_for_type(head.as_deref()),
                    TypeDomain::Finite(ctors) if ctors.iter().all(|(ctor, _)| ctor != name)
                )
            }
            NormPat::Or(alts) => alts.iter().all(|alt| self.is_of_another_type(alt, ty_expr)),
            _ => false,
        }
    }

    fn domain_for_ctor(&self, ctor: &PatHead) -> TypeDomain {
        match ctor {
            PatHead::Lit(_) => TypeDomain::Infinite,
            PatHead::Tuple(k) => TypeDomain::Finite(vec![(format!("__Tuple{k}"), *k)]),
            PatHead::Unnamed(ty) => self.domain_for_type(Some(ty)),
            PatHead::Ctor(name) => {
                if let Some(ty) = self.ctor_to_type.get(name) {
                    self.domain_for_type(Some(ty))
                } else {
                    TypeDomain::Infinite
                }
            }
        }
    }
}

fn split_gadt_type_expr(ty: &TypeExpr) -> (Vec<TypeExpr>, TypeExpr) {
    let mut fields = Vec::new();
    let mut cur = ty;
    loop {
        match cur {
            TypeExpr::Constrained { ty: inner, .. } => cur = &inner.node,
            TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => {
                fields.push(param.node.clone());
                cur = &ret.node;
            }
            other => return (fields, other.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum PatHead {
    Ctor(String),
    Tuple(usize),
    Lit(String),
    /// The values of the named type whose constructors no pattern can write (ADR 0151). It is
    /// a head of the witnesses, never of a pattern.
    Unnamed(String),
}

/// The start of the name that [`PatHead::Unnamed`] has in a [`TypeDomain`].
const UNNAMED: &str = "__Unnamed ";

/// Normalized pattern for Maranget's algorithm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormPat {
    Wildcard,
    Ctor {
        head: PatHead,
        args: Vec<NormPat>,
    },
    Or(Vec<NormPat>),
    /// Structural record; a label that is not listed matches anything (ADR 0150).
    Record(BTreeMap<String, NormPat>),
}

impl NormPat {
    /// Lowers a syntax [`Pattern`] into [`NormPat`], normalizing lists and records.
    #[must_use]
    pub fn from_ast(pat: &Pattern, env: &PatternEnv) -> Self {
        match pat {
            Pattern::Wildcard | Pattern::Var(_) => Self::Wildcard,
            Pattern::Lazy(inner) => Self::from_ast(&inner.node, env),
            Pattern::Unit => Self::Ctor {
                head: PatHead::Ctor("()".to_owned()),
                args: Vec::new(),
            },
            Pattern::Bool(b) => Self::Ctor {
                head: PatHead::Ctor(if *b { "True" } else { "False" }.to_owned()),
                args: Vec::new(),
            },
            Pattern::Nat(n) => Self::Ctor {
                head: PatHead::Lit(format!("num:{}", BigRat::from_nat(n.clone()))),
                args: Vec::new(),
            },
            Pattern::NegNat(n) => {
                let r = BigRat::from_nat(n.clone()).negate();
                Self::Ctor {
                    head: PatHead::Lit(format!("num:{r}")),
                    args: Vec::new(),
                }
            }
            Pattern::Rat(r) => Self::Ctor {
                head: PatHead::Lit(format!("num:{r}")),
                args: Vec::new(),
            },
            Pattern::NegRat(r) => Self::Ctor {
                head: PatHead::Lit(format!("num:{}", r.negate())),
                args: Vec::new(),
            },
            Pattern::Char(c) => Self::Ctor {
                head: PatHead::Lit(format!("char:{c:?}")),
                args: Vec::new(),
            },
            Pattern::String(s) => Self::Ctor {
                head: PatHead::Lit(format!("str:{s:?}")),
                args: Vec::new(),
            },
            Pattern::Symbol(s) => Self::Ctor {
                head: PatHead::Lit(format!("sym:{s}")),
                args: Vec::new(),
            },
            Pattern::Tuple(elems) => Self::Ctor {
                head: PatHead::Tuple(elems.len()),
                args: elems.iter().map(|e| Self::from_ast(&e.node, env)).collect(),
            },
            Pattern::List(elems) => {
                let mut acc = Self::Ctor {
                    head: PatHead::Ctor("[]".to_owned()),
                    args: Vec::new(),
                };
                for elem in elems.iter().rev() {
                    acc = Self::Ctor {
                        head: PatHead::Ctor(":".to_owned()),
                        args: vec![Self::from_ast(&elem.node, env), acc],
                    };
                }
                acc
            }
            Pattern::Cons(h, t) => Self::Ctor {
                head: PatHead::Ctor(":".to_owned()),
                args: vec![Self::from_ast(&h.node, env), Self::from_ast(&t.node, env)],
            },
            Pattern::Con { name, args } => Self::Ctor {
                head: PatHead::Ctor(name.clone()),
                args: args.iter().map(|a| Self::from_ast(&a.node, env)).collect(),
            },
            Pattern::AnonRecord { fields, .. } => Self::Record(
                fields
                    .iter()
                    .map(|(label, p)| (label.clone(), Self::from_ast(&p.node, env)))
                    .collect(),
            ),
            Pattern::Record { name, fields } => {
                let declared = env.ctor_fields.get(name);
                let args = if let Some(order) = declared {
                    order
                        .iter()
                        .map(|fname| {
                            fields
                                .iter()
                                .find(|(n, _)| n == fname)
                                .map_or(Self::Wildcard, |(_, p)| Self::from_ast(&p.node, env))
                        })
                        .collect()
                } else {
                    fields
                        .iter()
                        .map(|(_, p)| Self::from_ast(&p.node, env))
                        .collect()
                };
                Self::Ctor {
                    head: PatHead::Ctor(name.clone()),
                    args,
                }
            }
            Pattern::Or(pats) => {
                if pats.len() == 1 {
                    Self::from_ast(&pats[0].node, env)
                } else {
                    Self::Or(pats.iter().map(|p| Self::from_ast(&p.node, env)).collect())
                }
            }
        }
    }

    /// A variable, `_`, or a structural record of only these.
    fn matches_anything(&self) -> bool {
        match self {
            Self::Wildcard => true,
            Self::Record(fields) => fields.values().all(Self::matches_anything),
            Self::Ctor { .. } | Self::Or(_) => false,
        }
    }

    /// Formats a witness that is an argument of a constructor.
    fn format_witness_arg(&self) -> String {
        let text = self.format_witness();
        match self {
            Self::Record(_) => format!("({text})"),
            Self::Ctor {
                head: PatHead::Ctor(name),
                args,
            } if name != ":" && !args.is_empty() => format!("({text})"),
            _ => text,
        }
    }

    fn format_witness(&self) -> String {
        match self {
            Self::Wildcard => "_".to_owned(),
            Self::Record(fields) => {
                let inner: Vec<String> = fields
                    .iter()
                    .map(|(label, p)| format!("{label} = {}", p.format_witness()))
                    .collect();
                format!("{{ {} }}", inner.join(", "))
            }
            Self::Or(alts) => alts
                .first()
                .map_or_else(|| "_".to_owned(), Self::format_witness),
            Self::Ctor { head, args } => match head {
                PatHead::Tuple(_) => {
                    let inner: Vec<String> = args.iter().map(Self::format_witness).collect();
                    format!("({})", inner.join(", "))
                }
                PatHead::Ctor(name) if name == ":" && args.len() == 2 => {
                    format!(
                        "({} : {})",
                        args[0].format_witness(),
                        args[1].format_witness()
                    )
                }
                PatHead::Ctor(name) => {
                    if args.is_empty() {
                        name.clone()
                    } else {
                        let inner: Vec<String> =
                            args.iter().map(Self::format_witness_arg).collect();
                        format!("{name} {}", inner.join(" "))
                    }
                }
                PatHead::Lit(s) => s.clone(),
                PatHead::Unnamed(_) => "_".to_owned(),
            },
        }
    }

    /// The type of the first [`PatHead::Unnamed`] in a witness.
    fn unnamed_type(&self) -> Option<&str> {
        match self {
            Self::Wildcard => None,
            Self::Ctor {
                head: PatHead::Unnamed(ty),
                ..
            } => Some(ty),
            Self::Ctor { args: pats, .. } | Self::Or(pats) => {
                pats.iter().find_map(Self::unnamed_type)
            }
            Self::Record(fields) => fields.values().find_map(Self::unnamed_type),
        }
    }
}

/// Adds the help for the values that only a `_` matches, if `witness` has one.
fn with_wildcard_help(diag: Diagnostic, witness: &[NormPat], env: &PatternEnv) -> Diagnostic {
    let Some(ty) = witness.iter().find_map(NormPat::unnamed_type) else {
        return diag;
    };
    let has_constructors =
        matches!(env.type_domains.get(ty), Some(TypeDomain::Finite(ctors)) if ctors.len() > 1);
    diag.with_help(wildcard_help(ty, has_constructors))
}

fn specialize_row(
    first: &NormPat,
    rest: &[NormPat],
    head: &PatHead,
    arity: usize,
    out: &mut Vec<Vec<NormPat>>,
) {
    match first {
        NormPat::Wildcard => {
            let mut new_row = vec![NormPat::Wildcard; arity];
            new_row.extend_from_slice(rest);
            out.push(new_row);
        }
        NormPat::Ctor {
            head: row_head,
            args,
        } if row_head == head => {
            let mut new_row = args.clone();
            if new_row.len() < arity {
                new_row.resize(arity, NormPat::Wildcard);
            }
            new_row.extend_from_slice(rest);
            out.push(new_row);
        }
        NormPat::Or(alts) => {
            for alt in alts {
                specialize_row(alt, rest, head, arity, out);
            }
        }
        _ => {}
    }
}

fn specialize_matrix(matrix: &[Vec<NormPat>], head: &PatHead, arity: usize) -> Vec<Vec<NormPat>> {
    let mut out = Vec::new();
    for row in matrix {
        let Some(first) = row.first() else {
            continue;
        };
        specialize_row(first, &row[1..], head, arity, &mut out);
    }
    out
}

fn default_row(first: &NormPat, rest: &[NormPat], out: &mut Vec<Vec<NormPat>>) {
    match first {
        NormPat::Wildcard => out.push(rest.to_vec()),
        NormPat::Or(alts) => {
            for alt in alts {
                default_row(alt, rest, out);
            }
        }
        NormPat::Ctor { .. } | NormPat::Record(_) => {}
    }
}

fn default_matrix(matrix: &[Vec<NormPat>]) -> Vec<Vec<NormPat>> {
    let mut out = Vec::new();
    for row in matrix {
        if let Some(first) = row.first() {
            default_row(first, &row[1..], &mut out);
        }
    }
    out
}

fn collect_heads_from_pat(pat: &NormPat, out: &mut BTreeSet<PatHead>) {
    match pat {
        NormPat::Ctor { head, .. } => {
            out.insert(head.clone());
        }
        NormPat::Or(alts) => {
            for alt in alts {
                collect_heads_from_pat(alt, out);
            }
        }
        NormPat::Wildcard | NormPat::Record(_) => {}
    }
}

fn collect_present_heads(matrix: &[Vec<NormPat>]) -> BTreeSet<PatHead> {
    let mut out = BTreeSet::new();
    for row in matrix {
        if let Some(first) = row.first() {
            collect_heads_from_pat(first, &mut out);
        }
    }
    out
}

/// The first constructor of a pattern, looking inside or-patterns.
fn first_head(pat: &NormPat) -> Option<&PatHead> {
    match pat {
        NormPat::Ctor { head, .. } => Some(head),
        NormPat::Or(alts) => alts.iter().find_map(first_head),
        NormPat::Wildcard | NormPat::Record(_) => None,
    }
}

fn collect_labels(pat: &NormPat, out: &mut Option<BTreeSet<String>>) {
    match pat {
        NormPat::Record(fields) => out.get_or_insert_default().extend(fields.keys().cloned()),
        NormPat::Or(alts) => alts.iter().for_each(|alt| collect_labels(alt, out)),
        NormPat::Wildcard | NormPat::Ctor { .. } => {}
    }
}

/// The labels of the structural records in the first column of `matrix` and in
/// `probe`, or `None` when neither has a record (ADR 0150).
fn record_labels(matrix: &[Vec<NormPat>], probe: Option<&NormPat>) -> Option<BTreeSet<String>> {
    let mut out = None;
    for pat in matrix.iter().filter_map(|row| row.first()).chain(probe) {
        collect_labels(pat, &mut out);
    }
    out
}

/// Replaces the first column of a row by one column per label. A constructor
/// is ill-typed next to a record, so its row is dropped.
fn open_record_row(
    first: &NormPat,
    rest: &[NormPat],
    labels: &BTreeSet<String>,
    out: &mut Vec<Vec<NormPat>>,
) {
    let mut row: Vec<NormPat> = match first {
        NormPat::Wildcard => vec![NormPat::Wildcard; labels.len()],
        NormPat::Record(fields) => labels
            .iter()
            .map(|label| fields.get(label).cloned().unwrap_or(NormPat::Wildcard))
            .collect(),
        NormPat::Or(alts) => {
            for alt in alts {
                open_record_row(alt, rest, labels, out);
            }
            return;
        }
        NormPat::Ctor { .. } => return,
    };
    row.extend_from_slice(rest);
    out.push(row);
}

fn open_record_matrix(matrix: &[Vec<NormPat>], labels: &BTreeSet<String>) -> Vec<Vec<NormPat>> {
    let mut out = Vec::new();
    for row in matrix {
        if let Some((first, rest)) = row.split_first() {
            open_record_row(first, rest, labels, &mut out);
        }
    }
    out
}

fn infer_column_domain(
    matrix: &[Vec<NormPat>],
    known_type: Option<&TypeExpr>,
    assumptions: &[Pred],
    env: &PatternEnv,
) -> TypeDomain {
    if let Some(ty) = known_type {
        let dom = env.domain_for_type_expr(Some(ty), assumptions);
        if matches!(dom, TypeDomain::Finite(_)) {
            return dom;
        }
    }
    matrix
        .iter()
        .filter_map(|row| row.first())
        .find_map(first_head)
        .map_or(TypeDomain::Infinite, |head| env.domain_for_ctor(head))
}

fn head_from_ctor_name(cname: &str) -> PatHead {
    if let Some(rest) = cname.strip_prefix("__Tuple") {
        PatHead::Tuple(rest.parse::<usize>().unwrap_or(0))
    } else if let Some(ty) = cname.strip_prefix(UNNAMED) {
        PatHead::Unnamed(ty.to_owned())
    } else {
        PatHead::Ctor(cname.to_owned())
    }
}

/// Maranget usefulness predicate `U(P, q)`.
#[must_use]
pub fn is_useful(
    matrix: &[Vec<NormPat>],
    vector: &[NormPat],
    col_types: &[Option<String>],
    env: &PatternEnv,
) -> bool {
    let expr_cols: Vec<Option<TypeExpr>> = col_types
        .iter()
        .map(|opt| opt.as_ref().map(|n| TypeExpr::Con(n.clone())))
        .collect();
    is_useful_with_gadt(matrix, vector, &expr_cols, &[], env)
}

fn is_useful_with_gadt(
    matrix: &[Vec<NormPat>],
    vector: &[NormPat],
    col_types: &[Option<TypeExpr>],
    assumptions: &[Pred],
    env: &PatternEnv,
) -> bool {
    if vector.is_empty() {
        return matrix.is_empty();
    }
    let q0 = &vector[0];
    let rest_q = &vector[1..];
    let rest_tys = if col_types.len() > 1 {
        &col_types[1..]
    } else {
        &[]
    };

    // An or-pattern is split first, so that each alternative meets the column alone.
    if !matches!(q0, NormPat::Or(_))
        && let Some(labels) = record_labels(matrix, Some(q0))
    {
        let mut opened = Vec::new();
        open_record_row(q0, rest_q, &labels, &mut opened);
        // Only a constructor opens to nothing. The type checker reports it.
        let Some(vector) = opened.first() else {
            return true;
        };
        let mut open_tys = vec![None; labels.len()];
        open_tys.extend_from_slice(rest_tys);
        let open_m = open_record_matrix(matrix, &labels);
        return is_useful_with_gadt(&open_m, vector, &open_tys, assumptions, env);
    }

    match q0 {
        NormPat::Record(_) => unreachable!("a record column is opened above"),
        NormPat::Ctor { head, args } => {
            if let Some(known_ty) = col_types.first().and_then(Option::as_ref)
                && let TypeDomain::Finite(allowed) =
                    env.domain_for_type_expr(Some(known_ty), assumptions)
                && !allowed
                    .iter()
                    .any(|(cname, _)| &head_from_ctor_name(cname) == head)
            {
                return false;
            }
            let spec_m = specialize_matrix(matrix, head, args.len());
            let mut spec_v = args.clone();
            spec_v.extend_from_slice(rest_q);
            let mut spec_tys = vec![None; args.len()];
            spec_tys.extend_from_slice(rest_tys);
            is_useful_with_gadt(&spec_m, &spec_v, &spec_tys, assumptions, env)
        }
        NormPat::Or(alts) => alts.iter().any(|alt| {
            let mut v = vec![alt.clone()];
            v.extend_from_slice(rest_q);
            is_useful_with_gadt(matrix, &v, col_types, assumptions, env)
        }),
        NormPat::Wildcard => {
            let known_ty = col_types.first().and_then(Option::as_ref);
            let domain = infer_column_domain(matrix, known_ty, assumptions, env);
            let present_heads = collect_present_heads(matrix);

            if let TypeDomain::Finite(all_ctors) = &domain {
                if all_ctors.is_empty() {
                    return false;
                }
                let all_covered = all_ctors
                    .iter()
                    .all(|(cname, _)| present_heads.contains(&head_from_ctor_name(cname)));

                if all_covered {
                    return all_ctors.iter().any(|(cname, arity)| {
                        let head = head_from_ctor_name(cname);
                        let spec_m = specialize_matrix(matrix, &head, *arity);
                        let mut spec_v = vec![NormPat::Wildcard; *arity];
                        spec_v.extend_from_slice(rest_q);
                        let mut spec_tys = vec![None; *arity];
                        spec_tys.extend_from_slice(rest_tys);
                        is_useful_with_gadt(&spec_m, &spec_v, &spec_tys, assumptions, env)
                    });
                }
            }

            let def_m = default_matrix(matrix);
            is_useful_with_gadt(&def_m, rest_q, rest_tys, assumptions, env)
        }
    }
}

/// Computes a concrete missing pattern witness (Maranget `I(P, n)`), if non-exhaustive.
#[must_use]
pub fn find_missing_witness(
    matrix: &[Vec<NormPat>],
    arity: usize,
    col_types: &[Option<String>],
    env: &PatternEnv,
) -> Option<Vec<NormPat>> {
    let expr_cols: Vec<Option<TypeExpr>> = col_types
        .iter()
        .map(|opt| opt.as_ref().map(|n| TypeExpr::Con(n.clone())))
        .collect();
    find_missing_witness_with_gadt(matrix, arity, &expr_cols, &[], env)
}

fn find_missing_witness_with_gadt(
    matrix: &[Vec<NormPat>],
    arity: usize,
    col_types: &[Option<TypeExpr>],
    assumptions: &[Pred],
    env: &PatternEnv,
) -> Option<Vec<NormPat>> {
    if arity == 0 {
        return if matrix.is_empty() {
            Some(Vec::new())
        } else {
            None
        };
    }
    let rest_tys = if col_types.len() > 1 {
        &col_types[1..]
    } else {
        &[]
    };
    if let Some(labels) = record_labels(matrix, None) {
        let mut open_tys = vec![None; labels.len()];
        open_tys.extend_from_slice(rest_tys);
        let mut fields = find_missing_witness_with_gadt(
            &open_record_matrix(matrix, &labels),
            labels.len() + arity - 1,
            &open_tys,
            assumptions,
            env,
        )?;
        let tail = fields.split_off(labels.len());
        let named: BTreeMap<String, NormPat> = labels
            .into_iter()
            .zip(fields)
            .filter(|(_, p)| !matches!(p, NormPat::Wildcard))
            .collect();
        let mut out = vec![if named.is_empty() {
            NormPat::Wildcard
        } else {
            NormPat::Record(named)
        }];
        out.extend(tail);
        return Some(out);
    }
    let known_ty = col_types.first().and_then(Option::as_ref);
    let domain = infer_column_domain(matrix, known_ty, assumptions, env);

    let present_heads = collect_present_heads(matrix);

    if let TypeDomain::Finite(all_ctors) = &domain {
        if all_ctors.is_empty() {
            return None;
        }
        let named: Vec<&(String, usize)> = all_ctors
            .iter()
            .filter(|(cname, _)| !cname.starts_with(UNNAMED))
            .collect();
        let all_named_covered = named
            .iter()
            .all(|(cname, _)| present_heads.contains(&head_from_ctor_name(cname)));

        if all_named_covered {
            for (cname, c_arity) in &named {
                let head = head_from_ctor_name(cname);
                let spec_m = specialize_matrix(matrix, &head, *c_arity);
                let mut spec_tys = vec![None; *c_arity];
                spec_tys.extend_from_slice(rest_tys);
                if let Some(sub) = find_missing_witness_with_gadt(
                    &spec_m,
                    c_arity + (arity - 1),
                    &spec_tys,
                    assumptions,
                    env,
                ) {
                    let (args, tail) = sub.split_at(*c_arity);
                    let mut out = vec![NormPat::Ctor {
                        head,
                        args: args.to_vec(),
                    }];
                    out.extend_from_slice(tail);
                    return Some(out);
                }
            }
            if named.len() == all_ctors.len() {
                return None;
            }
        }
    }

    let def_m = default_matrix(matrix);
    let tail = find_missing_witness_with_gadt(&def_m, arity - 1, rest_tys, assumptions, env)?;
    let missing_head = if let TypeDomain::Finite(all_ctors) = &domain {
        all_ctors
            .iter()
            .find_map(|(cname, c_arity)| {
                let head = head_from_ctor_name(cname);
                (!present_heads.contains(&head)).then(|| NormPat::Ctor {
                    head,
                    args: vec![NormPat::Wildcard; *c_arity],
                })
            })
            // A row that takes any value here takes the unnamed ones, so another column lacks
            // a case.
            .filter(|missing| def_m.is_empty() || missing.unnamed_type().is_none())
            .unwrap_or(NormPat::Wildcard)
    } else {
        NormPat::Wildcard
    };
    let mut out = vec![missing_head];
    out.extend(tail);
    Some(out)
}

fn span_for(file: &str, source: &str, range: ByteRange) -> Span {
    if source.is_empty() {
        Span::new(file, 1, 1, range)
    } else {
        Span::from_source(file, source, range.start, range.end)
    }
}

fn extract_param_type_exprs(sig: Option<&TypeExpr>, arity: usize) -> Vec<Option<TypeExpr>> {
    let mut out = Vec::with_capacity(arity);
    let mut cur = sig;
    while let Some(TypeExpr::Constrained { ty, .. } | TypeExpr::EffectAnnotated { ty, .. }) = cur {
        cur = Some(&ty.node);
    }
    for _ in 0..arity {
        while let Some(TypeExpr::EffectAnnotated { ty, .. }) = cur {
            cur = Some(&ty.node);
        }
        match cur {
            Some(TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. }) => {
                out.push(Some(param.node.clone()));
                cur = Some(&ret.node);
            }
            _ => out.push(None),
        }
    }
    out
}

pub(crate) fn head_type_name(ty: &TypeExpr) -> Option<String> {
    match ty {
        TypeExpr::Lazy(inner) | TypeExpr::Refined { base: inner, .. } => {
            head_type_name(&inner.node)
        }
        TypeExpr::Constrained { ty, .. } | TypeExpr::EffectAnnotated { ty, .. } => {
            head_type_name(&ty.node)
        }
        TypeExpr::Unit => Some("Unit".to_owned()),
        TypeExpr::Con(name) => Some(name.clone()),
        TypeExpr::App(f, _) => head_type_name(&f.node),
        TypeExpr::Tuple(elems) => Some(format!("__Tuple{}", elems.len())),
        _ => None,
    }
}

/// Checks guard chains, pattern reachability, and exhaustiveness across a module.
pub fn check_module_patterns(file: &str, source: &str, module: &Module, bag: &mut DiagnosticBag) {
    check_all_patterns(file, source, module, bag);
}

/// Checks patterns and guards in a contiguous slice of equations for one function.
pub fn check_fun_equations(
    file: &str,
    source: &str,
    equations: &[(&FunEq, ByteRange)],
    sig: Option<&TypeExpr>,
    env: &PatternEnv,
    bag: &mut DiagnosticBag,
) {
    let ctx = PatternCheckContext::default();
    check_fun_equations_with_context(file, source, equations, sig, env, &ctx, bag);
}

fn check_fun_equations_with_context(
    file: &str,
    source: &str,
    equations: &[(&FunEq, ByteRange)],
    sig: Option<&TypeExpr>,
    env: &PatternEnv,
    ctx: &PatternCheckContext,
    bag: &mut DiagnosticBag,
) {
    if equations.is_empty() {
        return;
    }
    let fn_name = equations[0].0.name.as_str();
    let arity = equations[0].0.params.len();
    let col_types = extract_param_type_exprs(sig, arity);
    let empty_preds = Vec::new();
    let assumptions = ctx
        .fn_param_refinements
        .get(fn_name)
        .unwrap_or(&empty_preds);

    // Precompute whether each equation covers its pattern unconditionally.
    let mut is_unconditional = Vec::with_capacity(equations.len());
    for (eq, _) in equations {
        let uncond = check_body_guards(file, source, &eq.body, env, bag);
        is_unconditional.push(uncond);
        check_expr_cases(file, source, &eq.body, env, ctx, assumptions, bag);
        let mut where_sigs: BTreeMap<&str, &TypeExpr> = BTreeMap::new();
        let mut where_grouped: Vec<(&str, Vec<(&FunEq, ByteRange)>)> = Vec::new();
        for wc in &eq.where_clauses {
            for item in &wc.node {
                match &item.node {
                    WhereItem::Sig { name, ty, .. } => {
                        where_sigs.insert(name.as_str(), &ty.node);
                    }
                    WhereItem::Eq(weq) => {
                        if let Some((_, list)) =
                            where_grouped.iter_mut().find(|(n, _)| *n == weq.name)
                        {
                            list.push((weq, item.span));
                        } else {
                            where_grouped.push((weq.name.as_str(), vec![(weq, item.span)]));
                        }
                    }
                }
            }
        }
        for (wname, weq_group) in where_grouped {
            let wsig = where_sigs.get(wname).copied();
            check_fun_equations_with_context(file, source, &weq_group, wsig, env, ctx, bag);
        }
    }

    // Check missing `otherwise` when no subsequent unconditional equation exists.
    for (i, (eq, span)) in equations.iter().enumerate() {
        if !is_unconditional[i] {
            let has_later_unconditional = is_unconditional[i + 1..].iter().any(|&u| u);
            if !has_later_unconditional {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02107"),
                    span_for(file, source, *span),
                    format!(
                        "guard chain in `{}` does not end with `otherwise` and has no following unconditional equation",
                        eq.name
                    ),
                ));
            }
        }
    }

    // Reachability & exhaustiveness using Maranget matrix.
    let mut covered: Vec<Vec<NormPat>> = Vec::new();
    let mut skipped_all_wildcard_guard = false;
    for (i, (eq, span)) in equations.iter().enumerate() {
        if eq.params.len() != arity {
            continue;
        }
        let row: Vec<NormPat> = eq
            .params
            .iter()
            .map(|p| NormPat::from_ast(&p.node, env))
            .collect();
        let mut is_valid_absurd = false;
        for (idx, p) in eq.params.iter().enumerate() {
            if matches!(p.node, Pattern::Unit)
                && let Some(Some(ty)) = col_types.get(idx)
                && !is_unit_type_expr(ty)
            {
                let mut probe = row.clone();
                probe[idx] = NormPat::Wildcard;
                if is_useful_with_gadt(&covered, &probe, &col_types, assumptions, env) {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E02108"),
                        span_for(file, source, p.span),
                        "absurd pattern `()` used on an inhabited branch",
                    ));
                } else {
                    is_valid_absurd = true;
                }
            }
        }
        let is_mistyped = row
            .iter()
            .zip(&col_types)
            .any(|(pat, ty)| env.is_of_another_type(pat, ty.as_ref()));
        if !is_valid_absurd
            && !is_mistyped
            && !is_useful_with_gadt(&covered, &row, &col_types, assumptions, env)
            && !(eq.params.iter().all(is_variable)
                && !is_useful_with_gadt(&[], &row, &col_types, assumptions, env))
            && !has_unreachable(bag, file, patterns_range(&eq.params))
        {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E07100"),
                span_for(file, source, *span),
                format!("unreachable pattern branch in `{}`", eq.name),
            ));
        }
        if is_unconditional[i] && !is_valid_absurd {
            covered.push(row);
        } else if row.iter().all(NormPat::matches_anything) {
            skipped_all_wildcard_guard = true;
        }
    }

    if arity > 0
        && !skipped_all_wildcard_guard
        && let Some(witness) =
            find_missing_witness_with_gadt(&covered, arity, &col_types, assumptions, env)
    {
        let witness_str: Vec<String> = witness.iter().map(NormPat::format_witness).collect();
        let last_span = equations.last().map_or(ByteRange::new(0, 0), |(_, s)| *s);
        let diag = Diagnostic::error(
            DiagnosticCode::from_static("E02103"),
            span_for(file, source, last_span),
            format!(
                "non-exhaustive patterns in `{}`: missing case `{}`",
                equations[0].0.name,
                witness_str.join(" ")
            ),
        );
        bag.push(with_wildcard_help(diag, &witness, env));
    }
}

fn check_body_guards(
    file: &str,
    source: &str,
    body: &EqBody,
    _env: &PatternEnv,
    bag: &mut DiagnosticBag,
) -> bool {
    match body {
        EqBody::Simple(_) | EqBody::With { .. } => true,
        EqBody::Guarded(branches) => {
            let mut saw_otherwise = false;
            for b in branches {
                if saw_otherwise {
                    bag.push(Diagnostic::error(
                        DiagnosticCode::from_static("E07100"),
                        span_for(file, source, b.span),
                        "unreachable guard branch after `otherwise`",
                    ));
                }
                if matches!(b.node.cond.node, GuardCond::Otherwise) {
                    saw_otherwise = true;
                }
            }
            saw_otherwise
        }
    }
}

fn check_expr_cases(
    file: &str,
    source: &str,
    body: &EqBody,
    env: &PatternEnv,
    ctx: &PatternCheckContext,
    assumptions: &[Pred],
    bag: &mut DiagnosticBag,
) {
    match body {
        EqBody::Simple(e) => {
            check_cases_in_expr(file, source, &e.node, e.span, env, ctx, assumptions, bag);
        }
        EqBody::With {
            scrutinee,
            branches,
        } => {
            check_cases_in_expr(
                file,
                source,
                &scrutinee.node,
                scrutinee.span,
                env,
                ctx,
                assumptions,
                bag,
            );
            check_case_branches(
                file,
                source,
                scrutinee.span,
                branches,
                env,
                ctx,
                assumptions,
                bag,
            );
        }
        EqBody::Guarded(branches) => {
            for b in branches {
                if let GuardCond::Expr(cond_e) = &b.node.cond.node {
                    check_cases_in_expr(
                        file,
                        source,
                        &cond_e.node,
                        cond_e.span,
                        env,
                        ctx,
                        assumptions,
                        bag,
                    );
                }
                check_cases_in_expr(
                    file,
                    source,
                    &b.node.body.node,
                    b.node.body.span,
                    env,
                    ctx,
                    assumptions,
                    bag,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_cases_in_expr(
    file: &str,
    source: &str,
    expr: &Expr,
    expr_span: ByteRange,
    env: &PatternEnv,
    ctx: &PatternCheckContext,
    assumptions: &[Pred],
    bag: &mut DiagnosticBag,
) {
    match expr {
        Expr::Neg(e) | Expr::Lazy(e) => {
            check_cases_in_expr(file, source, &e.node, e.span, env, ctx, assumptions, bag);
        }
        Expr::FieldAccess { target, .. } => {
            check_cases_in_expr(
                file,
                source,
                &target.node,
                target.span,
                env,
                ctx,
                assumptions,
                bag,
            );
        }
        Expr::App(f, a) => {
            check_cases_in_expr(file, source, &f.node, f.span, env, ctx, assumptions, bag);
            check_cases_in_expr(file, source, &a.node, a.span, env, ctx, assumptions, bag);
        }
        Expr::BinOp { lhs, rhs, .. } => {
            check_cases_in_expr(
                file,
                source,
                &lhs.node,
                lhs.span,
                env,
                ctx,
                assumptions,
                bag,
            );
            check_cases_in_expr(
                file,
                source,
                &rhs.node,
                rhs.span,
                env,
                ctx,
                assumptions,
                bag,
            );
        }
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            check_cases_in_expr(
                file,
                source,
                &cond.node,
                cond.span,
                env,
                ctx,
                assumptions,
                bag,
            );
            check_cases_in_expr(
                file,
                source,
                &then_br.node,
                then_br.span,
                env,
                ctx,
                assumptions,
                bag,
            );
            check_cases_in_expr(
                file,
                source,
                &else_br.node,
                else_br.span,
                env,
                ctx,
                assumptions,
                bag,
            );
        }
        Expr::Assume { cond, body } => {
            check_cases_in_expr(
                file,
                source,
                &cond.node,
                cond.span,
                env,
                ctx,
                assumptions,
                bag,
            );
            check_cases_in_expr(
                file,
                source,
                &body.node,
                body.span,
                env,
                ctx,
                assumptions,
                bag,
            );
        }
        Expr::Perform { args, .. } => {
            for a in args {
                check_cases_in_expr(file, source, &a.node, a.span, env, ctx, assumptions, bag);
            }
        }
        Expr::Lambda { params, body } => {
            check_lambda_params(file, source, expr_span, params, env, assumptions, bag);
            check_cases_in_expr(
                file,
                source,
                &body.node,
                body.span,
                env,
                ctx,
                assumptions,
                bag,
            );
        }
        Expr::Handle {
            body,
            return_clauses,
            op_clauses,
        } => {
            check_cases_in_expr(
                file,
                source,
                &body.node,
                body.span,
                env,
                ctx,
                assumptions,
                bag,
            );
            for rc in return_clauses {
                check_cases_in_expr(
                    file,
                    source,
                    &rc.node.body.node,
                    rc.node.body.span,
                    env,
                    ctx,
                    assumptions,
                    bag,
                );
            }
            for oc in op_clauses {
                check_cases_in_expr(
                    file,
                    source,
                    &oc.node.body.node,
                    oc.node.body.span,
                    env,
                    ctx,
                    assumptions,
                    bag,
                );
            }
        }
        Expr::Tuple(elems) | Expr::List(elems) => {
            for e in elems {
                check_cases_in_expr(file, source, &e.node, e.span, env, ctx, assumptions, bag);
            }
        }
        Expr::Record { fields, .. } => {
            for (_, v) in fields {
                check_cases_in_expr(file, source, &v.node, v.span, env, ctx, assumptions, bag);
            }
        }
        Expr::Case {
            scrutinee,
            branches,
        } => {
            check_cases_in_expr(
                file,
                source,
                &scrutinee.node,
                scrutinee.span,
                env,
                ctx,
                assumptions,
                bag,
            );
            check_case_branches(
                file,
                source,
                expr_span,
                branches,
                env,
                ctx,
                assumptions,
                bag,
            );
        }
        _ => {}
    }
}

/// Checks the parameter patterns of a lambda as the one equation of a function
/// (Emet ADR 0079).
fn check_lambda_params(
    file: &str,
    source: &str,
    lambda_span: ByteRange,
    params: &[Spanned<Pattern>],
    env: &PatternEnv,
    assumptions: &[Pred],
    bag: &mut DiagnosticBag,
) {
    let row: Vec<NormPat> = params
        .iter()
        .map(|p| NormPat::from_ast(&p.node, env))
        .collect();
    let col_types = vec![None; params.len()];
    if let Some(witness) =
        find_missing_witness_with_gadt(&[row], params.len(), &col_types, assumptions, env)
    {
        let witness_str: Vec<String> = witness.iter().map(NormPat::format_witness).collect();
        let diag = Diagnostic::error(
            DiagnosticCode::from_static("E02103"),
            span_for(file, source, lambda_span),
            format!(
                "non-exhaustive patterns in a lambda: missing case `{}`",
                witness_str.join(" ")
            ),
        );
        bag.push(with_wildcard_help(diag, &witness, env));
    }
}

/// Whether `pat` is a variable or `_`. An equation or a branch of such patterns can be the only
/// way to write a function on a type without values (Emet ADR 0187).
fn is_variable(pat: &Spanned<Pattern>) -> bool {
    match &pat.node {
        Pattern::Var(_) | Pattern::Wildcard => true,
        Pattern::Lazy(inner) => is_variable(inner),
        _ => false,
    }
}

/// The range from the first to the last of `patterns`.
pub(crate) fn patterns_range(patterns: &[Spanned<Pattern>]) -> ByteRange {
    match patterns {
        [first, .., last] => ByteRange::new(first.span.start, last.span.end),
        [only] => only.span,
        [] => ByteRange::new(0, 0),
    }
}

/// Whether `bag` already has the diagnostic of an unreachable branch for the patterns at
/// `range`, so that a branch has one at most (Emet ADR 0187).
pub(crate) fn has_unreachable(bag: &DiagnosticBag, file: &str, range: ByteRange) -> bool {
    bag.has_code_in("E07100", file, range)
}

/// The variables that `patterns` bind again after the first time. The alternatives of an
/// or-pattern do not bind for each other (Emet ADR 0187).
pub(crate) fn repeated_variables(patterns: &[Spanned<Pattern>]) -> Vec<(&str, ByteRange)> {
    fn visit<'p>(
        pat: &'p Spanned<Pattern>,
        bound: &mut BTreeSet<&'p str>,
        repeated: &mut Vec<(&'p str, ByteRange)>,
    ) {
        match &pat.node {
            Pattern::Var(name) => {
                if !bound.insert(name) {
                    repeated.push((name, pat.span));
                }
            }
            Pattern::Lazy(inner) => visit(inner, bound, repeated),
            Pattern::Tuple(parts) | Pattern::List(parts) | Pattern::Con { args: parts, .. } => {
                for part in parts {
                    visit(part, bound, repeated);
                }
            }
            Pattern::Cons(head, tail) => {
                visit(head, bound, repeated);
                visit(tail, bound, repeated);
            }
            Pattern::Record { fields, .. } => {
                for (_, part) in fields {
                    visit(part, bound, repeated);
                }
            }
            Pattern::AnonRecord { fields, rest } => {
                for (_, part) in fields {
                    visit(part, bound, repeated);
                }
                if let Some(name) = rest
                    && !bound.insert(name)
                {
                    repeated.push((name, pat.span));
                }
            }
            Pattern::Or(alternatives) => {
                let before = bound.clone();
                for alternative in alternatives {
                    let mut in_alternative = before.clone();
                    visit(alternative, &mut in_alternative, repeated);
                    bound.extend(in_alternative);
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
    let mut bound = BTreeSet::new();
    let mut repeated = Vec::new();
    for pattern in patterns {
        visit(pattern, &mut bound, &mut repeated);
    }
    repeated
}

fn is_unit_type_expr(ty: &TypeExpr) -> bool {
    match ty {
        TypeExpr::Unit => true,
        TypeExpr::Con(name) => name == "Unit",
        TypeExpr::Refined { base, .. } => is_unit_type_expr(&base.node),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn check_case_branches(
    file: &str,
    source: &str,
    case_span: ByteRange,
    branches: &[Spanned<CaseBranch>],
    env: &PatternEnv,
    ctx: &PatternCheckContext,
    assumptions: &[Pred],
    bag: &mut DiagnosticBag,
) {
    let scrutinee_ty = ctx.case_scrutinee_types.get(&case_span).cloned();
    let col_types = vec![scrutinee_ty];
    let mut covered: Vec<Vec<NormPat>> = Vec::new();
    let mut is_uncond = Vec::with_capacity(branches.len());
    for b in branches {
        let uncond = check_body_guards(file, source, &b.node.body, env, bag);
        is_uncond.push(uncond);
        check_expr_cases(file, source, &b.node.body, env, ctx, assumptions, bag);
    }

    for (i, b) in branches.iter().enumerate() {
        if !is_uncond[i] && !is_uncond[i + 1..].iter().any(|&u| u) {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02107"),
                span_for(file, source, b.span),
                "guarded `case` branch does not end with `otherwise`",
            ));
        }
        let row = vec![NormPat::from_ast(&b.node.pat.node, env)];
        let is_absurd = matches!(b.node.pat.node, Pattern::Unit)
            && col_types
                .first()
                .and_then(Option::as_ref)
                .is_some_and(|ty| !is_unit_type_expr(ty));
        if is_absurd {
            if is_useful_with_gadt(&covered, &[NormPat::Wildcard], &col_types, assumptions, env) {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02108"),
                    span_for(file, source, b.node.pat.span),
                    "absurd pattern `()` used on an inhabited branch",
                ));
            }
            continue;
        }
        if !env.is_of_another_type(&row[0], col_types[0].as_ref())
            && !is_useful_with_gadt(&covered, &row, &col_types, assumptions, env)
            && !(is_variable(&b.node.pat)
                && !is_useful_with_gadt(&[], &row, &col_types, assumptions, env))
            && !has_unreachable(bag, file, b.node.pat.span)
        {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E07100"),
                span_for(file, source, b.span),
                "unreachable `case` branch",
            ));
        }
        if is_uncond[i] {
            covered.push(row);
        }
    }

    if let Some(witness) = find_missing_witness_with_gadt(&covered, 1, &col_types, assumptions, env)
    {
        let diag = Diagnostic::error(
            DiagnosticCode::from_static("E02103"),
            span_for(file, source, case_span),
            format!(
                "non-exhaustive `case` expression: missing pattern `{}`",
                witness[0].format_witness()
            ),
        );
        bag.push(with_wildcard_help(diag, &witness, env));
    }
}

/// Runs pattern and guard checks over all equations and `case` expressions in `module`.
pub fn check_all_patterns(file: &str, source: &str, module: &Module, bag: &mut DiagnosticBag) {
    let ctx = PatternCheckContext::default();
    check_all_patterns_with_context(file, source, module, &ctx, bag);
}

/// Runs pattern and guard checks with type-checker GADT scrutinee and refinement context.
pub fn check_all_patterns_with_context(
    file: &str,
    source: &str,
    module: &Module,
    ctx: &PatternCheckContext,
    bag: &mut DiagnosticBag,
) {
    let env = PatternEnv::from_module_with_context(module, ctx);
    let mut sigs: BTreeMap<&str, &TypeExpr> = BTreeMap::new();
    for decl in &module.decls {
        if let Decl::TypeSig { name, ty, .. } = &decl.node {
            sigs.insert(name.as_str(), &ty.node);
        }
    }

    let mut idx = 0usize;
    while idx < module.decls.len() {
        if let Decl::FunEq(first_eq) = &module.decls[idx].node {
            let fn_name = first_eq.name.as_str();
            let mut group = Vec::new();
            let mut scan = idx;
            while scan < module.decls.len() {
                if let Decl::FunEq(eq) = &module.decls[scan].node
                    && eq.name == fn_name
                {
                    group.push((eq, module.decls[scan].span));
                    scan += 1;
                } else {
                    break;
                }
            }
            let sig = sigs.get(fn_name).copied();
            check_fun_equations_with_context(file, source, &group, sig, &env, ctx, bag);
            idx = scan;
        } else {
            idx += 1;
        }
    }
}
