//! The instances that `deriving ... via` writes (Emet ADR 0156).
//!
//! Each method calls the one of the other type. The constructors of the newtypes between the
//! two types are taken off and put on along the type of the method.

use super::deriving::{Body, Writer, is_plain};
use super::numbers::fixed_ty;
use super::{
    CtorDef, Kind, Ty, TypeEnv, collect_free_vars, head_con_name, lower_type_expr, subst_ty,
};
use crate::numeric::BigNat;
use crate::syntax::{
    BinOp, CaseBranch, Decl, DerivingViaClause, EqBody, Expr, FunEq, Pattern, Spanned, TypeExpr,
    WhereItem,
};
use std::collections::{BTreeMap, BTreeSet};

/// The newtypes that one value can go through.
const MAX_NEWTYPES: usize = 16;

/// How the methods of an instance are made.
enum Source {
    /// With the methods of the type after `via`.
    Methods,
    /// With the methods for each field of the type. The argument of `Generically`.
    Fields(Ty),
    /// With an operator on integers and its unit. The argument of `Sum` or `Product`, whose
    /// instances have no body for each number type.
    Integers(Ty, BinOp, u64),
}

impl Source {
    fn of(class: &str, via: &Ty) -> Self {
        let Ty::App(function, arg) = via else {
            return Self::Methods;
        };
        let Ty::Con(name) = &**function else {
            return Self::Methods;
        };
        if !matches!(class, "Semigroup" | "Monoid") {
            return Self::Methods;
        }
        let ty = (**arg).clone();
        let is_integer = matches!(ty, Ty::Int | Ty::Nat) || fixed_ty(&ty).is_some();
        match name.as_str() {
            "Generically" => Self::Fields(ty),
            "Sum" if is_integer => Self::Integers(ty, BinOp::Add, 0),
            "Product" if is_integer => Self::Integers(ty, BinOp::Mul, 1),
            _ => Self::Methods,
        }
    }

    /// The type whose values the methods take and give, when it is not the one after `via`.
    const fn ty(&self) -> Option<&Ty> {
        match self {
            Self::Methods => None,
            Self::Fields(ty) | Self::Integers(ty, ..) => Some(ty),
        }
    }
}

/// A type, and the constructor of the newtype around it.
struct Layer {
    ty: Ty,
    ctor: Option<String>,
}

/// `ty` and the types under its newtypes, from the outside in.
fn layers(env: &TypeEnv, ty: &Ty) -> Vec<Layer> {
    let mut out = vec![Layer {
        ty: ty.clone(),
        ctor: None,
    }];
    while out.len() <= MAX_NEWTYPES
        && let Some(layer) = out.last().and_then(|outer| field_layer(env, &outer.ty))
    {
        out.push(layer);
    }
    out
}

fn field_layer(env: &TypeEnv, ty: &Ty) -> Option<Layer> {
    let mut args = Vec::new();
    let mut head = ty;
    while let Ty::App(function, arg) = head {
        args.push((**arg).clone());
        head = function;
    }
    args.reverse();
    let Ty::Con(name) = head else {
        return None;
    };
    let (params, field) = env.get_newtype(name)?;
    if params.len() != args.len() {
        return None;
    }
    let map: BTreeMap<String, Ty> = params.iter().cloned().zip(args).collect();
    let (ctor, _) = env.iter_ctors().find(|(_, def)| def.type_name == *name)?;
    Some(Layer {
        ty: subst_ty(field, &map),
        ctor: Some(ctor.clone()),
    })
}

/// The only constructor of the type `ty`, whose fields `Generically` uses.
fn only_ctor<'e>(env: &'e TypeEnv, ty: &Ty) -> Result<(&'e str, &'e CtorDef), String> {
    let name = head_con_name(ty).unwrap_or_default();
    let info = env.get_type(&name);
    let ctors: Vec<_> = env
        .iter_ctors()
        .filter(|(_, def)| def.type_name == name)
        .collect();
    match (ctors.as_slice(), info) {
        ([(ctor, def)], Some(info)) if is_plain(def, info) => Ok((ctor.as_str(), *def)),
        _ => Err(format!(
            "`{name}` does not have one constructor for all of its values"
        )),
    }
}

/// Whether the type `method` of a method has the variable `var` of its class as the result
/// and nowhere else.
fn gives_only(method: &Ty, var: &str) -> bool {
    let mut ty = method;
    while let Ty::Fun { param, ret, .. } = ty {
        let mut vars = BTreeSet::new();
        collect_free_vars(param, &mut vars);
        if vars.contains(var) {
            return false;
        }
        ty = ret;
    }
    matches!(ty, Ty::Var(name) if name == var)
}

impl Writer {
    /// The instance of `class` that `clause` gives to the type `type_name`. `None` when the
    /// clause was rejected, or when the class has no instances here.
    pub(super) fn via_instance(
        &mut self,
        env: &TypeEnv,
        class: &str,
        type_name: &str,
        clause: &DerivingViaClause,
    ) -> Option<Result<Spanned<Decl>, String>> {
        let key = (class.to_owned(), type_name.to_owned());
        // The comparisons of `Eq` and `Ord` look at the type themselves (Emet ADR 0152).
        if matches!(class, "Eq" | "Ord") || !env.derived_via.contains_key(&key) {
            return None;
        }
        let info = env.get_type(type_name)?;
        let class_info = env.get_class(class)?;
        if class_info.declared.is_some() {
            return None;
        }
        let [(class_var, _)] = class_info.params.as_slice() else {
            return None;
        };
        let params: Vec<&str> = info.params.iter().map(|(name, _)| name.as_str()).collect();
        let head = params
            .iter()
            .fold(Ty::Con(type_name.to_owned()), |head, param| {
                Ty::App(Box::new(head), Box::new(Ty::Var((*param).to_owned())))
            });
        let via = lower_type_expr(&clause.via.node, env);
        let source = Source::of(class, &via);
        let at = |ty: &Ty, class_ty: &Ty| {
            subst_ty(ty, &BTreeMap::from([(class_var.clone(), class_ty.clone())]))
        };
        let mut equations = Vec::new();
        for (method, ty) in &class_info.methods {
            // The default joins the elements with the methods of this instance.
            if source.ty().is_some() && method == "mconcat" {
                continue;
            }
            let types = (at(ty, source.ty().unwrap_or(&via)), at(ty, &head));
            let call = |writer: &mut Self, args| match &source {
                Source::Methods => Ok(writer.method([class, method], args)),
                Source::Fields(ty) => writer.each_field(env, [class, method], ty, args),
                Source::Integers(_, op, unit) => Ok(writer.integers(*op, *unit, args)),
            };
            // The type checker does not find the type of the result from a pattern.
            let is_open = matches!(source, Source::Methods) && gives_only(ty, class_var);
            let result = is_open.then_some(&clause.via);
            match self.via_method(env, method, &types, result, call) {
                Ok(equation) => equations.push(equation),
                Err(reason) => return Some(Err(format!("`{method}`: {reason}"))),
            }
        }
        // The fields can have the types of the parameters.
        let constrained = info.params.iter().filter(|(_, kind)| *kind == Kind::Star);
        let constrained: Vec<&str> = constrained
            .filter(|_| matches!(source, Source::Fields(_)))
            .map(|(name, _)| name.as_str())
            .collect();
        Some(Ok(self.declaration(
            class,
            type_name,
            &params,
            &constrained,
            equations,
        )))
    }

    /// `method` of the type `to`, which calls the one of the type `from`. `result` is the type
    /// of what the call gives, when nothing else says it.
    fn via_method(
        &mut self,
        env: &TypeEnv,
        method: &str,
        (from, to): &(Ty, Ty),
        result_ty: Option<&Spanned<TypeExpr>>,
        call: impl FnOnce(&mut Self, Vec<Spanned<Expr>>) -> Body,
    ) -> Result<Spanned<FunEq>, String> {
        let (mut from, mut to) = (from, to);
        let mut params = Vec::new();
        let mut args = Vec::new();
        while let (
            Ty::Fun {
                param: from_param,
                ret: from_ret,
                ..
            },
            Ty::Fun {
                param: to_param,
                ret: to_ret,
                ..
            },
        ) = (from, to)
        {
            let name = self.name();
            let value = self.var(&name);
            params.push(self.at(Pattern::Var(name)));
            args.push(self.convert(env, value, to_param, from_param)?);
            (from, to) = (from_ret, to_ret);
        }
        let mut result = call(self, args)?;
        let mut where_clauses = Vec::new();
        if let Some(ty) = result_ty {
            let name = self.name();
            let signature = self.at(WhereItem::Sig {
                name: name.clone(),
                is_lazy: false,
                ty: ty.clone(),
            });
            let value = self.var(&name);
            let equation = self.at(WhereItem::Eq(FunEq {
                annotations: Vec::new(),
                name,
                is_lazy: false,
                params: Vec::new(),
                body: EqBody::Simple(std::mem::replace(&mut result, value)),
                where_clauses: Vec::new(),
            }));
            where_clauses.push(self.at(vec![signature, equation]));
        }
        let body = self.convert(env, result, from, to)?;
        Ok(self.at(FunEq {
            annotations: Vec::new(),
            name: method.to_owned(),
            is_lazy: false,
            params,
            body: EqBody::Simple(body),
            where_clauses,
        }))
    }

    /// `append` or `mempty` for integers.
    fn integers(&mut self, op: BinOp, unit: u64, args: Vec<Spanned<Expr>>) -> Spanned<Expr> {
        let mut args = args.into_iter().map(Box::new);
        match (args.next(), args.next()) {
            (Some(lhs), Some(rhs)) => self.at(Expr::BinOp { op, lhs, rhs }),
            _ => self.at(Expr::Nat(BigNat::from_u64(unit))),
        }
    }

    /// `append` or `mempty` for each field of `ty`.
    fn each_field(
        &mut self,
        env: &TypeEnv,
        method: [&str; 2],
        ty: &Ty,
        args: Vec<Spanned<Expr>>,
    ) -> Body {
        let (ctor, def) = only_ctor(env, ty)?;
        let names: Vec<Vec<String>> = args
            .iter()
            .map(|_| def.field_types.iter().map(|_| self.name()).collect())
            .collect();
        let mut fields = Vec::new();
        for index in 0..def.field_types.len() {
            let parts = names.iter().map(|names| self.var(&names[index])).collect();
            fields.push(self.method(method, parts));
        }
        let con = self.at(Expr::Con(ctor.to_owned()));
        let joined = self.apply(con, fields);
        Ok(args
            .into_iter()
            .zip(names)
            .rev()
            .fold(joined, |body, (value, names)| {
                let parts = names
                    .into_iter()
                    .map(|name| self.at(Pattern::Var(name)))
                    .collect();
                let pattern = self.at(Pattern::Con {
                    name: ctor.to_owned(),
                    args: parts,
                });
                self.open(value, pattern, body)
            }))
    }

    /// `case value of { pattern -> body }`.
    fn open(
        &mut self,
        value: Spanned<Expr>,
        pat: Spanned<Pattern>,
        body: Spanned<Expr>,
    ) -> Spanned<Expr> {
        let branch = self.at(CaseBranch {
            pat,
            body: EqBody::Simple(body),
        });
        self.at(Expr::Case {
            scrutinee: Box::new(value),
            branches: vec![branch],
        })
    }

    /// The value of the type `to` that has the representation of `value`, of the type `from`.
    fn convert(&mut self, env: &TypeEnv, value: Spanned<Expr>, from: &Ty, to: &Ty) -> Body {
        let (outer, inner) = (layers(env, from), layers(env, to));
        let shared = outer.iter().enumerate().find_map(|(taken, layer)| {
            let put = inner.iter().position(|other| other.ty == layer.ty)?;
            Some((taken, put))
        });
        let (taken, put) = shared.unwrap_or((outer.len() - 1, inner.len() - 1));
        let ctors = |layers: &[Layer], depth: usize| -> Vec<String> {
            let ctors = layers[1..=depth].iter();
            ctors.filter_map(|layer| layer.ctor.clone()).collect()
        };
        let (off, on) = (ctors(&outer, taken), ctors(&inner, put));
        let name = self.name();
        let field = if off.is_empty() {
            value.clone()
        } else {
            self.var(&name)
        };
        let field = if shared.is_some() {
            field
        } else {
            self.convert_inside(env, field, &outer[taken].ty, &inner[put].ty)?
        };
        let body = on.into_iter().rev().fold(field, |field, ctor| {
            let con = self.at(Expr::Con(ctor));
            self.apply(con, vec![field])
        });
        if off.is_empty() {
            return Ok(body);
        }
        let variable = self.at(Pattern::Var(name));
        let pattern = off.into_iter().rev().fold(variable, |field, ctor| {
            self.at(Pattern::Con {
                name: ctor,
                args: vec![field],
            })
        });
        Ok(self.open(value, pattern, body))
    }

    /// [`Self::convert`] for two types that are not newtypes, but have some inside.
    fn convert_inside(&mut self, env: &TypeEnv, value: Spanned<Expr>, from: &Ty, to: &Ty) -> Body {
        let name = self.name();
        match (from, to) {
            (
                Ty::Fun {
                    param: from_param,
                    ret: from_ret,
                    ..
                },
                Ty::Fun {
                    param: to_param,
                    ret: to_ret,
                    ..
                },
            ) => {
                let arg = self.var(&name);
                let arg = self.convert(env, arg, to_param, from_param)?;
                let result = self.apply(value, vec![arg]);
                let result = self.convert(env, result, from_ret, to_ret)?;
                Ok(self.lambda(&[&name], result))
            }
            (Ty::Tuple(from), Ty::Tuple(to)) if from.len() == to.len() => {
                let names: Vec<String> = from.iter().map(|_| self.name()).collect();
                let mut parts = Vec::new();
                for (name, (from, to)) in names.iter().zip(from.iter().zip(to)) {
                    let part = self.var(name);
                    parts.push(self.convert(env, part, from, to)?);
                }
                let tuple = self.at(Expr::Tuple(parts));
                Ok(self.open_tuple(value, &names, tuple))
            }
            (Ty::List(from), Ty::List(to)) | (Ty::Maybe(from), Ty::Maybe(to)) => {
                self.convert_elements(env, value, from, to)
            }
            (Ty::App(from_head, from), Ty::App(to_head, to)) if from_head == to_head => {
                self.convert_elements(env, value, from, to)
            }
            _ => Err(format!("no value of `{to}` can be made of one of `{from}`")),
        }
    }

    fn convert_elements(
        &mut self,
        env: &TypeEnv,
        value: Spanned<Expr>,
        from: &Ty,
        to: &Ty,
    ) -> Body {
        let name = self.name();
        let element = self.var(&name);
        let element = self.convert(env, element, from, to)?;
        let function = self.lambda(&[&name], element);
        Ok(self.method(["Functor", "fmap"], vec![function, value]))
    }
}
