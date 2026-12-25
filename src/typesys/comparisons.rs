//! The instances of `Eq` and `Ord` that a comparison needs (Emet ADR 0152).
//!
//! The operators always use the classes of the standard library. When a class of the program
//! hides one of them, its instances move to the name [`hidden_name`].

use std::collections::{BTreeMap, BTreeSet};

use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode};
use crate::haskell_import::names;
use crate::syntax::{BinOp, Decl, Expr, Module, Spanned};

use super::floats::LiteralVar;
use super::{
    ClassConstraint, InstanceInfo, Kind, LinExpr, Pred, Scheme, Ty, TypeEngine, TypeEnv,
    decompose_app, expr_to_lin_opt, expr_to_pred, head_con_name, match_instance_arg,
    replace_metas_with_vars_and_rows, span_for, subst_ty, with_optional_help,
};

/// The most contexts of written instances that a check follows.
const MAX_CONTEXTS: usize = 16;

const HIDDEN: &str = "std::";

/// The standard class `class` where a class of the program has its name.
fn hidden_name(class: &str) -> String {
    format!("{HIDDEN}{class}")
}

/// The name of a class without the mark of [`hidden_name`].
pub(super) fn shown_class(class: &str) -> &str {
    class.strip_prefix(HIDDEN).unwrap_or(class)
}

/// The class of the operator `op` in the standard library.
pub(super) const fn operator_class(op: BinOp) -> &'static str {
    match op {
        BinOp::Eq | BinOp::Ne => "Eq",
        _ => "Ord",
    }
}

fn rename_class(constraints: &mut [ClassConstraint], from: &str, to: &str) {
    for constraint in constraints {
        if constraint.class_name == from {
            to.clone_into(&mut constraint.class_name);
        }
    }
}

/// Whether the values of a type can be compared.
pub(super) enum Comparable {
    Yes,
    /// This type inside it has no instance of the class.
    Missing(String, Ty),
    /// The instance for this type depends on a type that is not decided.
    Ambiguous(Ty),
}

impl TypeEnv {
    fn hides(&self, class: &str) -> bool {
        self.classes.contains_key(&hidden_name(class))
    }

    /// The name of the standard class `class`, `Eq` or `Ord`, in this module.
    pub(super) fn standard_class(&self, class: &str) -> String {
        if self.hides(class) {
            hidden_name(class)
        } else {
            class.to_owned()
        }
    }

    /// Whether `class` names `Eq` or `Ord` of the standard library.
    pub(super) fn is_standard_comparison(&self, class: &str) -> bool {
        matches!(shown_class(class), "Eq" | "Ord")
            && (class.starts_with(HIDDEN) || !self.hides(class))
    }

    /// Keeps the standard class `class`, before a class of the program takes its name.
    pub(super) fn hide_standard_class(&mut self, class: &str) {
        if !matches!(class, "Eq" | "Ord") || self.hides(class) {
            return;
        }
        let hidden = hidden_name(class);
        let mut instances: Vec<InstanceInfo> = self.iter_instances(class).cloned().collect();
        for instance in &mut instances {
            instance.class_name.clone_from(&hidden);
        }
        self.instances.insert(hidden.clone(), instances);
        for instance in self.instances.values_mut().flatten() {
            rename_class(&mut instance.constraints, class, &hidden);
        }
        if let Some(info) = self.get_class(class).cloned() {
            self.classes.insert(hidden.clone(), info);
        }
        for name in ["Ord", "std::Ord"] {
            if let Some(mut info) = self.get_class(name).cloned()
                && info.declared.is_none()
            {
                rename_class(&mut info.supers, class, &hidden);
                self.classes.insert(name.to_owned(), info);
            }
        }
    }

    /// The instance `instance` of `class` as `target`, which imports it, names it. `None` for
    /// an instance of a class that `target` cannot name.
    pub(super) fn exported_instance(
        &self,
        target: &Self,
        class: &str,
        instance: &InstanceInfo,
    ) -> Option<(String, InstanceInfo)> {
        let mut instance = instance.clone();
        for name in ["Eq", "Ord"] {
            let (from, to) = (self.standard_class(name), target.standard_class(name));
            rename_class(&mut instance.constraints, &from, &to);
        }
        let name = shown_class(class);
        if matches!(name, "Eq" | "Ord") {
            instance.class_name = if self.is_standard_comparison(class) {
                target.standard_class(name)
            } else if target.hides(name) {
                name.to_owned()
            } else {
                return None;
            };
        }
        Some((instance.class_name.clone(), instance))
    }

    /// Whether a comparison of values of the type `ty` may call a method of the program: the
    /// type constructors in `ty` and in the fields of the types reach a written instance of
    /// `class` or one that is derived via another type.
    fn reaches_written_instance(&self, class: &str, ty: &Ty) -> bool {
        let class = self.standard_class(class);
        let written: BTreeSet<String> = self
            .iter_instances(&class)
            .filter(|instance| instance.is_written)
            .filter_map(|instance| instance.args.first().and_then(head_con_name))
            .collect();
        !written.is_empty() && self.reaches_type(ty, &|head| written.contains(head))
    }

    /// Whether the values of the type `ty` have floating-point numbers in them.
    fn contains_floating(&self, ty: &Ty) -> bool {
        self.reaches_type(ty, &|head| head == FLOATING)
    }

    /// Whether `is_wanted` holds for a type constructor in `ty` or in the fields of its types.
    fn reaches_type(&self, ty: &Ty, is_wanted: &dyn Fn(&str) -> bool) -> bool {
        let mut seen = BTreeSet::new();
        let mut queue = Vec::new();
        collect_heads(ty, &mut queue);
        while let Some(head) = queue.pop() {
            if is_wanted(&head) {
                return true;
            }
            if !seen.insert(head.clone()) {
                continue;
            }
            let ctors = self.base.ctors.iter().chain(&self.ctors);
            for (_, ctor) in ctors.filter(|(_, ctor)| ctor.type_name == head) {
                for field in &ctor.field_types {
                    collect_heads(field, &mut queue);
                }
            }
        }
        false
    }
}

/// The name that [`collect_heads`] gives to `Float` and `Double`, which no other type has.
const FLOATING: &str = "#floating";

/// The type constructors in `ty`.
fn collect_heads(ty: &Ty, out: &mut Vec<String>) {
    match ty.unlazy().strip_refined() {
        Ty::List(a) | Ty::Maybe(a) => collect_heads(a, out),
        Ty::Tuple(parts) => parts.iter().for_each(|part| collect_heads(part, out)),
        Ty::Con(name) => out.push(name.clone()),
        Ty::Floating(_) => out.push(FLOATING.to_owned()),
        ty => {
            if let Some((f, a)) = decompose_app(ty) {
                collect_heads(&f, out);
                collect_heads(&a, out);
            }
        }
    }
}

/// Whether the instance head `pattern` may match `ty` once its inference variables are
/// decided.
fn may_match(pattern: &Ty, ty: &Ty) -> bool {
    let (pattern, ty) = (
        pattern.unlazy().strip_refined(),
        ty.unlazy().strip_refined(),
    );
    match (pattern, ty) {
        (Ty::Var(_), _) | (_, Ty::Meta { .. }) => true,
        (Ty::List(a), Ty::List(b)) | (Ty::Maybe(a), Ty::Maybe(b)) => may_match(a, b),
        (Ty::Tuple(xs), Ty::Tuple(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| may_match(x, y))
        }
        _ => match (decompose_app(pattern), decompose_app(ty)) {
            (Some((f, a)), Some((g, b))) => may_match(&f, &g) && may_match(&a, &b),
            (None, None) => pattern == ty,
            _ => false,
        },
    }
}

/// The type `ty` as an argument of a class.
fn shown_arg(ty: &Ty) -> String {
    let shown = ty.to_string();
    if shown.contains(' ') && !shown.starts_with(['(', '[']) {
        format!("({shown})")
    } else {
        shown
    }
}

/// `ty` as a diagnostic shows a whole type. A function type has no parentheses.
fn shown_type(ty: &Ty) -> String {
    let shown = ty.to_string();
    let inner = shown.strip_prefix('(').and_then(|s| s.strip_suffix(')'));
    match (ty, inner) {
        (Ty::Fun { .. }, Some(inner)) => inner.to_owned(),
        _ => shown,
    }
}

impl TypeEngine<'_> {
    /// Gives the variables of the signature `scheme` of `function` fixed types, for which
    /// its constraints hold.
    pub(super) fn assume_signature(
        &mut self,
        function: &str,
        scheme: &Scheme,
    ) -> (Ty, BTreeMap<String, Ty>) {
        let (assumed, ty, vars) = self.rigidify_scheme(scheme);
        self.assumed_classes.extend(assumed);
        for (name, var) in &vars {
            if let Ty::Skolem { id, .. } = var {
                self.signature_vars.insert(*id, function.to_owned());
                if let Some(literals) = &scheme.literals {
                    self.literal_vars
                        .insert(*id, LiteralVar::new(literals, name));
                }
            }
        }
        (ty, vars)
    }

    /// Requires an instance of the class of the operator `op` for `ty`.
    pub(super) fn require_comparable(&mut self, op: BinOp, ty: Ty, span: ByteRange) {
        let has_builtin = matches!(
            ty.unlazy().strip_refined(),
            Ty::Nat | Ty::Int | Ty::Rat | Ty::Bool | Ty::Unit | Ty::Char | Ty::String | Ty::Symbol
        );
        if !has_builtin {
            self.pending_classes.push(super::PendingClassObligation {
                constraint: ClassConstraint {
                    class_name: self.env.standard_class(operator_class(op)),
                    args: vec![ty],
                },
                span,
            });
        }
    }

    /// Whether `ty` has an instance of `class`, `Eq` or `Ord` of the standard library. A type
    /// that nothing decides has no values, so it has every instance. `open` receives the
    /// constraints on such types.
    pub(super) fn comparable(
        &self,
        class: &str,
        ty: &Ty,
        assumed: &[ClassConstraint],
        depth: usize,
        open: &mut Vec<ClassConstraint>,
    ) -> Comparable {
        let ty = ty.unlazy().strip_refined();
        let goal = ClassConstraint {
            class_name: class.to_owned(),
            args: vec![ty.clone()],
        };
        if matches!(ty, Ty::Meta { .. }) {
            open.push(goal);
            return Comparable::Yes;
        }
        if assumed
            .iter()
            .any(|a| *a == goal || self.is_superclass_of(&goal, a, 1))
        {
            return Comparable::Yes;
        }
        let missing = || Comparable::Missing(class.to_owned(), ty.clone());
        if let Ty::Tuple(parts) = ty
            && parts.len() > 4
        {
            for part in parts {
                match self.comparable(class, part, assumed, depth, open) {
                    Comparable::Yes => {}
                    other => return other,
                }
            }
            return Comparable::Yes;
        }
        let mut is_open = false;
        for instance in self.env.iter_instances(class) {
            let [pattern] = instance.args.as_slice() else {
                continue;
            };
            let mut types = BTreeMap::new();
            if !match_instance_arg(pattern, ty, &mut types) {
                is_open |= may_match(pattern, ty);
                continue;
            }
            // Only the context of a written instance can be as large as its head.
            let depth = depth + usize::from(instance.is_written);
            if depth > MAX_CONTEXTS {
                return missing();
            }
            for context in &instance.constraints {
                let args: Vec<Ty> = context.args.iter().map(|a| subst_ty(a, &types)).collect();
                if let [arg] = args.as_slice()
                    && self.env.is_standard_comparison(&context.class_name)
                {
                    match self.comparable(&context.class_name, arg, assumed, depth, open) {
                        Comparable::Yes => {}
                        other => return other,
                    }
                } else {
                    let goal = ClassConstraint {
                        class_name: context.class_name.clone(),
                        args,
                    };
                    if !self.entails_class(&goal, assumed, depth + 1) {
                        return missing();
                    }
                }
            }
            return Comparable::Yes;
        }
        if is_open {
            Comparable::Ambiguous(ty.clone())
        } else {
            missing()
        }
    }

    /// The constraints of `Eq` and `Ord` on the inference variables `vars` that a local
    /// function generalizes, with their names.
    pub(super) fn comparison_constraints(
        &self,
        vars: &BTreeMap<usize, Ty>,
    ) -> Vec<ClassConstraint> {
        let has_var = |ty: &Ty| {
            let mut metas = BTreeSet::new();
            self.collect_metas(ty, &mut metas);
            metas.iter().any(|meta| vars.contains_key(meta))
        };
        let mut constraints: Vec<ClassConstraint> = Vec::new();
        for pending in &self.pending_classes {
            let class = &pending.constraint;
            let [ty] = class.args.as_slice() else {
                continue;
            };
            if !self.env.is_standard_comparison(&class.class_name) || !has_var(ty) {
                continue;
            }
            let mut open = Vec::new();
            let ty = self.resolve(ty);
            if let Comparable::Ambiguous(ty) =
                self.comparable(&class.class_name, &ty, &self.assumed_classes, 0, &mut open)
            {
                open.push(ClassConstraint {
                    class_name: class.class_name.clone(),
                    args: vec![ty],
                });
            }
            for mut constraint in open {
                if !constraint.args.iter().any(has_var) {
                    continue;
                }
                for arg in &mut constraint.args {
                    *arg = replace_metas_with_vars_and_rows(arg, vars, &BTreeMap::new());
                }
                if !constraints.contains(&constraint) {
                    constraints.push(constraint);
                }
            }
        }
        constraints
    }

    /// Reports that `ty`, which the program compares at `span`, has no instance of `class`.
    pub(super) fn check_comparable(&mut self, class: &str, ty: &Ty, span: ByteRange) {
        let found = self.comparable(class, ty, &self.assumed_classes, 0, &mut Vec::new());
        let class = shown_class(class);
        let goal = format!("`{class} {}`", shown_arg(ty));
        let (message, part) = match found {
            Comparable::Yes => return,
            Comparable::Ambiguous(part) => {
                let mut metas = BTreeSet::new();
                self.collect_metas(&part, &mut metas);
                // A caller decides the type, and has the constraint.
                if metas.iter().any(|m| self.generalized_metas.contains_key(m)) {
                    return;
                }
                let part = super::normalize_display_ty(self, &part);
                let shown = question_vars(&part).to_string();
                let inner = shown.strip_prefix('(').and_then(|s| s.strip_suffix(')'));
                let shown = inner.unwrap_or(&shown);
                let message =
                    format!("ambiguous `{class}` instance for `{shown}`: add a type annotation");
                (message, part)
            }
            Comparable::Missing(part_class, part) => {
                let part_class = shown_class(&part_class);
                let is_whole = part == *ty.unlazy().strip_refined();
                let reason = match &part {
                    Ty::Fun { .. } if is_whole => ": functions cannot be compared".to_owned(),
                    Ty::Skolem { id, name, .. } if is_whole => self
                        .signature_vars
                        .get(id)
                        .map_or_else(String::new, |function| {
                            format!(": add `{class} {name} =>` to the signature of `{function}`")
                        }),
                    _ if is_whole => String::new(),
                    _ => format!(": `{}` has no `{part_class}` instance", shown_type(&part)),
                };
                (format!("no instance for {goal}{reason}"), part)
            }
        };
        let help = names::operand_help(&part, self.env.haskell_types.names());
        self.bag.push(with_optional_help(
            Diagnostic::error(
                DiagnosticCode::from_static("E02114"),
                span_for(self.file, self.source, span),
                message,
            ),
            help,
        ));
    }

    /// The proposition that the condition `expr` states. A comparison that may call a method
    /// of the program is only equal to itself.
    pub(super) fn condition_pred(&self, expr: &Spanned<Expr>) -> Pred {
        match &expr.node {
            Expr::App(f, a) if matches!(&f.node, Expr::Var(v) if v == "not") => {
                self.condition_pred(a).not()
            }
            Expr::BinOp {
                op: BinOp::And,
                lhs,
                rhs,
            } => Pred::and(self.condition_pred(lhs), self.condition_pred(rhs)),
            Expr::BinOp {
                op: BinOp::Or,
                lhs,
                rhs,
            } => Pred::or(self.condition_pred(lhs), self.condition_pred(rhs)),
            Expr::BinOp { op, lhs, rhs } if op.is_comparison() => {
                let ty = self.numbers.operand_type(expr.span);
                let ty = ty.map(|ty| self.resolve(ty));
                // Rounding and NaN do not follow the rules of the integers (Emet ADR 0146).
                if ty.as_ref().is_some_and(|ty| self.env.contains_floating(ty)) {
                    let unknown = format!("__floating_{:?}", expr.span);
                    Pred::eq(&LinExpr::var(unknown), &LinExpr::constant(1))
                } else if ty.is_some_and(|ty| self.may_call_method(*op, &ty)) {
                    opaque_comparison(*op, &lhs.node, &rhs.node)
                } else {
                    expr_to_pred(&expr.node)
                }
            }
            node => expr_to_pred(node),
        }
    }

    fn may_call_method(&self, op: BinOp, ty: &Ty) -> bool {
        let ty = self.resolve(ty);
        matches!(ty.unlazy().strip_refined(), Ty::Skolem { .. } | Ty::Var(_))
            || self.env.reaches_written_instance(operator_class(op), &ty)
    }

    /// The predicate `pred` of a refinement of `base`. Its comparisons are equations and
    /// inequations unless they may call a method of the program.
    pub(super) fn refinement_pred(&self, base: &Ty, pred: &Pred) -> Pred {
        pred.settle(&|op| self.may_call_method(op, base))
    }
}

/// Writes the names of the variables of `ty` as those of types that are not decided.
fn question_vars(ty: &Ty) -> Ty {
    let mut vars = BTreeSet::new();
    super::collect_free_vars(ty, &mut vars);
    let names = vars
        .into_iter()
        .map(|var| {
            let shown = Ty::Var(format!("?{var}"));
            (var, shown)
        })
        .collect();
    subst_ty(ty, &names)
}

fn opaque_comparison(op: BinOp, lhs: &Expr, rhs: &Expr) -> Pred {
    let term =
        |expr: &Expr| expr_to_lin_opt(expr).unwrap_or_else(|| LinExpr::var(format!("{expr:?}")));
    Pred::Compared {
        op,
        holds: true,
        lhs: term(lhs),
        rhs: term(rhs),
    }
}

/// The predicate of a refinement type. The comparisons on `base` stay as they are written
/// until the instances are known, when `base` may have written ones.
pub(super) fn written_pred(base: &Ty, expr: &Expr) -> Pred {
    let may_be_written = matches!(
        base.unlazy().strip_refined(),
        Ty::Con(_) | Ty::App(..) | Ty::Var(_) | Ty::Tuple(_) | Ty::List(_) | Ty::Maybe(_)
    );
    if !may_be_written {
        return expr_to_pred(expr);
    }
    match expr {
        Expr::App(f, a) if matches!(&f.node, Expr::Var(v) if v == "not") => {
            written_pred(base, &a.node).not()
        }
        Expr::BinOp {
            op: BinOp::And,
            lhs,
            rhs,
        } => Pred::and(written_pred(base, &lhs.node), written_pred(base, &rhs.node)),
        Expr::BinOp {
            op: BinOp::Or,
            lhs,
            rhs,
        } => Pred::or(written_pred(base, &lhs.node), written_pred(base, &rhs.node)),
        Expr::BinOp { op, lhs, rhs } if op.is_comparison() => {
            opaque_comparison(*op, &lhs.node, &rhs.node)
        }
        _ => expr_to_pred(expr),
    }
}

/// Checks that the types of the fields of each type that derives `Eq` or `Ord` have an
/// instance, once every instance of the module is known.
pub(super) fn check_derived_comparisons(
    file: &str,
    source: &str,
    module: &Module,
    env: &TypeEnv,
    bag: &mut DiagnosticBag,
) {
    for decl in &module.decls {
        let Decl::Data { name, deriving, .. } = &decl.node else {
            continue;
        };
        // The program can write the instance of `Eq` after the type.
        let has_eq = env
            .iter_instances(&env.standard_class("Eq"))
            .any(|i| i.args.first().and_then(head_con_name).as_deref() == Some(name));
        if deriving.iter().any(|class| class == "Ord") && !has_eq {
            bag.push(Diagnostic::error(
                DiagnosticCode::from_static("E02114"),
                span_for(file, source, decl.span),
                format!("deriving `Ord` on `{name}` requires an `Eq` instance"),
            ));
        }
        for class in deriving
            .iter()
            .filter(|c| matches!(c.as_str(), "Eq" | "Ord"))
        {
            let standard = env.standard_class(class);
            let Some(info) = env.types.get(name) else {
                continue;
            };
            let engine = TypeEngine::new(file, source, env, bag);
            let mut found = None;
            for ctor in env.ctors.values().filter(|ctor| ctor.type_name == *name) {
                let mut args = Vec::new();
                let mut head = ctor.ret_type.clone();
                while let Some((f, arg)) = decompose_app(&head) {
                    args.push(arg);
                    head = f;
                }
                args.reverse();
                let assumed: Vec<ClassConstraint> = args
                    .into_iter()
                    .zip(&info.params)
                    .filter(|(_, (_, kind))| *kind == Kind::Star)
                    .map(|(arg, _)| ClassConstraint {
                        class_name: standard.clone(),
                        args: vec![arg],
                    })
                    .collect();
                found = ctor.field_types.iter().find_map(|field| {
                    match engine.comparable(&standard, field, &assumed, 0, &mut Vec::new()) {
                        Comparable::Yes => None,
                        _ => Some(field.clone()),
                    }
                });
                if found.is_some() {
                    break;
                }
            }
            drop(engine);
            if let Some(field) = found {
                bag.push(Diagnostic::error(
                    DiagnosticCode::from_static("E02114"),
                    span_for(file, source, decl.span),
                    format!(
                        "cannot derive `{class}` for `{name}`: a field of `{name}` has type \
                         `{}`, which has no `{class}` instance",
                        shown_type(&field)
                    ),
                ));
            }
        }
    }
}
