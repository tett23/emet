//! The modules that declare the types of a program, for the lists of public functions and
//! data types that the host gets (Emet ADR 0184).
//!
//! [`Ty::Con`] has only a name, so the types are lowered once more with [`declared_name`]s.
//! A synonym is lowered in the module that declares it, because the same name can mean
//! another type where the synonym is used.

use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    Kind, LowerCx, ProjectCheckOutput, Ty, TypeEnv, build_data_ret_ty, declared_name,
    lower_scheme_cx, lower_ty, module_id_file_label, split_fun_ty,
};
use crate::diagnostic::DiagnosticBag;
use crate::embed::HostModuleSpec;
use crate::module::{ModuleId, PackageOrigin};
use crate::scope::{ExportedModuleSymbols, TypeNames, host_module_exports};
use crate::syntax::{CtorKind, Decl, Module, TypeExpr, TypeParam, parse_module_recover};

/// A module of the program.
pub(crate) struct LoadedModule<'a> {
    pub(crate) file: Cow<'a, str>,
    pub(crate) source: &'a str,
    pub(crate) ast: Cow<'a, Module>,
    names: OnceCell<TypeNames>,
}

impl<'a> LoadedModule<'a> {
    fn new(file: Cow<'a, str>, source: &'a str, ast: Cow<'a, Module>) -> Self {
        Self {
            file,
            source,
            ast,
            names: OnceCell::new(),
        }
    }
}

/// A type as the type checker lowers it, and the same type with the [`declared_name`]s of
/// the `data` types of packages.
pub(crate) struct DeclaredTy {
    pub(crate) plain: Ty,
    pub(crate) declared: Ty,
}

/// The modules of a program and the types in them.
pub(crate) struct DeclaredTypes<'a> {
    /// The program, unless a source stands alone.
    checked: Option<&'a ProjectCheckOutput>,
    host_modules: &'a [HostModuleSpec],
    modules: BTreeMap<ModuleId, LoadedModule<'a>>,
    /// The bodies of the synonyms, with `None` while one is lowered.
    synonyms: RefCell<BTreeMap<(ModuleId, String), Option<Ty>>>,
}

impl<'a> DeclaredTypes<'a> {
    /// The modules of `checked`. The check parses none when the imports have a cycle, so the
    /// modules of the package that it left out are parsed here.
    pub(crate) fn new(checked: &'a ProjectCheckOutput, host_modules: &'a [HostModuleSpec]) -> Self {
        let mut modules: BTreeMap<ModuleId, LoadedModule<'a>> = checked
            .parsed
            .iter()
            .map(|(id, (file, source, ast))| {
                let module = LoadedModule::new(Cow::Borrowed(file), source, Cow::Borrowed(ast));
                (id.clone(), module)
            })
            .collect();
        let res = &checked.resolution;
        let order = res.topological_order.iter().flatten();
        for id in res.module_files.keys().chain(order) {
            if id.package != PackageOrigin::Current || modules.contains_key(id) {
                continue;
            }
            let file = res.module_files.get(id).map_or_else(
                || Cow::Owned(module_id_file_label(id)),
                |f| Cow::Borrowed(&**f),
            );
            if let Some(source) = res.sources.get(&file)
                && let Some(ast) = parse_module_recover(&file, source, &mut DiagnosticBag::new())
            {
                let module = LoadedModule::new(file, source, Cow::Owned(ast));
                modules.insert(id.clone(), module);
            }
        }
        Self {
            checked: Some(checked),
            host_modules,
            modules,
            synonyms: RefCell::default(),
        }
    }

    /// The source `source` alone, as the entry of a package.
    pub(crate) fn of_source(file: &'a str, source: &'a str, ast: &'a Module) -> Self {
        let module = LoadedModule::new(Cow::Borrowed(file), source, Cow::Borrowed(ast));
        Self {
            checked: None,
            host_modules: &[],
            modules: BTreeMap::from([(ModuleId::root(PackageOrigin::Current), module)]),
            synonyms: RefCell::default(),
        }
    }

    /// The modules of the package of the entry.
    pub(crate) fn package_modules(&self) -> impl Iterator<Item = (&ModuleId, &LoadedModule<'a>)> {
        self.modules
            .iter()
            .filter(|(id, _)| id.package == PackageOrigin::Current)
    }

    fn env(&self, module: &ModuleId) -> Option<&TypeEnv> {
        self.checked?.envs.get(module)
    }

    fn names(&self, module: &ModuleId) -> Option<&TypeNames> {
        let loaded = self.modules.get(module)?;
        Some(loaded.names.get_or_init(|| self.names_of(module, loaded)))
    }

    fn names_of(&self, module: &ModuleId, loaded: &LoadedModule<'_>) -> TypeNames {
        let hosts: BTreeSet<String> = self
            .host_modules
            .iter()
            .map(|host| host.module_name.clone())
            .collect();
        let mut exports: BTreeMap<ModuleId, ExportedModuleSymbols> =
            host_module_exports(self.host_modules).into_iter().collect();
        let mut deps = BTreeSet::new();
        let mut relative = BTreeMap::new();
        if let Some(checked) = self.checked {
            let res = &checked.resolution;
            deps.extend(res.manifest.dependencies.keys().cloned());
            for import in res.module_imports.get(module).into_iter().flatten() {
                let Some(target) = res.resolve_import_target(module, import, &hosts) else {
                    continue;
                };
                if let Some(imported) = self.modules.get(&target) {
                    exports.insert(
                        target.clone(),
                        ExportedModuleSymbols::from_module_for_caller(
                            &target,
                            module,
                            &imported.ast,
                            &deps,
                        ),
                    );
                }
                if let Some(path) = &import.relative_path {
                    relative.insert(path.clone(), target);
                }
            }
        }
        TypeNames::new(
            module,
            loaded.source,
            &loaded.ast,
            &exports,
            &deps,
            &relative,
            &hosts,
        )
    }

    /// The module of the `data` declaration that `name` with the qualifier `quals` means in
    /// `module`. The types of the standard library, the host and Haskell have none.
    pub(crate) fn data_module(
        &self,
        module: &ModuleId,
        quals: &[String],
        name: &str,
    ) -> Option<ModuleId> {
        let found = self.names(module)?.module_of(quals, name)?;
        let is_package = matches!(
            found.package,
            PackageOrigin::Current | PackageOrigin::Dependency(_)
        );
        let declares = |d: &Decl| matches!(d, Decl::Data { name: n, .. } if n == name);
        let decls = &self.modules.get(&found)?.ast.decls;
        (is_package && decls.iter().any(|d| declares(&d.node))).then_some(found)
    }

    fn synonym_body(&self, module: &ModuleId, name: &str) -> Option<Ty> {
        let key = (self.names(module)?.module_of(&[], name)?, name.to_owned());
        if let Some(body) = self.synonyms.borrow().get(&key) {
            return body.clone();
        }
        let env = self.env(&key.0)?;
        let decls = &self.modules.get(&key.0)?.ast.decls;
        let ty = decls.iter().find_map(|d| match &d.node {
            Decl::TypeAlias { name: n, ty, .. } if n == name => Some(&ty.node),
            _ => None,
        })?;
        let rows = env
            .type_synonyms
            .get(name)
            .map(|syn| row_params(&syn.params))
            .unwrap_or_default();
        self.synonyms.borrow_mut().insert(key.clone(), None);
        let body = lower_ty(
            ty,
            &LowerCx {
                row_vars: rows,
                declared: Some(self.scope(&key.0)),
                ..LowerCx::of_env(env)
            },
        );
        self.synonyms.borrow_mut().insert(key, Some(body.clone()));
        Some(body)
    }

    fn scope<'s>(&'s self, module: &'s ModuleId) -> Scope<'s> {
        Scope {
            types: self,
            module,
        }
    }

    /// The type of the signature `ty` in `module` with [`declared_name`]s, when the module was
    /// checked.
    pub(crate) fn signature(&self, module: &ModuleId, ty: &TypeExpr) -> Option<Ty> {
        let cx = LowerCx {
            declared: Some(self.scope(module)),
            ..LowerCx::of_type(ty, self.env(module)?)
        };
        Some(lower_scheme_cx(ty, &cx).ty)
    }

    /// The types of the fields of a constructor of the `data` type `name` in `module`, and the
    /// type of its values, when the module was checked.
    pub(crate) fn constructor(
        &self,
        module: &ModuleId,
        name: &str,
        params: &[TypeParam],
        ctor: &CtorKind,
    ) -> Option<(Vec<DeclaredTy>, DeclaredTy)> {
        let env = self.env(module)?;
        let rows = env
            .get_type(name)
            .map(|info| row_params(&info.params))
            .unwrap_or_default();
        let pair = |mut plain: Ty, declared: Ty| {
            env.show_haskell_names(&mut plain);
            DeclaredTy { plain, declared }
        };
        let field = |ty: &TypeExpr| {
            let mut cx = LowerCx {
                row_vars: rows.clone(),
                ..LowerCx::of_env(env)
            };
            let plain = lower_ty(ty, &cx);
            cx.declared = Some(self.scope(module));
            pair(plain, lower_ty(ty, &cx))
        };
        let result = || {
            let declared = declared_name(name, &module.to_string());
            pair(
                build_data_ret_ty(name, params, &rows),
                build_data_ret_ty(&declared, params, &rows),
            )
        };
        Some(match ctor {
            CtorKind::Positional(tys) => (tys.iter().map(|t| field(&t.node)).collect(), result()),
            CtorKind::Record(fields) => (
                fields.iter().map(|f| field(&f.node.ty.node)).collect(),
                result(),
            ),
            CtorKind::Gadt(ty) => {
                let mut cx = LowerCx::of_type(&ty.node, env);
                let (plain, plain_result) = split_fun_ty(&lower_scheme_cx(&ty.node, &cx).ty);
                cx.declared = Some(self.scope(module));
                let (declared, result) = split_fun_ty(&lower_scheme_cx(&ty.node, &cx).ty);
                (
                    plain
                        .into_iter()
                        .zip(declared)
                        .map(|(p, d)| pair(p, d))
                        .collect(),
                    pair(plain_result, result),
                )
            }
        })
    }
}

/// The parameters of kind `Row`.
fn row_params(params: &[(String, Kind)]) -> BTreeSet<String> {
    params
        .iter()
        .filter(|(_, kind)| *kind == Kind::Row)
        .map(|(name, _)| name.clone())
        .collect()
}

/// The names that a module sees.
#[derive(Clone, Copy)]
pub(super) struct Scope<'a> {
    types: &'a DeclaredTypes<'a>,
    module: &'a ModuleId,
}

impl Scope<'_> {
    pub(super) fn data_module(&self, quals: &[String], name: &str) -> Option<ModuleId> {
        self.types.data_module(self.module, quals, name)
    }

    pub(super) fn synonym_body(&self, name: &str) -> Option<Ty> {
        self.types.synonym_body(self.module, name)
    }
}
