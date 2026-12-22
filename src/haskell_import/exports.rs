//! The Emet functions that Haskell modules can import, and their Haskell types (Emet ADR 0153).

use std::collections::{BTreeMap, BTreeSet};

use super::{haskell_module_names, names};
use crate::diagnostic::Span;
use crate::eval::subst_type_expr;
use crate::module::{ImportDecl, ImportItems, ModuleId, PackageOrigin};
use crate::syntax::{Decl, Module, Spanned, TypeExpr, VisibilitySpec, declared_lazy_params};
use crate::typesys::Ty;

/// An Emet top-level function signature injected into Haskell compilation for 2-pass mutual recursion.
#[derive(Debug, Clone)]
pub struct ExternalEmetBridge {
    pub hs_module_names: Vec<String>,
    pub name: String,
    pub emet_core_symbol: String,
    pub bridge_core_symbol: String,
    pub arity: usize,
    /// Per parameter, whether the function declares it `lazy`.
    pub lazy_params: Vec<bool>,
    /// The signature, with the type synonyms expanded and the imported Haskell types qualified.
    pub emet_sig_ty: TypeExpr,
    /// The name of the function to show in a diagnostic, such as `Main.double`.
    pub shown_name: String,
    /// Where the signature is.
    pub sig_span: Span,
}

type ParsedModules = BTreeMap<ModuleId, (String, String, Module)>;

/// Extracts exportable Emet function signatures for pass-1 Haskell external symbol injection.
#[must_use]
pub fn extract_emet_external_symbols(
    parsed_modules: &ParsedModules,
    module_imports: &BTreeMap<ModuleId, Vec<ImportDecl>>,
    entry_id: &ModuleId,
    package_name: &str,
) -> Vec<ExternalEmetBridge> {
    let scope = SignatureScope {
        parsed: parsed_modules,
        imports: module_imports,
    };
    let mut out = Vec::new();
    for (mod_id, (file, source, module)) in parsed_modules {
        let is_entry = mod_id == entry_id;
        let mod_id_str = mod_id.to_string();
        let hs_module_names = haskell_module_names(mod_id, is_entry, package_name);
        let shown_module = match mod_id.segments.as_slice() {
            [] => "Main".to_owned(),
            segs => segs.join("::"),
        };
        let fun_names: BTreeSet<&str> = module
            .decls
            .iter()
            .filter_map(|decl| match &decl.node {
                Decl::FunEq(eq) => Some(eq.name.as_str()),
                _ => None,
            })
            .collect();

        for decl in &module.decls {
            let Decl::TypeSig { vis, name, ty, .. } = &decl.node else {
                continue;
            };
            if (!is_entry && *vis == VisibilitySpec::Private) || !fun_names.contains(name.as_str())
            {
                continue;
            }
            let equations = module.decls.iter().filter_map(|d| match &d.node {
                Decl::FunEq(eq) if eq.name == *name => Some(eq),
                _ => None,
            });
            let emet_core_symbol =
                crate::compiler::mcore::mangle_module_symbol(&mod_id_str, is_entry, name);
            out.push(ExternalEmetBridge {
                hs_module_names: hs_module_names.clone(),
                name: name.clone(),
                bridge_core_symbol: format!("__hs_to_emet__{emet_core_symbol}"),
                emet_core_symbol,
                arity: arity_of(&ty.node),
                lazy_params: declared_lazy_params(equations, Some(&ty.node)),
                emet_sig_ty: scope.expand(mod_id, &ty.node, 0),
                shown_name: format!("{shown_module}.{name}"),
                sig_span: Span::from_source(file, source, decl.span.start, decl.span.end),
            });
        }
    }
    out
}

fn arity_of(ty: &TypeExpr) -> usize {
    match ty {
        TypeExpr::Forall { ty, .. }
        | TypeExpr::Constrained { ty, .. }
        | TypeExpr::EffectAnnotated { ty, .. } => arity_of(&ty.node),
        TypeExpr::Fun { ret, .. } | TypeExpr::DepFun { ret, .. } => 1 + arity_of(&ret.node),
        _ => 0,
    }
}

/// What a type name stands for in the module that writes it.
enum Meaning<'a> {
    Synonym {
        owner: &'a ModuleId,
        params: Vec<&'a str>,
        ty: &'a TypeExpr,
    },
    Haskell(Vec<String>),
    Other,
}

/// Synonyms nested deeper than this are left as they are. The type checker reports the cycle.
const MAX_SYNONYM_DEPTH: usize = 64;

struct SignatureScope<'a> {
    parsed: &'a ParsedModules,
    imports: &'a BTreeMap<ModuleId, Vec<ImportDecl>>,
}

impl SignatureScope<'_> {
    fn synonym(&self, owner: &ModuleId, name: &str) -> Option<Meaning<'_>> {
        let (owner, (_, _, module)) = self.parsed.get_key_value(owner)?;
        module.decls.iter().find_map(|decl| match &decl.node {
            Decl::TypeAlias {
                name: n,
                params,
                ty,
                ..
            } if n == name => Some(Meaning::Synonym {
                owner,
                params: params.iter().map(|p| p.name.as_str()).collect(),
                ty: &ty.node,
            }),
            Decl::Data { name: n, .. } if n == name => Some(Meaning::Other),
            _ => None,
        })
    }

    fn meaning(&self, mod_id: &ModuleId, name: &str) -> Meaning<'_> {
        if let Some(found) = self.synonym(mod_id, name) {
            return found;
        }
        for import in self.imports.get(mod_id).into_iter().flatten() {
            let Some(target) = &import.resolved_module else {
                continue;
            };
            let is_listed = match &import.items {
                ImportItems::Named(items) => items.iter().any(|(item, _)| item == name),
                ImportItems::All => true,
                ImportItems::Module | ImportItems::Empty => false,
            };
            if !is_listed {
                continue;
            }
            let root = match &target.package {
                PackageOrigin::HsStd => "hs",
                PackageOrigin::Dependency(dep) if !self.parsed.contains_key(target) => dep,
                _ => match self.synonym(target, name) {
                    Some(found) => return found,
                    None => continue,
                },
            };
            // `import h::*` brings names of other languages' prelude types into question only
            // when nothing else defines them.
            if matches!(import.items, ImportItems::All) && is_emet_builtin(name) {
                continue;
            }
            let path = std::iter::once(root.to_owned())
                .chain(target.segments.iter().cloned())
                .chain([name.to_owned()]);
            return Meaning::Haskell(path.collect());
        }
        Meaning::Other
    }

    fn expand(&self, mod_id: &ModuleId, ty: &TypeExpr, depth: usize) -> TypeExpr {
        let sub = |t: &Spanned<TypeExpr>| {
            Box::new(Spanned::new(self.expand(mod_id, &t.node, depth), t.span))
        };
        match ty {
            TypeExpr::Con(_) | TypeExpr::App(..) => {
                let (head, args) = spine(ty);
                let args: Vec<Box<Spanned<TypeExpr>>> = args.into_iter().map(sub).collect();
                let (head, args) = match head {
                    TypeExpr::Con(name) => match self.meaning(mod_id, name) {
                        Meaning::Synonym { owner, params, ty }
                            if params.len() <= args.len() && depth < MAX_SYNONYM_DEPTH =>
                        {
                            let mut args = args;
                            let rest = args.split_off(params.len());
                            let map: BTreeMap<String, TypeExpr> = params
                                .iter()
                                .map(|p| (*p).to_owned())
                                .zip(args.into_iter().map(|a| a.node))
                                .collect();
                            let body = self.expand(owner, ty, depth + 1);
                            (subst_type_expr(&body, &map), rest)
                        }
                        Meaning::Haskell(path) => (TypeExpr::QualifiedCon(path), args),
                        _ => (head.clone(), args),
                    },
                    other => (other.clone(), args),
                };
                args.into_iter().fold(head, |f, a| {
                    let span = a.span;
                    TypeExpr::App(Box::new(Spanned::new(f, span)), a)
                })
            }
            TypeExpr::Fun {
                multiplicity,
                param,
                effect,
                ret,
            } => TypeExpr::Fun {
                multiplicity: *multiplicity,
                param: sub(param),
                effect: effect.clone(),
                ret: sub(ret),
            },
            TypeExpr::DepFun {
                multiplicity,
                param_name,
                param,
                effect,
                ret,
            } => TypeExpr::DepFun {
                multiplicity: *multiplicity,
                param_name: param_name.clone(),
                param: sub(param),
                effect: effect.clone(),
                ret: sub(ret),
            },
            TypeExpr::Forall { binders, ty } => TypeExpr::Forall {
                binders: binders.clone(),
                ty: sub(ty),
            },
            TypeExpr::Constrained { constraints, ty } => TypeExpr::Constrained {
                constraints: constraints.clone(),
                ty: sub(ty),
            },
            TypeExpr::EffectAnnotated { effect, ty } => TypeExpr::EffectAnnotated {
                effect: effect.clone(),
                ty: sub(ty),
            },
            TypeExpr::Lazy(ty) => TypeExpr::Lazy(sub(ty)),
            _ => ty.clone(),
        }
    }
}

fn is_emet_builtin(name: &str) -> bool {
    matches!(
        name,
        "Int" | "Nat" | "Rat" | "Bool" | "Char" | "String" | "List" | "Maybe" | "Either"
    )
}

fn spine(ty: &TypeExpr) -> (&TypeExpr, Vec<&Spanned<TypeExpr>>) {
    let mut args = Vec::new();
    let mut head = ty;
    while let TypeExpr::App(f, a) = head {
        args.push(&**a);
        head = &f.node;
    }
    args.reverse();
    (head, args)
}

/// The type of an Emet function as Haskell sees it, or the first Emet type in it, written as
/// in the source. `owner_of` gives the `Ty::Con` name of a type of a module that the project
/// compiles.
pub(super) fn haskell_signature(
    ty: &TypeExpr,
    owner_of: &dyn Fn(&[String]) -> Option<String>,
) -> Result<Ty, String> {
    match ty {
        TypeExpr::Forall { ty, .. }
        | TypeExpr::Constrained { ty, .. }
        | TypeExpr::EffectAnnotated { ty, .. } => haskell_signature(&ty.node, owner_of),
        TypeExpr::Fun { param, ret, .. } | TypeExpr::DepFun { param, ret, .. } => Ok(Ty::Fun {
            multiplicity: crate::syntax::Multiplicity::Many,
            param_name: None,
            param: Box::new(haskell_type(&param.node, owner_of)?),
            effect: crate::typesys::EffRow::pure(),
            ret: Box::new(haskell_signature(&ret.node, owner_of)?),
        }),
        other => haskell_type(other, owner_of),
    }
}

fn haskell_type(
    ty: &TypeExpr,
    owner_of: &dyn Fn(&[String]) -> Option<String>,
) -> Result<Ty, String> {
    match ty {
        TypeExpr::Lazy(ty) => haskell_type(&ty.node, owner_of),
        TypeExpr::Refined { base, .. } => haskell_type(&base.node, owner_of),
        TypeExpr::Var(name) => Ok(Ty::Var(name.clone())),
        TypeExpr::QualifiedCon(path) => names::builtin_type(path)
            .or_else(|| owner_of(path).map(Ty::Con))
            .ok_or_else(|| path.join("::")),
        TypeExpr::App(f, a) => {
            // The head decides first, so that `List Int` is named as a whole.
            let head = haskell_type(spine(ty).0, owner_of)
                .map_err(|_| crate::lsp::render_type_expr(ty))?;
            let f = match &f.node {
                TypeExpr::App(..) => haskell_type(&f.node, owner_of)?,
                _ => head,
            };
            Ok(Ty::App(
                Box::new(f),
                Box::new(haskell_type(&a.node, owner_of)?),
            ))
        }
        other => Err(crate::lsp::render_type_expr(other)),
    }
}
