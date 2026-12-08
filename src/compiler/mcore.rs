//! High-level pure intermediate representation (`mCore`) for Emet.
//!
//! Represents typed A-Normal Form (ANF) with explicit `Join`/`Jump`
//! control-flow points, `TailApp` (`is_tail = true`), `LetThunk` for lazy
//! `where` bindings with cycle detection, and the 4-tier purity lattice
//! (`TotalPure` < `PartialPure` < `ReadOnlyEffect` < `MutOrHostEffect`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::numeric::{BigInt, BigNat, BigRat};
use crate::syntax::{
    BinOp, CtorKind, Decl, EqBody, Expr, FunEq, GuardCond, Module, Pattern, TypeExpr, WhereItem,
};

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
    Concat,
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
            | Self::Concat
            | Self::Cons => Purity::TotalPure,
        }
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
            Self::Concat => "++",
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
    Force(Box<CoreExpr>),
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
        args: Vec<CoreExpr>,
    },
    MakeCon {
        type_name: String,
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
    CallClosure {
        callee: Box<CoreExpr>,
        args: Vec<CoreExpr>,
        is_tail: bool,
    },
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
            Self::Let {
                value,
                body,
                purity,
                ..
            } => purity.join(value.purity()).join(body.purity()),
            Self::LetThunk { value, body, .. } => value.purity().join(body.purity()),
            Self::Force(inner) => Purity::PartialPure.join(inner.purity()),
            Self::Join { body, cont, .. } => body.purity().join(cont.purity()),
            Self::Jump { args, .. } => args
                .iter()
                .fold(Purity::TotalPure, |acc, a| acc.join(a.purity())),
            Self::Prim { op, args } => args.iter().fold(op.purity(), |acc, a| acc.join(a.purity())),
            Self::MakeCon { fields, .. } | Self::MakeTuple(fields) | Self::MakeList(fields) => {
                fields
                    .iter()
                    .fold(Purity::TotalPure, |acc, f| acc.join(f.purity()))
            }
            Self::FieldGet { target, .. } => Purity::PartialPure.join(target.purity()),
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
            Self::CallClosure { callee, args, .. } => args
                .iter()
                .fold(Purity::PartialPure.join(callee.purity()), |acc, a| {
                    acc.join(a.purity())
                }),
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
            Self::Force(e) | Self::FieldGet { target: e, .. } => 1 + e.size(),
            Self::Let { value, body, .. }
            | Self::LetThunk { value, body, .. }
            | Self::Assume { cond: value, body } => 1 + value.size() + body.size(),
            Self::Join { body, cont, .. } => 1 + body.size() + cont.size(),
            Self::Jump { args, .. }
            | Self::Prim { args, .. }
            | Self::MakeCon { fields: args, .. }
            | Self::MakeTuple(args)
            | Self::MakeList(args)
            | Self::App { args, .. } => 1 + args.iter().map(Self::size).sum::<usize>(),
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
        }
    }
}

/// Constructor metadata registered in `mCore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtorMeta {
    pub type_name: String,
    pub ctor_name: String,
    pub tag: u32,
    pub order: usize,
    pub arity: usize,
    pub field_names: Option<Vec<String>>,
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

struct LowerCtx {
    ctors: BTreeMap<String, CtorMeta>,
    fn_arities: BTreeMap<String, usize>,
    next_id: usize,
    extra_funcs: Vec<CoreFunc>,
}

impl LowerCtx {
    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!("_{prefix}_{id}")
    }
}

/// Lowers a parsed and type-checked Emet [`Module`] into `mCore`.
pub fn lower_module_to_mcore(module: &Module) -> Result<CoreProgram, DiagnosticBag> {
    let mut ctx = LowerCtx {
        ctors: default_ctors(),
        fn_arities: BTreeMap::new(),
        next_id: 0,
        extra_funcs: Vec::new(),
    };

    let mut sigs: BTreeMap<String, (bool, TypeExpr)> = BTreeMap::new();
    let mut grouped_eqs: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
    let mut fn_order: Vec<String> = Vec::new();
    let mut bag = DiagnosticBag::new();

    for decl in &module.decls {
        match &decl.node {
            Decl::Data { name, ctors, .. } => {
                for (tag_idx, ctor) in ctors.iter().enumerate() {
                    let (arity, field_names) = match &ctor.node.kind {
                        CtorKind::Positional(tys) => (tys.len(), None),
                        CtorKind::Record(fields) => (
                            fields.len(),
                            Some(fields.iter().map(|f| f.node.name.clone()).collect()),
                        ),
                        CtorKind::Gadt(ty) => (count_gadt_arity(&ty.node), None),
                    };
                    ctx.ctors.insert(
                        ctor.node.name.clone(),
                        CtorMeta {
                            type_name: name.clone(),
                            ctor_name: ctor.node.name.clone(),
                            tag: u32::try_from(tag_idx).unwrap_or(u32::MAX),
                            order: tag_idx,
                            arity,
                            field_names,
                        },
                    );
                }
            }
            Decl::TypeSig { name, ty, vis, .. } => {
                let is_pub = !matches!(vis, crate::syntax::VisibilitySpec::Private);
                sigs.insert(name.clone(), (is_pub, ty.node.clone()));
            }
            Decl::FunEq(eq) => {
                if !grouped_eqs.contains_key(&eq.name) {
                    fn_order.push(eq.name.clone());
                }
                grouped_eqs
                    .entry(eq.name.clone())
                    .or_default()
                    .push(eq.clone());
            }
            Decl::Import { .. }
            | Decl::TypeAlias { .. }
            | Decl::Class { .. }
            | Decl::Instance { .. }
            | Decl::Default { .. }
            | Decl::Effect { .. } => {}
        }
    }

    for (name, eqs) in &grouped_eqs {
        if let Some(first) = eqs.first() {
            ctx.fn_arities.insert(name.clone(), first.params.len());
        }
    }

    let mut funcs = Vec::new();
    for name in fn_order {
        let Some(eqs) = grouped_eqs.get(&name) else {
            continue;
        };
        let (is_pub, full_sig) = sigs
            .get(&name)
            .map_or((false, None), |(p, t)| (*p, Some(t.clone())));
        let arity = eqs.first().map_or(0, |e| e.params.len());
        let return_type = full_sig.as_ref().map(|t| return_type_after_arity(t, arity));
        let func = lower_function(&mut ctx, &name, is_pub, return_type, eqs, &mut bag)?;
        funcs.push(func);
    }
    funcs.extend(ctx.extra_funcs);

    if bag.has_errors(false) {
        Err(bag)
    } else {
        Ok(CoreProgram {
            funcs,
            ctors: ctx.ctors,
        })
    }
}

fn default_ctors() -> BTreeMap<String, CtorMeta> {
    let mut map = BTreeMap::new();
    for (name, ty, tag, order, arity) in [
        ("False", "Bool", 0, 0, 0),
        ("True", "Bool", 1, 1, 0),
        ("Nothing", "Maybe", 0, 0, 0),
        ("Just", "Maybe", 1, 1, 1),
        ("LT", "Ordering", 0, 0, 0),
        ("EQ", "Ordering", 1, 1, 0),
        ("GT", "Ordering", 2, 2, 0),
    ] {
        map.insert(
            name.to_owned(),
            CtorMeta {
                type_name: ty.to_owned(),
                ctor_name: name.to_owned(),
                tag,
                order,
                arity,
                field_names: None,
            },
        );
    }
    map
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

fn lower_function(
    ctx: &mut LowerCtx,
    name: &str,
    is_pub: bool,
    return_type: Option<TypeExpr>,
    eqs: &[FunEq],
    bag: &mut DiagnosticBag,
) -> Result<CoreFunc, DiagnosticBag> {
    let arity = eqs.first().map_or(0, |e| e.params.len());
    let params: Vec<String> = (0..arity).map(|i| format!("_arg_{i}")).collect();

    // Collect where bindings from the last equation (visible across all equations).
    let mut where_thunks: Vec<(String, CoreExpr)> = Vec::new();
    let mut where_renames: BTreeMap<String, String> = BTreeMap::new();
    if let Some(last_eq) = eqs.last() {
        for block in &last_eq.where_clauses {
            let mut local_eqs: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
            let mut local_order: Vec<String> = Vec::new();
            for item in &block.node {
                if let WhereItem::Eq(weq) = &item.node {
                    if !local_eqs.contains_key(&weq.name) {
                        local_order.push(weq.name.clone());
                    }
                    local_eqs
                        .entry(weq.name.clone())
                        .or_default()
                        .push(weq.clone());
                }
            }
            for wname in local_order {
                let Some(weqs) = local_eqs.get(&wname) else {
                    continue;
                };
                let warity = weqs.first().map_or(0, |e| e.params.len());
                if warity == 0 && weqs.len() == 1 {
                    let val = lower_eq_body(ctx, &weqs[0].body, &where_renames, true, bag)?;
                    where_thunks.push((wname, val));
                } else {
                    let lifted_name = format!("{name}__where_{wname}_{}", ctx.next_id);
                    ctx.next_id += 1;
                    ctx.fn_arities.insert(lifted_name.clone(), warity);
                    where_renames.insert(wname.clone(), lifted_name.clone());
                    let lifted = lower_function(ctx, &lifted_name, false, None, weqs, bag)?;
                    ctx.extra_funcs.push(lifted);
                }
            }
        }
    }

    let mut body = CoreExpr::MatchFail;
    for eq in eqs.iter().rev() {
        let on_match = lower_eq_body(ctx, &eq.body, &where_renames, true, bag)?;
        let param_pairs: Vec<(CoreExpr, &Pattern)> = params
            .iter()
            .zip(eq.params.iter())
            .map(|(p, pat)| (CoreExpr::Var(p.clone()), &pat.node))
            .collect();
        if matches!(body, CoreExpr::MatchFail) {
            body = compile_pattern_sequence(ctx, &param_pairs, on_match, CoreExpr::MatchFail, bag)?;
        } else {
            let fail_join = ctx.fresh("eq_next");
            let jump_fail = CoreExpr::Jump {
                name: fail_join.clone(),
                args: Vec::new(),
            };
            let matched = compile_pattern_sequence(ctx, &param_pairs, on_match, jump_fail, bag)?;
            body = CoreExpr::Join {
                name: fail_join,
                params: Vec::new(),
                body: Box::new(body),
                cont: Box::new(matched),
            };
        }
    }

    for (wname, wval) in where_thunks.into_iter().rev() {
        body = CoreExpr::LetThunk {
            name: wname,
            cycle_mode: CycleMode::StrictCycleError,
            value: Box::new(wval),
            body: Box::new(body),
        };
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

fn lower_eq_body(
    ctx: &mut LowerCtx,
    body: &EqBody,
    renames: &BTreeMap<String, String>,
    tail_pos: bool,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    match body {
        EqBody::Simple(expr) => lower_expr(ctx, &expr.node, renames, tail_pos, bag),
        EqBody::Guarded(branches) => {
            let mut acc = CoreExpr::MatchFail;
            for br in branches.iter().rev() {
                let rhs = lower_expr(ctx, &br.node.body.node, renames, tail_pos, bag)?;
                match &br.node.cond.node {
                    GuardCond::Otherwise => {
                        acc = rhs;
                    }
                    GuardCond::Expr(cond) => {
                        let c = lower_expr(ctx, &cond.node, renames, false, bag)?;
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
    pairs: &[(CoreExpr, &Pattern)],
    on_match: CoreExpr,
    on_fail: CoreExpr,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    if pairs.is_empty() {
        return Ok(on_match);
    }
    let (scrut, pat) = (&pairs[0].0, pairs[0].1);
    let rest = &pairs[1..];
    let inner = compile_pattern_sequence(ctx, rest, on_match, on_fail.clone(), bag)?;
    compile_single_pattern(ctx, scrut.clone(), pat, inner, on_fail, bag)
}

fn compile_single_pattern(
    ctx: &mut LowerCtx,
    scrut: CoreExpr,
    pat: &Pattern,
    on_match: CoreExpr,
    on_fail: CoreExpr,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    match pat {
        Pattern::Wildcard => Ok(on_match),
        Pattern::Var(name) => Ok(CoreExpr::Let {
            name: name.clone(),
            value: Box::new(scrut),
            body: Box::new(on_match),
            purity: Purity::TotalPure,
        }),
        Pattern::Lazy(inner) => {
            compile_single_pattern(ctx, scrut, &inner.node, on_match, on_fail, bag)
        }
        Pattern::Unit => Ok(on_match),
        Pattern::Bool(b) => {
            let ctor_name = if *b { "True" } else { "False" };
            let tag = u32::from(*b);
            Ok(CoreExpr::Case {
                scrutinee: Box::new(scrut),
                alts: vec![CoreAlt {
                    pat: CoreAltTag::Ctor {
                        ctor_name: ctor_name.to_owned(),
                        tag,
                    },
                    bindings: Vec::new(),
                    body: on_match,
                }],
                default: Some(Box::new(on_fail)),
            })
        }
        Pattern::Nat(n) => Ok(lit_match(scrut, CoreLit::Nat(n.clone()), on_match, on_fail)),
        Pattern::NegNat(n) => {
            let neg = BigInt::from_nat(n.clone()).negate();
            Ok(lit_match(scrut, CoreLit::Int(neg), on_match, on_fail))
        }
        Pattern::Rat(r) => Ok(lit_match(scrut, CoreLit::Rat(r.clone()), on_match, on_fail)),
        Pattern::NegRat(r) => Ok(lit_match(
            scrut,
            CoreLit::Rat(r.negate()),
            on_match,
            on_fail,
        )),
        Pattern::Char(c) => Ok(lit_match(scrut, CoreLit::Char(*c), on_match, on_fail)),
        Pattern::String(s) => Ok(lit_match(
            scrut,
            CoreLit::String(s.clone()),
            on_match,
            on_fail,
        )),
        Pattern::Symbol(s) => Ok(lit_match(
            scrut,
            CoreLit::Symbol(s.clone()),
            on_match,
            on_fail,
        )),
        Pattern::Tuple(elems) => {
            let vars: Vec<String> = (0..elems.len()).map(|_| ctx.fresh("tup")).collect();
            let sub_pairs: Vec<(CoreExpr, &Pattern)> = vars
                .iter()
                .zip(elems.iter())
                .map(|(v, p)| (CoreExpr::Var(v.clone()), &p.node))
                .collect();
            let sub_body =
                compile_pattern_sequence(ctx, &sub_pairs, on_match, on_fail.clone(), bag)?;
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
                let tail_pat = Pattern::List(elems[1..].to_vec());
                let tail_body = compile_single_pattern(
                    ctx,
                    CoreExpr::Var(tail_var.clone()),
                    &tail_pat,
                    on_match,
                    on_fail.clone(),
                    bag,
                )?;
                let full_body = compile_single_pattern(
                    ctx,
                    CoreExpr::Var(head_var.clone()),
                    &elems[0].node,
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
                &tl.node,
                on_match,
                on_fail.clone(),
                bag,
            )?;
            let full_body = compile_single_pattern(
                ctx,
                CoreExpr::Var(head_var.clone()),
                &hd.node,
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
            let tag = ctx.ctors.get(name).map_or(0, |m| m.tag);
            let vars: Vec<String> = (0..args.len()).map(|_| ctx.fresh("fld")).collect();
            let sub_pairs: Vec<(CoreExpr, &Pattern)> = vars
                .iter()
                .zip(args.iter())
                .map(|(v, p)| (CoreExpr::Var(v.clone()), &p.node))
                .collect();
            let sub_body =
                compile_pattern_sequence(ctx, &sub_pairs, on_match, on_fail.clone(), bag)?;
            Ok(CoreExpr::Case {
                scrutinee: Box::new(scrut),
                alts: vec![CoreAlt {
                    pat: CoreAltTag::Ctor {
                        ctor_name: name.clone(),
                        tag,
                    },
                    bindings: vars,
                    body: sub_body,
                }],
                default: Some(Box::new(on_fail)),
            })
        }
        Pattern::Record { name, fields } => {
            let meta = ctx.ctors.get(name).cloned();
            let tag = meta.as_ref().map_or(0, |m| m.tag);
            let field_order: Vec<String> = meta
                .and_then(|m| m.field_names)
                .unwrap_or_else(|| fields.iter().map(|(f, _)| f.clone()).collect());
            let vars: Vec<String> = (0..field_order.len()).map(|_| ctx.fresh("rfld")).collect();
            let mut sub_pairs: Vec<(CoreExpr, &Pattern)> = Vec::new();
            for (var, fname) in vars.iter().zip(field_order.iter()) {
                if let Some((_, pat)) = fields.iter().find(|(k, _)| k == fname) {
                    sub_pairs.push((CoreExpr::Var(var.clone()), &pat.node));
                }
            }
            let sub_body =
                compile_pattern_sequence(ctx, &sub_pairs, on_match, on_fail.clone(), bag)?;
            Ok(CoreExpr::Case {
                scrutinee: Box::new(scrut),
                alts: vec![CoreAlt {
                    pat: CoreAltTag::Ctor {
                        ctor_name: name.clone(),
                        tag,
                    },
                    bindings: vars,
                    body: sub_body,
                }],
                default: Some(Box::new(on_fail)),
            })
        }
    }
}

fn lit_match(scrut: CoreExpr, lit: CoreLit, on_match: CoreExpr, on_fail: CoreExpr) -> CoreExpr {
    CoreExpr::If {
        cond: Box::new(CoreExpr::Prim {
            op: PrimOp::Eq,
            args: vec![scrut, CoreExpr::Lit(lit)],
        }),
        then_br: Box::new(on_match),
        else_br: Box::new(on_fail),
    }
}

fn lower_expr(
    ctx: &mut LowerCtx,
    expr: &Expr,
    renames: &BTreeMap<String, String>,
    tail_pos: bool,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    match expr {
        Expr::Var(v) => {
            let resolved = renames.get(v).cloned().unwrap_or_else(|| v.clone());
            if ctx.fn_arities.get(&resolved).copied() == Some(0) {
                Ok(CoreExpr::App {
                    func: resolved,
                    args: Vec::new(),
                    is_tail: tail_pos,
                })
            } else {
                Ok(CoreExpr::Var(resolved))
            }
        }
        Expr::Qualified(segs) => Ok(CoreExpr::Var(segs.join("::"))),
        Expr::Con(name) => {
            if name == "True" {
                return Ok(CoreExpr::Lit(CoreLit::Bool(true)));
            }
            if name == "False" {
                return Ok(CoreExpr::Lit(CoreLit::Bool(false)));
            }
            let meta = ctx.ctors.get(name).cloned();
            Ok(CoreExpr::MakeCon {
                type_name: meta
                    .as_ref()
                    .map_or_else(|| name.clone(), |m| m.type_name.clone()),
                tag: meta.as_ref().map_or(0, |m| m.tag),
                ctor_name: name.clone(),
                field_names: meta.and_then(|m| m.field_names),
                fields: Vec::new(),
            })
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
                items.push(lower_expr(ctx, &x.node, renames, false, bag)?);
            }
            Ok(CoreExpr::MakeTuple(items))
        }
        Expr::List(xs) => {
            let mut items = Vec::with_capacity(xs.len());
            for x in xs {
                items.push(lower_expr(ctx, &x.node, renames, false, bag)?);
            }
            Ok(CoreExpr::MakeList(items))
        }
        Expr::Record { name, fields } => {
            let meta = ctx.ctors.get(name).cloned();
            let ordered_names: Vec<String> = meta
                .as_ref()
                .and_then(|m| m.field_names.clone())
                .unwrap_or_else(|| fields.iter().map(|(k, _)| k.clone()).collect());
            let mut lowered_fields = Vec::with_capacity(ordered_names.len());
            for fname in &ordered_names {
                if let Some((_, fexpr)) = fields.iter().find(|(k, _)| k == fname) {
                    lowered_fields.push(lower_expr(ctx, &fexpr.node, renames, false, bag)?);
                }
            }
            Ok(CoreExpr::MakeCon {
                type_name: meta
                    .as_ref()
                    .map_or_else(|| name.clone(), |m| m.type_name.clone()),
                tag: meta.as_ref().map_or(0, |m| m.tag),
                ctor_name: name.clone(),
                field_names: Some(ordered_names),
                fields: lowered_fields,
            })
        }
        Expr::FieldAccess { target, field } => Ok(CoreExpr::FieldGet {
            target: Box::new(lower_expr(ctx, &target.node, renames, false, bag)?),
            field: field.clone(),
        }),
        Expr::Neg(inner) => {
            // Fold literal `-N` directly into Int/Rat literal when possible.
            match &inner.node {
                Expr::Nat(n) => Ok(CoreExpr::Lit(CoreLit::Int(
                    BigInt::from_nat(n.clone()).negate(),
                ))),
                Expr::Rat(r) => Ok(CoreExpr::Lit(CoreLit::Rat(r.negate()))),
                _ => Ok(CoreExpr::Prim {
                    op: PrimOp::Neg,
                    args: vec![lower_expr(ctx, &inner.node, renames, false, bag)?],
                }),
            }
        }
        Expr::Lazy(inner) => {
            let val = lower_expr(ctx, &inner.node, renames, false, bag)?;
            let tname = ctx.fresh("lazy");
            Ok(CoreExpr::LetThunk {
                name: tname.clone(),
                cycle_mode: CycleMode::StrictCycleError,
                value: Box::new(val),
                body: Box::new(CoreExpr::Force(Box::new(CoreExpr::Var(tname)))),
            })
        }
        Expr::App(_, _) => lower_app_chain(ctx, expr, renames, tail_pos, bag),
        Expr::BinOp { op, lhs, rhs } => match op {
            BinOp::And => {
                let l = lower_expr(ctx, &lhs.node, renames, false, bag)?;
                let r = lower_expr(ctx, &rhs.node, renames, tail_pos, bag)?;
                Ok(CoreExpr::If {
                    cond: Box::new(l),
                    then_br: Box::new(r),
                    else_br: Box::new(CoreExpr::Lit(CoreLit::Bool(false))),
                })
            }
            BinOp::Or => {
                let l = lower_expr(ctx, &lhs.node, renames, false, bag)?;
                let r = lower_expr(ctx, &rhs.node, renames, tail_pos, bag)?;
                Ok(CoreExpr::If {
                    cond: Box::new(l),
                    then_br: Box::new(CoreExpr::Lit(CoreLit::Bool(true))),
                    else_br: Box::new(r),
                })
            }
            other => {
                let l = lower_expr(ctx, &lhs.node, renames, false, bag)?;
                let r = lower_expr(ctx, &rhs.node, renames, false, bag)?;
                Ok(CoreExpr::Prim {
                    op: map_binop(*other),
                    args: vec![l, r],
                })
            }
        },
        Expr::Ternary {
            cond,
            then_br,
            else_br,
        } => {
            let c = lower_expr(ctx, &cond.node, renames, false, bag)?;
            let t = lower_expr(ctx, &then_br.node, renames, tail_pos, bag)?;
            let e = lower_expr(ctx, &else_br.node, renames, tail_pos, bag)?;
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
            let scrut = lower_expr(ctx, &scrutinee.node, renames, false, bag)?;
            let scrut_var = ctx.fresh("scrut");
            let mut acc = CoreExpr::MatchFail;
            for br in branches.iter().rev() {
                let arm_body = lower_eq_body(ctx, &br.node.body, renames, tail_pos, bag)?;
                if matches!(acc, CoreExpr::MatchFail) {
                    acc = compile_single_pattern(
                        ctx,
                        CoreExpr::Var(scrut_var.clone()),
                        &br.node.pat.node,
                        arm_body,
                        CoreExpr::MatchFail,
                        bag,
                    )?;
                } else {
                    let next_j = ctx.fresh("case_next");
                    let jump_next = CoreExpr::Jump {
                        name: next_j.clone(),
                        args: Vec::new(),
                    };
                    let matched = compile_single_pattern(
                        ctx,
                        CoreExpr::Var(scrut_var.clone()),
                        &br.node.pat.node,
                        arm_body,
                        jump_next,
                        bag,
                    )?;
                    acc = CoreExpr::Join {
                        name: next_j,
                        params: Vec::new(),
                        body: Box::new(acc),
                        cont: Box::new(matched),
                    };
                }
            }
            Ok(CoreExpr::Let {
                name: scrut_var,
                value: Box::new(scrut),
                body: Box::new(acc),
                purity: Purity::TotalPure,
            })
        }
        Expr::Assume { cond, body } => {
            let c = lower_expr(ctx, &cond.node, renames, false, bag)?;
            let b = lower_expr(ctx, &body.node, renames, tail_pos, bag)?;
            Ok(CoreExpr::Assume {
                cond: Box::new(c),
                body: Box::new(b),
            })
        }
        Expr::Perform { op, .. } => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E04001"),
                Span::new("<compiler>", 1, 1, ByteRange::new(0, 0)),
                format!(
                    "unhandled effect operation `{op}` cannot be lowered to pure compiled code"
                ),
            ));
            Err(bag.clone())
        }
        Expr::Handle { .. } | Expr::Resume => {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E04001"),
                Span::new("<compiler>", 1, 1, ByteRange::new(0, 0)),
                "algebraic effect handlers are outside the minimal compilable pure subset",
            ));
            Err(bag.clone())
        }
    }
}

fn lower_app_chain(
    ctx: &mut LowerCtx,
    expr: &Expr,
    renames: &BTreeMap<String, String>,
    tail_pos: bool,
    bag: &mut DiagnosticBag,
) -> Result<CoreExpr, DiagnosticBag> {
    let mut rev_args = Vec::new();
    let mut head = expr;
    while let Expr::App(f, a) = head {
        rev_args.push(&a.node);
        head = &f.node;
    }
    rev_args.reverse();
    let mut args = Vec::with_capacity(rev_args.len());
    for a in rev_args {
        args.push(lower_expr(ctx, a, renames, false, bag)?);
    }

    match head {
        Expr::Con(ctor_name) => {
            let meta = ctx.ctors.get(ctor_name).cloned();
            Ok(CoreExpr::MakeCon {
                type_name: meta
                    .as_ref()
                    .map_or_else(|| ctor_name.clone(), |m| m.type_name.clone()),
                tag: meta.as_ref().map_or(0, |m| m.tag),
                ctor_name: ctor_name.clone(),
                field_names: meta.and_then(|m| m.field_names),
                fields: args,
            })
        }
        Expr::Var(name) => {
            let resolved = renames.get(name).cloned().unwrap_or_else(|| name.clone());
            if let Some(&arity) = ctx.fn_arities.get(&resolved)
                && args.len() == arity
            {
                return Ok(CoreExpr::App {
                    func: resolved,
                    args,
                    is_tail: tail_pos,
                });
            }
            let callee = CoreExpr::Var(resolved);
            Ok(CoreExpr::CallClosure {
                callee: Box::new(callee),
                args,
                is_tail: tail_pos,
            })
        }
        other => {
            let callee = lower_expr(ctx, other, renames, false, bag)?;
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
    for _pass in 0..MAX_OPT_PASSES {
        let mut changed = false;
        stats.passes_run += 1;
        let thunks = BTreeSet::new();
        for func in &mut program.funcs {
            let (new_body, pass_changed) = optimize_expr(func.body.clone(), &thunks, &mut stats);
            if pass_changed {
                func.body = new_body;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for func in &program.funcs {
        stats.tail_calls_marked += count_tail_calls(&func.body);
    }
    stats
}

fn optimize_expr(
    expr: CoreExpr,
    active_thunks: &BTreeSet<String>,
    stats: &mut OptimizationStats,
) -> (CoreExpr, bool) {
    match expr {
        CoreExpr::Let {
            name,
            value,
            body,
            purity,
        } => {
            let (v, c1) = optimize_expr(*value, active_thunks, stats);
            let (b, c2) = optimize_expr(*body, active_thunks, stats);
            let effective_purity = purity.join(v.purity());
            if effective_purity == Purity::TotalPure && !expr_mentions_var(&b, &name) {
                stats.eliminated_dead_lets += 1;
                return (b, true);
            }
            (
                CoreExpr::Let {
                    name,
                    value: Box::new(v),
                    body: Box::new(b),
                    purity: effective_purity,
                },
                c1 || c2,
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
            let (v, c1) = optimize_expr(*value, &sub_thunks, stats);
            let (b, c2) = optimize_expr(*body, &sub_thunks, stats);
            let references_any_thunk = sub_thunks.iter().any(|t| expr_mentions_var(&v, t));
            if v.purity() == Purity::TotalPure && !references_any_thunk {
                stats.promoted_thunks += 1;
                return (
                    CoreExpr::Let {
                        name,
                        value: Box::new(v),
                        body: Box::new(b),
                        purity: Purity::TotalPure,
                    },
                    true,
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
            )
        }
        CoreExpr::Join {
            name,
            params,
            body,
            cont,
        } => {
            let (b, c1) = optimize_expr(*body, active_thunks, stats);
            let (k, c2) = optimize_expr(*cont, active_thunks, stats);
            (
                CoreExpr::Join {
                    name,
                    params,
                    body: Box::new(b),
                    cont: Box::new(k),
                },
                c1 || c2,
            )
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let (c, c0) = optimize_expr(*cond, active_thunks, stats);
            let (t, c1) = optimize_expr(*then_br, active_thunks, stats);
            let (e, c2) = optimize_expr(*else_br, active_thunks, stats);
            match c {
                CoreExpr::Lit(CoreLit::Bool(true)) => {
                    stats.folded_constants += 1;
                    (t, true)
                }
                CoreExpr::Lit(CoreLit::Bool(false)) => {
                    stats.folded_constants += 1;
                    (e, true)
                }
                other => (
                    CoreExpr::If {
                        cond: Box::new(other),
                        then_br: Box::new(t),
                        else_br: Box::new(e),
                    },
                    c0 || c1 || c2,
                ),
            }
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            let (s, mut changed) = optimize_expr(*scrutinee, active_thunks, stats);
            let new_alts = alts
                .into_iter()
                .map(|alt| {
                    let (b, c) = optimize_expr(alt.body, active_thunks, stats);
                    changed |= c;
                    CoreAlt { body: b, ..alt }
                })
                .collect();
            let new_default = default.map(|d| {
                let (db, c) = optimize_expr(*d, active_thunks, stats);
                changed |= c;
                Box::new(db)
            });
            (
                CoreExpr::Case {
                    scrutinee: Box::new(s),
                    alts: new_alts,
                    default: new_default,
                },
                changed,
            )
        }
        CoreExpr::Assume { cond, body } => {
            let (c, c1) = optimize_expr(*cond, active_thunks, stats);
            let (b, c2) = optimize_expr(*body, active_thunks, stats);
            (
                CoreExpr::Assume {
                    cond: Box::new(c),
                    body: Box::new(b),
                },
                c1 || c2,
            )
        }
        other => (other, false),
    }
}

fn expr_mentions_var(expr: &CoreExpr, target: &str) -> bool {
    match expr {
        CoreExpr::Var(v) => v == target,
        CoreExpr::Lit(_) | CoreExpr::Erased | CoreExpr::MatchFail => false,
        CoreExpr::Force(e) | CoreExpr::FieldGet { target: e, .. } => expr_mentions_var(e, target),
        CoreExpr::Let {
            name, value, body, ..
        }
        | CoreExpr::LetThunk {
            name, value, body, ..
        } => {
            expr_mentions_var(value, target) || (name != target && expr_mentions_var(body, target))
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
        | CoreExpr::MakeList(args) => args.iter().any(|a| expr_mentions_var(a, target)),
        CoreExpr::App { func, args, .. } => {
            func == target || args.iter().any(|a| expr_mentions_var(a, target))
        }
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
        CoreExpr::Assume { cond, body } => {
            expr_mentions_var(cond, target) || expr_mentions_var(body, target)
        }
    }
}

fn count_tail_calls(expr: &CoreExpr) -> usize {
    match expr {
        CoreExpr::App { is_tail: true, .. } | CoreExpr::CallClosure { is_tail: true, .. } => 1,
        CoreExpr::Force(e) | CoreExpr::FieldGet { target: e, .. } => count_tail_calls(e),
        CoreExpr::Let { value, body, .. }
        | CoreExpr::LetThunk { value, body, .. }
        | CoreExpr::Assume { cond: value, body } => {
            count_tail_calls(value) + count_tail_calls(body)
        }
        CoreExpr::Join { body, cont, .. } => count_tail_calls(body) + count_tail_calls(cont),
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => count_tail_calls(cond) + count_tail_calls(then_br) + count_tail_calls(else_br),
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            count_tail_calls(scrutinee)
                + alts
                    .iter()
                    .map(|a| count_tail_calls(&a.body))
                    .sum::<usize>()
                + default.as_ref().map_or(0, |d| count_tail_calls(d))
        }
        _ => 0,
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
        CoreExpr::Prim { op, args } => {
            let _ = writeln!(out, "{pad}Prim({op})");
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
        CoreExpr::FieldGet { field, target } => {
            let _ = writeln!(out, "{pad}FieldGet(.{field})");
            dump_expr(out, target, indent + 2);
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
        CoreExpr::Assume { cond, body } => {
            let _ = writeln!(out, "{pad}Assume");
            dump_expr(out, cond, indent + 2);
            dump_expr(out, body, indent + 2);
        }
    }
}
