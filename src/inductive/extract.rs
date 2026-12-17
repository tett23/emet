use std::collections::{BTreeMap, BTreeSet};

use crate::diagnostic::{ByteRange, DiagnosticBag, Severity, Span};
use crate::syntax::{
    CtorKind, DataCtor, Decl, EqBody, Expr, FunEq, Module, Pattern, Spanned, TypeExpr, parse_module,
};
use crate::typesys::{Scheme, Ty, check_module_with_artifacts};

use super::{Definition, Term};

pub(super) fn model(file: &str, source: &str, functions: &[&str]) -> Result<Vec<Definition>, Span> {
    let at = |range: ByteRange| Span::from_source(file, source, range.start, range.end);
    let mut diagnostics = DiagnosticBag::default();
    let module = parse_module(file, source, &mut diagnostics).ok_or_else(|| {
        first_error(&diagnostics).unwrap_or_else(|| at(ByteRange::new(0, source.len())))
    })?;
    crate::module::check_duplicate_and_conflicting_imports_in_module(
        file,
        source,
        &module,
        &mut diagnostics,
    );
    crate::module::check_standalone_explicit_import_collisions(
        file,
        source,
        &module,
        &mut diagnostics,
    );
    let artifacts = check_module_with_artifacts(file, source, &module, &mut diagnostics);
    if let Some(error) = first_error(&diagnostics) {
        return Err(error);
    }
    extract(&module, &artifacts.top_level_schemes, functions).map_err(at)
}

fn first_error(diagnostics: &DiagnosticBag) -> Option<Span> {
    diagnostics
        .resolve()
        .into_iter()
        .find(|diag| diag.severity() == Severity::Error)
        .map(|diag| diag.span().clone())
}

struct NatConstructors<'a> {
    zero: &'a str,
    successor: &'a str,
}

fn classify_nat<'a>(module: &'a Module, name: &str) -> Option<NatConstructors<'a>> {
    let [first, second] = module.decls.iter().find_map(|decl| match &decl.node {
        Decl::Data {
            name: actual,
            params,
            ctors,
            ..
        } if actual == name && params.is_empty() => Some(ctors.as_slice()),
        _ => None,
    })?
    else {
        return None;
    };
    let (zero, successor) = if matches!(&first.node.kind, CtorKind::Positional(fields) if fields.is_empty())
    {
        (&first.node, &second.node)
    } else {
        (&second.node, &first.node)
    };
    match (zero, successor) {
        (
            DataCtor {
                name: zero,
                kind: CtorKind::Positional(empty),
            },
            DataCtor {
                name: successor,
                kind: CtorKind::Positional(single),
            },
        ) if empty.is_empty()
            && matches!(single.as_slice(), [field]
                if matches!(&field.node, TypeExpr::Con(recursive) if recursive == name)) =>
        {
            Some(NatConstructors { zero, successor })
        }
        _ => None,
    }
}

fn signature(scheme: &Scheme) -> Option<(&str, usize)> {
    if !scheme.constraints.is_empty() {
        return None;
    }
    let (mut ty, mut arity) = (&scheme.ty, 0);
    let mut input_type = None;
    while let Ty::Fun {
        multiplicity: crate::syntax::Multiplicity::Many,
        param_name: None,
        param,
        effect,
        ret,
    } = ty
    {
        let Ty::Con(name) = param.as_ref() else {
            return None;
        };
        if !effect.is_pure() || input_type.get_or_insert(name) != &name {
            return None;
        }
        ty = ret;
        arity += 1;
    }
    match ty {
        Ty::Con(name) if input_type == Some(name) => Some((name, arity)),
        _ => None,
    }
}

type SignatureTable<'a> = BTreeMap<&'a str, usize>;
type CallSite<'a> = (&'a str, ByteRange);

#[derive(Clone, Copy)]
struct SourceFunction<'a> {
    name: &'a str,
    arity: usize,
    signature_span: ByteRange,
}

fn extract(
    module: &Module,
    schemes: &BTreeMap<String, Scheme>,
    functions: &[&str],
) -> Result<Vec<Definition>, ByteRange> {
    let mut signatures = SignatureTable::new();
    let mut selected = Vec::new();
    for &name in functions {
        let signature_span = module
            .decls
            .iter()
            .find_map(|decl| match &decl.node {
                Decl::TypeSig {
                    name: symbol,
                    ty,
                    is_lazy: false,
                    ..
                } if symbol == name => Some(ty.span),
                _ => None,
            })
            .ok_or(ByteRange::new(0, 0))?;
        let (type_name, arity) = schemes
            .get(name)
            .and_then(signature)
            .ok_or(signature_span)?;
        let constructors = classify_nat(module, type_name).ok_or(signature_span)?;
        if signatures.insert(name, arity).is_some() {
            return Err(signature_span);
        }
        selected.push((
            SourceFunction {
                name,
                arity,
                signature_span,
            },
            constructors,
        ));
    }

    let mut definitions = Vec::new();
    let mut dependencies = BTreeMap::new();
    for (function, constructors) in selected {
        let lower = Lower {
            function,
            constructors,
            signatures: &signatures,
            dependencies: Vec::new(),
        };
        let (definition, calls) = lower.definition(module)?;
        definitions.push(definition);
        dependencies.insert(function.name, calls);
    }
    check_dependencies(functions, &dependencies)?;
    Ok(definitions)
}

// The only recursive edges left out here are local, structurally decreasing
// self calls, which the branch lowerer checks before adding a dependency.
fn check_dependencies<'a>(
    functions: &[&'a str],
    dependencies: &BTreeMap<&'a str, Vec<CallSite<'a>>>,
) -> Result<(), ByteRange> {
    fn visit<'a>(
        name: &'a str,
        dependencies: &BTreeMap<&'a str, Vec<CallSite<'a>>>,
        active: &mut BTreeSet<&'a str>,
        done: &mut BTreeSet<&'a str>,
    ) -> Result<(), ByteRange> {
        if done.contains(name) {
            return Ok(());
        }
        active.insert(name);
        for &(callee, span) in &dependencies[name] {
            if active.contains(callee) {
                return Err(span);
            }
            visit(callee, dependencies, active, done)?;
        }
        active.remove(name);
        done.insert(name);
        Ok(())
    }
    let (mut active, mut done) = (BTreeSet::new(), BTreeSet::new());
    for name in functions {
        visit(name, dependencies, &mut active, &mut done)?;
    }
    Ok(())
}

struct Lower<'a, 'signatures> {
    function: SourceFunction<'a>,
    constructors: NatConstructors<'a>,
    signatures: &'signatures SignatureTable<'a>,
    dependencies: Vec<CallSite<'a>>,
}

impl<'a> Lower<'a, '_> {
    fn definition(
        mut self,
        module: &'a Module,
    ) -> Result<(Definition, Vec<CallSite<'a>>), ByteRange> {
        let equations: Vec<_> = module
            .decls
            .iter()
            .filter_map(|decl| match &decl.node {
                Decl::FunEq(eq) if eq.name == self.function.name => {
                    Some(Spanned::new(eq, decl.span))
                }
                _ => None,
            })
            .collect();

        let mut zero = None;
        let mut step = None;
        let (branches, matched) = self.branches(&equations)?;
        for (head, rest, body) in branches {
            let (is_step, mut slots) = match &head.node {
                Pattern::Con { name, args }
                    if name == self.constructors.zero && args.is_empty() =>
                {
                    (false, Vec::new())
                }
                Pattern::Con { name, args } if name == self.constructors.successor => {
                    let [previous] = args.as_slice() else {
                        return Err(head.span);
                    };
                    (true, vec![binding(previous)?])
                }
                _ => return Err(head.span),
            };
            let mut parameters = BTreeSet::new();
            if let Some(argument) = matched {
                parameters.insert(argument);
            } else if let [Some(previous)] = slots.as_slice() {
                parameters.insert(previous);
            }
            for param in rest {
                let slot = binding(param)?;
                if slot.is_some_and(|name| !parameters.insert(name)) {
                    return Err(param.span);
                }
                slots.push(slot);
            }
            let bindings = Bindings {
                slots,
                matched,
                is_step,
            };
            let term = self.term(body, &bindings)?;
            let branch = if is_step { &mut step } else { &mut zero };
            if branch.replace(term).is_some() {
                return Err(head.span);
            }
        }
        let (Some(zero), Some(step)) = (zero, step) else {
            return Err(self.function.signature_span);
        };
        Ok((
            Definition {
                id: self.function.name.into(),
                arity: self.function.arity,
                zero,
                step,
            },
            self.dependencies,
        ))
    }

    fn branches(
        &self,
        equations: &[Spanned<&'a FunEq>],
    ) -> Result<([Branch<'a>; 2], Option<&'a str>), ByteRange> {
        let equation_parts = |eq: &Spanned<&'a FunEq>| {
            if eq.node.is_lazy
                || !eq.node.where_clauses.is_empty()
                || eq.node.params.len() != self.function.arity
            {
                return Err(eq.span);
            }
            let (head, rest) = eq.node.params.split_first().ok_or(eq.span)?;
            Ok((head, rest, simple(&eq.node.body, eq.span)?))
        };
        match equations {
            [first, second] => Ok(([equation_parts(first)?, equation_parts(second)?], None)),
            [single] => {
                let (param, rest, body) = equation_parts(single)?;
                let argument = binding(param)?.ok_or(param.span)?;
                let Expr::Case {
                    scrutinee,
                    branches,
                } = &body.node
                else {
                    return Err(body.span);
                };
                if !matches!(&scrutinee.node, Expr::Var(name) if name == argument) {
                    return Err(scrutinee.span);
                }
                let [first, second] = branches.as_slice() else {
                    return Err(body.span);
                };
                Ok((
                    [
                        (&first.node.pat, rest, simple(&first.node.body, first.span)?),
                        (
                            &second.node.pat,
                            rest,
                            simple(&second.node.body, second.span)?,
                        ),
                    ],
                    Some(argument),
                ))
            }
            _ => Err(self.function.signature_span),
        }
    }

    fn term(
        &mut self,
        expr: &'a Spanned<Expr>,
        bindings: &Bindings<'_>,
    ) -> Result<Term, ByteRange> {
        let mut args = Vec::new();
        let mut head = expr;
        while let Expr::App(callee, arg) = &head.node {
            args.push(arg.as_ref());
            head = callee;
        }
        args.reverse();
        match &head.node {
            Expr::Con(name) if name == self.constructors.zero && args.is_empty() => Ok(Term::Zero),
            Expr::Con(name) if name == self.constructors.successor && args.len() == 1 => {
                Ok(Term::Succ(Box::new(self.term(args[0], bindings)?)))
            }
            Expr::Var(name) => {
                if let Some(term) = bindings.find(name) {
                    return if args.is_empty() {
                        Ok(term)
                    } else {
                        Err(expr.span)
                    };
                }
                let argc = self.signatures.get(name.as_str()).ok_or(expr.span)?;
                if args.len() != *argc {
                    return Err(expr.span);
                }
                let terms = args
                    .into_iter()
                    .map(|arg| self.term(arg, bindings))
                    .collect::<Result<Vec<_>, _>>()?;
                if name == self.function.name {
                    if !bindings.is_step
                        || !terms
                            .iter()
                            .enumerate()
                            .all(|(i, term)| *term == Term::Bound(i))
                    {
                        return Err(expr.span);
                    }
                } else {
                    self.dependencies.push((name, expr.span));
                }
                Ok(Term::Call(name.clone(), terms))
            }
            _ => Err(expr.span),
        }
    }
}

type Branch<'a> = (
    &'a Spanned<Pattern>,
    &'a [Spanned<Pattern>],
    &'a Spanned<Expr>,
);

fn simple(body: &EqBody, span: ByteRange) -> Result<&Spanned<Expr>, ByteRange> {
    match body {
        EqBody::Simple(expr) => Ok(expr),
        EqBody::Guarded(_) | EqBody::With { .. } => Err(span),
    }
}

struct Bindings<'a> {
    slots: Vec<Option<&'a str>>,
    matched: Option<&'a str>,
    is_step: bool,
}

impl Bindings<'_> {
    fn find(&self, name: &str) -> Option<Term> {
        if let Some(index) = self.slots.iter().position(|slot| *slot == Some(name)) {
            return Some(Term::Bound(index));
        }
        if self.matched == Some(name) {
            // In a case branch, the original argument is zero or S(predecessor).
            return Some(if self.is_step {
                Term::Succ(Box::new(Term::Bound(0)))
            } else {
                Term::Zero
            });
        }
        None
    }
}

fn binding(pattern: &Spanned<Pattern>) -> Result<Option<&str>, ByteRange> {
    match &pattern.node {
        Pattern::Var(name) => Ok(Some(name)),
        Pattern::Wildcard => Ok(None),
        _ => Err(pattern.span),
    }
}
