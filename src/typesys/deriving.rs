//! The instances of `Show`, `Functor`, `Foldable`, and `Traversable` that `deriving` writes
//! (Emet ADR 0156).
//!
//! The type of each field gives the body, as an `instance` declaration that is checked and
//! lowered like one of the program. Its positions are after the end of the source, so each
//! expression has its own and none is the position of an expression of the program.

use super::{CtorDef, DataInfo, Kind, Ty, TypeEnv, collect_free_vars};
use crate::diagnostic::ByteRange;
use crate::stdlib::BUILTIN_MODULE;
use crate::syntax::{
    BinOp, CaseBranch, Decl, EqBody, Expr, FunEq, Module, Pattern, Spanned, TypeConstraint,
    TypeExpr, TypeParam,
};
use std::collections::BTreeSet;

const CLASSES: [&str; 4] = ["Show", "Functor", "Foldable", "Traversable"];

/// An instance that `deriving` writes, or the reason why there is none.
pub(super) struct Derived {
    pub(super) class: String,
    pub(super) type_name: String,
    /// The position of the class in the `deriving` clause.
    pub(super) at: ByteRange,
    /// The instance is the one of another type.
    pub(super) is_via: bool,
    pub(super) instance: Result<Spanned<Decl>, String>,
}

/// The derived instances of the `data` declarations of `module`, whose types `env` has.
pub(super) fn derived_instances(module: &Module, source: &str, env: &TypeEnv) -> Vec<Derived> {
    let mut out = Vec::new();
    let mut writer = Writer {
        next: source.len() + 1,
        names: 0,
    };
    for decl in &module.decls {
        let Decl::Data {
            name,
            params,
            ctors,
            deriving,
            deriving_via,
            ..
        } = &decl.node
        else {
            continue;
        };
        for class in deriving {
            if !CLASSES.contains(&class.as_str())
                || env
                    .get_class(class)
                    .is_none_or(|class| class.declared.is_some())
            {
                continue;
            }
            let Some(info) = env.get_type(name) else {
                continue;
            };
            let defs: Option<Vec<(&str, &CtorDef)>> = ctors
                .iter()
                .map(|ctor| {
                    let def = env.get_ctor(&ctor.node.name)?;
                    let is_known = class == "Show" || is_plain(def, info);
                    is_known.then_some((ctor.node.name.as_str(), def))
                })
                .collect();
            // The result types of the other constructors say more than the fields do.
            let Some(defs) = defs else {
                continue;
            };
            let instance = if class == "Show" {
                Ok(writer.show_instance(name, info, &defs))
            } else if let Some((last, params)) = params.split_last() {
                writer.instance(class, name, params, &last.name, &defs)
            } else {
                continue;
            };
            out.push(Derived {
                class: class.clone(),
                type_name: name.clone(),
                at: class_position(source, decl.span, class),
                is_via: false,
                instance,
            });
        }
        for clause in deriving_via {
            for class in &clause.classes {
                if let Some(instance) = writer.via_instance(env, class, name, clause) {
                    out.push(Derived {
                        class: class.clone(),
                        type_name: name.clone(),
                        at: clause.via.span,
                        is_via: true,
                        instance,
                    });
                }
            }
        }
    }
    out
}

/// Whether the result of `ctor` is its type with its own parameters.
pub(super) fn is_plain(ctor: &CtorDef, info: &DataInfo) -> bool {
    let mut ty = &ctor.ret_type;
    for (param, _) in info.params.iter().rev() {
        let Ty::App(head, arg) = ty else {
            return false;
        };
        if !matches!(&**arg, Ty::Var(name) if name == param) {
            return false;
        }
        ty = head;
    }
    matches!(ty, Ty::Con(_))
}

fn class_position(source: &str, decl: ByteRange, class: &str) -> ByteRange {
    let text = source.get(decl.start..decl.end).unwrap_or_default();
    let found = text
        .rfind("deriving")
        .and_then(|from| Some(from + text[from..].find(class)?));
    found.map_or(decl, |at| {
        ByteRange::new(decl.start + at, decl.start + at + class.len())
    })
}

/// How a type holds the last type parameter of the `data` type.
enum Shape<'t> {
    Absent,
    Element,
    /// The last argument of the type constructor `head`.
    Inside {
        head: Ty,
        arg: &'t Ty,
    },
    Tuple(&'t [Ty]),
    /// The result of a function.
    Result(&'t Ty),
}

fn shape<'t>(ty: &'t Ty, var: &str) -> Result<Shape<'t>, String> {
    let holds = |ty: &Ty| {
        let mut vars = BTreeSet::new();
        collect_free_vars(ty, &mut vars);
        vars.contains(var)
    };
    if !holds(ty) {
        return Ok(Shape::Absent);
    }
    let constructor = |name: &str| Ty::Con(name.to_owned());
    match ty {
        Ty::Var(_) => Ok(Shape::Element),
        Ty::List(arg) => Ok(Shape::Inside {
            head: constructor("List"),
            arg,
        }),
        Ty::Maybe(arg) => Ok(Shape::Inside {
            head: constructor("Maybe"),
            arg,
        }),
        Ty::App(head, _) if holds(head) => Err(format!(
            "`{var}` is in an argument of `{ty}` that is not the last"
        )),
        Ty::App(head, arg) => Ok(Shape::Inside {
            head: (**head).clone(),
            arg,
        }),
        Ty::Tuple(parts) => Ok(Shape::Tuple(parts)),
        Ty::Fun { param, .. } if holds(param) => {
            Err(format!("`{var}` appears to the left of `->`"))
        }
        Ty::Fun { effect, ret, .. } if effect.is_pure() => Ok(Shape::Result(ret)),
        _ => Err(format!("`{var}` is in the type `{ty}`")),
    }
}

/// Makes the names and the positions of the generated code.
pub(super) struct Writer {
    next: usize,
    names: usize,
}

pub(super) type Body = Result<Spanned<Expr>, String>;

impl Writer {
    pub(super) fn at<T>(&mut self, node: T) -> Spanned<T> {
        self.next += 1;
        Spanned {
            node,
            span: ByteRange::new(self.next - 1, self.next),
        }
    }

    /// A name that no program can write.
    pub(super) fn name(&mut self) -> String {
        self.names += 1;
        format!("derived#{}", self.names)
    }

    pub(super) fn var(&mut self, name: &str) -> Spanned<Expr> {
        self.at(Expr::Var(name.to_owned()))
    }

    pub(super) fn apply(
        &mut self,
        function: Spanned<Expr>,
        args: Vec<Spanned<Expr>>,
    ) -> Spanned<Expr> {
        args.into_iter().fold(function, |function, arg| {
            self.at(Expr::App(Box::new(function), Box::new(arg)))
        })
    }

    /// The method `name` of the standard library for `args`.
    pub(super) fn method(&mut self, name: [&str; 2], args: Vec<Spanned<Expr>>) -> Spanned<Expr> {
        let method = Expr::Qualified(name.map(str::to_owned).to_vec());
        let method = self.at(method);
        self.apply(method, args)
    }

    pub(super) fn lambda(&mut self, params: &[&str], body: Spanned<Expr>) -> Spanned<Expr> {
        let params = params
            .iter()
            .map(|name| self.at(Pattern::Var((*name).to_owned())))
            .collect();
        self.at(Expr::Lambda {
            params,
            body: Box::new(body),
        })
    }

    /// `case value of { (names) -> body }`.
    pub(super) fn open_tuple(
        &mut self,
        value: Spanned<Expr>,
        names: &[String],
        body: Spanned<Expr>,
    ) -> Spanned<Expr> {
        let parts = names
            .iter()
            .map(|name| self.at(Pattern::Var(name.clone())))
            .collect();
        let pat = self.at(Pattern::Tuple(parts));
        let branch = self.at(CaseBranch {
            pat,
            body: EqBody::Simple(body),
        });
        self.at(Expr::Case {
            scrutinee: Box::new(value),
            branches: vec![branch],
        })
    }

    /// `show` gives the constructor and its fields.
    fn show_instance(
        &mut self,
        type_name: &str,
        info: &DataInfo,
        ctors: &[(&str, &CtorDef)],
    ) -> Spanned<Decl> {
        let mut equations = Vec::new();
        for (ctor, def) in ctors {
            let fields: Vec<String> = def.field_types.iter().map(|_| self.name()).collect();
            let mut shown = self.at(Expr::String((*ctor).to_owned()));
            for field in &fields {
                let space = self.at(Expr::String(" ".to_owned()));
                let value = self.var(field);
                let field = self.method([BUILTIN_MODULE, "showField"], vec![value]);
                shown = self.concat(shown, space);
                shown = self.concat(shown, field);
            }
            equations.push(self.equation("show", &[], (*ctor, &fields), shown));
        }
        if ctors.is_empty() {
            equations.push(self.absurd("show", 0));
        }
        // A parameter of another kind has no `Show` of its own.
        let shown = info.params.iter().filter(|(_, kind)| *kind == Kind::Star);
        let shown: Vec<&str> = shown.map(|(name, _)| name.as_str()).collect();
        let params: Vec<&str> = info.params.iter().map(|(name, _)| name.as_str()).collect();
        self.declaration("Show", type_name, &params, &shown, equations)
    }

    fn concat(&mut self, lhs: Spanned<Expr>, rhs: Spanned<Expr>) -> Spanned<Expr> {
        self.at(Expr::BinOp {
            op: BinOp::Concat,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        })
    }

    /// `method args (ctor fields) = body`.
    fn equation(
        &mut self,
        method: &str,
        args: &[String],
        (ctor, fields): (&str, &[String]),
        body: Spanned<Expr>,
    ) -> Spanned<FunEq> {
        let mut params: Vec<_> = args
            .iter()
            .map(|name| self.at(Pattern::Var(name.clone())))
            .collect();
        let field_patterns = fields
            .iter()
            .map(|name| self.at(Pattern::Var(name.clone())))
            .collect();
        params.push(self.at(Pattern::Con {
            name: ctor.to_owned(),
            args: field_patterns,
        }));
        self.at(FunEq {
            annotations: Vec::new(),
            name: method.to_owned(),
            is_lazy: false,
            params,
            body: EqBody::Simple(body),
            where_clauses: Vec::new(),
        })
    }

    /// The equation of `method` for a type without constructors, after `before` parameters.
    fn absurd(&mut self, method: &str, before: usize) -> Spanned<FunEq> {
        let mut params: Vec<_> = (0..before).map(|_| self.at(Pattern::Wildcard)).collect();
        let value = self.name();
        params.push(self.at(Pattern::Var(value.clone())));
        let scrutinee = Box::new(self.var(&value));
        let body = self.at(Expr::Case {
            scrutinee,
            branches: Vec::new(),
        });
        self.at(FunEq {
            annotations: Vec::new(),
            name: method.to_owned(),
            is_lazy: false,
            params,
            body: EqBody::Simple(body),
            where_clauses: Vec::new(),
        })
    }

    /// `instance (class c, ...) => class (type_name params)` for each `c` of `constrained`.
    pub(super) fn declaration(
        &mut self,
        class: &str,
        type_name: &str,
        params: &[&str],
        constrained: &[&str],
        methods: Vec<Spanned<FunEq>>,
    ) -> Spanned<Decl> {
        let mut head = self.at(TypeExpr::Con(type_name.to_owned()));
        for param in params {
            let param = self.at(TypeExpr::Var((*param).to_owned()));
            head = self.at(TypeExpr::App(Box::new(head), Box::new(param)));
        }
        let mut constraints = Vec::new();
        for var in constrained {
            let arg = self.at(TypeExpr::Var((*var).to_owned()));
            constraints.push(self.at(TypeConstraint {
                class_name: class.to_owned(),
                args: vec![arg],
            }));
        }
        self.at(Decl::Instance {
            annotations: Vec::new(),
            constraints,
            class_name: class.to_owned(),
            args: vec![head],
            methods,
        })
    }

    fn instance(
        &mut self,
        class: &str,
        type_name: &str,
        params: &[TypeParam],
        var: &str,
        ctors: &[(&str, &CtorDef)],
    ) -> Result<Spanned<Decl>, String> {
        let methods: &[(&str, usize)] = match class {
            "Functor" => &[("fmap", 1)],
            "Foldable" => &[("foldr", 2), ("foldMap", 1)],
            _ => &[("traverse", 1)],
        };
        let mut equations = Vec::new();
        for &(method, arity) in methods {
            let args: Vec<String> = (0..arity).map(|_| self.name()).collect();
            for (ctor, def) in ctors {
                let fields: Vec<String> = def.field_types.iter().map(|_| self.name()).collect();
                let typed: Vec<(&str, &Ty)> = fields
                    .iter()
                    .map(String::as_str)
                    .zip(&def.field_types)
                    .collect();
                let con = Expr::Con((*ctor).to_owned());
                let body = match method {
                    "fmap" => self.map_fields(con, &typed, var, &args[0]),
                    "foldr" => self.fold_fields(&typed, var, &args[0], &args[1]),
                    "foldMap" => self.fold_map_fields(&typed, var, &args[0]),
                    _ => self.traverse_fields(con, &typed, var, &args[0]),
                }?;
                equations.push(self.equation(method, &args, (*ctor, &fields), body));
            }
            if ctors.is_empty() {
                equations.push(self.absurd(method, arity));
            }
        }
        if class == "Traversable" {
            equations.push(self.sequence());
        }
        let params: Vec<&str> = params.iter().map(|param| param.name.as_str()).collect();
        let applied = applied_params(ctors, var);
        let applied: Vec<&str> = applied.iter().map(String::as_str).collect();
        Ok(self.declaration(class, type_name, &params, &applied, equations))
    }

    /// `sequenceA`, which has no default.
    fn sequence(&mut self) -> Spanned<FunEq> {
        let (value, action) = (self.name(), self.name());
        let step = self.var(&action);
        let step = self.lambda(&[&action], step);
        let actions = self.var(&value);
        let body = self.method(["Traversable", "traverse"], vec![step, actions]);
        let param = self.at(Pattern::Var(value));
        self.at(FunEq {
            annotations: Vec::new(),
            name: "sequenceA".to_owned(),
            is_lazy: false,
            params: vec![param],
            body: EqBody::Simple(body),
            where_clauses: Vec::new(),
        })
    }

    /// `con` for the fields with `function` at each element.
    fn map_fields(&mut self, con: Expr, fields: &[(&str, &Ty)], var: &str, function: &str) -> Body {
        let mut args = Vec::new();
        for (index, (name, ty)) in fields.iter().enumerate() {
            let value = self.var(name);
            args.push(in_field(index, self.map(ty, var, function, value))?);
        }
        let con = self.at(con);
        Ok(self.apply(con, args))
    }

    fn map(&mut self, ty: &Ty, var: &str, function: &str, value: Spanned<Expr>) -> Body {
        let inner = match shape(ty, var)? {
            Shape::Absent => return Ok(value),
            Shape::Element => {
                let function = self.var(function);
                return Ok(self.apply(function, vec![value]));
            }
            Shape::Tuple(parts) => {
                let names: Vec<String> = parts.iter().map(|_| self.name()).collect();
                let mut mapped = Vec::new();
                for (name, part) in names.iter().zip(parts) {
                    let value = self.var(name);
                    mapped.push(self.map(part, var, function, value)?);
                }
                let tuple = self.at(Expr::Tuple(mapped));
                return Ok(self.open_tuple(value, &names, tuple));
            }
            Shape::Inside { arg, .. } => arg,
            Shape::Result(result) => result,
        };
        let name = self.name();
        let element = self.var(&name);
        let body = self.map(inner, var, function, element)?;
        let step = self.lambda(&[&name], body);
        Ok(self.method(["Functor", "fmap"], vec![step, value]))
    }

    /// The fold of the fields from the last one.
    fn fold_fields(
        &mut self,
        fields: &[(&str, &Ty)],
        var: &str,
        function: &str,
        init: &str,
    ) -> Body {
        let mut acc = self.var(init);
        for (index, (name, ty)) in fields.iter().enumerate().rev() {
            let value = self.var(name);
            acc = in_field(index, self.fold(ty, var, function, value, acc))?;
        }
        Ok(acc)
    }

    fn fold(
        &mut self,
        ty: &Ty,
        var: &str,
        function: &str,
        value: Spanned<Expr>,
        acc: Spanned<Expr>,
    ) -> Body {
        match shape(ty, var)? {
            Shape::Absent => Ok(acc),
            Shape::Element => {
                let function = self.var(function);
                Ok(self.apply(function, vec![value, acc]))
            }
            Shape::Tuple(parts) => {
                let names: Vec<String> = parts.iter().map(|_| self.name()).collect();
                let mut body = acc;
                for (name, part) in names.iter().zip(parts).rev() {
                    let value = self.var(name);
                    body = self.fold(part, var, function, value, body)?;
                }
                Ok(self.open_tuple(value, &names, body))
            }
            Shape::Inside { arg, .. } => {
                let (element, rest) = (self.name(), self.name());
                let (value_in, acc_in) = (self.var(&element), self.var(&rest));
                let body = self.fold(arg, var, function, value_in, acc_in)?;
                let step = self.lambda(&[&element, &rest], body);
                Ok(self.method(["Foldable", "foldr"], vec![step, acc, value]))
            }
            Shape::Result(_) => Err(format!("`{var}` is in the result of a function")),
        }
    }

    fn fold_map_fields(&mut self, fields: &[(&str, &Ty)], var: &str, function: &str) -> Body {
        let mut parts = Vec::new();
        for (index, (name, ty)) in fields.iter().enumerate() {
            let value = self.var(name);
            parts.extend(in_field(index, self.fold_map(ty, var, function, value))?);
        }
        Ok(self.append_all(parts))
    }

    fn append_all(&mut self, mut parts: Vec<Spanned<Expr>>) -> Spanned<Expr> {
        let Some(last) = parts.pop() else {
            return self.method(["Monoid", "mempty"], Vec::new());
        };
        parts.into_iter().rev().fold(last, |rest, part| {
            self.method(["Semigroup", "append"], vec![part, rest])
        })
    }

    /// `None` for a value without an element.
    fn fold_map(
        &mut self,
        ty: &Ty,
        var: &str,
        function: &str,
        value: Spanned<Expr>,
    ) -> Result<Option<Spanned<Expr>>, String> {
        match shape(ty, var)? {
            Shape::Absent => Ok(None),
            Shape::Element => {
                let function = self.var(function);
                Ok(Some(self.apply(function, vec![value])))
            }
            Shape::Tuple(types) => {
                let names: Vec<String> = types.iter().map(|_| self.name()).collect();
                let mut parts = Vec::new();
                for (name, part) in names.iter().zip(types) {
                    let value = self.var(name);
                    parts.extend(self.fold_map(part, var, function, value)?);
                }
                let body = self.append_all(parts);
                Ok(Some(self.open_tuple(value, &names, body)))
            }
            Shape::Inside { arg, .. } => {
                let name = self.name();
                let element = self.var(&name);
                let body = self.fold_map(arg, var, function, element)?;
                let body = match body {
                    Some(body) => body,
                    None => self.append_all(Vec::new()),
                };
                let step = self.lambda(&[&name], body);
                Ok(Some(
                    self.method(["Foldable", "foldMap"], vec![step, value]),
                ))
            }
            Shape::Result(_) => Err(format!("`{var}` is in the result of a function")),
        }
    }

    /// `con` for the fields in the applicative functor of `function`.
    fn traverse_fields(
        &mut self,
        con: Expr,
        fields: &[(&str, &Ty)],
        var: &str,
        function: &str,
    ) -> Body {
        let mut parts = Vec::new();
        for (index, (name, ty)) in fields.iter().enumerate() {
            let value = self.var(name);
            let actions = in_field(index, self.traverse(ty, var, function, value))?;
            parts.push(((*name).to_owned(), actions));
        }
        let args = parts.iter().map(|(name, _)| self.var(name)).collect();
        let con = self.at(con);
        let built = self.apply(con, args);
        Ok(self.combine(built, parts))
    }

    /// Runs the actions of `parts` from the first one and gives `built` their results by the
    /// names of the parts.
    fn combine(
        &mut self,
        built: Spanned<Expr>,
        parts: Vec<(String, Option<Spanned<Expr>>)>,
    ) -> Spanned<Expr> {
        let actions: Vec<(String, Spanned<Expr>)> = parts
            .into_iter()
            .filter_map(|(name, action)| Some((name, action?)))
            .collect();
        let build = actions
            .iter()
            .rev()
            .fold(built, |body, (name, _)| self.lambda(&[name], body));
        let mut actions = actions.into_iter();
        let Some((_, first)) = actions.next() else {
            return self.method(["Applicative", "pure"], vec![build]);
        };
        let first = self.method(["Functor", "fmap"], vec![build, first]);
        actions.fold(first, |done, (_, action)| {
            self.method(["Applicative", "ap"], vec![done, action])
        })
    }

    /// `None` for a value without an element.
    fn traverse(
        &mut self,
        ty: &Ty,
        var: &str,
        function: &str,
        value: Spanned<Expr>,
    ) -> Result<Option<Spanned<Expr>>, String> {
        match shape(ty, var)? {
            Shape::Absent => Ok(None),
            Shape::Element => {
                let function = self.var(function);
                Ok(Some(self.apply(function, vec![value])))
            }
            Shape::Tuple(types) => {
                let names: Vec<String> = types.iter().map(|_| self.name()).collect();
                let mut parts = Vec::new();
                for (name, part) in names.iter().zip(types) {
                    let value = self.var(name);
                    let action = self.traverse(part, var, function, value)?;
                    parts.push((name.clone(), action));
                }
                let built = names.iter().map(|name| self.var(name)).collect();
                let built = self.at(Expr::Tuple(built));
                let body = self.combine(built, parts);
                Ok(Some(self.open_tuple(value, &names, body)))
            }
            Shape::Inside { arg, .. } => {
                let name = self.name();
                let element = self.var(&name);
                let action = self.traverse(arg, var, function, element)?;
                let body = match action {
                    Some(action) => action,
                    None => {
                        let built = self.var(&name);
                        self.combine(built, Vec::new())
                    }
                };
                let step = self.lambda(&[&name], body);
                Ok(Some(
                    self.method(["Traversable", "traverse"], vec![step, value]),
                ))
            }
            Shape::Result(_) => Err(format!("`{var}` is in the result of a function")),
        }
    }
}

fn in_field<T>(index: usize, result: Result<T, String>) -> Result<T, String> {
    result.map_err(|reason| format!("{reason} in field {}", index + 1))
}

/// The type variables that are applied to a type with `var` in the fields of `ctors`.
fn applied_params(ctors: &[(&str, &CtorDef)], var: &str) -> BTreeSet<String> {
    fn add(ty: &Ty, var: &str, out: &mut BTreeSet<String>) {
        match shape(ty, var) {
            Ok(Shape::Inside { head, arg }) => {
                if let Ty::Var(name) = head {
                    out.insert(name);
                }
                add(arg, var, out);
            }
            Ok(Shape::Tuple(parts)) => parts.iter().for_each(|part| add(part, var, out)),
            Ok(Shape::Result(result)) => add(result, var, out),
            Ok(Shape::Absent | Shape::Element) | Err(_) => {}
        }
    }
    let mut out = BTreeSet::new();
    for (_, def) in ctors {
        for ty in &def.field_types {
            add(ty, var, &mut out);
        }
    }
    out
}
